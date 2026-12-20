import assert from 'node:assert/strict'
import test from 'node:test'
import { chromium } from 'playwright-core'
import { createServer } from 'vite'

const server = await createServer({
  cacheDir: '../node_modules/.vite-sync-settings',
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
 let currentSettings={
   ...useSettingsStore.getState().settings,
   language,
   theme:params.get('theme')??'light',
   syncEnabled:true,
   universalClipboard:false,
   universalClipboardWindowSecs:30,
   autoFetchImageMaxMb:16,
   liquidGlassEffect:params.has('glass'),
 }
 commands.settingsGet=async()=>({...currentSettings})
 commands.settingsPatch=async next=>{currentSettings={...currentSettings,...next}; return {...currentSettings}}
 commands.appInfo=async()=>({isDev:false})
 globalThis.statusReads=0
 commands.syncStatus=async()=>{
 globalThis.statusReads++
 return ({
   enabled:true,
   transportReady:true,
   transportStartFailed:false,
   effectiveRelayMode:currentSettings.relayMode,
   effectiveCustomRelayUrl:currentSettings.customRelayUrl,
   devices:[
     {
       deviceId:'11223344556677889900aabbccddeeff',
       name:'MacBook Pro',
       platform:'macOS',
       trusted:true,
       syncMode:'both',
       state:'live',
       transportPath:'direct',
       rttMs:4,
       lastExchangeMs:Date.now()-60000,
       lastReceivedMs:Date.now()-30000,
       exchangeFailed:false,
       nextRetryMs:null,
       manualDirectAddrs:['192.168.1.20:41842'],
       lastDirectAddrs:['192.168.1.20:41842'],
       diagnosticAlias:'a1b2c3d4',
     },
   ],
   localDirectAddrs:['192.168.1.10:41842'],
   localDeviceId:'abcdef0123456789abcdef0123456789',
   deviceName:'Workstation',
   onlineCount:1,
 })}
 commands.syncPairWithToken=async token=>{throw {kind:'platform',message:token}}
 commands.mailboxStatus=async()=>({
   enabled:false,
   configured:false,
   state:'disabled',
   pendingOpsCount:0,
   lastSyncMs:null,
   lastPushMs:null,
   lastPullMs:null,
   lastErrorCode:null,
   nextRetryMs:null,
   circuitBroken:false,
 })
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
  test('Sync 5-section layout, collapsibles, limits and pairing errors fit cleanly', async (t) => {
    t.after(() => server.close())
    const browser = await chromium.launch({
      channel: process.env.BROWSER_CHANNEL ?? (process.platform === 'win32' ? 'msedge' : 'chrome'),
    })
    t.after(() => browser.close())
    for (const lang of ['zh-CN', 'en']) {
      for (const theme of ['light', 'dark']) {
        const page = await browser.newPage({ viewport: { width: 780, height: 640 } })
        page.setDefaultTimeout(6000)
        const consoleErrors = []
        page.on('console', (msg) => {
          if (msg.type() === 'error') consoleErrors.push(msg.text())
        })
        page.on('pageerror', (err) => {
          consoleErrors.push(err.message)
        })

        await page.goto(url.href + '?lang=' + lang + '&theme=' + theme)

        // 1. 顶部标题栏状态徽章 + 5 个清晰分区
        const statusBadge = page.locator('[data-sync-status-badge]')
        await statusBadge.waitFor()
        assert.equal(await page.evaluate(() => globalThis.statusReads), 1)
        const badgeText = await statusBadge.innerText()
        assert.equal(badgeText, lang === 'en' ? 'Online · 1 device' : '已在线 · 1 台设备')

        for (const section of ['general', 'devices', 'content', 'network', 'mailbox']) {
          assert.equal(await page.locator(`[data-sync-section="${section}"]`).count(), 1)
        }

        // 2. 配对面板默认折叠，点击展开后测试分段与错误提示
        assert.equal(await page.locator('[data-sync-pair-panel]').count(), 0)
        await page.locator('[data-sync-pair-toggle]').click()
        await page.locator('[data-sync-pair-panel]').waitFor()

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
          const alert = page.locator('[data-sync-pair-panel] .settings-feedback[role=alert]')
          await alert.waitFor()
          const message = await alert.innerText()
          assert.ok(!message.includes(code))
          messages.add(message)
          assert.ok(await alert.evaluate((e) => e.scrollWidth <= e.clientWidth))
        }
        assert.equal(messages.size, 6)

        // 切换生成邀请码分段，再收起配对面板
        const pairTabs = page.locator('[data-sync-pair-panel] [role=radio]')
        assert.equal(await pairTabs.count(), 2)
        await pairTabs.nth(1).click()
        await page.locator('[data-sync-pair-toggle]').click()
        assert.equal(await page.locator('[data-sync-pair-panel]').count(), 0)

        // 3. 已配对设备默认折叠详情，点击连接详情后展开
        assert.equal(await page.locator('[data-sync-device-details]').count(), 0)
        await page.locator('[data-sync-device-details-toggle]').first().click()
        await page.locator('[data-sync-device-details]').waitFor()
        await page.locator('[data-sync-device-details-toggle]').first().click()
        assert.equal(await page.locator('[data-sync-device-details]').count(), 0)

        // 4. 内容与附件：通用剪贴板时间窗（条件显示）+ 图片自动下载上限
        assert.equal(await page.locator('[data-sync-ucb-window]').count(), 0)
        await page.locator('[data-sync-section="content"] [role="switch"]').first().click()
        const windowRadios = page.locator('[data-sync-ucb-window] [role=radio]')
        await windowRadios.first().waitFor()
        const windowLabels = await windowRadios.evaluateAll((items) =>
          items.map((i) => [i.textContent, i.scrollWidth, i.clientWidth]),
        )
        assert.deepEqual(
          windowLabels.map((item) => item[0]),
          lang === 'en' ? ['15s', '30s', '60s'] : ['15 秒', '30 秒', '60 秒'],
        )
        for (const [, width, client] of windowLabels) assert.ok(width <= client)
        await windowRadios.nth(0).click()
        assert.equal(await windowRadios.nth(0).getAttribute('aria-checked'), 'true')

        const imageRadios = page.locator('[data-sync-image-limit] [role=radio]')
        assert.equal(await imageRadios.count(), 4)
        const imageLabels = await imageRadios.evaluateAll((items) =>
          items.map((i) => [i.textContent, i.scrollWidth, i.clientWidth]),
        )
        assert.deepEqual(
          imageLabels.map((item) => item[0]),
          lang === 'en'
            ? ['5 MB', '16 MB', '32 MB', 'Manual']
            : ['5 MB', '16 MB', '32 MB', '仅手动'],
        )
        for (const [, width, client] of imageLabels) assert.ok(width <= client)
        const imageNote = page.locator('[data-sync-image-limit] [aria-live=polite]')
        const imageHints = new Set()
        for (const i of [0, 1, 2, 3]) {
          await imageRadios.nth(i).click()
          imageHints.add(await imageNote.innerText())
        }
        assert.equal(imageHints.size, 4)

        // 5. 网络与连接：连接策略短标签 + 高级网络默认折叠
        const radios = page.locator('[data-sync-relay] [role=radio]')
        assert.equal(await radios.count(), 3)
        const labels = await radios.evaluateAll((items) =>
          items.map((i) => [i.textContent, i.scrollWidth, i.clientWidth, i.clientHeight]),
        )
        assert.deepEqual(
          labels.map((item) => item[0]),
          lang === 'en' ? ['Auto', 'Custom', 'Direct only'] : ['自动', '自建中继', '仅直连'],
        )
        for (const [, width, client] of labels) assert.ok(width <= client)
        const note = page.locator('[data-sync-relay] [aria-live=polite]').first()
        const hints = new Set()
        for (const i of [0, 1, 2]) {
          await radios.nth(i).click()
          hints.add(await note.innerText())
        }
        assert.equal(hints.size, 3)

        assert.equal(await page.locator('[data-sync-advanced-panel]').count(), 0)
        await page.locator('[data-sync-advanced-toggle]').click()
        await page.locator('[data-sync-advanced-panel]').waitFor()
        assert.equal(await page.locator('.settings-sync-port-input').count(), 1)
        await page.locator('[data-sync-advanced-toggle]').click()
        assert.equal(await page.locator('[data-sync-advanced-panel]').count(), 0)

        assert.ok(
          await page.locator('.settings-main').evaluate((e) => e.scrollWidth <= e.clientWidth),
        )
        assert.deepEqual(consoleErrors, [])
        await page.close()
      }
    }
  })
