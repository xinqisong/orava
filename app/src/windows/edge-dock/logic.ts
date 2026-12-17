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

export function hoverTimers(open: () => void, close: () => void) {
  let timer: ReturnType<typeof setTimeout> | undefined
  function cancel() {
    clearTimeout(timer)
  }
  return {
    cancel,
    enter(delayMs: number, blocked: boolean) {
      cancel()
      if (!blocked) timer = setTimeout(open, delayMs)
    },
    leave(holdOpen: boolean) {
      cancel()
      if (!holdOpen) timer = setTimeout(close, 240)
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

export function dragDistance(startY: number, endY: number) {
  return Math.abs(endY - startY) >= 4 ? endY - startY : 0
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
