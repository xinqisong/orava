import assert from 'node:assert/strict'
import test from 'node:test'
import {
  DOCK_SIZE_DEFAULT,
  DOCK_SIZE_MAX,
  DOCK_SIZE_MIN,
  DOCK_SIZE_STEP,
  collapsedLogicalSize,
  dockSizeVariables,
  isDockFloating,
  normalizeDockSize,
} from '../src/lib/edgeDock.ts'
import {
  drawerRefreshTimer,
  menuLeaveTimer,
  outcome,
  resolveClipQuery,
  resolveDockSwitchLabelKey,
  resolveDockViewState,
  resolveFloatingExpandEdge,
  resolvePasteParams,
  visibility,
} from '../src/windows/edge-dock/logic.ts'

test('context menu leave debounce and cancel', (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] })
  const events = []
  const timers = menuLeaveTimer(
    () => events.push('close'),
    (leaving) => events.push(leaving ? 'leaving' : 'stay'),
  )
  timers.leave(true)
  t.mock.timers.tick(500)
  assert.deepEqual(events, ['stay'])
  timers.leave(false)
  t.mock.timers.tick(239)
  timers.cancel()
  t.mock.timers.tick(250)
  assert.deepEqual(events, ['stay', 'stay', 'leaving', 'stay'])
  timers.leave(false)
  t.mock.timers.tick(240)
  assert.deepEqual(events, ['stay', 'stay', 'leaving', 'stay', 'stay', 'leaving', 'close'])
})

test('Shift dispatch', () => {
  assert.deepEqual(resolvePasteParams('a', true, false), {
    id: 'a',
    plainText: true,
    copyOnly: false,
  })
  assert.deepEqual(resolvePasteParams('a', false, false), {
    id: 'a',
    plainText: false,
    copyOnly: false,
  })
  assert.deepEqual(resolvePasteParams('a', true, true), {
    id: 'a',
    plainText: false,
    copyOnly: true,
  })
  const ok = { copied: true, pasted: true }
  assert.equal(outcome(ok, false), 'stay')
  assert.equal(outcome({ ...ok, pasted: false }, false), 'fallback')
  assert.equal(outcome({ copied: true, pasted: false }, true), 'copied')
  assert.equal(outcome({ copied: false, pasted: false }, false), 'error')
})

test('dock close, external settings and tray restore', () => {
  assert.equal(visibility(false, true), 'restore')
  assert.equal(visibility(true, true), 'handle')
  assert.equal(visibility(false, false), 'hidden')
  assert.equal(visibility(true, false), 'handle')
  assert.deepEqual(resolveDockViewState(true, true, true, false), {
    visible: true,
    muted: true,
    masked: true,
  })
  assert.equal(resolveDockViewState(true, false, true, true).masked, false)
})

test('server filters and bounded history', () => {
  assert.deepEqual(resolveClipQuery('recent'), {
    cursor: null,
    limit: 20,
    kind: null,
    pinnedOnly: false,
  })
  assert.deepEqual(resolveClipQuery('image'), {
    cursor: null,
    limit: 20,
    kind: 'image',
    pinnedOnly: false,
  })
  assert.deepEqual(resolveClipQuery('pinned'), {
    cursor: null,
    limit: 20,
    kind: null,
    pinnedOnly: true,
  })
})

test('floating state, adaptive expand edge, and context menu label', () => {
  assert.equal(isDockFloating(null, null), false)
  assert.equal(isDockFloating(undefined, undefined), false)
  assert.equal(isDockFloating(500, null), false)
  assert.equal(isDockFloating(null, 500), false)
  assert.equal(isDockFloating(-1, 500), false)
  assert.equal(isDockFloating(1001, 500), false)
  assert.equal(isDockFloating(0, 1000), true)
  assert.equal(isDockFloating(500, 500), true)

  assert.equal(resolveFloatingExpandEdge(0), 'left')
  assert.equal(resolveFloatingExpandEdge(500), 'left')
  assert.equal(resolveFloatingExpandEdge(501), 'right')
  assert.equal(resolveFloatingExpandEdge(1000), 'right')

  assert.equal(resolveDockSwitchLabelKey(false, 'left'), 'dock.switch')
  assert.equal(resolveDockSwitchLabelKey(false, 'right'), 'dock.switch')
  assert.equal(resolveDockSwitchLabelKey(true, 'left'), 'dock.snapLeft')
  assert.equal(resolveDockSwitchLabelKey(true, 'right'), 'dock.snapRight')
})

test('dock size normalization and geometry stay clamped and synchronized', () => {
  assert.equal(normalizeDockSize(Number.NaN), DOCK_SIZE_DEFAULT)
  assert.equal(normalizeDockSize(Number.POSITIVE_INFINITY), DOCK_SIZE_DEFAULT)
  assert.equal(normalizeDockSize(10), DOCK_SIZE_MIN)
  assert.equal(normalizeDockSize(140), DOCK_SIZE_MAX)

  // 超界与非有限值不会导致外框和内部图标变量失配
  assert.deepEqual(dockSizeVariables(10), dockSizeVariables(DOCK_SIZE_MIN))
  assert.deepEqual(dockSizeVariables(140), dockSizeVariables(DOCK_SIZE_MAX))
  assert.deepEqual(dockSizeVariables(Number.NaN), dockSizeVariables(DOCK_SIZE_DEFAULT))

  for (let size = DOCK_SIZE_MIN; size <= DOCK_SIZE_MAX; size += DOCK_SIZE_STEP) {
    const vars = dockSizeVariables(size)
    const floating = collapsedLogicalSize(false, true, size)
    const minimalFloat = collapsedLogicalSize(true, true, size)
    const docked = collapsedLogicalSize(false, false, size)
    const minimalDock = collapsedLogicalSize(true, false, size)
    assert.equal(vars['--dock-float-size'], `${floating.width}px`)
    assert.equal(vars['--dock-float-body'], `${size}px`)
    assert.equal(vars['--dock-float-min'], `${minimalFloat.width}px`)
    assert.equal(vars['--dock-collapsed-w'], `${docked.width}px`)
    assert.equal(vars['--dock-collapsed-h'], `${docked.height}px`)
    assert.equal(vars['--dock-min-w'], `${minimalDock.width}px`)
    assert.equal(vars['--dock-min-h'], `${minimalDock.height}px`)
    assert.equal(floating.width, size + 16)
    assert.equal(floating.height, size + 16)
    assert.ok(docked.width >= 42 && docked.height >= 64)
    assert.ok(minimalDock.width >= 26 && minimalDock.height >= 56)
    assert.ok(minimalFloat.width >= 40 && minimalFloat.height >= 40)
  }
})

test('drawer batches bursts, masks immediately and cancels refresh on close', (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] })
  const events = []
  const timer = drawerRefreshTimer(
    () => events.push('reload'),
    () => events.push('mask'),
  )
  for (let i = 0; i < 20; i++) timer.schedule()
  t.mock.timers.tick(79)
  assert.deepEqual(events, [])
  timer.schedule()
  t.mock.timers.tick(1)
  assert.deepEqual(events, ['reload'])
  timer.schedule()
  timer.sensitive()
  assert.deepEqual(events, ['reload', 'mask', 'reload'])
  t.mock.timers.tick(80)
  timer.maskAndSchedule()
  timer.maskAndSchedule()
  assert.deepEqual(events, ['reload', 'mask', 'reload', 'mask', 'mask'])
  t.mock.timers.tick(80)
  assert.deepEqual(events, ['reload', 'mask', 'reload', 'mask', 'mask', 'reload'])
  timer.schedule()
  timer.dispose()
  timer.schedule()
  timer.maskAndSchedule()
  timer.sensitive()
  t.mock.timers.tick(80)
  assert.deepEqual(events, ['reload', 'mask', 'reload', 'mask', 'mask', 'reload'])
})
