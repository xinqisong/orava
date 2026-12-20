import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { after, test } from 'node:test'
import { chromium } from 'playwright-core'
import { createServer } from 'vite'

const server = await createServer({
  cacheDir: '../node_modules/.vite-settings-lazy',
  server: { port: 0, hmr: false },
})
await server.listen()
after(() => server.close())

const { drainPendingSaves } = await server.ssrLoadModule('/windows/settings/closeDrain.ts')

test('Settings lazy-loads heavy non-general tabs behind Suspense', async () => {
  const source = await readFile(
    new URL('../src/windows/settings/Settings.tsx', import.meta.url),
    'utf8',
  )

  for (const mod of ['SyncSettings', 'PrivacySettings', 'GlassLabSettings', 'AboutSettings']) {
    assert.match(
      source,
      new RegExp(`const ${mod} = lazy\\(`),
      `${mod} must be loaded with React.lazy`,
    )
    assert.doesNotMatch(
      source,
      new RegExp(`^import\\s+\\{[^}]*\\b${mod}\\b`, 'm'),
      `${mod} must not be statically imported on initial General tab load`,
    )
  }

  assert.match(source, /<Suspense\s+fallback=/, 'Settings must wrap lazy tabs in Suspense')
  assert.doesNotMatch(
    source,
    /commands\.storageStats\(/,
    'storageStats should load lazily inside PrivacySettings rather than on General tab mount',
  )
})

test('Settings browser tab switching loads lazy modules on demand with zero errors', async (t) => {
  const browser = await chromium.launch({
    channel: process.env.BROWSER_CHANNEL ?? (process.platform === 'win32' ? 'msedge' : 'chrome'),
  })
  t.after(() => browser.close())
  const page = await browser.newPage({ viewport: { width: 920, height: 640 } })
  page.setDefaultTimeout(9000)

  const errors = []
  const requestedUrls = []
  page.on('pageerror', (e) => errors.push(e.message))
  page.on('console', (m) => {
    if (m.type() === 'error') errors.push(m.text())
  })
  page.on('request', (req) => {
    requestedUrls.push(req.url())
  })

  const url = server.resolvedUrls.local[0] + 'windows/settings/index.html'
  await page.goto(url)
  await page.locator('.settings-heading h1').waitFor()

  // 打开默认“通用”页时，不应预先请求非首屏重模块。
  for (const lazyMod of ['SyncSettings', 'PrivacySettings', 'GlassLabSettings', 'AboutSettings']) {
    assert.equal(
      requestedUrls.some((u) => u.includes(lazyMod)),
      false,
      `General tab must not eagerly load ${lazyMod}`,
    )
  }

  const tabs = page.locator('nav button')
  const checks = [
    { index: 1, moduleName: 'GlassLabSettings' },
    { index: 3, moduleName: 'PrivacySettings' },
    { index: 4, moduleName: 'SyncSettings' },
    { index: 5, moduleName: 'AboutSettings' },
  ]
  for (const { index, moduleName } of checks) {
    await tabs.nth(index).click()
    await page.locator('[data-settings-tab-fallback]').waitFor({ state: 'detached' })
    await page.waitForFunction(() => true)
    assert.equal(
      requestedUrls.some((u) => u.includes(moduleName)),
      true,
      `Switching to tab index ${index} must dynamically load ${moduleName}`,
    )
  }

  assert.deepEqual(errors, [])
})

test('drainPendingSaves waits for in-flight settings_patch and honors bounded timeout', async () => {
  let completed = false
  const fastSave = new Promise((resolve) => {
    setTimeout(() => {
      completed = true
      resolve(true)
    }, 20)
  })
  await drainPendingSaves(fastSave, 500)
  assert.equal(completed, true)

  const started = Date.now()
  const stuckSave = new Promise(() => {})
  await drainPendingSaves(stuckSave, 60)
  const elapsed = Date.now() - started
  assert.ok(elapsed >= 45 && elapsed < 500, `expected bounded timeout, got ${elapsed}ms`)
})

test('close drains saves appended while waiting for the previous write', async () => {
  let resolve
  let tail = Promise.resolve()
  const waiting = drainPendingSaves(() => tail, 1000)
  tail = new Promise((done) => {
    resolve = done
  })
  let drained = false
  const closing = waiting.then(() => {
    drained = true
  })
  await new Promise((done) => setTimeout(done, 15))
  assert.equal(drained, false)
  resolve()
  await closing
  assert.equal(drained, true)
})
