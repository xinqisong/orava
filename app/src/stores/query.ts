import { create } from 'zustand'

import type { ClipKindDto } from '@/lib/ipc'

export type FilterKey = 'all' | 'pinned' | ClipKindDto

// 唯一的类别顺序：所有窗口密度、标签与 Tab / Shift+Tab 快捷键始终一致。
export const FILTER_ORDER: readonly FilterKey[] = [
  'all',
  'text',
  'link',
  'image',
  'code',
  'files',
  'rich_text',
  'color',
  'pinned',
]

interface QueryState {
  searchText: string
  filter: FilterKey
  setSearchText: (text: string) => void
  setFilter: (filter: FilterKey) => void
  cycleFilter: (direction: 1 | -1) => void
  clearFilters: () => void
}

export const useQueryStore = create<QueryState>((set) => ({
  searchText: '',
  filter: 'all',

  setSearchText: (searchText) => {
    set({ searchText })
  },

  setFilter: (filter) => {
    set({ filter })
  },

  cycleFilter: (direction) => {
    set((state) => {
      const idx = FILTER_ORDER.indexOf(state.filter)
      const nextIdx = (idx + direction + FILTER_ORDER.length) % FILTER_ORDER.length
      return { filter: FILTER_ORDER[nextIdx] ?? 'all' }
    })
  },

  clearFilters: () => {
    set({ searchText: '', filter: 'all' })
  },
}))

export function filterToQueryParams(filter: FilterKey): {
  kind: ClipKindDto | null
  pinnedOnly: boolean
} {
  if (filter === 'all') {
    return { kind: null, pinnedOnly: false }
  }
  if (filter === 'pinned') {
    return { kind: null, pinnedOnly: true }
  }
  return { kind: filter, pinnedOnly: false }
}
