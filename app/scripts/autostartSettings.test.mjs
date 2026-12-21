import assert from 'node:assert/strict'
import { test } from 'node:test'
import { chromium } from 'playwright-core'
import { createServer } from 'vite'

test('General reflects Windows autostart on mount, toggle, failure and refocus', async (t) => {
  const server = await createServer({
    cacheDir: '../node_modules/.vite-autostart',
    server: { port: 0, hmr: false },
  })
  t.after(() => server.close())
  await server.listen()
  const browser = await chromium.launch({
    channel: process.env.BROWSER_CHANNEL ?? (process.platform === 'win32' ? 'msedge' : 'chrome'),
  })
  t.after(() => browser.close())
  const page = await browser.newPage({ locale: 'en-US', viewport: { width: 920, height: 640 } })
  page.setDefaultTimeout(15000)
  const errors = []
  page.on('pageerror', (e) => errors.push(e.message))
  page.on('console', (m) => {
    if (m.type() === 'error') errors.push(m.text())
  })
  await page.goto(server.resolvedUrls.local[0] + 'windows/settings/index.html')
  const toggle = page.getByRole('switch', { name: 'Start at sign-in' })
  await toggle.waitFor()

  // 只替换浏览器内的两个命令，重新挂载通用页以验证首次读取。
  await page.evaluate(async () => {
    const { commands } = await import('/lib/ipc.ts')
    globalThis.state = { supported: true, enabled: false, devBuild: false, blockedBySystem: false }
    globalThis.writes = []
    commands.autostartStatus = async () => ({ ...globalThis.state })
    commands.autostartSetEnabled = async (enabled) => {
      globalThis.writes.push(enabled)
      if (globalThis.rejectWrite) throw new Error('denied')
      if (globalThis.delayWrite)
        await new Promise((resolve) => {
          globalThis.finish = resolve
        })
      globalThis.state = { ...globalThis.state, enabled, blockedBySystem: false }
      return { ...globalThis.state }
    }
  })
  await page.getByRole('radio', { name: 'Shortcuts', exact: true }).click()
  await toggle.waitFor({ state: 'detached' })
  await page.getByRole('radio', { name: 'General', exact: true }).click()
  const normal = page.getByText(/Start Orava in the background/)
  await normal.waitFor()
  assert.equal(await toggle.isChecked(), false)
  await toggle.click()
  assert.equal(await toggle.isChecked(), true)
  await toggle.click()
  assert.equal(await toggle.isChecked(), false)

  const refresh = (patch) =>
    page.evaluate((values) => {
      Object.assign(globalThis.state, values)
      globalThis.dispatchEvent(new Event('focus'))
    }, patch)
  await refresh({ blockedBySystem: true })
  await page.getByText(/Disabled in Windows Task Manager/).waitFor()
  assert.equal(await toggle.isChecked(), false)
  await page.evaluate(() => {
    globalThis.delayWrite = true
  })
  await toggle.click()
  assert.equal(await toggle.isDisabled(), true)
  await toggle.evaluate((node) => node.click())
  await page.evaluate(() => globalThis.finish())
  await normal.waitFor()
  assert.equal(await toggle.isChecked(), true)
  assert.deepEqual(await page.evaluate(() => globalThis.writes), [true, false, true])

  await page.evaluate(() => {
    globalThis.rejectWrite = true
  })
  await toggle.click()
  await page.getByRole('alert').waitFor()
  assert.equal(await toggle.isChecked(), true)
  assert.equal(await toggle.isEnabled(), true)

  // 键盘 Space 操作可正常切换，且旧的延迟查询不会覆盖新写入结果。
  await page.evaluate(async () => {
    const { commands } = await import('/lib/ipc.ts')
    globalThis.rejectWrite = false
    globalThis.delayWrite = false
    const originalStatus = commands.autostartStatus
    globalThis.origAutostartStatus = originalStatus
    commands.autostartStatus = async () => {
      if (globalThis.holdNextStatus) {
        globalThis.holdNextStatus = false
        return await new Promise((resolve) => {
          globalThis.releaseStaleStatus = () => resolve({ ...globalThis.staleSnapshot })
        })
      }
      return await originalStatus()
    }
  })
  await page.evaluate(() => {
    globalThis.holdNextStatus = true
    globalThis.staleSnapshot = {
      supported: true,
      enabled: true,
      devBuild: false,
      blockedBySystem: false,
    }
    globalThis.dispatchEvent(new Event('focus'))
  })
  await toggle.focus()
  await page.keyboard.press('Space')
  assert.equal(await toggle.isChecked(), false)
  await page.evaluate(() => globalThis.releaseStaleStatus?.())
  await page.waitForTimeout(50)
  assert.equal(await toggle.isChecked(), false)

  // 写入进行中收到 focus，写完后应补发一次刷新以反映任务管理器并发变更。
  await page.evaluate(() => {
    globalThis.delayWrite = true
  })
  await toggle.click()
  assert.equal(await toggle.isDisabled(), true)
  await page.evaluate(async () => {
    const { commands } = await import('/lib/ipc.ts')
    globalThis.dispatchEvent(new Event('focus'))
    globalThis.afterWriteBlocked = true
    const originalStatus = globalThis.origAutostartStatus
    commands.autostartStatus = async () => {
      if (globalThis.afterWriteBlocked) {
        globalThis.afterWriteBlocked = false
        globalThis.state = {
          supported: true,
          enabled: false,
          devBuild: false,
          blockedBySystem: true,
        }
      }
      return await originalStatus()
    }
    globalThis.finish()
  })
  await page.getByText(/Disabled in Windows Task Manager/).waitFor()
  assert.equal(await toggle.isChecked(), false)

  // 初始挂载读取失败时展示错误与重试按钮，点击重试后恢复正常。
  await page.evaluate(async () => {
    const { commands } = await import('/lib/ipc.ts')
    globalThis.delayWrite = false
    const originalStatus = globalThis.origAutostartStatus
    globalThis.failStatus = true
    commands.autostartStatus = async () => {
      if (globalThis.failStatus) {
        throw new Error('registry read failed')
      }
      return await originalStatus()
    }
  })
  await page.getByRole('radio', { name: 'Shortcuts', exact: true }).click()
  await toggle.waitFor({ state: 'detached' })
  await page.getByRole('radio', { name: 'General', exact: true }).click()
  await page.getByRole('alert').waitFor()
  const retry = page.getByRole('button', { name: 'Retry' })
  await retry.waitFor()
  assert.equal(await toggle.isDisabled(), true)
  await page.evaluate(() => {
    globalThis.failStatus = false
  })
  await retry.click()
  await retry.waitFor({ state: 'detached' })
  assert.equal(await page.getByRole('alert').count(), 0)

  // 在途查询期间切换标签卸载组件，不应触发控制台或页面错误。
  await page.evaluate(async () => {
    const { commands } = await import('/lib/ipc.ts')
    const originalStatus = globalThis.origAutostartStatus
    globalThis.holdUnmountStatus = true
    commands.autostartStatus = async () => {
      if (globalThis.holdUnmountStatus) {
        globalThis.holdUnmountStatus = false
        return await new Promise((resolve) => {
          globalThis.releaseUnmountStatus = () => resolve({ ...globalThis.state })
        })
      }
      return await originalStatus()
    }
    globalThis.dispatchEvent(new Event('focus'))
  })
  await page.getByRole('radio', { name: 'Shortcuts', exact: true }).click()
  await toggle.waitFor({ state: 'detached' })
  await page.evaluate(() => globalThis.releaseUnmountStatus?.())
  await page.waitForTimeout(50)
  await page.getByRole('radio', { name: 'General', exact: true }).click()
  await toggle.waitFor()

  await refresh({ enabled: false, supported: false, devBuild: true })
  await page.getByText(/unavailable in development builds/).waitFor()
  assert.equal(await toggle.isDisabled(), true)
  assert.equal(await toggle.isChecked(), false)
  await refresh({ devBuild: false })
  await page.getByText(/unavailable on this platform/).waitFor()
  assert.equal(await toggle.isDisabled(), true)
  await refresh({ supported: true, enabled: true, blockedBySystem: false })
  await normal.waitFor()
  assert.equal(await toggle.isChecked(), true)
  assert.equal(await page.getByRole('alert').count(), 0)
  assert.deepEqual(errors, [])
})
