import assert from 'node:assert/strict'
import test from 'node:test'
import { chromium } from 'playwright-core'
import { createServer } from 'vite'

// Run from app with node --test scripts/panelTabSwitch.test.mjs and a local Edge or Chrome.
test('switching filter tabs adapts inner glass panel width without native resize, keeps light lens mounted, and hides on transparent backdrop click', async (t) => {
  const server = await createServer({
    cacheDir: '../node_modules/.vite-panel-tab-switch',
    server: { port: 0, strictPort: false, open: false },
    plugins: [
      {
        name: 'panel-tab-switch-test',
        transformIndexHtml(html) {
          return html.replace(
            'src="./main.tsx"></script>',
            `>
    window.__TAURI_INTERNALS__ = window.__TAURI_INTERNALS__ || {
      transformCallback: () => 0,
      invoke: async () => 0,
    }
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = window.__TAURI_EVENT_PLUGIN_INTERNALS__ || {
      unregisterListener: () => {},
    }
    import { commands } from '/lib/ipc.ts'
    import { useSettingsStore } from '/stores/settings.ts'
    const now = Date.now()
    const makeTextClip = (index) => ({
      id: 'clip-text-' + index,
      kind: 'text',
      previewText: 'Hello Orava clipboard #' + index,
      charCount: 24,
      byteSize: 24,
      sourceApp: 'Code',
      sourceDeviceName: null,
      pinned: false,
      sensitive: false,
      createdAtMs: now - (index + 3) * 1000,
      sortAtMs: now - (index + 3) * 1000,
      linkHost: null,
      colorHex: null,
      imageWidth: null,
      imageHeight: null,
      imageFormat: null,
      fileCount: null,
      fileName: null,
      fileDir: null,
      hasBlob: false,
      blobReady: true,
    })
    // 共 18 条记录（16 条文本 + 1 条图片 + 1 条链接，0 条文件），覆盖满宽 ↔ 3 卡最小宽度伸缩。
    const sampleClips = [
      {
        id: 'clip-image-1',
        kind: 'image',
        previewText: '',
        charCount: 0,
        byteSize: 4096,
        sourceApp: 'SnippingTool',
        sourceDeviceName: null,
        pinned: false,
        sensitive: false,
        createdAtMs: now - 1000,
        sortAtMs: now - 1000,
        linkHost: null,
        colorHex: null,
        imageWidth: 800,
        imageHeight: 600,
        imageFormat: 'png',
        fileCount: null,
        fileName: null,
        fileDir: null,
        hasBlob: false,
        blobReady: true,
      },
      {
        id: 'clip-link-1',
        kind: 'link',
        previewText: 'https://orava.app/docs',
        charCount: 22,
        byteSize: 22,
        sourceApp: 'Edge',
        sourceDeviceName: null,
        pinned: false,
        sensitive: false,
        createdAtMs: now - 2000,
        sortAtMs: now - 2000,
        linkHost: 'orava.app',
        colorHex: null,
        imageWidth: null,
        imageHeight: null,
        imageFormat: null,
        fileCount: null,
        fileName: null,
        fileDir: null,
        hasBlob: false,
        blobReady: true,
      },
      ...Array.from({ length: 16 }, (_, idx) => makeTextClip(idx + 1)),
    ]
    const settings = {
      ...useSettingsStore.getState().settings,
      language: 'zh-CN',
      panelLayout: 'bottom_cards',
      density: 'standard',
    }
    window.__panelFitCalls = []
    window.__panelHideCount = 0
    commands.settingsGet = async () => settings
    commands.appInfo = async () => ({
      isDev: false,
      shortcutError: null,
      screenshotSupported: false,
    })
    commands.panelFit = async (width, animate) => {
      window.__panelFitCalls.push({ width, animate })
    }
    commands.panelHide = async () => {
      window.__panelHideCount += 1
    }
    commands.clipsPage = async (_cursor, _limit, kind, pinnedOnly) => {
      // 模拟短暂 IPC 异步耗时，确保骨架屏若被误触发必然在 DOM 中显现。
      await new Promise((resolve) => setTimeout(resolve, 25))
      const items = sampleClips.filter((item) => {
        if (pinnedOnly && !item.pinned) return false
        if (kind && item.kind !== kind) return false
        return true
      })
      return { items, nextCursor: null }
    }
    commands.clipsSearch = async () => []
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

  const context = await browser.newContext({
    viewport: { width: 1280, height: 356 },
    reducedMotion: 'no-preference',
  })
  const page = await context.newPage()
  page.setDefaultTimeout(10000)

  const errors = []
  page.on('pageerror', (error) => errors.push(error.message))
  page.on('console', (msg) => {
    if (msg.type() === 'error') errors.push(msg.text())
  })

  await page.goto(new URL('/windows/panel/index.html', server.resolvedUrls.local[0]).href)
  await page.locator('#clip-history').waitFor()
  await page.locator('.lg-tabs[data-light-lens]').waitFor()
  await page.locator('.orava-panel[data-animate-width="true"]').waitFor()

  const readPanelBox = () =>
    page.evaluate(() => {
      const panel = globalThis.document.querySelector('.orava-panel')
      const rect = panel.getBoundingClientRect()
      return {
        width: Math.round(rect.width),
        left: Math.round(rect.left),
        right: Math.round(rect.right),
        collapsed: panel.getAttribute('data-collapsed'),
        viewportWidth: globalThis.window.innerWidth,
      }
    })

  // 安装观察器：监测 data-light-lens 是否在切标签期间被移除，以及是否出现 .clip-loading 骨架屏。
  await page.evaluate(() => {
    const doc = globalThis.document
    const win = globalThis.window
    const tabs = doc.querySelector('.lg-tabs')
    const panel = doc.querySelector('.orava-panel')
    win.__lensRemovedCount = 0
    win.__skeletonSeenCount = 0
    if (tabs) {
      new globalThis.MutationObserver(() => {
        if (!tabs.hasAttribute('data-light-lens')) {
          win.__lensRemovedCount += 1
        }
      }).observe(tabs, { attributes: true, attributeFilter: ['data-light-lens'] })
    }
    if (panel) {
      new globalThis.MutationObserver(() => {
        if (panel.querySelector('.clip-loading')) {
          win.__skeletonSeenCount += 1
        }
      }).observe(panel, { childList: true, subtree: true })
    }
  })

  const initialFitCount = await page.evaluate(() => globalThis.window.__panelFitCalls.length)
  assert.equal(initialFitCount, 1)
  assert.equal(await page.evaluate(() => globalThis.window.__panelFitCalls[0].animate), false)

  // 18 条「全部」应撑满工作区可用宽度（1280 - 2 * 12 = 1256）
  const fullBox = await readPanelBox()
  assert.equal(fullBox.width, 1256)

  // 切到 1 条「图片」：内层毛玻璃面板应缩窄到 3 张卡宽度（682px）并水平居中
  await page.getByRole('radio', { name: '图片', exact: true }).click()
  await page.waitForFunction(() => {
    const panel = globalThis.document.querySelector('.orava-panel')
    return panel !== null && Math.round(panel.getBoundingClientRect().width) === 682
  })
  const imageBox = await readPanelBox()
  assert.equal(imageBox.width, 682)
  assert.equal(imageBox.collapsed, 'true')
  assert.ok(Math.abs(imageBox.left - (imageBox.viewportWidth - imageBox.right)) <= 1)

  // 点击内层 .orava-panel 区域绝不误触发 panelHide()
  await page.mouse.click(imageBox.left + 20, 220)
  assert.equal(await page.evaluate(() => globalThis.window.__panelHideCount), 0)

  // 点击左侧透明空白区触发 panelHide()
  await page.mouse.click(Math.floor(imageBox.left / 2), 220)
  assert.equal(await page.evaluate(() => globalThis.window.__panelHideCount), 1)

  // 点击右侧透明空白区触发 panelHide()
  await page.mouse.click(
    imageBox.right + Math.floor((imageBox.viewportWidth - imageBox.right) / 2),
    220,
  )
  assert.equal(await page.evaluate(() => globalThis.window.__panelHideCount), 2)

  // 切到 0 条「文件」：保持 3 卡最小宽度（682px）且展示空状态
  await page.getByRole('radio', { name: '文件', exact: true }).click()
  await page.locator('.clip-state').waitFor()
  const emptyBox = await readPanelBox()
  assert.equal(emptyBox.width, 682)
  assert.ok(Math.abs(emptyBox.left - (emptyBox.viewportWidth - emptyBox.right)) <= 1)

  // 切回 18 条「全部」：内层面板恢复撑满 1256px
  await page.getByRole('radio', { name: '全部', exact: true }).click()
  await page.locator('#clip-history').waitFor()
  await page.waitForFunction(() => {
    const panel = globalThis.document.querySelector('.orava-panel')
    return panel !== null && Math.round(panel.getBoundingClientRect().width) === 1256
  })

  const metrics = await page.evaluate(() => ({
    lensMounted:
      globalThis.document.querySelector('.lg-tabs')?.hasAttribute('data-light-lens') ?? false,
    lensRemovedCount: globalThis.window.__lensRemovedCount,
    skeletonSeenCount: globalThis.window.__skeletonSeenCount,
    panelFitCalls: globalThis.window.__panelFitCalls,
  }))

  assert.equal(metrics.lensMounted, true)
  assert.equal(metrics.lensRemovedCount, 0)
  assert.equal(metrics.skeletonSeenCount, 0)
  assert.equal(metrics.panelFitCalls.length, 1)
  assert.deepEqual(errors, [])
})
