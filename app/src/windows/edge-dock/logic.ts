export const LEAVE_CLOSE_DELAY_MS = 240
export const LEAVE_FADE_DELAY_MS = 100
export const CLOSE_FADE_MS = 120
export const NOTICE_DURATION_MS = 2000
// 非 Tauri 浏览器预览模式下的抽屉/菜单垂直锚点（对应原生高度一半）。
export const BROWSER_PREVIEW_ANCHOR = {
  drawer: 255,
  menu: 94,
} as const

export type Filter = 'recent' | 'pinned' | 'image'

export interface ClipQueryParams {
  cursor: null
  limit: number
  kind: 'image' | null
  pinnedOnly: boolean
}

export interface PasteParams {
  id: string
  plainText: boolean
  copyOnly: boolean
}

export interface DockViewState {
  visible: boolean
  muted: boolean
  masked: boolean
}

export function hoverTimers(
  open: () => void,
  close: () => void,
  onLeaving?: (leaving: boolean) => void,
) {
  let timer: ReturnType<typeof setTimeout> | undefined
  function cancel() {
    clearTimeout(timer)
    onLeaving?.(false)
  }
  return {
    cancel,
    enter(delayMs: number, blocked: boolean) {
      cancel()
      if (!blocked) timer = setTimeout(open, delayMs)
    },
    leave(holdOpen: boolean) {
      cancel()
      if (!holdOpen) {
        onLeaving?.(true)
        timer = setTimeout(close, LEAVE_CLOSE_DELAY_MS)
      }
    },
  }
}

export function resolveClipQuery(filter: Filter): ClipQueryParams {
  return {
    cursor: null,
    limit: 20,
    kind: filter === 'image' ? 'image' : null,
    pinnedOnly: filter === 'pinned',
  }
}

export function resolvePasteParams(id: string, shiftKey: boolean, copyOnly: boolean): PasteParams {
  return {
    id,
    plainText: !copyOnly && shiftKey,
    copyOnly,
  }
}

export function outcome(
  result: { copied: boolean; pasted: boolean },
  pinned: boolean,
  copyOnly: boolean,
) {
  if (!result.copied) return 'error'
  if (copyOnly) return 'copied'
  if (!result.pasted) return 'fallback'
  return pinned ? 'stay' : 'close'
}

export function resolveDockViewState(
  enabled: boolean,
  paused: boolean,
  sensitive: boolean,
  allowSensitivePreviews: boolean,
): DockViewState {
  return {
    visible: enabled,
    muted: paused,
    masked: sensitive && !allowSensitivePreviews,
  }
}

export function visibility(enabled: boolean, closedHere: boolean) {
  return enabled ? 'handle' : closedHere ? 'restore' : 'hidden'
}

export function isDockFloating(
  floatX: number | null | undefined,
  floatY: number | null | undefined,
): boolean {
  return (
    typeof floatX === 'number' &&
    typeof floatY === 'number' &&
    floatX >= 0 &&
    floatX <= 1000 &&
    floatY >= 0 &&
    floatY <= 1000
  )
}

export function resolveFloatingExpandEdge(floatX: number): 'left' | 'right' {
  // 右侧剩余空间更宽（或相等）时向右展开，图标挂在左侧；否则向左展开，图标挂在右侧。
  return floatX <= 500 ? 'left' : 'right'
}

export function resolveDockSwitchLabelKey(floating: boolean, edge: 'left' | 'right'): string {
  if (!floating) return 'dock.switch'
  return edge === 'left' ? 'dock.snapLeft' : 'dock.snapRight'
}
