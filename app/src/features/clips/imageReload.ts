export interface ImageLoadState {
  requested: boolean
  failed: boolean
  ready: boolean
  attempt: number
  fallbackToFull: boolean
}

export type ImageLoadAction =
  | { type: 'reset' }
  | { type: 'intersect' }
  | { type: 'hide' }
  | { type: 'show' }
  | { type: 'blob_arrived' }
  | { type: 'load_ok' }
  | { type: 'load_error'; canFallback: boolean }

export const INITIAL_IMAGE_LOAD_STATE: ImageLoadState = {
  requested: false,
  failed: false,
  ready: false,
  attempt: 0,
  fallbackToFull: false,
}

export function imageLoadReducer(state: ImageLoadState, action: ImageLoadAction): ImageLoadState {
  switch (action.type) {
    case 'reset':
      return INITIAL_IMAGE_LOAD_STATE
    case 'intersect':
      return state.requested ? state : { ...state, requested: true }
    case 'hide':
      return { ...state, requested: false, ready: false }
    case 'show':
      return state.failed ? { ...state, failed: false } : state
    case 'blob_arrived':
      if (state.ready) return state
      return {
        ...state,
        failed: false,
        fallbackToFull: false,
        attempt: state.attempt + 1,
      }
    case 'load_ok':
      return { ...state, ready: true, failed: false }
    case 'load_error':
      if (action.canFallback) {
        return { ...state, fallbackToFull: true }
      }
      return { ...state, failed: true, ready: false }
  }
}

export function bumpImageRevisions(
  current: Record<string, number>,
  clipIds: readonly string[],
): Record<string, number> {
  if (clipIds.length === 0) return current
  const next = { ...current }
  for (const id of clipIds) {
    next[id] = (next[id] ?? 0) + 1
  }
  return next
}
