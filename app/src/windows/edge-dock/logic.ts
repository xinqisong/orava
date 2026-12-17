export function hoverTimers(open: () => void, close: () => void) {
  let timer: ReturnType<typeof setTimeout> | undefined
  function cancel() {
    clearTimeout(timer)
  }
  return {
    cancel,
    enter(delay: number, blocked: boolean) {
      cancel()
      if (!blocked) timer = setTimeout(open, delay)
    },
    leave(pinned: boolean) {
      cancel()
      if (!pinned) timer = setTimeout(close, 240)
    },
  }
}
export type Filter = 'recent' | 'pinned' | 'image'
export function query(filter: Filter) {
  return [null, 20, filter === 'image' ? 'image' : null, filter === 'pinned'] as const
}
export function dragDistance(start: number, end: number) {
  return Math.abs(end - start) >= 4 ? end - start : 0
}
export function pasteArgs(id: string, shift: boolean, copy: boolean) {
  return [id, !copy && shift, copy] as const
}
export function outcome(
  result: { copied: boolean; pasted: boolean },
  pinned: boolean,
  copy: boolean,
) {
  if (!result.copied) return 'error'
  if (copy) return 'copied'
  if (!result.pasted) return 'fallback'
  return pinned ? 'stay' : 'close'
}
export function display(enabled: boolean, paused: boolean, sensitive: boolean, allow: boolean) {
  return { visible: enabled, muted: paused, masked: sensitive && !allow }
}

export function visibility(enabled: boolean, closedHere: boolean) {
  return enabled ? 'handle' : closedHere ? 'restore' : 'hidden'
}
