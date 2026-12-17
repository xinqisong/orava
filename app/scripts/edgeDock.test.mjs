import assert from 'node:assert/strict'
import test from 'node:test'
import {
  hoverTimers,
  dragDistance,
  pasteArgs,
  outcome,
  display,
  query,
  visibility,
} from '../src/windows/edge-dock/logic.ts'
for (const delay of [150, 250, 400])
  test('hover and leave ' + delay, (t) => {
    t.mock.timers.enable({ apis: ['setTimeout'] })
    let events = []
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
test('drag threshold and Shift dispatch', () => {
  assert.equal(dragDistance(50, 53), 0)
  assert.equal(dragDistance(50, 46), -4)
  assert.deepEqual(pasteArgs('a', true, false), ['a', true, false])
  assert.deepEqual(pasteArgs('a', false, false), ['a', false, false])
  assert.deepEqual(pasteArgs('a', true, true), ['a', false, true])
  const ok = { copied: true, pasted: true }
  assert.equal(outcome(ok, true, false), 'stay')
  assert.equal(outcome(ok, false, false), 'close')
  assert.equal(outcome({ ...ok, pasted: false }, false, false), 'fallback')
})
test('dock close, external settings and tray restore', () => {
  assert.equal(visibility(false, true), 'restore')
  assert.equal(visibility(true, true), 'handle')
  assert.equal(visibility(false, false), 'hidden')
  assert.equal(visibility(true, false), 'handle')
  assert.deepEqual(display(true, true, true, false), { visible: true, muted: true, masked: true })
  assert.equal(display(true, false, true, true).masked, false)
})
test('server filters and bounded history', () => {
  assert.deepEqual(query('recent'), [null, 20, null, false])
  assert.deepEqual(query('image'), [null, 20, 'image', false])
  assert.deepEqual(query('pinned'), [null, 20, null, true])
})
