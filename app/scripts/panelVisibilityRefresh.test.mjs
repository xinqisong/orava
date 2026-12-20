import assert from 'node:assert/strict'
import { after, test } from 'node:test'
import { createServer } from 'vite'

const server = await createServer({
  cacheDir: '../node_modules/.vite-panel-visibility',
  server: { middlewareMode: true, hmr: false },
})
after(() => server.close())

const { createPanelVisibilityController } = await server.ssrLoadModule(
  '/windows/panel/visibilityRefresh.ts',
)
const { useClipsStore } = await server.ssrLoadModule('/stores/clips.ts')
const { commands } = await server.ssrLoadModule('/lib/ipc.ts')

const secretClip = {
  id: 'secret-1',
  kind: 'text',
  previewText: 'sk-live-secret',
  sourceApp: '1Password',
  createdAtMs: 1000,
  sortAtMs: 1000,
  sortHlc: '1000',
  totalSize: 14,
  pinned: false,
  sensitive: false,
}

const normalClip = {
  id: 'clip-2',
  kind: 'text',
  previewText: 'hello world',
  sourceApp: 'Code',
  createdAtMs: 900,
  sortAtMs: 900,
  sortHlc: '900',
  totalSize: 11,
  pinned: false,
  sensitive: false,
}

async function seedStore() {
  commands.clipsPage = async () => ({
    items: [secretClip, normalClip],
    nextCursor: null,
  })
  await useClipsStore.getState().refresh({ query: '', kind: null, pinnedOnly: false })
}

test('hidden panel marks ordinary clip events dirty without IPC or store redraw and refreshes on panel_shown', async () => {
  await seedStore()
  let ipcCalls = 0
  let scheduleCalls = 0
  let cancelCalls = 0
  let invalidatedIds = []
  let closedSensitive = 0

  commands.clipsPage = async () => {
    ipcCalls += 1
    return { items: [normalClip], nextCursor: null }
  }

  const controller = createPanelVisibilityController({
    suspendRequests: () => false,
    scheduleRefresh: () => {
      scheduleCalls += 1
    },
    cancelQueuedRefresh: () => {
      cancelCalls += 1
    },
    refreshNow: (keepSelection) => {
      void useClipsStore.getState().refresh({
        query: '',
        kind: null,
        pinnedOnly: false,
        keepSelection,
      })
    },
    applyUpdated: (id, pinned) => useClipsStore.getState().applyUpdated(id, pinned, false),
    applyRemoved: (id) => useClipsStore.getState().applyRemoved(id),
    bumpImageRevision: (ids) => useClipsStore.getState().bumpImageRevision(ids),
    applySensitivity: (id, sensitive) =>
      useClipsStore.getState().applySensitivity(id, sensitive, false),
    applyPreviewPolicy: (enabled) => useClipsStore.getState().applyPreviewPolicy(enabled),
    clearAll: () => useClipsStore.getState().clearAll(),
    invalidateSensitive: (id) => {
      invalidatedIds.push(id)
    },
    closeSensitive: () => {
      closedSensitive += 1
    },
    isListReady: () => {
      const { initialized, error } = useClipsStore.getState()
      return initialized && error === null
    },
  })

  controller.onPanelHidden()
  assert.equal(controller.isHidden(), true)
  assert.equal(controller.isDirty(), false)

  // 隐藏期间收到普通变更、置顶更新、删除、附件到达：不触发 IPC 重拉与列表变更，仅置脏。
  controller.onClipsChanged()
  controller.onClipsUpdated('clip-2', true)
  controller.onClipsRemoved('clip-2')
  controller.onClipBlobArrived(['clip-2'])

  assert.equal(controller.isDirty(), true)
  assert.equal(scheduleCalls, 0)
  assert.equal(ipcCalls, 0)
  assert.equal(useClipsStore.getState().byId['clip-2']?.pinned, false)
  assert.deepEqual(useClipsStore.getState().ids, ['secret-1', 'clip-2'])
  assert.deepEqual(invalidatedIds, ['clip-2'])
  assert.ok(cancelCalls > 0)

  // 下次 panel_shown 时统一拉取最新列表并清除脏标记。
  controller.onPanelShown(false)
  await new Promise((r) => setTimeout(r, 0))
  assert.equal(controller.isHidden(), false)
  assert.equal(controller.isDirty(), false)
  assert.equal(ipcCalls, 1)
  assert.equal(closedSensitive, 1)
  assert.deepEqual(useClipsStore.getState().ids, ['clip-2'])

  // 隐藏后再打开期间若无任何变更，不再发起冗余 IPC。
  controller.onPanelHidden()
  controller.onPanelShown(false)
  await new Promise((r) => setTimeout(r, 0))
  assert.equal(ipcCalls, 1)
})

test('sensitive hide, clear, and preview policy disable take effect immediately even while panel is hidden', async () => {
  await seedStore()
  let ipcCalls = 0
  let invalidatedIds = []
  let closedSensitive = 0

  commands.clipsPage = async () => {
    ipcCalls += 1
    return { items: [], nextCursor: null }
  }

  const controller = createPanelVisibilityController({
    suspendRequests: () => false,
    scheduleRefresh: () => {
      ipcCalls += 1
    },
    cancelQueuedRefresh: () => {},
    refreshNow: () => {
      ipcCalls += 1
    },
    applyUpdated: (id, pinned) => useClipsStore.getState().applyUpdated(id, pinned, false),
    applyRemoved: (id) => useClipsStore.getState().applyRemoved(id),
    bumpImageRevision: (ids) => useClipsStore.getState().bumpImageRevision(ids),
    applySensitivity: (id, sensitive) =>
      useClipsStore.getState().applySensitivity(id, sensitive, false),
    applyPreviewPolicy: (enabled) => useClipsStore.getState().applyPreviewPolicy(enabled),
    clearAll: () => useClipsStore.getState().clearAll(),
    invalidateSensitive: (id) => {
      invalidatedIds.push(id)
    },
    closeSensitive: () => {
      closedSensitive += 1
    },
    isListReady: () => {
      const { initialized, error } = useClipsStore.getState()
      return initialized && error === null
    },
  })

  controller.onPanelHidden()

  // 1. 敏感标记事件在隐藏态必须零延迟擦除预览文本与来源应用。
  controller.onClipsSensitiveChanged('secret-1', true)
  assert.deepEqual(invalidatedIds, ['secret-1'])
  assert.equal(useClipsStore.getState().byId['secret-1']?.sensitive, true)
  assert.equal(useClipsStore.getState().byId['secret-1']?.previewText, '')
  assert.equal(useClipsStore.getState().byId['secret-1']?.sourceApp, null)
  assert.equal(ipcCalls, 0)
  assert.equal(controller.isDirty(), true)

  // 2. 隐藏态关闭敏感预览策略必须零延迟擦除缓存中的敏感摘要。
  useClipsStore.setState((state) => ({
    byId: {
      ...state.byId,
      'secret-1': { ...secretClip, sensitive: true, previewText: 'visible-preview' },
    },
  }))
  controller.onSensitivePreviewPolicyChanged(false)
  assert.equal(useClipsStore.getState().byId['secret-1']?.previewText, '')
  assert.equal(ipcCalls, 0)

  // 3. 隐藏态清空历史必须零延迟清空前端缓存与关闭敏感弹窗，同时置脏等待下次显示。
  assert.equal(closedSensitive, 1)
  controller.onClipsCleared()
  assert.equal(closedSensitive, 2)
  assert.deepEqual(useClipsStore.getState().ids, [])
  assert.deepEqual(useClipsStore.getState().byId, {})
  assert.equal(ipcCalls, 0)
  assert.equal(controller.isDirty(), true)
})

test('hiding before the scheduled refresh preserves dirty state until the host shows the panel', () => {
  let queued = false
  const calls = []
  const panel = createPanelVisibilityController({
    suspendRequests: () => false,
    scheduleRefresh: () => {
      queued = true
    },
    cancelQueuedRefresh: () => {
      const pending = queued
      queued = false
      return pending
    },
    closeSensitive: () => {},
    isListReady: () => true,
    refreshNow: (keep) => calls.push(keep),
  })
  panel.onClipsChanged()
  panel.onPanelHidden()
  assert.equal(panel.isDirty(), true)
  panel.onDocumentVisibilityChange(false)
  assert.deepEqual(calls, [])
  panel.onPanelShown(false)
  assert.deepEqual(calls, [false])
})

test('hide invalidates an in-flight query and coalesces hidden filter changes', async () => {
  await seedStore()
  const { promise, resolve } = Promise.withResolvers()
  commands.clipsSearch = () => promise
  const clips = useClipsStore.getState()
  const stale = clips.refresh({ query: 'secret', kind: null, pinnedOnly: false })
  const before = useClipsStore.getState().ids
  const calls = []
  let filter = 'text'
  const panel = createPanelVisibilityController({
    cancelQueuedRefresh: () => false,
    closeSensitive: () => {},
    suspendRequests: () => {
      clips.invalidateRequests()
      return true
    },
    isListReady: () => true,
    refreshNow: () => calls.push(filter),
  })
  panel.onPanelHidden()
  panel.onQueryChanged()
  filter = 'image'
  panel.onQueryChanged()
  resolve([])
  await stale
  assert.equal(useClipsStore.getState().ids, before)
  assert.deepEqual(calls, [])
  panel.onPanelShown()
  assert.deepEqual(calls, ['image'])
})
