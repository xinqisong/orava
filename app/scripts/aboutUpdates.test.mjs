import assert from 'node:assert/strict'
import test from 'node:test'
import { chromium } from 'playwright-core'
import { preview } from './aboutUpdatesPreview.mjs'

test('About updates: opt-in, check, release, install progress, errors, retry and tray', async (t) => {
  const server = await preview()
  t.after(() => server.close())
  const browser = await chromium.launch({
    channel: process.env.BROWSER_CHANNEL ?? (process.platform === 'win32' ? 'msedge' : 'chrome'),
  })
  t.after(() => browser.close())
  const page = await browser.newPage({ viewport: { width: 720, height: 480 } })
  page.setDefaultTimeout(9000)
  const errors = []
  page.on('pageerror', (e) => errors.push(e.message))
  page.on('console', (m) => {
    if (m.type() === 'error') errors.push(m.text())
  })
  const url = server.resolvedUrls.local[0] + 'windows/settings/index.html'
  // 阻塞首次模块加载，先让顶层宿主收到事件。解除阻塞后必须渲染最新结果。
  const holdChunk = async (name) => {
    const pattern = new RegExp('/' + name + '[.]tsx')
    const { promise, resolve } = Promise.withResolvers()
    await page.route(pattern, resolve, { times: 1 })
    return { request: promise }
  }
  const sync = await holdChunk('SyncSettings')
  const about = await holdChunk('AboutSettings')
  await page.goto(url)
  await page.getByText('同步', { exact: true }).first().click()
  const syncRoute = await sync.request
  await page.evaluate(() => globalThis.updates.syncChanged('After event'))
  await syncRoute.continue()
  await page.getByText(/After event/).waitFor()
  await page.evaluate(() => globalThis.updates.tray())
  const aboutRoute = await about.request
  await page.waitForFunction(() => globalThis.updates.checks === 1)
  await aboutRoute.continue()
  await page.locator('.about-updates').getByText('已是最新版').waitFor()
  assert.equal(await page.evaluate(() => globalThis.updates.checks), 1)
  await page.goto(url)
  const button = (name) => page.getByRole('button', { name, exact: true })
  const card = page.locator('.about-updates')
  await page.getByText('关于', { exact: true }).first().click()
  await card.getByText('版本 v0.1.3').waitFor()
  assert.equal(await page.evaluate(() => globalThis.updates.checks), 0)
  const toggle = card.getByRole('switch')
  assert.equal(await toggle.getAttribute('aria-checked'), 'false')
  await toggle.click()
  await page.waitForFunction(() => globalThis.updates.settings.autoCheckUpdates)
  await button('检查更新').click()
  await card.getByText('已是最新版').waitFor()
  await page.evaluate(() => (globalThis.updates.mode = '404'))
  await button('检查更新').click()
  await card.getByRole('alert').getByText(/私有/).waitFor()
  await page.evaluate(() => (globalThis.updates.mode = 'wait'))
  await button('重试').click()
  await button('正在检查…').waitFor()
  assert.equal(await button('正在检查…').isDisabled(), true)
  await page.evaluate(() => globalThis.updates.resolve())
  await card.getByText(/发现新版本 v0.2.0/).waitFor()
  assert.equal(await card.locator('img').count(), 0)
  assert.match(await card.getByRole('region').innerText(), /<img/)
  await button('在浏览器中查看').click()
  assert.equal(
    await page.evaluate(() => globalThis.updates.opened),
    'https://github.com/xinqisong/orava/releases/tag/v0.2.0',
  )
  await button('下载并升级').click()
  await card.getByText('6.0 / 12.0 MB').waitFor()
  assert.equal(await page.evaluate(() => globalThis.updates.version), '0.2.0')
  assert.equal(await card.getByRole('progressbar').getAttribute('value'), '6291456')
  await page.evaluate(() => globalThis.updates.progress('verifying'))
  await card.getByText(/正在校验 SHA-256/).waitFor()
  await page.evaluate(() => globalThis.updates.progress('installing'))
  await card.getByText(/正在启动安装程序/).waitFor()
  await page.evaluate(() => globalThis.updates.reject('update_checksum_mismatch'))
  await card
    .getByRole('alert')
    .getByText(/校验失败/)
    .waitFor()
  assert.equal(await card.locator('.update-error svg').count(), 1)
  // 晚到的进度事件不能把失败后的卡片重新锁回进度条。
  await page.evaluate(() => globalThis.updates.progress('downloading'))
  assert.equal(await card.getByRole('progressbar').count(), 0)
  assert.equal(await button('下载并升级').isEnabled(), true)
  await page.goto(url + '?lang=en&theme=dark&tray&state=available&manual')
  await button('View in browser').waitFor()
  assert.equal(await button('Download and upgrade').count(), 0)
  assert.equal(await page.evaluate(() => globalThis.updates.checks), 1)
  await page.evaluate(() => globalThis.updates.tray())
  await page.waitForFunction(() => globalThis.updates.checks === 2)
  assert.ok(await card.evaluate((el) => el.scrollWidth <= el.clientWidth))
  await page.goto(url + '?cached')
  await page.getByText('关于', { exact: true }).first().click()
  await button('下载并升级').waitFor()
  assert.equal(await page.evaluate(() => globalThis.updates.checks), 0)
  await page.goto(url + '?cached&tray&resume')
  await card.getByText('6.0 / 12.0 MB').waitFor()
  assert.equal(await page.evaluate(() => globalThis.updates.checks), 0)
  assert.deepEqual(errors, [])
})
