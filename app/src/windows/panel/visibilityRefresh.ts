/**
 * Panel 隐藏态刷新节流控制器：
 * - 面板隐藏时收到普通列表事件仅置脏，不触发 IPC 重拉与 DOM 重绘，待下次 panel_shown 时再统一刷新；
 * - 敏感内容隐藏/清空与敏感预览关闭必须零延迟实时生效，不受隐藏跳过逻辑影响。
 */
export interface PanelVisibilityHandlers {
  scheduleRefresh: () => void
  cancelQueuedRefresh: () => boolean
  refreshNow: (keepSelection?: boolean) => void
  applyUpdated: (id: string, pinned: boolean) => void
  applyRemoved: (id: string) => void
  bumpImageRevision: (clipIds: string[]) => void
  applySensitivity: (id: string, sensitive: boolean) => void
  applyPreviewPolicy: (enabled: boolean) => void
  clearAll: () => void
  invalidateSensitive: (id: string) => void
  closeSensitive: () => void
  isListReady: () => boolean
  suspendRequests: () => boolean
}

export interface PanelVisibilityController {
  isHidden: () => boolean
  isDirty: () => boolean
  onPanelHidden: () => void
  onQueryChanged: () => void
  onPanelShown: (keepSelection?: boolean) => void
  onDocumentVisibilityChange: (documentHidden: boolean) => void
  onClipsChanged: () => void
  onClipsRestored: () => void
  onClipsUpdated: (id: string, pinned: boolean) => void
  onClipsRemoved: (id: string) => void
  onClipBlobArrived: (clipIds: string[]) => void
  onClipsSensitiveChanged: (id: string, sensitive: boolean) => void
  onClipsCleared: () => void
  onSensitivePreviewPolicyChanged: (enabled: boolean) => void
}

export function createPanelVisibilityController(
  handlers: PanelVisibilityHandlers,
  initialHidden = false,
): PanelVisibilityController {
  let hidden = initialHidden
  let dirty = false
  let hostHidden = false

  function hide() {
    hidden = true
    if (handlers.suspendRequests()) dirty = true
    if (handlers.cancelQueuedRefresh()) dirty = true
  }

  return {
    isHidden: () => hidden,
    isDirty: () => dirty,

    onQueryChanged() {
      handlers.cancelQueuedRefresh()
      dirty = hidden
      if (!hidden) handlers.refreshNow(false)
    },

    onPanelHidden() {
      hostHidden = true
      hide()
    },

    onPanelShown(keepSelection = true) {
      hostHidden = false
      hidden = false
      handlers.closeSensitive()
      if (handlers.cancelQueuedRefresh()) dirty = true
      if (dirty || !handlers.isListReady()) {
        dirty = false
        handlers.refreshNow(keepSelection)
      }
    },

    onDocumentVisibilityChange(documentHidden: boolean) {
      if (documentHidden) {
        hide()
      } else if (hidden && !hostHidden) {
        hidden = false
        if (dirty || !handlers.isListReady()) {
          dirty = false
          handlers.refreshNow(true)
        }
      }
    },

    onClipsChanged() {
      if (hidden) {
        dirty = true
        handlers.cancelQueuedRefresh()
        return
      }
      handlers.scheduleRefresh()
    },

    onClipsRestored() {
      if (hidden) {
        dirty = true
        handlers.cancelQueuedRefresh()
        return
      }
      handlers.scheduleRefresh()
    },

    onClipsUpdated(id: string, pinned: boolean) {
      if (hidden) {
        dirty = true
        handlers.cancelQueuedRefresh()
        return
      }
      handlers.applyUpdated(id, pinned)
    },

    onClipsRemoved(id: string) {
      handlers.invalidateSensitive(id)
      if (hidden) {
        dirty = true
        handlers.cancelQueuedRefresh()
        return
      }
      handlers.applyRemoved(id)
    },

    onClipBlobArrived(clipIds: string[]) {
      if (hidden) {
        dirty = true
        return
      }
      handlers.bumpImageRevision(clipIds)
    },

    onClipsSensitiveChanged(id: string, sensitive: boolean) {
      // 敏感状态变更必须零延迟即时生效，即使 Panel 处于隐藏态也不能延迟擦除内存预览。
      handlers.invalidateSensitive(id)
      handlers.cancelQueuedRefresh()
      handlers.applySensitivity(id, sensitive)
      if (hidden) {
        dirty = true
        return
      }
      handlers.refreshNow(true)
    },

    onClipsCleared() {
      // 清空历史必须零延迟即时擦除前端缓存，隐藏态置脏待下次显示时同步保留的置顶项。
      handlers.closeSensitive()
      handlers.cancelQueuedRefresh()
      handlers.clearAll()
      if (hidden) {
        dirty = true
        return
      }
      handlers.refreshNow(true)
    },

    onSensitivePreviewPolicyChanged(enabled: boolean) {
      // 关闭敏感预览必须零延迟即时擦除缓存中的敏感摘要。
      handlers.cancelQueuedRefresh()
      if (!enabled) handlers.closeSensitive()
      handlers.applyPreviewPolicy(enabled)
      if (hidden) {
        dirty = true
        return
      }
      handlers.refreshNow(true)
    },
  }
}
