import assert from 'node:assert/strict'
import test from 'node:test'
import { chromium } from 'playwright-core'
import { createServer } from 'vite'

test('dock geometry, privacy, paste, close and restore with synthetic history', async (t) => {
  const server = await createServer({
    cacheDir: '../node_modules/.vite-edge-dock',
    server: { port: 0, strictPort: false, open: false },
    plugins: [
      {
        name: 'dock-test',
        transformIndexHtml(html) {
          return html.replace(
            'src="/windows/edge-dock/main.tsx"></script>',
            `>
 import { commands } from '/lib/ipc.ts'
 import { useSettingsStore as store } from '/stores/settings.ts'
 const settings={...store.getState().settings,language:'en',edgeDockHoverDelayMs:150}
 globalThis.change=patch=>store.getState().applyExternal({...Object.assign(settings,patch)})
 commands.settingsGet=async()=>({...settings})
 commands.clipsPage=async()=>({items:Array.from({length:21},(_,i)=>({id:String(i),kind:'text',previewText:i===1?'secret sample':'Note '+i,sensitive:i===1}))})
 globalThis.pastes=[]
 commands.edgeDockPaste=async(id,plain,copy)=>{globalThis.pastes.push([id,plain,copy]);return {copied:true,pasted:!plain}}
 commands.edgeDockAction=async action=>{if(action==='disable')globalThis.change({edgeDockEnabled:false})}
 await import('/windows/edge-dock/main.tsx')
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
  })
  t.after(() => browser.close())
  const page = await browser.newPage({
    viewport: { width: 480, height: 520 },
    reducedMotion: 'reduce',
  })
  page.setDefaultTimeout(6000)
  const errors = []
  page.on('pageerror', (e) => errors.push(e.message))
  page.on('console', (m) => {
    if (m.type() === 'error') errors.push(m.text())
  })
  await page.goto(new URL('/edge-dock.html', server.resolvedUrls.local[0]).href)
  const handle = page.locator('.handle')
  await handle.waitFor()
  for (const theme of ['light', 'dark'])
    for (const edgeDockStyle of ['squirrel', 'tab', 'minimal'])
      for (const edgeDockEdge of ['left', 'right']) {
        const patch = { theme, edgeDockStyle, edgeDockEdge }
        await page.evaluate((p) => globalThis.change(p), patch)
        await page.waitForFunction(
          (p) =>
            globalThis.document.documentElement.dataset.theme === p.theme &&
            globalThis.document.querySelector('main')?.dataset.edge === p.edgeDockEdge &&
            globalThis.document.querySelector('.handle')?.dataset.style === p.edgeDockStyle,
          patch,
        )
        const { width, height, x } = await handle.boundingBox()
        assert.deepEqual([width, height], edgeDockStyle === 'minimal' ? [12, 80] : [22, 52])
        assert.equal(x, edgeDockEdge === 'left' ? 0 : 480 - width)
      }
  await handle.hover()
  const first = page.getByText('Note 0', { exact: true })
  await first.waitFor()
  assert.equal(await page.locator('article').count(), 20)
  assert.equal(await page.getByText('secret sample').count(), 0)
  assert.ok(
    await page
      .locator('section')
      .evaluate((el) => el.scrollWidth === el.clientWidth && el.scrollHeight === el.clientHeight),
  )
  await first.click()
  await first.waitFor({ state: 'hidden' })
  await handle.hover()
  await first.click({ modifiers: ['Shift'] })
  await page.getByText('Copied. Press Ctrl+V to paste.').waitFor()
  assert.deepEqual(await page.evaluate(() => globalThis.pastes), [
    ['0', false, false],
    ['0', true, false],
  ])
  await page.getByRole('button', { name: 'Turn off desktop edge dock' }).click()
  await page.getByText('Dock off.', { exact: false }).waitFor()
  await page.evaluate(() => globalThis.change({ edgeDockEnabled: true }))
  await handle.waitFor()
  assert.deepEqual(errors, [])
})
