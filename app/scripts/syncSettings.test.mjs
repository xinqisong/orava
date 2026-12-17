import assert from 'node:assert/strict'
import test from 'node:test'
import { chromium } from 'playwright-core'
import { createServer } from 'vite'

const server = await createServer({
  server: { port: process.env.SYNC_PREVIEW ? 15361 : 0, strictPort: false, open: false },
  plugins: [
    {
      name: 'sync-settings-test',
      transformIndexHtml(html) {
        return html.replace(
          /src="\.\/main\.tsx(?:\?[^"]*)?"><\/script>/,
          `>
 import { commands } from '/lib/ipc.ts'
 import { useSettingsStore } from '/stores/settings.ts'
 const params=new URLSearchParams(location.search)
 const language=params.get('lang') ?? 'zh-CN'
 commands.settingsGet=async()=>({...useSettingsStore.getState().settings,language,theme:params.get('theme')??'light',syncEnabled:true,liquidGlassEffect:params.has('glass')})
 commands.settingsSet=async next=>next
 commands.appInfo=async()=>({isDev:false})
 commands.syncStatus=async()=>({enabled:true,transportReady:true,effectiveRelayMode:'default',devices:[],localDirectAddrs:[],localDeviceId:'12345678',deviceName:'Preview',onlineCount:0})
 commands.syncPairWithToken=async token=>{throw {kind:'platform',message:token}}
 await import('./main.tsx')
 const timer=setInterval(()=>{
 const tab=[...document.querySelectorAll('nav button')].find(b=>b.textContent.trim()===(language==='en'?'Sync':'同步'))
 if(tab){tab.click();clearInterval(timer)}
 },100)
 </script>`,
        )
      },
    },
  ],
})
await server.listen()
const url = new URL('/windows/settings/index.html', server.resolvedUrls.local[0])
if (process.env.SYNC_PREVIEW) console.log(url.href)
else
  test('Sync relay labels and pairing errors fit in the settings window', async (t) => {
    t.after(() => server.close())
    const browser = await chromium.launch({
      channel: process.env.BROWSER_CHANNEL ?? (process.platform === 'win32' ? 'msedge' : 'chrome'),
    })
    t.after(() => browser.close())
    for (const lang of ['zh-CN', 'en']) {
      for (const theme of ['light', 'dark']) {
        const page = await browser.newPage({ viewport: { width: 780, height: 640 } })
        page.setDefaultTimeout(6000)
        await page.goto(url.href + '?lang=' + lang + '&theme=' + theme)
        const radios = page.locator('[data-sync-relay] [role=radio]')
        await radios.first().waitFor()
        assert.equal(await radios.count(), 3)
        const labels = await radios.evaluateAll((items) =>
          items.map((i) => [i.textContent, i.scrollWidth, i.clientWidth, i.clientHeight]),
        )
        assert.deepEqual(
          labels.map((item) => item[0]),
          lang === 'en' ? ['Auto', 'Custom', 'Direct only'] : ['自动', '自建中继', '仅直连'],
        )
        const note = page.locator('[data-sync-relay] [aria-live=polite]').first()
        const hints = new Set()
        for (const i of [0, 1, 2]) {
          await radios.nth(i).click()
          hints.add(await note.innerText())
        }
        assert.equal(hints.size, 3)
        for (const [, width, client] of labels) assert.ok(width <= client)
        const input = page.locator('.settings-pair-input')
        const messages = new Set()
        for (const code of [
          'pairRelayDisabled',
          'pairTimeout',
          'pairInvalidated',
          'pairExpired',
          'pairVerification',
          'sensitive-data',
        ]) {
          await input.fill(code)
          await input.press('Enter')
          const alert = page.locator('.settings-feedback[role=alert]')
          await alert.waitFor()
          const message = await alert.innerText()
          assert.ok(!message.includes(code))
          messages.add(message)
          assert.ok(await alert.evaluate((e) => e.scrollWidth <= e.clientWidth))
        }
        assert.equal(messages.size, 6)
        assert.ok(
          await page.locator('.settings-main').evaluate((e) => e.scrollWidth <= e.clientWidth),
        )
        await page.close()
      }
    }
  })
