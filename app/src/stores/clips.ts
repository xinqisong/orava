import { create } from 'zustand'

import {
  type ClipKindDto,
  type ClipSummaryDto_Serialize,
  commands,
  type PageCursorDto,
} from '@/lib/ipc'

interface ClipsState {
  ids: string[]
  byId: Record<string, ClipSummaryDto_Serialize | undefined>
  nextCursor: PageCursorDto | null
  loading: boolean
  loadingMore: boolean
  error: string | null
  refresh: (params: {
    query: string
    kind: ClipKindDto | null
    pinnedOnly: boolean
  }) => Promise<void>
  loadMore: (params: { kind: ClipKindDto | null; pinnedOnly: boolean }) => Promise<void>
  applyChanged: (
    summary: ClipSummaryDto_Serialize,
    filter: { query: string; kind: ClipKindDto | null; pinnedOnly: boolean },
  ) => void
  applyUpdated: (id: string, pinned: boolean, pinnedOnly: boolean) => void
  applyRemoved: (id: string) => void
  clearAll: () => void
}

let activeRequestSeq = 0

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
  nextCursor: null,
  loading: true,
  loadingMore: false,
  error: null,

  refresh: async ({ query, kind, pinnedOnly }) => {
    const reqId = ++activeRequestSeq
    const hasExisting = get().ids.length > 0
    if (!hasExisting) {
      set({ loading: true, error: null })
    } else {
      set({ error: null })
    }

    try {
      const trimmed = query.trim()
      if (trimmed.length > 0) {
        const items = await commands.clipsSearch(trimmed, kind, pinnedOnly, 80)
        if (reqId !== activeRequestSeq) {
          return
        }
        const byId: Record<string, ClipSummaryDto_Serialize> = {}
        const ids: string[] = []
        for (const item of items) {
          byId[item.id] = item
          ids.push(item.id)
        }
        set({ ids, byId, nextCursor: null, loading: false, error: null })
      } else {
        const page = await commands.clipsPage(null, 40, kind, pinnedOnly)
        if (reqId !== activeRequestSeq) {
          return
        }
        const byId: Record<string, ClipSummaryDto_Serialize> = {}
        const ids: string[] = []
        for (const item of page.items) {
          byId[item.id] = item
          ids.push(item.id)
        }
        set({ ids, byId, nextCursor: page.nextCursor, loading: false, error: null })
      }
    } catch (err) {
      if (reqId !== activeRequestSeq) {
        return
      }
      set({ loading: false, error: errorToMessage(err) })
    }
  },

  loadMore: async ({ kind, pinnedOnly }) => {
    const { nextCursor, loadingMore } = get()
    if (!nextCursor || loadingMore) {
      return
    }
    set({ loadingMore: true })
    try {
      const page = await commands.clipsPage(nextCursor, 40, kind, pinnedOnly)
      set((state) => {
        const byId = { ...state.byId }
        const ids = [...state.ids]
        for (const item of page.items) {
          if (!(item.id in byId)) {
            ids.push(item.id)
          }
          byId[item.id] = item
        }
        return {
          ids,
          byId,
          nextCursor: page.nextCursor,
          loadingMore: false,
        }
      })
    } catch {
      set({ loadingMore: false })
    }
  },

  applyChanged: (summary, filter) => {
    const matchesKind = !filter.kind || summary.kind === filter.kind
    const matchesPinned = !filter.pinnedOnly || summary.pinned
    const trimmed = filter.query.trim().toLowerCase()
    const matchesQuery =
      trimmed.length === 0 ||
      summary.previewText.toLowerCase().includes(trimmed) ||
      (summary.sourceApp?.toLowerCase().includes(trimmed) ?? false)

    if (!matchesKind || !matchesPinned || !matchesQuery) {
      return
    }

    set((state) => {
      const filtered = state.ids.filter((id) => id !== summary.id)
      return {
        ids: [summary.id, ...filtered],
        byId: { ...state.byId, [summary.id]: summary },
      }
    })
  },

  applyUpdated: (id, pinned, pinnedOnly) => {
    set((state) => {
      const existing = state.byId[id]
      if (!existing) {
        return state
      }
      const nextById = { ...state.byId, [id]: { ...existing, pinned } }
      const nextIds = pinnedOnly && !pinned ? state.ids.filter((x) => x !== id) : state.ids
      return { ids: nextIds, byId: nextById }
    })
  },

  applyRemoved: (id) => {
    set((state) => {
      if (!(id in state.byId)) {
        return state
      }
      const rest = Object.fromEntries(Object.entries(state.byId).filter(([k]) => k !== id))
      return {
        ids: state.ids.filter((x) => x !== id),
        byId: rest,
      }
    })
  },

  clearAll: () => {
    set({ ids: [], byId: {}, nextCursor: null })
  },
}))
