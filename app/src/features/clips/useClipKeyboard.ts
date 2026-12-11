import { type RefObject, useEffect } from 'react'

import { isImeComposing, isMacPlatform } from '@/lib/time'
import { useClipsStore } from '@/stores/clips'
import { useQueryStore } from '@/stores/query'
import { useSelectionStore } from '@/stores/selection'

interface UseClipKeyboardOptions {
  searchInputRef: RefObject<HTMLInputElement | null>
  onPaste: (id: string, plainTextOnly: boolean) => void
  onCopy: (id: string) => void
  onTogglePin: (id: string) => void
  onDelete: (id: string) => void
  onHidePanel: () => void
}

/** 面板内完整键盘导航（严格遵循 docs/ui-design.md §7.2 与输入法组合输入安全规则）。 */
export function useClipKeyboard({
  searchInputRef,
  onPaste,
  onCopy,
  onTogglePin,
  onDelete,
  onHidePanel,
}: UseClipKeyboardOptions) {
  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (isImeComposing(event)) {
        return
      }

      const mod = isMacPlatform() ? event.metaKey : event.ctrlKey
      const inSearch = document.activeElement === searchInputRef.current
      const ids = useClipsStore.getState().ids
      const activeIndex = useSelectionStore.getState().activeIndex
      const activeId = ids[activeIndex]

      if (mod && event.key.toLowerCase() === 'f') {
        event.preventDefault()
        searchInputRef.current?.focus()
        searchInputRef.current?.select()
        return
      }

      // Mod+1..9 快速粘贴对应序号卡片
      if (mod && event.key >= '1' && event.key <= '9') {
        const targetIdx = Number(event.key) - 1
        const targetId = ids[targetIdx]
        if (targetId) {
          event.preventDefault()
          useSelectionStore.getState().setActiveIndex(targetIdx)
          onPaste(targetId, event.shiftKey)
        }
        return
      }

      if (event.key === 'Tab') {
        event.preventDefault()
        useQueryStore.getState().cycleFilter(event.shiftKey ? -1 : 1)
        useSelectionStore.getState().setActiveIndex(0)
        return
      }

      if (event.key === 'Escape') {
        event.preventDefault()
        const { searchText, setSearchText } = useQueryStore.getState()
        if (searchText.length > 0) {
          setSearchText('')
        } else {
          onHidePanel()
        }
        return
      }

      if (event.key === 'Enter' && activeId) {
        event.preventDefault()
        onPaste(activeId, event.shiftKey)
        return
      }

      if (mod && event.key.toLowerCase() === 'c' && !inSearch && activeId) {
        event.preventDefault()
        onCopy(activeId)
        return
      }

      if (mod && event.key.toLowerCase() === 'p' && activeId) {
        event.preventDefault()
        onTogglePin(activeId)
        return
      }

      if ((event.key === 'Delete' || (mod && event.key === 'Backspace')) && !inSearch && activeId) {
        event.preventDefault()
        onDelete(activeId)
        return
      }

      if (!inSearch) {
        if (event.key === 'ArrowLeft') {
          event.preventDefault()
          useSelectionStore.getState().moveBy(-1, ids.length)
          return
        }
        if (event.key === 'ArrowRight') {
          event.preventDefault()
          useSelectionStore.getState().moveBy(1, ids.length)
          return
        }
        if (event.key === 'Home') {
          event.preventDefault()
          useSelectionStore.getState().setActiveIndex(0)
          return
        }
        if (event.key === 'End' && ids.length > 0) {
          event.preventDefault()
          useSelectionStore.getState().setActiveIndex(ids.length - 1)
          return
        }
        // 直接打字自动聚焦搜索框（排除修饰键组合）
        if (!mod && !event.altKey && event.key.length === 1) {
          searchInputRef.current?.focus()
        }
      }
    }

    window.addEventListener('keydown', handleKeyDown)
    return () => {
      window.removeEventListener('keydown', handleKeyDown)
    }
  }, [onCopy, onDelete, onHidePanel, onPaste, onTogglePin, searchInputRef])
}
