import assert from 'node:assert/strict'
import test from 'node:test'
import { chromium } from 'playwright-core'
import { createServer } from 'vite'

const appInfoMock = `commands.appInfo=async()=>({isDev:false,version:'0.1.2',dataDir:'',shortcutError:null,screenshotShortcutError:null,edgeDockSupported:true,screenshotSupported:true,glassMaterialSupported:true,liquidGlassEffectSupported:true})`
test('dock geometry, transparent hover, skeleton, context menu, paste, close and settings', async (t) => {
  const server = await createServer({
    cacheDir: '../node_modules/.vite-edge-dock',
    server: { port: 0, strictPort: false, open: false },
    plugins: [
      {
        name: 'dock-test',
        transformIndexHtml(html, ctx) {
          if (ctx.path.includes('/windows/edge-dock/')) {
            return html.replace(
              'src="./main.tsx"></script>',
              `>
 import { commands } from '/lib/ipc.ts'
 import { useSettingsStore as store } from '/stores/settings.ts'
 const settings={...store.getState().settings,language:'en'}
 globalThis.change=patch=>store.getState().applyExternal({...Object.assign(settings,patch)})
 const ready=new Promise(resolve=>{globalThis.loadDock=resolve})
 commands.settingsGet=async()=>{globalThis.loadingDock=true;await ready;return {...settings}}
 ${appInfoMock}
 globalThis.delayClips=false
 commands.clipsPage=async()=>{
   if(globalThis.delayClips) await new Promise(r=>setTimeout(r,160))
   return {items:Array.from({length:21},(_,i)=>({id:String(i),kind:i===2?'code':i===3?'color':i===4?'link':'text',previewText:i===1?'secret sample':i===2?'const x = 1':i===3?'#a54623':i===4?'https://example.com/docs/edge-dock':'Note '+i,sensitive:i===1,sourceApp:i===0?'VeryLongSourceApplicationName.exe':'Notes.exe',sortAtMs:Date.now()-60_000,pinned:i===0})),nextCursor:null}
 }
 globalThis.pastes=[]
 globalThis.settingsOpened=0
 commands.edgeDockPaste=async(id,plain,copy)=>{globalThis.pastes.push([id,plain,copy]);return {copied:true,pasted:!plain}}
 commands.edgeDockAction=async action=>{if(action==='disable')globalThis.change({edgeDockEnabled:false})}
 commands.settingsOpen=async()=>{globalThis.settingsOpened++}
 await import('/windows/edge-dock/main.tsx')
 </script>`,
            )
          }
          if (ctx.path.includes('/windows/settings/')) {
            return html.replace(
              'src="./main.tsx"></script>',
              `>
 import { commands } from '/lib/ipc.ts'
 import { useSettingsStore as store } from '/stores/settings.ts'
 let settings={...store.getState().settings,language:'en'}
 globalThis.changeSettings=patch=>store.getState().applyExternal({...Object.assign(settings,patch)})
 commands.settingsGet=async()=>({...settings})
 globalThis.sizeWrites=[]
 globalThis.patches=[]
 globalThis.current=()=>settings
 commands.settingsPatch=async next=>{
   globalThis.patches.push(next)
   if(next.maxItems===null) next={...next,maxItems:0}
   if('edgeDockSize' in next && next.edgeDockSize!==settings.edgeDockSize){
     globalThis.sizeWrites.push(next.edgeDockSize)
     await new Promise(r=>setTimeout(r,100))
   }
   settings={...settings,...next}
   return settings
 }
 ${appInfoMock}
 commands.storageStats=async()=>({count:0,totalBytes:0,dataDir:''})
 commands.syncStatus=async()=>({enabled:false,state:'idle',deviceId:'dev',deviceName:'dev',listenAddrs:[],devices:[],relayMode:'default',customRelayUrl:null})
 await import('/windows/settings/main.tsx')
 </script>`,
            )
          }
          return html
        },
      },
    ],
  })
  t.after(() => server.close())
  await server.listen()
  const browser = await chromium.launch({
    args: ['--enable-unsafe-swiftshader'],
    channel: process.env.BROWSER_CHANNEL ?? (process.platform === 'win32' ? 'msedge' : 'chrome'),
  })
  t.after(() => browser.close())
  const page = await browser.newPage({
    viewport: { width: 480, height: 520 },
    reducedMotion: 'no-preference',
  })
  page.setDefaultTimeout(6000)
  const errors = []
  page.on('pageerror', (e) => errors.push(e.message))
  page.on('console', (m) => {
    if (m.type() === 'error') errors.push(m.text())
  })

  await page.addInitScript(() => {
    const gl = globalThis.WebGL2RenderingContext.prototype
    globalThis.draws = 0
    const draw = gl.drawArrays
    gl.drawArrays = function (...args) {
      globalThis.draws++
      return draw.apply(this, args)
    }
  })
  await page.goto(new URL('/windows/edge-dock/index.html', server.resolvedUrls.local[0]).href)
  await page.waitForFunction(() => globalThis.loadingDock)
  const handle = page.locator('.handle')
  assert.equal(await handle.count(), 0, 'avoid showing default geometry before settings load')
  await page.evaluate(() => globalThis.loadDock())
  await handle.waitFor()

  // 亮/暗主题 × 3 样式 × 左/右边缘：检查松鼠本体尺寸、贴边、悬停小 × 显隐与居中不裁切，且悬停不再自动展开抽屉
  const closeBadge = page.locator('.handle-close')
  async function waitCloseOpacity(expected) {
    await page.waitForFunction((target) => {
      const el = globalThis.document.querySelector('.handle-close')
      if (!el) return false
      const css = globalThis.getComputedStyle(el)
      if (css.opacity !== target) return false
      if (target === '1') {
        return css.transform === 'none' || css.transform === 'matrix(1, 0, 0, 1, 0, 0)'
      }
      return true
    }, expected)
  }
  async function assertCloseIconCentered() {
    const delta = await page.evaluate(() => {
      const dot = globalThis.document.querySelector('.handle-close-dot')
      const svg = dot?.querySelector('svg')
      if (!dot || !svg) return null
      const d = dot.getBoundingClientRect()
      const s = svg.getBoundingClientRect()
      return {
        dx: Math.abs(d.left + d.width / 2 - (s.left + s.width / 2)),
        dy: Math.abs(d.top + d.height / 2 - (s.top + s.height / 2)),
      }
    })
    assert.ok(delta !== null, 'close dot or svg missing')
    assert.ok(delta.dx < 0.5 && delta.dy < 0.5, `close svg off-center: ${JSON.stringify(delta)}`)
  }

  // 初始未悬停、仅聚焦 handle（模拟 WS_EX_NOACTIVATE 焦点粘滞）时，小 × 必须保持隐藏
  await waitCloseOpacity('0')
  assert.equal(
    await closeBadge.evaluate((el) => globalThis.getComputedStyle(el).pointerEvents),
    'none',
  )
  await handle.focus()
  await page.waitForTimeout(160)
  await waitCloseOpacity('0')

  for (const theme of ['light', 'dark']) {
    for (const edgeDockStyle of ['squirrel', 'tab', 'minimal']) {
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
        const mainBox = await page.locator('main').boundingBox()
        assert.deepEqual(
          [mainBox.width, mainBox.height],
          edgeDockStyle === 'minimal' ? [32, 80] : [56, 80],
        )
        const { width, height, x } = await handle.boundingBox()
        assert.deepEqual([width, height], edgeDockStyle === 'minimal' ? [12, 80] : [32, 68])
        assert.equal(x, edgeDockEdge === 'left' ? 0 : 480 - width)
        await waitCloseOpacity('0')
        const iconStyle = await page.locator('.handle i').evaluate((el) => {
          const css = globalThis.getComputedStyle(el)
          return {
            bgImage: css.backgroundImage,
            maskImage: css.maskImage,
          }
        })
        if (edgeDockStyle === 'minimal') {
          assert.equal(iconStyle.bgImage, 'none')
        } else {
          assert.equal(iconStyle.maskImage, 'none')
          assert.notEqual(iconStyle.bgImage, 'none')
        }
        await handle.hover()
        await waitCloseOpacity('1')
        if (edgeDockStyle !== 'tab') {
          const bg = await handle.evaluate((el) => globalThis.getComputedStyle(el).backgroundColor)
          assert.equal(bg, 'rgba(0, 0, 0, 0)')
        }
        const badgeBox = await closeBadge.boundingBox()
        assert.deepEqual([badgeBox.width, badgeBox.height], [20, 20])
        assert.ok(
          badgeBox.x >= mainBox.x && badgeBox.x + badgeBox.width <= mainBox.x + mainBox.width,
        )
        assert.ok(
          badgeBox.y >= mainBox.y && badgeBox.y + badgeBox.height <= mainBox.y + mainBox.height,
        )
        await assertCloseIconCentered()
        await page.mouse.move(240, 240)
        await waitCloseOpacity('0')
      }
    }
  }
  // 确认悬停松鼠不会自动展开抽屉
  await handle.hover()
  await page.waitForTimeout(260)
  assert.equal(await page.locator('.dock-drawer').count(), 0)

  // 右键紧凑菜单验证：不含抽屉顶栏/底栏，且宽度紧凑，移出 240ms 自动收起
  await handle.click({ button: 'right' })
  const menu = page.getByRole('menu')
  await menu.waitFor()
  const shell = page.locator('.dock-shell')
  async function checkMenuGutters(width, height) {
    const box = await page.locator('main').boundingBox()
    assert.deepEqual([box.width, box.height], [width, height])
    const surface = await shell.boundingBox()
    assert.ok(
      surface.x - box.x >= 28 &&
        surface.y - box.y >= 16 &&
        box.y + height - surface.y - surface.height >= 36,
    )
  }
  await checkMenuGutters(252, 188)
  assert.equal(await page.locator('header').count(), 0)
  assert.equal(await page.getByRole('menuitem').count(), 3)
  await page.mouse.move(0, 0)
  await page.locator('main[data-closing="true"]').waitFor()
  await menu.waitFor({ state: 'hidden' })

  // 左键单击松鼠立即展开抽屉：隐藏松鼠与小 ×，对称 384×510 布局，顶栏 3 个按钮（无图钉）且可拖动光标
  await page.evaluate(() => {
    globalThis.delayClips = true
  })
  await handle.click()
  await page.locator('[data-skeleton]').first().waitFor()
  const first = page.getByText('Note 0', { exact: true })
  await first.waitFor()
  assert.equal(await page.locator('.handle').count(), 0)
  assert.equal(await page.locator('.handle-close').count(), 0)
  assert.equal(await page.locator('header button').count(), 3)
  assert.equal(await page.getByRole('button', { name: 'Orava Settings' }).count(), 1)
  assert.equal(await page.getByRole('button', { name: 'Collapse to floating icon' }).count(), 1)
  assert.equal(
    await page.locator('.dock-header').evaluate((el) => globalThis.getComputedStyle(el).cursor),
    'grab',
  )
  assert.equal(await page.locator('article').count(), 20)
  assert.equal(await page.getByText('secret sample').count(), 0)
  assert.equal(await page.locator('[data-glass-skip] article').count(), 20)
  assert.equal(await page.getByText('example.com', { exact: true }).count(), 1)
  assert.equal(await page.getByText('/docs/edge-dock', { exact: true }).count(), 1)
  const drawerMainBox = await page.locator('main').boundingBox()
  const drawerShellBox = await shell.boundingBox()
  assert.deepEqual([drawerMainBox.width, drawerMainBox.height], [384, 510])
  assert.equal(
    Math.round(drawerShellBox.x - drawerMainBox.x),
    Math.round(drawerMainBox.x + drawerMainBox.width - (drawerShellBox.x + drawerShellBox.width)),
  )
  const firstHead = page.locator('article').first().locator('.dock-clip-head')
  await page.locator('article').first().hover()
  const headPaddingEnd = await firstHead.evaluate((el) =>
    Number.parseFloat(globalThis.getComputedStyle(el).paddingInlineEnd),
  )
  assert.ok(headPaddingEnd >= 48)
  await page.evaluate(() => globalThis.change({ density: 'standard' }))
  const card = page.locator('article').first()
  const standard = await card.boundingBox()
  await page.evaluate(() => globalThis.change({ density: 'compact' }))
  await page.waitForFunction(
    (h) => globalThis.document.querySelector('article')?.offsetHeight < h,
    standard.height,
  )
  await page.evaluate(() => globalThis.change({ density: 'standard' }))
  assert.ok(
    await page
      .locator('section')
      .evaluate((el) => el.scrollWidth === el.clientWidth && el.scrollHeight === el.clientHeight),
  )

  // 验证 亮/暗 × 薄磨砂/清透 × 液态玻璃动效开/关 组合下玻璃外壳正常渲染、无溢出且无控制台报错
  for (const theme of ['light', 'dark']) {
    for (const glassMaterial of ['frosted', 'clear']) {
      for (const liquidGlassEffect of [false, true]) {
        const patch = { theme, glassMaterial, liquidGlassEffect }
        await page.evaluate((p) => globalThis.change(p), patch)
        await page.waitForFunction(
          (p) =>
            globalThis.document.documentElement.dataset.theme === p.theme &&
            globalThis.document.documentElement.dataset.material === p.glassMaterial &&
            globalThis.document.documentElement.dataset.glassRenderer ===
              (p.liquidGlassEffect ? 'glass' : 'lightweight'),
          patch,
        )
        if (liquidGlassEffect) {
          await page.locator('.dock-shell[data-glass-ready]').waitFor()
          assert.ok(await page.evaluate(() => globalThis.draws > 0))
        } else {
          await page.locator('.dock-shell.lg-dom').waitFor()
          const tokens = await page.evaluate((material) => {
            const shellEl = globalThis.document.querySelector('.dock-shell.lg-dom')
            const clipEl = globalThis.document.querySelector('.dock-clip')
            const shellCss = globalThis.getComputedStyle(shellEl)
            const shellBefore = globalThis.getComputedStyle(shellEl, '::before')
            const clipCss = globalThis.getComputedStyle(clipEl)
            const ref = globalThis.document.createElement('div')
            ref.style.backgroundColor = 'var(--lg-lite-base)'
            ref.style.opacity = 'var(--lg-lite-cover)'
            ref.style.borderTop = '1px solid var(--lg-lite-line)'
            ref.style.boxShadow = 'var(--lg-lite-relief)'
            shellEl.append(ref)
            const refCss = globalThis.getComputedStyle(ref)
            const clipRef = globalThis.document.createElement('div')
            clipRef.style.backgroundColor =
              material === 'clear' ? 'var(--lg-lite-clear-clip)' : 'var(--lg-lite-sheet)'
            shellEl.append(clipRef)
            const clipRefCss = globalThis.getComputedStyle(clipRef)
            const result = {
              shellBg: shellBefore.backgroundColor,
              expectedShellBg: refCss.backgroundColor,
              shellOpacity: shellBefore.opacity,
              expectedShellOpacity: refCss.opacity,
              shellBorder: shellCss.borderTopColor,
              expectedShellBorder: refCss.borderTopColor,
              shellShadow: shellCss.boxShadow,
              expectedShellShadow: refCss.boxShadow,
              clipBg: clipCss.backgroundColor,
              expectedClipBg: clipRefCss.backgroundColor,
            }
            ref.remove()
            clipRef.remove()
            return result
          }, glassMaterial)
          assert.equal(tokens.shellBg, tokens.expectedShellBg)
          assert.equal(tokens.shellOpacity, tokens.expectedShellOpacity)
          assert.equal(tokens.shellBorder, tokens.expectedShellBorder)
          assert.equal(tokens.shellShadow, tokens.expectedShellShadow)
          assert.equal(tokens.clipBg, tokens.expectedClipBg)
        }
        assert.equal(await page.locator('.history canvas').count(), 0)
        const ok = await page
          .locator('section')
          .evaluate(
            (el) => el.scrollWidth === el.clientWidth && el.scrollHeight === el.clientHeight,
          )
        assert.ok(
          ok,
          `drawer overflowed under ${theme}/${glassMaterial}/liquid=${String(liquidGlassEffect)}`,
        )
      }
    }
  }

  // 展开抽屉移出鼠标不自动收起，单击直贴后也保持展开以便连贴；Shift+单击显示降级提示
  await page.evaluate(() => {
    globalThis.delayClips = false
  })
  await page.mouse.move(0, 0)
  await page.waitForTimeout(280)
  assert.equal(await shell.count(), 1)
  await first.click()
  await page.waitForTimeout(150)
  assert.equal(await shell.count(), 1)
  await first.click({ modifiers: ['Shift'] })
  await page.getByText('Copied. Press Ctrl+V to paste.').waitFor()
  assert.deepEqual(await page.evaluate(() => globalThis.pastes), [
    ['0', false, false],
    ['0', true, false],
  ])

  // 点顶栏右上角 × 仅收起退回松鼠，不关闭桌面悬浮条，且收起态停止 WebGL 绘制并隐藏小 ×
  await page.getByRole('button', { name: 'Collapse to floating icon' }).click()
  await shell.waitFor({ state: 'detached' })
  await handle.waitFor()
  await waitCloseOpacity('0')
  assert.equal(await page.locator('[data-glass-host]').count(), 0)
  const draws = await page.evaluate(() => globalThis.draws)
  await page.waitForTimeout(250)
  assert.equal(await page.evaluate(() => globalThis.draws), draws)

  // 高对比 + 减少动态效果下再次点击展开，验证顶栏齿轮「设置」入口先收起抽屉再调用 settingsOpen
  await page.emulateMedia({ contrast: 'more', reducedMotion: 'reduce' })
  await handle.click()
  await first.waitFor()
  assert.equal(await shell.evaluate((el) => globalThis.getComputedStyle(el).backdropFilter), 'none')
  assert.equal(await page.locator('header button[aria-label]').count(), 3)
  await page.getByRole('button', { name: 'Orava Settings' }).click()
  await shell.waitFor({ state: 'detached' })
  assert.equal(await page.evaluate(() => globalThis.settingsOpened), 1)
  await handle.waitFor()
  await waitCloseOpacity('0')

  // 收起态悬停松鼠浮现小 ×（高对比 + 减少动态下实底无阴影且关闭缩放）→ 点击彻底关闭悬浮条并弹出找回提示 → 恢复显示
  await handle.hover()
  await waitCloseOpacity('1')
  const closeDot = page.locator('.handle-close-dot')
  const idleCloseStyle = await closeDot.evaluate((el) => {
    const css = globalThis.getComputedStyle(el)
    return { boxShadow: css.boxShadow, backgroundColor: css.backgroundColor }
  })
  assert.equal(idleCloseStyle.boxShadow, 'none')
  assert.ok(!idleCloseStyle.backgroundColor.startsWith('rgba('))
  await assertCloseIconCentered()
  await closeBadge.hover()
  assert.equal(await closeDot.evaluate((el) => globalThis.getComputedStyle(el).transform), 'none')
  await closeBadge.click()
  const restore = page.getByText('Dock off.', { exact: false })
  await restore.waitFor()
  assert.equal(
    await restore.evaluate((el) => globalThis.getComputedStyle(el).backdropFilter),
    'none',
  )
  await page.evaluate(() => globalThis.change({ edgeDockEnabled: true }))
  await handle.waitFor()

  // 亮/暗主题 × 3 样式 × 自由悬浮态：检查完整红松鼠/深咖徽标/极简圆球尺寸、悬停小 × 右上角位置与暂停态弱化透明度
  for (const theme of ['light', 'dark']) {
    for (const edgeDockStyle of ['squirrel', 'tab', 'minimal']) {
      const patch = {
        theme,
        edgeDockStyle,
        edgeDockEdge: 'right',
        edgeDockFloatX: 300,
        edgeDockFloatY: 500,
      }
      await page.evaluate((p) => globalThis.change(p), patch)
      await page.waitForFunction(
        (p) =>
          globalThis.document.documentElement.dataset.theme === p.theme &&
          globalThis.document.querySelector('main')?.dataset.floating === 'true' &&
          globalThis.document.querySelector('main')?.dataset.edge === 'left' &&
          globalThis.document.querySelector('.handle')?.dataset.style === p.edgeDockStyle,
        patch,
      )
      const mainBox = await page.locator('main').boundingBox()
      assert.deepEqual(
        [mainBox.width, mainBox.height],
        edgeDockStyle === 'minimal' ? [50, 50] : [76, 76],
      )
      const box = await handle.boundingBox()
      assert.deepEqual([box.width, box.height], edgeDockStyle === 'minimal' ? [36, 36] : [60, 60])
      const iconBox = await page.locator('.handle i').boundingBox()
      const expectedIcon = edgeDockStyle === 'squirrel' ? 54 : edgeDockStyle === 'tab' ? 44 : 16
      assert.deepEqual(
        [Math.round(iconBox.width), Math.round(iconBox.height)],
        [expectedIcon, expectedIcon],
      )
      const floatIconStyle = await page.locator('.handle i').evaluate((el) => {
        const css = globalThis.getComputedStyle(el)
        return { bgImage: css.backgroundImage, maskImage: css.maskImage }
      })
      if (edgeDockStyle === 'minimal') {
        assert.equal(floatIconStyle.bgImage, 'none')
      } else {
        assert.equal(floatIconStyle.maskImage, 'none')
        assert.notEqual(floatIconStyle.bgImage, 'none')
      }
      // 暂停态在自由悬浮下同样保持 0.45 弱化透明度（含 tab 样式与悬停态），且未悬停隐藏小 ×、悬停显示并居中
      await waitCloseOpacity('0')
      await page.evaluate(() => globalThis.change({ paused: true }))
      await page.waitForFunction(
        () => globalThis.document.querySelector('.handle')?.dataset.muted === 'true',
      )
      assert.equal(await handle.evaluate((el) => globalThis.getComputedStyle(el).opacity), '0.45')
      await handle.hover()
      await waitCloseOpacity('1')
      assert.equal(await handle.evaluate((el) => globalThis.getComputedStyle(el).opacity), '0.45')
      const floatBadge = await closeBadge.boundingBox()
      assert.ok(floatBadge.x + floatBadge.width <= mainBox.x + mainBox.width + 1)
      assert.ok(floatBadge.y >= mainBox.y - 1)
      await assertCloseIconCentered()
      await page.mouse.move(240, 240)
      await waitCloseOpacity('0')
      await page.evaluate(() => globalThis.change({ paused: false }))
    }
  }

  // 独立列出原生期望值，避免用被测公式生成断言。此时已开启减少动态效果。
  for (const [edgeDockSize, side, dot, docked, line] of [
    [40, 56, 40, [42, 64], [26, 56]],
    [60, 76, 50, [56, 80], [32, 80]],
    [96, 112, 80, [90, 128], [51, 128]],
  ]) {
    for (const edgeDockStyle of ['squirrel', 'tab', 'minimal']) {
      for (const floating of [false, true]) {
        const minimal = edgeDockStyle === 'minimal'
        const length = minimal ? dot : side
        const dims = floating ? [length, length] : minimal ? line : docked
        await page.evaluate((patch) => globalThis.change(patch), {
          edgeDockSize,
          edgeDockStyle,
          edgeDockFloatX: floating ? 500 : null,
          edgeDockFloatY: floating ? 500 : null,
        })
        await handle.hover()
        await waitCloseOpacity('1')
        const box = await page.locator('main').boundingBox()
        assert.deepEqual([box.width, box.height], dims)
        const body = await handle.boundingBox()
        if (floating && !minimal) {
          assert.deepEqual([body.width, body.height], [edgeDockSize, edgeDockSize])
          assert.equal(body.x - box.x, 8)
          assert.equal(body.y - box.y, 8)
        }
        const badge = await closeBadge.boundingBox()
        assert.ok(badge.x >= box.x && badge.x + badge.width <= box.x + box.width)
        assert.ok(badge.y >= box.y && badge.y + badge.height <= box.y + box.height)
        const visual = await closeDot.boundingBox()
        assert.deepEqual([visual.width, visual.height], [16, 16])
        await assertCloseIconCentered()
        await page.mouse.move(240, 240)
      }
    }
  }

  // 自由态：在 40px 与 96px 极端尺寸下验证右键菜单自适应展开方向与紧凑保护；点击松鼠展开对称抽屉，Esc 收起
  for (const edgeDockSize of [40, 96]) {
    await page.evaluate(
      (size) =>
        globalThis.change({
          theme: 'light',
          edgeDockStyle: 'squirrel',
          edgeDockSize: size,
          edgeDockEdge: 'right',
          edgeDockFloatX: 300,
          edgeDockFloatY: 500,
        }),
      edgeDockSize,
    )
    await handle.click({ button: 'right' })
    await page.getByRole('menu').waitFor()
    assert.equal(await page.locator('main').getAttribute('data-edge'), 'left')
    await checkMenuGutters(252, 188)
    assert.equal((await handle.boundingBox()).width, 40)
    assert.equal(await page.getByRole('menuitem', { name: 'Snap to right edge' }).count(), 1)
    await handle.click()
    await page.getByRole('menu').waitFor({ state: 'hidden' })
  }

  await page.evaluate(() => globalThis.change({ edgeDockFloatX: 750, edgeDockFloatY: 500 }))
  await handle.click()
  await page.getByText('Note 0', { exact: true }).waitFor()
  assert.equal(await page.locator('main').getAttribute('data-edge'), 'right')
  assert.ok(
    await page
      .locator('section')
      .evaluate((el) => el.scrollWidth === el.clientWidth && el.scrollHeight === el.clientHeight),
  )
  await page.getByRole('button', { name: 'Collapse to floating icon' }).click()
  await page.locator('.dock-shell').waitFor({ state: 'detached' })

  // 恢复贴边态继续执行既有设置页检查
  await page.evaluate(() =>
    globalThis.change({ edgeDockFloatX: null, edgeDockFloatY: null, edgeDockEdge: 'right' }),
  )

  // 亮/暗主题验证设置页桌面悬浮条卡片无报错、无横向溢出，以及自由悬浮态提示与一键贴回
  await page.setViewportSize({ width: 920, height: 700 })
  await page.emulateMedia({ contrast: 'no-preference', reducedMotion: 'no-preference' })
  await page.goto(new URL('/windows/settings/index.html', server.resolvedUrls.local[0]).href)
  const dockCard = page.locator('#edge-dock')
  await dockCard.waitFor()
  assert.equal(await dockCard.getByRole('radiogroup', { name: 'Hover delay' }).count(), 0)
  for (const theme of ['light', 'dark']) {
    await page.evaluate((nextTheme) => {
      globalThis.document.documentElement.dataset.theme = nextTheme
    }, theme)
    const noOverflow = await dockCard.evaluate((el) => el.scrollWidth <= el.clientWidth + 1)
    assert.ok(noOverflow, `edge-dock settings card overflowed in ${theme} theme`)
  }
  const slider = dockCard.getByRole('slider', { name: 'Icon size' })
  const reset = dockCard.getByRole('button', { name: 'Restore default' })
  assert.deepEqual(await slider.evaluate((el) => [el.min, el.max, el.step, el.value]), [
    '40',
    '96',
    '2',
    '60',
  ])
  assert.ok(await reset.isDisabled())
  // 同一帧的输入只提交一次，尚未写完时滑块继续响应，失焦与原生 change 都要补发。
  async function slide(values, finish) {
    return slider.evaluate(
      (el, { values, finish }) => {
        el.focus()
        const set = Object.getOwnPropertyDescriptor(
          globalThis.HTMLInputElement.prototype,
          'value',
        ).set
        for (const n of values) {
          set.call(el, String(n))
          el.dispatchEvent(new globalThis.Event('input', { bubbles: true }))
        }
        if (finish === 'blur') el.blur()
        else if (finish) el.dispatchEvent(new globalThis.Event(finish, { bubbles: true }))
        return globalThis.document.querySelector('#edge-dock output').textContent
      },
      { values, finish },
    )
  }
  assert.equal(await slide([62, 64, 66, 68, 70]), '70 px')
  await page.waitForFunction(() => globalThis.sizeWrites.length === 1)
  assert.ok(await slider.isEnabled())
  // 慢写入期间连续触发 change 和 blur 时，单飞合并跳过过时中间值 96，直接提交最终值 40。
  assert.equal(await slide([72, 80, 96], 'change'), '96 px')
  assert.equal(await slide([68, 40], 'blur'), '40 px')
  await page.waitForFunction(() => globalThis.sizeWrites.length === 2)
  assert.deepEqual(await page.evaluate(() => globalThis.sizeWrites), [70, 40])
  // 空闲态下原生 change 与 blur 均立即提交，且拖动写入期间并发切换外观不互相覆盖。
  await page.waitForTimeout(120)
  assert.equal(await slide([88], 'change'), '88 px')
  await dockCard.getByRole('radio', { name: 'Tab' }).click()
  await page.waitForFunction(() => globalThis.sizeWrites.length === 3)
  await page.waitForTimeout(120)
  assert.equal(await slider.inputValue(), '88')
  assert.equal(
    await dockCard.getByRole('radio', { name: 'Tab' }).getAttribute('aria-checked'),
    'true',
  )
  await dockCard.getByRole('radio', { name: 'Squirrel' }).click()
  assert.equal(await slide([40], 'blur'), '40 px')
  await page.waitForFunction(() => globalThis.sizeWrites.length === 4)
  assert.deepEqual(await page.evaluate(() => globalThis.sizeWrites), [70, 40, 88, 40])
  assert.equal(await slider.inputValue(), '40')
  await slider.press('ArrowRight')
  assert.equal(await slider.inputValue(), '42')
  await reset.click()
  await page.waitForFunction(() => globalThis.sizeWrites.at(-1) === 60)
  // 真实按压、拖动、松手。保存期间滑块不能失去指针，松手时取最后的值。
  await slider.scrollIntoViewIfNeeded()
  const track = await slider.boundingBox()
  await page.mouse.move(track.x + 1, track.y + track.height / 2)
  await page.mouse.down()
  await page.waitForFunction(() => globalThis.sizeWrites.at(-1) === 40)
  assert.ok(await slider.isEnabled())
  await page.mouse.move(track.x + track.width - 1, track.y + track.height / 2, { steps: 8 })
  await page.mouse.up()
  assert.equal(await slider.inputValue(), '96')
  await page.waitForFunction(() => globalThis.sizeWrites.at(-1) === 96)
  await reset.click()
  await page.waitForFunction(() => globalThis.sizeWrites.at(-1) === 60)
  assert.equal(await slider.inputValue(), '60')
  assert.ok(await reset.isDisabled())
  // 贴边左侧切换到自由悬浮时，轻玻璃高亮镜片应立即撤除，避免残留在「左侧」按钮上
  const edgeGroup = dockCard.getByRole('radiogroup', { name: 'Dock edge' })
  await dockCard.getByRole('radio', { name: 'Left' }).click()
  await page.waitForFunction(
    () =>
      globalThis.document
        .querySelector('#edge-dock [role="radiogroup"][aria-label="Dock edge"]')
        ?.hasAttribute('data-light-lens') === true,
  )
  await page.evaluate(() =>
    globalThis.changeSettings({
      edgeDockEdge: 'left',
      edgeDockFloatX: 420,
      edgeDockFloatY: 360,
    }),
  )
  await page.getByText('Currently floating freely.', { exact: false }).waitFor()
  assert.equal(await edgeGroup.evaluate((el) => el.hasAttribute('data-light-lens')), false)
  assert.equal(
    await dockCard.getByRole('radio', { name: 'Left' }).getAttribute('aria-checked'),
    'false',
  )
  assert.equal(
    await dockCard.getByRole('radio', { name: 'Right' }).getAttribute('aria-checked'),
    'false',
  )
  await dockCard.getByRole('radio', { name: 'Right' }).click()
  await page.getByText('Currently floating freely.', { exact: false }).waitFor({ state: 'hidden' })
  assert.equal(await edgeGroup.evaluate((el) => el.hasAttribute('data-light-lens')), true)

  // 另一个窗口在编辑保留策略时改了天数与暂停状态。
  await page.getByText('Privacy & Storage', { exact: true }).first().click()
  await page.getByLabel('Max items', { exact: true }).fill('')
  await page.evaluate(() => globalThis.changeSettings({ paused: true, maxAgeDays: 42 }))
  await page.getByRole('button', { name: 'Save policy' }).click()
  await page.waitForFunction(() => globalThis.current().maxItems === 0)
  const { patches, current } = await page.evaluate(() => ({
    patches: globalThis.patches,
    current: globalThis.current(),
  }))
  assert.deepEqual(patches.at(-1), { maxItems: null })
  assert.equal(current.maxAgeDays, 42)
  assert.equal(current.paused, true)
  assert.ok(patches.some((p) => p.edgeDockSize === 88))
  for (const patch of patches.filter((p) => 'edgeDockSize' in p))
    assert.deepEqual(Object.keys(patch), ['edgeDockSize'])
  assert.deepEqual(errors, [])
})
