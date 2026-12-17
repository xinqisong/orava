import assert from 'node:assert/strict'
import test from 'node:test'
import { isDockFloating } from '../src/lib/edgeDock.ts'
import {
  hoverTimers,
  outcome,
  resolveClipQuery,
  resolveDockSwitchLabelKey,
  resolveDockViewState,
  resolveFloatingExpandEdge,
  resolvePasteParams,
  visibility,
} from '../src/windows/edge-dock/logic.ts'

for (const delay of [150, 250, 400]) {
  test('hover and leave ' + delay, (t) => {
    t.mock.timers.enable({ apis: ['setTimeout'] })
    const events = []
    const timers = hoverTimers(
      () => events.push('open'),
      () => events.push('close'),
    )
    timers.enter(delay, false)
    t.mock.timers.tick(delay - 1)
    timers.leave(true)
    t.mock.timers.tick(500)
    timers.enter(delay, true)
    t.mock.timers.tick(500)
    assert.deepEqual(events, [])
    timers.enter(delay, false)
    t.mock.timers.tick(delay)
    timers.leave(false)
    t.mock.timers.tick(239)
    timers.enter(delay, true)
    t.mock.timers.tick(250)
    timers.leave(true)
    t.mock.timers.tick(500)
    assert.deepEqual(events, ['open'])
    timers.leave(false)
    t.mock.timers.tick(240)
    assert.deepEqual(events, ['open', 'close'])
  })
}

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
  assert.equal(outcome(ok, true, false), 'stay')
  assert.equal(outcome(ok, false, false), 'close')
  assert.equal(outcome({ ...ok, pasted: false }, false, false), 'fallback')
  assert.equal(outcome({ copied: true, pasted: false }, false, true), 'copied')
  assert.equal(outcome({ copied: false, pasted: false }, false, false), 'error')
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
