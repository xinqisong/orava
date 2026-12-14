import { useEffect, useMemo, useRef, useSyncExternalStore } from 'react'

import { commands } from '@/lib/ipc'
import { useClipsStore } from '@/stores/clips'
import { useSettingsStore } from '@/stores/settings'

const WIDTH_DEBOUNCE_MS = 32
const reducedMotionPreference = window.matchMedia('(prefers-reduced-motion: reduce)')

function subscribeToReducedMotion(update: () => void) {
  reducedMotionPreference.addEventListener('change', update)
  return () => {
    reducedMotionPreference.removeEventListener('change', update)
  }
}

type WidthIntent = { width: number; animate: boolean }

function createWidthRequestQueue() {
  let current: WidthIntent | undefined
  let pending = false

  async function send() {
    const intent = current
    if (pending || !intent) return
    pending = true
    current = undefined
    try {
      // 后端接收目标，而非浏览器逐帧提供尺寸。
      await commands.panelFit(intent.width, intent.animate)
    } catch {
      console.warn('Unable to fit the clipboard panel')
    } finally {
      pending = false
      void send()
    }
  }

  return (intent: WidthIntent) => {
    current = intent
    void send()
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
    frame: 2 * (value('--panel-gutter') + value('--panel-pad') + value('--panel-stroke')),
    minimumSlots: value('--panel-min-slots'),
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
  // 原生调宽每帧都会有 resize；只有跨过语义断点才需要重渲染工具栏。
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
  const clipsReady = useClipsStore((s) => !s.loading)
  const frameRef = useRef<HTMLDivElement>(null)
  const sent = useRef<{ width: number; list: boolean; instant: boolean } | null>(null)
  const requestWidth = useMemo(() => createWidthRequestQueue(), [])

  // 密度只看设置和显示器，不根据本次调宽的结果再改卡宽，避免跨断点来回跳。
  const compact = density === 'compact' || (density === 'auto' && smallScreen)
  const card = compact ? layout.compact : layout.regular
  // 最少保留三张卡的空间，不向虚拟列表插入占位数据。实际宽度由原生端按工作区封顶。
  const slots = Math.max(layout.minimumSlots, count)
  const content = slots * card.width + (slots - 1) * card.gap
  const preferred = list ? layout.listWidth : Math.min(65_535, layout.frame + content)

  useEffect(() => {
    const previous = sent.current
    const instant = list || reducedMotion
    const switchedMode = previous?.list !== list
    if (!settingsReady || !clipsReady || !('__TAURI_INTERNALS__' in window)) return
    if (previous?.width === preferred && !switchedMode && previous.instant === instant) return

    const fit = (animate: boolean) => {
      sent.current = { width: preferred, list, instant }
      requestWidth({ width: preferred, animate })
    }
    if (!previous || instant || switchedMode || document.hidden) {
      fit(false)
      return
    }

    // 合并短时间内连续查询的结果；每次发送一个目标，过渡可以从实际宽度接续。
    const timer = window.setTimeout(() => {
      fit(!document.hidden)
    }, WIDTH_DEBOUNCE_MS)
    const onVisibilityChange = () => {
      if (!document.hidden) return
      window.clearTimeout(timer)
      fit(false)
    }
    document.addEventListener('visibilitychange', onVisibilityChange)
    return () => {
      window.clearTimeout(timer)
      document.removeEventListener('visibilitychange', onVisibilityChange)
    }
  }, [preferred, settingsReady, clipsReady, reducedMotion, list, requestWidth])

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
