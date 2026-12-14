import { animate } from 'motion/react'
import { useEffect, useLayoutEffect, useMemo, useRef, useSyncExternalStore } from 'react'

import { commands } from '@/lib/ipc'
import { useClipsStore } from '@/stores/clips'
import { useSettingsStore } from '@/stores/settings'

function subscribeToSize(update: () => void) {
  window.addEventListener('resize', update)
  return () => {
    window.removeEventListener('resize', update)
  }
}

function readLayout() {
  const styles = getComputedStyle(document.documentElement)
  const value = (name: string) => Number.parseFloat(styles.getPropertyValue(name))
  // CSS 压缩会将 180ms 写成 .18s，浏览器时间 API 使用毫秒。
  const durationMs = (name: string) => {
    const raw = styles.getPropertyValue(name).trim()
    return Number.parseFloat(raw) * (raw.endsWith('ms') ? 1 : 1000)
  }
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
    debounce: durationMs('--duration-instant'),
    duration: durationMs('--duration-fast'),
    shrinkDuration: durationMs('--duration-base'),
    easing: styles.getPropertyValue('--ease-standard'),
  }
}

export function usePanelLayout(count: number, reducedMotion: boolean | null) {
  const layout = useMemo(() => readLayout(), [])
  const viewport = useSyncExternalStore(subscribeToSize, () => window.innerWidth)
  const smallScreen = useSyncExternalStore(
    subscribeToSize,
    () => window.screen.availHeight < 800 || window.screen.availWidth <= layout.collapseAt,
  )
  const density = useSettingsStore((s) => s.settings.density)
  const list = useSettingsStore((s) => s.settings.panelLayout === 'centered_list')
  const lastMode = useRef(list)
  const settingsReady = useSettingsStore((s) => s.loaded)
  const clipsReady = useClipsStore((s) => !s.loading)
  const frameRef = useRef<HTMLDivElement>(null)
  const previous = useRef(viewport)
  const sent = useRef<number | null>(null)

  // 密度只看设置和显示器，不根据本次调宽的结果再改卡宽，避免跨断点来回跳。
  const compact = density === 'compact' || (density === 'auto' && smallScreen)
  const card = compact ? layout.compact : layout.regular
  // 最少保留三张卡的空间，不向虚拟列表插入占位数据。实际宽度由原生端按工作区封顶。
  const slots = Math.max(layout.minimumSlots, count)
  const content = slots * card.width + (slots - 1) * card.gap
  const preferred = list ? layout.listWidth : Math.min(65_535, layout.frame + content)

  useEffect(() => {
    // 换布局时，即便卡片数相同也重新定位一次；列表固定尺寸，不响应条数变化。
    if (lastMode.current !== list) {
      sent.current = null
      lastMode.current = list
    }
    if (
      !settingsReady ||
      !clipsReady ||
      sent.current === preferred ||
      !('__TAURI_INTERNALS__' in window)
    ) {
      return
    }
    let pending = false
    const fit = (width: number) => {
      // 慢帧只跳过中间值；最后一帧始终落在最新目标。
      if (width === sent.current || (pending && width !== preferred)) return
      pending = true
      sent.current = width
      void commands
        .panelFit(width)
        .catch(() => {
          if (sent.current === width) sent.current = null
          console.warn('Unable to fit the clipboard panel')
        })
        .finally(() => {
          pending = false
        })
    }
    if (sent.current === null || document.hidden) {
      fit(preferred)
      return
    }

    // 仅合并连续的调宽请求。收窄从当前可见宽度起步，原生端逐帧居中，文字和命中区不缩放。
    let animation: ReturnType<typeof animate> | undefined
    const timer = window.setTimeout(() => {
      const from = window.innerWidth
      if (preferred >= from || reducedMotion || document.hidden) {
        fit(preferred)
        return
      }
      animation = animate(from, preferred, {
        duration: layout.shrinkDuration / 1000,
        ease: 'easeInOut',
        onUpdate: (width) => {
          fit(Math.round(width))
        },
      })
    }, layout.debounce)

    const stop = () => {
      window.clearTimeout(timer)
      animation?.stop()
    }
    const onVisibilityChange = () => {
      if (document.hidden) {
        stop()
        fit(preferred)
      }
    }
    document.addEventListener('visibilitychange', onVisibilityChange)
    return () => {
      stop()
      document.removeEventListener('visibilitychange', onVisibilityChange)
    }
  }, [preferred, settingsReady, clipsReady, reducedMotion, layout, list])

  useLayoutEffect(() => {
    const from = previous.current
    previous.current = viewport
    if (list || reducedMotion || viewport <= from || document.hidden) return
    const animation = frameRef.current?.animate(
      [
        { transform: `scaleX(${String(Math.max(from / viewport, 0.92))})` },
        { transform: 'scaleX(1)' },
      ],
      { duration: layout.duration, easing: layout.easing },
    )
    return () => {
      animation?.cancel()
    }
  }, [viewport, reducedMotion, layout, list])

  return {
    card,
    list,
    rowGap: layout.rowGap,
    settingsReady,
    compact,
    collapsed: compact || viewport <= layout.collapseAt,
    slim: viewport <= layout.slimAt,
    frameRef,
  }
}
