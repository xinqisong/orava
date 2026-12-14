import { type RefObject, useEffect } from 'react'

import { isImeComposing, isMacPlatform } from '@/lib/time'
import { useClipsStore } from '@/stores/clips'
import { useQueryStore } from '@/stores/query'
import { useSelectionStore } from '@/stores/selection'

interface UseClipKeyboardOptions {
  list: boolean
  sensitiveDialogOpen: boolean
  searchInputRef: RefObject<HTMLInputElement | null>
  onPaste: (id: string, plainTextOnly: boolean) => void
  onCopy: (id: string) => void
  onTogglePin: (id: string) => void
  onDelete: (id: string) => void
  onHidePanel: () => void
}

/** 面板内完整键盘导航（严格遵循 docs/ui-design.md §7.2 与输入法组合输入安全规则）。 */
export function useClipKeyboard({
  list,
  sensitiveDialogOpen,
  searchInputRef,
  onPaste,
  onCopy,
  onTogglePin,
  onDelete,
  onHidePanel,
}: UseClipKeyboardOptions) {
  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (isImeComposing(event) || event.defaultPrevented) return

      const mod = isMacPlatform() ? event.metaKey : event.ctrlKey
      const target = event.target instanceof Element ? event.target : null
      // 原版菜单挂在顶层；导航、确认、Esc 都先交给菜单，不能穿透到下方历史。
      if (list) {
        if (
          target?.closest('[data-glass-popup]') ||
          document.querySelector('.panel-kind-select [aria-expanded="true"]')
        )
          return
        if (target?.closest('.panel-kind-select') && event.key !== 'Tab' && !mod) {
          if (event.key !== 'Escape') return
          if (
            target instanceof HTMLSelectElement &&
            CSS.supports('selector(select:open)') &&
            target.matches(':open')
          )
            return
        }
      }
      // Native modal owns Escape, Tab, Space and Enter; never pass any shortcut into history.
      if (sensitiveDialogOpen || document.querySelector('[data-orava-dialog]')) return
      // F8 moves focus to the capture button without launching or binding a global hotkey.
      if (event.key === 'F8' && !mod && !event.altKey && !event.shiftKey) {
        const screenshot = document.querySelector<HTMLButtonElement>(
          '.panel-screenshot:not(:disabled)',
        )
        if (screenshot) {
          event.preventDefault()
          screenshot.focus({ preventScroll: true })
          return
        }
      }
      // Tab still switches filters elsewhere; from the action buttons it navigates normally.
      if (event.key === 'Tab' && target?.closest('.panel-screenshot, .panel-settings')) return
      const inTimeline = target?.closest('.clip-timeline')
      if (event.key === 'F7' || (inTimeline && event.key === 'Escape')) {
        const next = inTimeline
          ? document.getElementById('clip-history')
          : document.querySelector<HTMLElement>(
              '.clip-timeline:not([hidden]) [role="slider"][aria-disabled="false"], .clip-timeline:not([hidden]) button',
            )
        if (next instanceof HTMLElement) {
          event.preventDefault()
          next.focus({ preventScroll: true })
        }
        return
      }
      if (inTimeline) return
      if (event.key === 'Tab' && target?.closest('.clip-actions, .clip-sensitive-view')) return
      if (
        (target?.closest('button, [role="button"], [role="radio"]') &&
          (event.key === 'Enter' || event.key === ' ')) ||
        (target?.closest('.panel-filters') &&
          (event.key.startsWith('Arrow') || event.key === 'Home' || event.key === 'End'))
      )
        return

      const inSearch = document.activeElement === searchInputRef.current
      const ids = useClipsStore.getState().ids
      const activeIndex = useSelectionStore.getState().activeIndex
      const activeId = ids[activeIndex]

      if (event.key === 'F6' && activeId) {
        const button = document
          .getElementById('clip-option-' + String(activeIndex))
          ?.parentElement?.querySelector<HTMLElement>('[data-sensitive-action]')
        if (button) {
          event.preventDefault()
          button.focus({ preventScroll: true })
          return
        }
      }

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
        if (event.repeat && useClipsStore.getState().byId[activeId]?.sensitive) return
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
        if (event.key === (list ? 'ArrowUp' : 'ArrowLeft')) {
          event.preventDefault()
          useSelectionStore.getState().moveBy(-1, ids.length)
          return
        }
        if (event.key === (list ? 'ArrowDown' : 'ArrowRight')) {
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
  }, [
    list,
    onCopy,
    onDelete,
    onHidePanel,
    onPaste,
    onTogglePin,
    searchInputRef,
    sensitiveDialogOpen,
  ])
}
