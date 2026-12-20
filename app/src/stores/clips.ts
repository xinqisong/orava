import { create } from 'zustand'

import { bumpImageRevisions } from '@/features/clips/imageReload'
import {
  type ClipKindDto,
  type ClipSummaryDto_Serialize,
  commands,
  type PageCursorDto,
} from '@/lib/ipc'
import { useSelectionStore } from '@/stores/selection'
import { useSettingsStore } from '@/stores/settings'

type Summary = ClipSummaryDto_Serialize

interface ClipsState {
  ids: string[]
  byId: Record<string, Summary | undefined>
  imageRevisionById: Record<string, number>
  nextCursor: PageCursorDto | null
  initialized: boolean
  refreshing: boolean
  loading: boolean
  loadingMore: boolean
  error: string | null
  refresh: (params: {
    query: string
    kind: ClipKindDto | null
    pinnedOnly: boolean
    keepSelection?: boolean
  }) => Promise<void>
  loadMore: (params: { kind: ClipKindDto | null; pinnedOnly: boolean }) => Promise<void>
  invalidateRequests: (keepInitialLoading?: boolean) => void
  applyPreviewPolicy: (show: boolean) => void
  applyUpdated: (id: string, pinned: boolean, pinnedOnly: boolean) => void
  applyRemoved: (id: string) => void
  applySensitivity: (id: string, sensitive: boolean, searching: boolean) => void
  bumpImageRevision: (clipIds: string[]) => void
  beginMask: (id: string, searching: boolean) => void
  endMask: (id: string) => void
  clearAll: () => void
}

let activeRequestSeq = 0
const masksInFlight = new Set<string>()

function maskedSummary(clip: Summary): Summary {
  return { ...clip, sensitive: true, previewText: '', sourceApp: null }
}

function allowPreviews() {
  return useSettingsStore.getState().settings.showSensitivePreviews === true
}

function cleanSummary(clip: Summary, show: boolean): Summary {
  if (masksInFlight.has(clip.id) || (clip.sensitive && !show)) return maskedSummary(clip)
  return clip.sensitive ? { ...clip, sourceApp: null } : clip
}

function errorToMessage(err: unknown): string {
  if (
    typeof err === 'object' &&
    err !== null &&
    'message' in err &&
    typeof err.message === 'string'
  ) {
    return err.message
  }
  return err instanceof Error ? err.message : String(err)
}

export const useClipsStore = create<ClipsState>((set, get) => ({
  ids: [],
  byId: {},
  imageRevisionById: {},
  nextCursor: null,
  initialized: false,
  refreshing: false,
  loading: true,
  loadingMore: false,
  error: null,

  refresh: async ({ query, kind, pinnedOnly, keepSelection }) => {
    const seq = ++activeRequestSeq
    const requestedPreview = allowPreviews()
    const isInitialLoad = !get().initialized
    set({
      refreshing: true,
      loading: isInitialLoad,
      loadingMore: false,
      nextCursor: null,
      error: null,
    })
    try {
      const trimmed = query.trim()
      const { items, nextCursor } = trimmed
        ? { items: await commands.clipsSearch(trimmed, kind, pinnedOnly, 80), nextCursor: null }
        : await commands.clipsPage(null, 40, kind, pinnedOnly)
      if (seq !== activeRequestSeq) return
      const selection = useSelectionStore.getState()
      const previouslyActive = keepSelection ? get().ids[selection.activeIndex] : undefined
      const show = requestedPreview && allowPreviews()
      const byId: Record<string, Summary> = {}
      const ids: string[] = []
      for (const item of items) {
        const clean = cleanSummary(item, show)
        if (trimmed && clean.sensitive) continue
        byId[item.id] = clean
        ids.push(item.id)
      }
      set({
        ids,
        byId,
        nextCursor,
        initialized: true,
        refreshing: false,
        loading: false,
        error: null,
      })
      if (previouslyActive) {
        const index = ids.indexOf(previouslyActive)
        if (index !== -1) selection.setActiveIndex(index)
      }
    } catch (err) {
      if (seq === activeRequestSeq) {
        set({ initialized: true, refreshing: false, loading: false, error: errorToMessage(err) })
      }
    }
  },

  loadMore: async ({ kind, pinnedOnly }) => {
    const { nextCursor, loadingMore } = get()
    if (!nextCursor || loadingMore) return
    const seq = activeRequestSeq
    const requestedPreview = allowPreviews()
    set({ loadingMore: true })
    try {
      const page = await commands.clipsPage(nextCursor, 40, kind, pinnedOnly)
      if (seq !== activeRequestSeq) return
      const show = requestedPreview && allowPreviews()
      set((state) => {
        const byId = { ...state.byId }
        const ids = [...state.ids]
        for (const item of page.items) {
          if (!(item.id in byId)) {
            ids.push(item.id)
            byId[item.id] = cleanSummary(item, show)
          }
        }
        return { ids, byId, nextCursor: page.nextCursor, loadingMore: false }
      })
    } catch {
      if (seq === activeRequestSeq) set({ loadingMore: false })
    }
  },

  invalidateRequests: (keepInitialLoading = false) => {
    // 事件可能指向正在加载的下一页，尚未出现在 byId 中。保留游标供重试。
    activeRequestSeq += 1
    const { initialized, loading, refreshing, loadingMore } = get()
    const nextLoading = keepInitialLoading && !initialized
    if (refreshing || loadingMore || loading !== nextLoading) {
      set({ refreshing: false, loading: nextLoading, loadingMore: false })
    }
  },

  applyPreviewPolicy: (show) => {
    // Invalidate every outstanding page on either change; turning OFF erases cached values now.
    get().invalidateRequests()
    set((state) => {
      if (show) return { loadingMore: false, nextCursor: null }
      const byId = Object.fromEntries(
        Object.entries(state.byId).map(([id, clip]) => [
          id,
          clip?.sensitive ? maskedSummary(clip) : clip,
        ]),
      )
      return { byId, loadingMore: false, nextCursor: null }
    })
  },

  applyUpdated: (id, pinned, pinnedOnly) => {
    get().invalidateRequests()
    set((state) => {
      const existing = state.byId[id]
      if (!existing) return state
      const nextById = { ...state.byId, [id]: { ...existing, pinned } }
      const nextIds = pinnedOnly && !pinned ? state.ids.filter((x) => x !== id) : state.ids
      return { ids: nextIds, byId: nextById }
    })
  },

  applyRemoved: (id) => {
    get().invalidateRequests()
    set((state) => {
      if (!(id in state.byId)) return state
      const rest = Object.fromEntries(Object.entries(state.byId).filter(([k]) => k !== id))
      const nextRevisions =
        id in state.imageRevisionById
          ? Object.fromEntries(Object.entries(state.imageRevisionById).filter(([k]) => k !== id))
          : state.imageRevisionById
      return {
        ids: state.ids.filter((x) => x !== id),
        byId: rest,
        imageRevisionById: nextRevisions,
      }
    })
  },

  bumpImageRevision: (clipIds) => {
    set((state) => {
      const next = bumpImageRevisions(state.imageRevisionById, clipIds)
      return next === state.imageRevisionById ? state : { imageRevisionById: next }
    })
  },

  applySensitivity: (id, sensitive, searching) => {
    // Invalidate both the ordinary query and pagination. A response from before the
    // mark must not restore a sensitive preview, even if it resolves much later.
    if (searching && sensitive) {
      get().applyRemoved(id)
      return
    }
    get().invalidateRequests()
    set((state) => {
      const existing = state.byId[id]
      let byId = state.byId
      if (sensitive && existing) byId = { ...byId, [id]: maskedSummary(existing) }
      else if (existing?.kind === 'image' && existing.sensitive && !masksInFlight.has(id)) {
        // The native write already succeeded; restore its clip-ID image without waiting for a page refresh.
        byId = { ...byId, [id]: { ...existing, sensitive: false } }
      }
      return { loadingMore: false, byId }
    })
  },

  beginMask: (id, searching) => {
    masksInFlight.add(id)
    get().applySensitivity(id, true, searching)
  },

  endMask: (id) => {
    get().invalidateRequests()
    masksInFlight.delete(id)
  },

  clearAll: () => {
    activeRequestSeq += 1
    set({
      ids: [],
      byId: {},
      imageRevisionById: {},
      nextCursor: null,
      initialized: true,
      refreshing: false,
      loading: false,
      loadingMore: false,
    })
  },
}))
