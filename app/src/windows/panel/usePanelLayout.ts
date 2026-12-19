import { useEffect, useMemo, useRef, useSyncExternalStore } from 'react'

import { commands } from '@/lib/ipc'
import { useSettingsStore } from '@/stores/settings'

const FULL_WIDTH_HINT = 65_535
const reducedMotionPreference = window.matchMedia('(prefers-reduced-motion: reduce)')

function subscribeToReducedMotion(update: () => void) {
  reducedMotionPreference.addEventListener('change', update)
  return () => {
    reducedMotionPreference.removeEventListener('change', update)
  }
}

function subscribeToSize(update: () => void) {
  window.addEventListener('resize', update)
  return () => {
    window.removeEventListener('resize', update)
  }
}

function readLayout() {
  const styles = getComputedStyle(document.documentElement)
  const value = (name: string) => Number.parseFloat(styles.getPropertyValue(name))
  return {
    regular: {
      width: value('--card-w-standard'),
      gap: value('--card-gap-standard'),
      row: value('--list-row-standard'),
    },
    compact: {
      width: value('--card-w-compact'),
      gap: value('--card-gap-compact'),
      row: value('--list-row-compact'),
    },
    rowGap: value('--list-row-gap'),
    listWidth: value('--list-window-width'),
    collapseAt: value('--panel-breakpoint'),
    slimAt: value('--panel-slim-breakpoint'),
  }
}

export function usePanelLayout() {
  const reducedMotion = useSyncExternalStore(
    subscribeToReducedMotion,
    () => reducedMotionPreference.matches,
  )
  const layout = useMemo(() => readLayout(), [])
  // 只有跨过语义断点才需要重渲染工具栏。
  const collapsedViewport = useSyncExternalStore(
    subscribeToSize,
    () => window.innerWidth <= layout.collapseAt,
  )
  const slim = useSyncExternalStore(subscribeToSize, () => window.innerWidth <= layout.slimAt)
  const smallScreen = useSyncExternalStore(
    subscribeToSize,
    () => window.screen.availHeight < 800 || window.screen.availWidth <= layout.collapseAt,
  )
  const density = useSettingsStore((s) => s.settings.density)
  const list = useSettingsStore((s) => s.settings.panelLayout === 'centered_list')
  const settingsReady = useSettingsStore((s) => s.loaded)
  const frameRef = useRef<HTMLDivElement>(null)
  const fittedListMode = useRef<boolean | null>(null)

  const compact = density === 'compact' || (density === 'auto' && smallScreen)
  const card = compact ? layout.compact : layout.regular

  // 底部卡片固定贴合工作区满宽，仅在首次就绪或 BottomCards ↔ CenteredList 切换时无动画定位一次。
  useEffect(() => {
    if (!settingsReady || !('__TAURI_INTERNALS__' in window)) return
    if (fittedListMode.current === list) return
    fittedListMode.current = list
    const width = list ? layout.listWidth : FULL_WIDTH_HINT
    void commands.panelFit(width, false).catch(() => {
      console.warn('Unable to fit the clipboard panel')
    })
  }, [settingsReady, list, layout.listWidth])

  return {
    card,
    list,
    rowGap: layout.rowGap,
    reducedMotion,
    settingsReady,
    compact,
    collapsed: compact || collapsedViewport,
    slim,
    frameRef,
  }
}
