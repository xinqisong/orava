import { create } from 'zustand'

interface SelectionState {
  activeIndex: number
  toast: string | null
  setActiveIndex: (index: number) => void
  clampIndex: (length: number) => void
  moveBy: (delta: number, length: number) => void
  showToast: (message: string) => void
}

let toastTimer: ReturnType<typeof setTimeout> | null = null

export const useSelectionStore = create<SelectionState>((set) => ({
  activeIndex: 0,
  toast: null,

  setActiveIndex: (index) => {
    set({ activeIndex: Math.max(0, index) })
  },

  clampIndex: (length) => {
    set((state) => ({
      activeIndex: length === 0 ? 0 : Math.min(state.activeIndex, length - 1),
    }))
  },

  moveBy: (delta, length) => {
    if (length === 0) {
      set({ activeIndex: 0 })
      return
    }
    set((state) => ({
      activeIndex: Math.max(0, Math.min(length - 1, state.activeIndex + delta)),
    }))
  },

  showToast: (message) => {
    if (toastTimer) {
      clearTimeout(toastTimer)
    }
    set({ toast: message })
    toastTimer = setTimeout(() => {
      set({ toast: null })
    }, 1_600)
  },
}))
