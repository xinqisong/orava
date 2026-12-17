import assert from 'node:assert/strict'
import test from 'node:test'
import { decodeCapture, afterPaint } from '../src/features/screenshot/captureReady.ts'

function clock() {
  const frames = new Map()
  const timers = new Map()
  let next = 0
  const add = (queue, cb) => {
    queue.set(next, cb)
    return next++
  }
  return {
    frames,
    timers,
    requestAnimationFrame: (cb) => add(frames, cb),
    cancelAnimationFrame: (id) => frames.delete(id),
    setTimeout(cb, delay) {
      this.delay = delay
      return add(timers, cb)
    },
    clearTimeout: (id) => timers.delete(id),
    run(queue) {
      const [key, cb] = queue.entries().next().value
      queue.delete(key)
      cb()
    },
  }
}

for (const outcome of ['paint', 'timeout', 'unmount']) {
  test('first paint: ' + outcome, () => {
    const w = clock()
    let calls = 0
    const dispose = afterPaint(() => calls++, w)
    assert.equal(w.delay, 300)
    w.run(w.frames)
    assert.equal(calls, 0)
    const late = w.frames.values().next().value
    if (outcome === 'paint') w.run(w.frames)
    if (outcome === 'timeout') w.run(w.timers)
    if (outcome === 'unmount') dispose()
    assert.equal(w.frames.size + w.timers.size, 0)
    late()
    assert.equal(calls, outcome === 'unmount' ? 0 : 1)
  })
}

for (const outcome of ['success', 'failure', 'timeout', 'unmount']) {
  test('decode: ' + outcome, async () => {
    const w = clock()
    const result = []
    const pending = Promise.withResolvers()
    const dispose = decodeCapture({ decode: () => pending.promise }, (ok) => result.push(ok), w)
    if (outcome === 'timeout') w.run(w.timers)
    if (outcome === 'unmount') dispose()
    if (outcome === 'failure') pending.reject(new Error('decode failed'))
    else pending.resolve()
    await pending.promise.catch(() => {})
    assert.equal(w.timers.size, 0)
    assert.deepEqual(result, outcome === 'unmount' ? [] : [outcome === 'success'])
  })
}
