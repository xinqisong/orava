import { listen, type UnlistenFn } from '@tauri-apps/api/event'

import type { AppSettings, ClipSummaryDto_Serialize } from '@/lib/ipc'

export interface ClipsChangedPayload {
  summary: ClipSummaryDto_Serialize
  deduped: boolean
}

export interface ClipsUpdatedPayload {
  id: string
  pinned: boolean
}

export interface ClipsRemovedPayload {
  id: string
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

/** Revokes send authorization for one specific local session; no contents cross the bridge. */
export function onPrivateSessionRevoked(handler: (sessionId: string) => void): Promise<UnlistenFn> {
  if (!isTauriRuntime()) return Promise.resolve(noopUnlisten)
  return listen<string>('manual_sensitive_revoked', (ev) => {
    if (typeof ev.payload === 'string' && ev.payload) handler(ev.payload)
  })
}
