import { listen, type UnlistenFn } from '@tauri-apps/api/event'

import type {
  AppSettings,
  DockLayoutPayload_Serialize as DockLayoutPayload,
  EdgeDockEdge,
} from '@/lib/ipc'

export interface ClipsChangedPayload {
  id: string
  deduped: boolean
}

export interface ClipsUpdatedPayload {
  id: string
  pinned: boolean
}

export interface ClipsRemovedPayload {
  id: string
}

export interface ClipBlobArrivedPayload {
  clipIds: string[]
}

function isTauriRuntime(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window
}

const noopUnlisten: UnlistenFn = () => {}

export function onClipsChanged(
  handler: (payload: ClipsChangedPayload) => void,
): Promise<UnlistenFn> {
  if (!isTauriRuntime()) {
    return Promise.resolve(noopUnlisten)
  }
  return listen<ClipsChangedPayload>('clips_changed', (ev) => {
    handler(ev.payload)
  })
}

export function onClipsUpdated(
  handler: (payload: ClipsUpdatedPayload) => void,
): Promise<UnlistenFn> {
  if (!isTauriRuntime()) {
    return Promise.resolve(noopUnlisten)
  }
  return listen<ClipsUpdatedPayload>('clips_updated', (ev) => {
    handler(ev.payload)
  })
}

export function onClipsRemoved(
  handler: (payload: ClipsRemovedPayload) => void,
): Promise<UnlistenFn> {
  if (!isTauriRuntime()) {
    return Promise.resolve(noopUnlisten)
  }
  return listen<ClipsRemovedPayload>('clips_removed', (ev) => {
    handler(ev.payload)
  })
}

export function onClipsCleared(handler: () => void): Promise<UnlistenFn> {
  if (!isTauriRuntime()) {
    return Promise.resolve(noopUnlisten)
  }
  return listen<null>('clips_cleared', () => {
    handler()
  })
}

export function onClipsRestored(handler: () => void): Promise<UnlistenFn> {
  if (!isTauriRuntime()) return Promise.resolve(noopUnlisten)
  return listen<null>('clips_restored', () => {
    handler()
  })
}

export function onPanelShown(handler: () => void): Promise<UnlistenFn> {
  if (!isTauriRuntime()) {
    return Promise.resolve(noopUnlisten)
  }
  return listen<null>('panel_shown', () => {
    handler()
  })
}

export function onSettingsChanged(handler: (settings: AppSettings) => void): Promise<UnlistenFn> {
  if (!isTauriRuntime()) {
    return Promise.resolve(noopUnlisten)
  }
  return listen<AppSettings>('settings_changed', (ev) => {
    handler(ev.payload)
  })
}

export function onSyncChanged(handler: () => void): Promise<UnlistenFn> {
  if (!isTauriRuntime()) {
    return Promise.resolve(noopUnlisten)
  }
  return listen<null>('sync_changed', () => {
    handler()
  })
}

export function onMailboxStatusChanged(handler: () => void): Promise<UnlistenFn> {
  if (!isTauriRuntime()) {
    return Promise.resolve(noopUnlisten)
  }
  return listen<null>('mailbox_status_changed', () => {
    handler()
  })
}

export function onClipsSensitiveChanged(
  handler: (payload: { id: string; sensitive: boolean }) => void,
): Promise<UnlistenFn> {
  if (!isTauriRuntime()) return Promise.resolve(noopUnlisten)
  return listen<{ id: string; sensitive: boolean }>('clips_sensitive_changed', (ev) => {
    handler(ev.payload)
  })
}

export function onPanelHidden(handler: () => void): Promise<UnlistenFn> {
  if (!isTauriRuntime()) return Promise.resolve(noopUnlisten)
  return listen<null>('panel_hidden', () => {
    handler()
  })
}

export function onClipBlobArrived(
  handler: (payload: ClipBlobArrivedPayload) => void,
): Promise<UnlistenFn> {
  if (!isTauriRuntime()) return Promise.resolve(noopUnlisten)
  return listen<ClipBlobArrivedPayload>('clip_blob_arrived', (ev) => {
    handler(ev.payload)
  })
}

export type { DockLayoutPayload }

export function onDockLayout(handler: (payload: DockLayoutPayload) => void): Promise<UnlistenFn> {
  if (!isTauriRuntime()) return Promise.resolve(noopUnlisten)
  return listen<DockLayoutPayload>('dock_layout', (ev) => {
    handler(ev.payload)
  })
}

export interface DockDragPayload {
  dragging: boolean
  floating: boolean
  edge: EdgeDockEdge
}

export function onDockDrag(handler: (payload: DockDragPayload) => void): Promise<UnlistenFn> {
  if (!isTauriRuntime()) return Promise.resolve(noopUnlisten)
  return listen<DockDragPayload>('dock_drag', (ev) => {
    handler(ev.payload)
  })
}

export function onDockHint(handler: () => void): Promise<UnlistenFn> {
  if (!isTauriRuntime()) return Promise.resolve(noopUnlisten)
  return listen<null>('dock_hint', () => {
    handler()
  })
}

export function isTauriEnvironment(): boolean {
  return isTauriRuntime()
}
