import assert from 'node:assert/strict'
import test from 'node:test'
import {
  INITIAL_IMAGE_LOAD_STATE,
  bumpImageRevisions,
  imageLoadReducer,
} from '../src/features/clips/imageReload.ts'

test('clip_blob_arrived clears failed state and bumps attempt to reload image', () => {
  let state = INITIAL_IMAGE_LOAD_STATE
  state = imageLoadReducer(state, { type: 'intersect' })
  assert.equal(state.requested, true)
  assert.equal(state.failed, false)

  // 初次请求撞 404 进入 failed 占位态
  state = imageLoadReducer(state, { type: 'load_error', canFallback: false })
  assert.equal(state.failed, true)
  assert.equal(state.ready, false)

  // 收到 clip_blob_arrived 后清除 failed 并递增 attempt 触发重新挂载 <img> 请求图片 URL
  state = imageLoadReducer(state, { type: 'blob_arrived' })
  assert.equal(state.failed, false)
  assert.equal(state.requested, true)
  assert.equal(state.attempt, 1)

  // 重试加载成功后进入 ready 态
  state = imageLoadReducer(state, { type: 'load_ok' })
  assert.equal(state.ready, true)
  assert.equal(state.failed, false)

  // 已加载完成的卡片再收到同 hash 到达事件不闪烁也不重复递增 attempt
  const stable = imageLoadReducer(state, { type: 'blob_arrived' })
  assert.equal(stable, state)
})

test('bumpImageRevisions only updates affected clip ids without mutating unrelated entries', () => {
  const initial = { 'clip-a': 1 }
  assert.equal(bumpImageRevisions(initial, []), initial)

  const updated = bumpImageRevisions(initial, ['clip-b', 'clip-a'])
  assert.deepEqual(updated, { 'clip-a': 2, 'clip-b': 1 })
  assert.deepEqual(initial, { 'clip-a': 1 })
})
