import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import test from 'node:test'
import { chromium } from 'playwright-core'
import { createServer } from 'vite'

// 使用独立 Vite 依赖缓存目录，避免并行运行 scripts/*.test.mjs 时与其它测试争用 node_modules/.vite。
const viteCacheDir = path.resolve(import.meta.dirname, '../node_modules/.vite-mailbox')

const server = await createServer({
  cacheDir: viteCacheDir,
  server: {
    port: process.env.MAILBOX_PREVIEW ? 15362 : 0,
    strictPort: false,
    open: false,
    hmr: Boolean(process.env.MAILBOX_PREVIEW),
  },
  plugins: [
    {
      name: 'mailbox-settings-test',
      transformIndexHtml(html) {
        return html.replace(
          /src="\.\/main\.tsx(?:\?[^"]*)?"><\/script>/,
          `>
 import { commands } from '/lib/ipc.ts'
 import { useSettingsStore } from '/stores/settings.ts'
 const params=new URLSearchParams(location.search)
 const language=params.get('lang') ?? 'zh-CN'
 const preset=params.get('state') ?? 'disabled'
 const everSynced=params.get('everSynced') === '1'
 let currentSettings={
   ...useSettingsStore.getState().settings,
   language,
   theme:params.get('theme')??'light',
   syncEnabled:true,
   mailboxEnabled:preset !== 'disabled',
   mailboxProvider:params.get('provider') === 'custom_s3' ? 'custom_s3' : 'r2',
   mailboxAccountId:preset === 'disabled' || params.get('provider') === 'custom_s3' ? null : '0123456789abcdef0123456789abcdef',
   mailboxEndpoint:params.get('provider') === 'custom_s3' ? 'https://s3.example.com' : null,
   mailboxRegion:params.get('provider') === 'custom_s3' ? 'us-east-1' : 'auto',
   mailboxBucket:preset === 'disabled' ? null : 'orava-mailbox',
   mailboxPrefix:'orava/',
   mailboxPathStyle:true,
   mailboxRetentionDays:30,
   mailboxPollIntervalSecs:60,
   mailboxSyncConfig:true,
   mailboxConfigHlc:preset === 'disabled' ? null : '9223372036854775806',
   mailboxEverSyncedConfig:everSynced,
 }
 let currentMailboxStatus={
   enabled:preset !== 'disabled',
   configured:preset !== 'disabled',
   state:preset === 'broken' ? 'circuit_broken' : preset === 'backoff' ? 'backoff' : preset === 'idle' ? 'idle' : 'disabled',
   pendingOpsCount:preset === 'broken' ? 7 : preset === 'backoff' ? 3 : 0,
   lastSyncMs:preset === 'idle' ? Date.now()-45000 : null,
   lastPushMs:preset === 'idle' ? Date.now()-45000 : null,
   lastPullMs:preset === 'idle' ? Date.now()-45000 : null,
   lastErrorCode:preset === 'broken' ? 'mailbox_auth_failed' : preset === 'backoff' ? 'mailbox_timeout' : null,
   nextRetryMs:preset === 'backoff' ? Date.now()+42000 : null,
   circuitBroken:preset === 'broken',
 }
 commands.settingsGet=async()=>({...currentSettings})
 commands.settingsPatch=async next=>{
   if (Object.keys(next).some(key=>key.startsWith('mailbox'))) {
     throw new Error('unknown field in SettingsPatch')
   }
   currentSettings={...currentSettings,...next}
   return {...currentSettings}
 }
 globalThis.saveDuringRemoteUpdate=async()=>{
   const save=commands.settingsPatch
   commands.settingsPatch=async next=>{
     globalThis.receiveConfig()
     return save(next)
   }
   const store=useSettingsStore
   await store.getState().save({autoFetchImageMaxMb:5})
   commands.settingsPatch=save
   await store.getState().save({syncPort:12345})
   let rejectedMailboxPatch = false
   try {
     await commands.settingsPatch({mailboxEnabled:false})
   } catch {
     rejectedMailboxPatch = true
   }
   return {limit:currentSettings.autoFetchImageMaxMb,version:store.getState().settings.mailboxConfigHlc,rejectedMailboxPatch}
 }
 commands.appInfo=async()=>({isDev:false})
 commands.syncStatus=async()=>({
   enabled:true,
   universalClipboard:false,
   transportReady:true,
   effectiveAllowRelay:true,
   effectiveRelayMode:'default',
   effectiveCustomRelayUrl:null,
   transportStartFailed:false,
   devices:[
     {
       deviceId:'11223344556677889900aabbccddeeff',
       name:'Office PC',
       platform:'Windows',
       trusted:true,
       syncMode:'both',
       state:'idle',
       transportPath:'unknown',
       rttMs:null,
       lastSeenMs:Date.now()-3600000,
       lastExchangeMs:Date.now()-3600000,
       lastReceivedMs:null,
       exchangeFailed:false,
       nextRetryMs:null,
       manualDirectAddrs:[],
       lastDirectAddrs:[],
       diagnosticAlias:'c0ffee12',
     },
   ],
   localDirectAddrs:['192.168.1.10:41842'],
   localDeviceId:'abcdef0123456789abcdef0123456789',
   deviceName:'Home Laptop',
   onlineCount:0,
 })
 commands.syncRemoveDevice=async()=>null
 commands.mailboxStatus=async()=>({...currentMailboxStatus})
 globalThis.receiveConfig=()=>{
   currentSettings={...currentSettings,mailboxConfigHlc:'9223372036854775807'}
   useSettingsStore.getState().applyExternal({...currentSettings})
 }
 commands.mailboxTestConnection=async input=>{
   if (input.bucket === 'untrusted-error') throw {message:'sensitive-error'}
   if (input.bucket === 'delayed') await new Promise(resolve=>{globalThis.finishProbe=resolve})
   if (input.bucket === 'bad-auth') {
     return { ok: false, latencyMs: null, errorCode: 'mailbox_auth_failed' }
   }
   if (input.endpoint && input.endpoint.startsWith('http://')) {
     return { ok: false, latencyMs: null, errorCode: 'mailbox_invalid_config' }
   }
   return { ok: true, latencyMs: 128, errorCode: null }
 }
 commands.mailboxSaveConfig=async input=>{
   globalThis.lastSave={
     enabled:input.enabled,
     sync:input.syncConfig,
     syncOnly:input.syncConfigOnly??false,
     bucket:input.bucket??null,
     hasSecrets:Boolean(input.accessKeyId||input.secretAccessKey),
     version:input.expectedConfigHlc,
   }
   if(input.syncConfigOnly){
     currentSettings={...currentSettings,mailboxSyncConfig:input.syncConfig}
     return {...currentMailboxStatus}
   }
   if (input.clearCredentials) {
     currentSettings={...currentSettings, mailboxEnabled:false, mailboxSyncConfig:false,mailboxConfigHlc:null,mailboxAccountId:null, mailboxEndpoint:null, mailboxBucket:null}
     currentMailboxStatus={...currentMailboxStatus, enabled:false, configured:false, state:'disabled', circuitBroken:false, lastErrorCode:null, pendingOpsCount:0}
     return {...currentMailboxStatus}
   }
   currentSettings={
     ...currentSettings,
     mailboxEnabled:input.enabled,
     mailboxProvider:input.provider,
     mailboxAccountId:input.accountId ?? null,
     mailboxEndpoint:input.endpoint ?? null,
     mailboxRegion:input.region,
     mailboxBucket:input.bucket ?? null,
     mailboxPrefix:input.prefix,
     mailboxPathStyle:input.pathStyle,
     mailboxRetentionDays:input.retentionDays,
     mailboxPollIntervalSecs:input.pollIntervalSecs,
     mailboxSyncConfig:input.syncConfig,
     mailboxConfigHlc:'9223372036854775806',
     mailboxEverSyncedConfig:currentSettings.mailboxEverSyncedConfig || (input.enabled && input.syncConfig),
   }
   currentMailboxStatus={
     ...currentMailboxStatus,
     enabled:input.enabled,
     configured:true,
     state:input.enabled ? 'idle' : 'disabled',
     circuitBroken:false,
     lastErrorCode:null,
     nextRetryMs:null,
   }
   return {...currentMailboxStatus}
 }
 commands.mailboxSyncNow=async()=>({
   pushedOps:2,
   pulledOps:1,
   uploadedBlobs:0,
   downloadedBlobs:0,
   deferredBlobs:0,
   prunedBatches:0,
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

if (process.env.MAILBOX_PREVIEW) {
  console.log(url.href)
} else {
  test('Mailbox error codes and locale paths stay aligned', () => {
    const paths = (obj, prefix = '') =>
      Object.entries(obj).flatMap(([k, v]) =>
        typeof v === 'string' ? [prefix + k] : paths(v, prefix + k + '.'),
      )
    const locale = (lang) =>
      JSON.parse(
        fs.readFileSync(path.resolve(import.meta.dirname, '../src/i18n/', lang + '.json'), 'utf8'),
      )
    const en = locale('en')
    assert.deepEqual(paths(en).sort(), paths(locale('zh-CN')).sort())
    assert.deepEqual(
      Object.keys(en.settings.mailbox.errors)
        .filter((key) => key.startsWith('mailbox_'))
        .sort(),
      [
        'mailbox_auth_failed',
        'mailbox_bucket_not_found',
        'mailbox_group_key_mismatch',
        'mailbox_invalid_config',
        'mailbox_network_error',
        'mailbox_protocol_error',
        'mailbox_rate_limited',
        'mailbox_server_error',
        'mailbox_storage_error',
        'mailbox_timeout',
      ],
    )
  })

  test('Mailbox settings UI, provider switch, states, and device removal token warning', async (t) => {
    t.after(async () => {
      await server.close()
    })
    const browser = await chromium.launch({
      channel: process.env.BROWSER_CHANNEL ?? (process.platform === 'win32' ? 'msedge' : 'chrome'),
    })
    t.after(() => browser.close())

    // 尚未配置时也能独立退出，开关不带草稿或明文凭据。
    const small = await browser.newPage({ viewport: { width: 720, height: 480 } })
    small.setDefaultTimeout(15000)
    const errors = []
    small.on('pageerror', (error) => errors.push(error.message))
    small.on('console', (msg) => {
      if (msg.type() === 'error') errors.push(msg.text())
    })
    await small.goto(`${url.href}?lang=en&state=disabled`)
    const toggle = small.locator('[data-mailbox-sync-config] [role=switch]')
    const secret = small.locator('[data-mailbox-field="secretAccessKey"]')
    const bucket = small.locator('[data-mailbox-field="bucket"]')
    await bucket.fill('in-progress')
    await secret.fill('dummy')
    await toggle.click()
    await small.waitForFunction(() => globalThis.lastSave !== undefined)
    assert.deepEqual(await small.evaluate(() => globalThis.lastSave), {
      enabled: false,
      sync: false,
      syncOnly: true,
      bucket: null,
      hasSecrets: false,
      version: null,
    })
    assert.equal(await bucket.inputValue(), 'in-progress')
    assert.equal(await toggle.getAttribute('aria-checked'), 'false')

    // 修改目标后不可将已输入的临时凭据误发给新端点。异常消息只能展示固定文案。
    await small.locator('[data-mailbox-provider] [role=radio]').nth(1).click()
    const endpoint = small.locator('[data-mailbox-field="endpoint"]')
    await endpoint.fill('https://s3.example.com')
    const access = small.locator('[data-mailbox-field="accessKeyId"]')
    await access.fill('dummy-access')
    await secret.fill('dummy-secret')
    await endpoint.fill('https://another.example.com')
    assert.equal(await access.inputValue(), '')
    assert.equal(await secret.inputValue(), '')
    await bucket.fill('untrusted-error')
    await small.locator('[data-mailbox-test]').click()
    const failure = small.locator('[data-mailbox-error]')
    await failure.waitFor()
    assert.ok(!(await failure.innerText()).includes('sensitive-error'))
    assert.ok(await failure.evaluate((e) => e.getBoundingClientRect().top < globalThis.innerHeight))

    // 只轮换了凭据的远端更新也应销毁旧草稿。旧请求的结果不得冒充新版本已测通。
    await small.goto(`${url.href}?lang=en&state=idle`)
    await bucket.fill('delayed')
    await secret.fill('dummy')
    await secret.locator('..').locator('button').click()
    await small.locator('[data-mailbox-clear]').click()
    await small.locator('[data-mailbox-test]').click()
    await small.waitForFunction(() => Boolean(globalThis.finishProbe))
    await small.evaluate(() => {
      globalThis.receiveConfig()
      globalThis.finishProbe()
    })
    await small.waitForFunction(
      () => !globalThis.document.querySelector('[data-mailbox-test]').disabled,
    )
    assert.equal(await secret.inputValue(), '')
    assert.equal(await secret.getAttribute('type'), 'password')
    assert.equal(await bucket.inputValue(), 'orava-mailbox')
    assert.equal(await small.locator('[data-mailbox-clear-confirm]').count(), 0)
    assert.equal(await small.locator('[data-mailbox-test-ok]').count(), 0)

    await bucket.fill('unsaved')
    await secret.fill('dummy')
    await small.locator('[data-mailbox-disable]').click()
    await small.locator('[data-mailbox-disable]').waitFor({ state: 'detached' })
    assert.deepEqual(await small.evaluate(() => globalThis.lastSave), {
      enabled: false,
      sync: true,
      syncOnly: false,
      bucket: 'orava-mailbox',
      hasSecrets: false,
      version: '9223372036854775807',
    })
    assert.equal(await secret.inputValue(), '')
    await small.emulateMedia({ forcedColors: 'active' })
    await small.locator('[data-mailbox-clear]').click()
    await small.locator('[data-mailbox-clear-confirm-btn]').click()
    await small.locator('[data-mailbox-clear-confirm]').waitFor({ state: 'detached' })
    assert.equal(await toggle.getAttribute('aria-checked'), 'false')
    assert.equal(await small.evaluate(() => globalThis.lastSave.sync), false)
    assert.ok(
      await small
        .locator('[data-sync-section="mailbox"]')
        .evaluate((e) => e.scrollWidth <= e.clientWidth),
    )
    assert.deepEqual(errors, [])
    await small.goto(`${url.href}?lang=en&state=idle&provider=custom_s3`)
    await endpoint.waitFor()
    assert.deepEqual(await small.evaluate(() => globalThis.saveDuringRemoteUpdate()), {
      limit: 5,
      version: '9223372036854775807',
      rejectedMailboxPatch: true,
    })
    await small.close()

    for (const lang of ['zh-CN', 'en']) {
      for (const theme of ['light', 'dark']) {
        const page = await browser.newPage({ viewport: { width: 820, height: 700 } })
        page.setDefaultTimeout(15000)
        const consoleErrors = []
        page.on('console', (msg) => {
          if (msg.type() === 'error') consoleErrors.push(msg.text())
        })
        page.on('pageerror', (err) => consoleErrors.push(err.message))

        // 1. 默认未启用态：验证最小权限横幅、R2 ↔ Custom S3 切换、密钥显隐、测试连接与保存启用
        await page.goto(`${url.href}?lang=${lang}&theme=${theme}&state=disabled&everSynced=0`)
        await page.locator('[data-sync-section="mailbox"]').waitFor()
        assert.equal(await page.locator('[data-mailbox-min-perm-banner]').count(), 1)
        assert.equal(await page.locator('[data-mailbox-field="accountId"]').count(), 1)
        assert.equal(await page.locator('[data-mailbox-field="endpoint"]').count(), 0)

        // 切换到自定义 S3，检查公网 Endpoint、Region、Path-Style 显示
        const providerRadios = page.locator('[data-mailbox-provider] [role=radio]')
        assert.equal(await providerRadios.count(), 2)
        await providerRadios.nth(1).click()
        await page.locator('[data-mailbox-field="endpoint"]').waitFor()
        assert.equal(await page.locator('[data-mailbox-field="region"]').count(), 1)
        assert.equal(await page.locator('[data-mailbox-path-style]').count(), 1)

        // 验证 http:// 端点报错不泄露内部错误码，展示可读文案
        await page.locator('[data-mailbox-field="endpoint"]').fill('http://127.0.0.1:9000')
        await page.locator('[data-mailbox-field="bucket"]').fill('orava-box')
        await page.locator('[data-mailbox-test]').click()
        const errBanner = page.locator('[data-mailbox-error]')
        await errBanner.waitFor()
        const errText = await errBanner.innerText()
        assert.ok(!errText.includes('mailbox_invalid_config'))

        // 切回 Cloudflare R2，切换密钥显隐并测试连接成功
        await providerRadios.nth(0).click()
        await page
          .locator('[data-mailbox-field="accountId"]')
          .fill('0123456789abcdef0123456789abcdef')
        await page.locator('[data-mailbox-field="bucket"]').fill('orava-mailbox')
        const skInput = page.locator('[data-mailbox-field="secretAccessKey"]')
        assert.equal(await skInput.getAttribute('type'), 'password')
        await skInput.locator('..').locator('button').click()
        assert.equal(await skInput.getAttribute('type'), 'text')
        await page.locator('[data-mailbox-field="accessKeyId"]').fill('AKIA1234567890')
        await skInput.fill('SECRET1234567890')

        await page.locator('[data-mailbox-test]').click()
        await page.locator('[data-mailbox-test-ok]').waitFor()

        // 保存并启用后清空前端密钥草稿，并显示离线设备的「离线信箱中转」标注
        await page.locator('[data-mailbox-save]').click()
        await page.locator('[data-sync-mailbox-fallback]').waitFor()
        assert.equal(await skInput.inputValue(), '')
        assert.equal(await page.locator('[data-mailbox-disable]').count(), 1)

        // 移除设备确认流程：此时 everSynced 已变为 true，必须弹出 Token 吊销轮换提醒
        await page.locator('[data-sync-device-details-toggle]').first().click()
        await page.locator('[data-sync-remove-trigger]').click()
        await page.locator('[data-sync-remove-confirm]').waitFor()
        assert.equal(await page.locator('[data-sync-token-rotation-warning]').count(), 1)

        // 验证无横向溢出与控制台报错
        assert.ok(
          await page.locator('.settings-main').evaluate((e) => e.scrollWidth <= e.clientWidth),
        )
        assert.deepEqual(consoleErrors, [])
        await page.close()
      }
    }

    // 2. 验证熔断态（circuit_broken）与退避态（backoff）以及 everSynced=0 时不误弹轮换提醒
    for (const preset of ['broken', 'backoff']) {
      const page = await browser.newPage({ viewport: { width: 820, height: 700 } })
      page.setDefaultTimeout(15000)
      const consoleErrors = []
      page.on('console', (msg) => {
        if (msg.type() === 'error') consoleErrors.push(msg.text())
      })
      page.on('pageerror', (err) => consoleErrors.push(err.message))

      await page.goto(`${url.href}?lang=zh-CN&theme=dark&state=${preset}&everSynced=0`)
      await page.locator('[data-mailbox-error]').waitFor()
      const badge = await page.locator('[data-mailbox-state-badge]').innerText()
      const pending = await page.locator('[data-mailbox-pending-badge]').innerText()
      if (preset === 'broken') {
        assert.equal(await page.locator('[data-sync-mailbox-fallback]').count(), 0)
        assert.equal(badge, '已暂停')
        assert.equal(pending, '待上传 7 条')
        assert.equal(await page.locator('[data-mailbox-sync-now]').isDisabled(), true)
      } else {
        assert.ok(badge.startsWith('等待重试'))
        assert.equal(pending, '待上传 3 条')
        assert.equal(await page.locator('[data-mailbox-sync-now]').isDisabled(), false)
      }

      // everSynced=0 时移除设备确认框不显示 Token 轮换提醒
      await page.locator('[data-sync-device-details-toggle]').first().click()
      await page.locator('[data-sync-remove-trigger]').click()
      await page.locator('[data-sync-remove-confirm]').waitFor()
      assert.equal(await page.locator('[data-sync-token-rotation-warning]').count(), 0)
      assert.deepEqual(consoleErrors, [])
      await page.close()
    }
  })
}
