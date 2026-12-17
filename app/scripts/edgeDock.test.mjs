import assert from 'node:assert/strict'
import test from 'node:test'
import {
  dragDistance,
  hoverTimers,
  outcome,
  resolveClipQuery,
  resolveDockViewState,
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

test('drag threshold and Shift dispatch', () => {
  assert.equal(dragDistance(50, 53), 0)
  assert.equal(dragDistance(50, 46), -4)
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
