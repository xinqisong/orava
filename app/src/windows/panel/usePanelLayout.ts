import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'

import { commands } from '@/lib/ipc'
import { useClipsStore } from '@/stores/clips'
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
    minimumSlots: value('--panel-min-slots'),
    panelPad: value('--panel-pad'),
    panelStroke: value('--panel-stroke'),
    gutter: value('--panel-gutter'),
    listWidth: value('--list-window-width'),
    collapseAt: value('--panel-breakpoint'),
    slimAt: value('--panel-slim-breakpoint'),
  }
}

export function usePanelLayout(count: number) {
  const reducedMotion = useSyncExternalStore(
    subscribeToReducedMotion,
    () => reducedMotionPreference.matches,
  )
  const layout = useMemo(() => readLayout(), [])
  const viewportWidth = useSyncExternalStore(subscribeToSize, () => window.innerWidth)
  const smallScreen = useSyncExternalStore(
    subscribeToSize,
    () => window.screen.availHeight < 800 || window.screen.availWidth <= layout.collapseAt,
  )
  const density = useSettingsStore((s) => s.settings.density)
  const list = useSettingsStore((s) => s.settings.panelLayout === 'centered_list')
  const settingsReady = useSettingsStore((s) => s.loaded)
  const clipsReady = useClipsStore((s) => s.initialized)
  const frameRef = useRef<HTMLDivElement>(null)
  const fittedListMode = useRef<boolean | null>(null)

  const compact = density === 'compact' || (density === 'auto' && smallScreen)
  const card = compact ? layout.compact : layout.regular
  const slots = Math.max(layout.minimumSlots, count)
  const content = slots * card.width + (slots - 1) * card.gap
  const innerFrame = 2 * (layout.panelPad + layout.panelStroke)
  const panelWidth = list ? null : Math.round(innerFrame + content)
  const effectiveWidth =
    panelWidth === null
      ? viewportWidth
      : Math.min(Math.max(0, viewportWidth - 2 * layout.gutter), panelWidth)
  const collapsed = compact || effectiveWidth <= layout.collapseAt
  const slim = effectiveWidth <= layout.slimAt

  const readyForCards = settingsReady && clipsReady && !list
  const [animateReady, setAnimateReady] = useState(false)

  // 首帧数据挂载完成后再开启宽度过渡，避免刚呼出面板时从窄突然撑宽。
  useEffect(() => {
    if (!readyForCards) return
    const id = window.requestAnimationFrame(() => {
      setAnimateReady(true)
    })
    return () => {
      window.cancelAnimationFrame(id)
      setAnimateReady(false)
    }
  }, [readyForCards])

  // 外层原生窗固定贴合工作区满宽，仅在首次就绪或 BottomCards ↔ CenteredList 切换时无动画定位一次。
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
    panelWidth,
    animateWidth: animateReady && readyForCards && !reducedMotion,
    reducedMotion,
    settingsReady,
    compact,
    collapsed,
    slim,
    frameRef,
  }
}
