import assert from 'node:assert/strict'
import test from 'node:test'
import { chromium } from 'playwright-core'
import { createServer } from 'vite'

// Run from app with node --test scripts/glass.test.mjs and a local Edge or Chrome.
test('Labs switches the live renderer and respects accessibility preferences', async (t) => {
  const server = await createServer({
    cacheDir: '../node_modules/.vite-glass',
    server: { port: 0, strictPort: false, open: false },
    plugins: [
      {
        name: 'settings-test',
        transformIndexHtml(html) {
          return html.replace(
            'src="./main.tsx"></script>',
            `>
    import { commands } from '/lib/ipc.ts'
    import { useSettingsStore } from '/stores/settings.ts'
    let settings = {...useSettingsStore.getState().settings, language:'en'}
    commands.settingsGet = async () => settings
    const channel = new BroadcastChannel('settings-test')
    channel.onmessage = ({data}) => useSettingsStore.getState().applyExternal(data)
    commands.settingsPatch = async next => {
      settings = {...settings,...next}
      channel.postMessage(settings)
      return settings
    }
    commands.clipsPage = async () => ({items:[],nextCursor:null})
    commands.appInfo = async () => ({isDev:false})
    commands.storageStats = async () => ({count:0,totalBytes:0,dataDir:''})
    await import('./main.tsx')
   </script>`,
          )
        },
      },
    ],
  })
  t.after(() => server.close())
  await server.listen()
  const browser = await chromium.launch({
    channel: process.env.BROWSER_CHANNEL ?? (process.platform === 'win32' ? 'msedge' : 'chrome'),
    args: ['--enable-unsafe-swiftshader'],
  })
  t.after(() => browser.close())
  const context = await browser.newContext({ reducedMotion: 'no-preference' })
  await t.test('applyAppearance and snapshot agree before and after settings load', async () => {
    const probe = await context.newPage()
    await probe.route('**/probe.html', (route) =>
      route.fulfill({ contentType: 'text/html', body: '<!doctype html><html></html>' }),
    )
    await probe.goto(new URL('/probe.html', server.resolvedUrls.local[0]).href)
    const modes = await probe.evaluate(async () => {
      const { snapshot } = await import('/components/glass/runtime.ts')
      const { applyAppearance } = await import('/lib/theme.ts')
      const read = () => [
        globalThis.document.documentElement.dataset.glassRenderer,
        snapshot().split('/')[0],
      ]
      const results = [read()]
      for (const liquidGlassEffect of [false, true, false]) {
        applyAppearance({ theme: 'light', language: 'en', liquidGlassEffect })
        results.push(read())
      }
      return results
    })
    assert.deepEqual(
      modes,
      ['lightweight', 'lightweight', 'glass', 'lightweight'].map((mode) => [mode, mode]),
    )
    await probe.close()
  })
  const page = await context.newPage()
  page.setDefaultTimeout(10000)
  const errors = []
  page.on('pageerror', (error) => errors.push(error.message))
  page.on('console', (msg) => {
    if (msg.type() === 'error') errors.push(msg.text())
  })
  const imports = []
  page.on('request', (req) => {
    if (req.url().includes('/glass-upstream/')) imports.push(req.url())
  })
  await page.goto(new URL('/windows/settings/index.html', server.resolvedUrls.local[0]).href)
  await page.getByText('Labs', { exact: true }).click()
  const toggle = page.getByRole('switch')
  const profile = () =>
    page.evaluate(
      async () => (await import('/components/glass/runtime.ts')).snapshot().split('/')[0],
    )
  const renderer = () => page.locator('html').getAttribute('data-glass-renderer')
  assert.equal(await toggle.getAttribute('aria-checked'), 'false')
  assert.equal(await renderer(), 'lightweight')
  assert.equal(await profile(), 'lightweight')
  assert.deepEqual(imports, [])
  const host = page.locator('.settings-window[data-glass-host]')
  const panel = await context.newPage()
  panel.on('pageerror', (error) => errors.push(error.message))
  panel.on('console', (msg) => {
    if (msg.type() === 'error') errors.push(msg.text())
  })
  await panel.goto(new URL('/windows/panel/index.html', server.resolvedUrls.local[0]).href)
  await panel.locator('.orava-panel').waitFor()
  const panelHost = panel.locator('[data-glass-host]').first()
  await toggle.click()
  await host.waitFor()
  await panelHost.waitFor({ state: 'attached', timeout: 5000 })
  assert.equal(await renderer(), 'glass')
  assert.equal(await profile(), 'glass')
  assert.equal(await toggle.getAttribute('aria-checked'), 'true')
  await page.emulateMedia({ forcedColors: 'active' })
  await host.waitFor({ state: 'detached' })
  assert.equal(await profile(), 'solid')
  await page.emulateMedia({ forcedColors: 'none', reducedMotion: 'reduce' })
  await host.waitFor({ state: 'detached' })
  assert.equal(await profile(), 'solid')
  await page.emulateMedia({ reducedMotion: 'no-preference' })
  await host.waitFor()
  await toggle.click()
  await host.waitFor({ state: 'detached' })
  assert.equal(await renderer(), 'lightweight')
  assert.equal(await profile(), 'lightweight')
  assert.equal(await toggle.getAttribute('aria-checked'), 'false')
  await toggle.click()
  await host.waitFor()
  await toggle.click()
  await host.waitFor({ state: 'detached' })
  await panelHost.waitFor({ state: 'detached', timeout: 5000 })
  assert.deepEqual(errors, [])
})
