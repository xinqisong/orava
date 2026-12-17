import { memo, useCallback, useLayoutEffect, useMemo, useRef } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassSelect, GlassTabs } from '@/components/glass'
import { LightKindSelect } from '@/features/search/LightKindSelect'
import { useLightweight } from '@/components/glass/runtime'
import { isImeComposing } from '@/lib/time'
import { FILTER_ORDER, useQueryStore } from '@/stores/query'

const checkedRadio = '[role="radio"][aria-checked="true"]'

function syncRail(rail: HTMLElement, reveal: boolean) {
  const width = rail.clientWidth
  const max = rail.scrollWidth - width
  let left = rail.scrollLeft
  if (reveal && width > 0 && max > 0) {
    const selected = rail.querySelector<HTMLElement>(checkedRadio)
    if (selected) {
      const inset = Number.parseFloat(getComputedStyle(rail).scrollPaddingInlineStart) || 0
      const gutter = Math.min(inset, Math.max(0, (width - selected.offsetWidth) / 2))
      const start = selected.offsetLeft - gutter
      const end = selected.offsetLeft + selected.offsetWidth + gutter
      const next = Math.min(max, Math.max(0, Math.min(start, Math.max(left, end - width))))
      if (Math.abs(left - next) >= 1) {
        // 只补当前裁掉的部分，镜片仍由原版 Tabs 滑行。不再额外启动一段原生平滑滚动。
        rail.scrollLeft = next
        left = rail.scrollLeft
      }
    }
  }
  rail.toggleAttribute('data-overflow-start', left >= 1)
  rail.toggleAttribute('data-overflow-end', Math.round(left) < max)
}

// 两种布局共享同一个筛选值、顺序与快捷键，不在换布局或重新呼出时重置。
function useKindChoice() {
  const { t } = useTranslation()
  const value = useQueryStore((s) => s.filter)
  const setFilter = useQueryStore((s) => s.setFilter)
  const items = useMemo(
    () => FILTER_ORDER.map((item) => ({ value: item, label: t(`kind.${item}`) })),
    [t],
  )
  const onChange = useCallback(
    (next: string) => {
      const key = FILTER_ORDER.find((name) => name === next)
      if (key) setFilter(key)
    },
    [setFilter],
  )
  return { label: t('search.filter'), value, items, onChange }
}

export function KindSelect({ onPick }: { onPick: () => void }) {
  const choice = useKindChoice()
  if (useLightweight()) {
    return (
      <div className="panel-kind-select" data-filtered={choice.value !== 'all'}>
        <LightKindSelect {...choice} onPick={onPick} />
      </div>
    )
  }
  return (
    <div
      className="panel-kind-select"
      data-filtered={choice.value !== 'all'}
      onFocusCapture={(event) => {
        const item = event.target
        if (!item.matches('[role="option"][aria-selected="true"]')) return
        // SDK 先聚焦，再按可用高度收窄菜单；窄窗重新打开时末项也要可见。
        requestAnimationFrame(() => {
          if (item === document.activeElement) item.scrollIntoView({ block: 'nearest' })
        })
      }}
    >
      <GlassSelect
        {...choice}
        onChange={(next) => {
          choice.onChange(next)
          // 只在菜单确认后接回输入。Esc 沿用原件的焦点归还，原生 select 保留方向键。
          if (!document.activeElement?.closest('[data-glass-popup]')) return
          requestAnimationFrame(() => {
            if (document.activeElement?.closest('.panel-kind-select [aria-expanded="false"]'))
              onPick()
          })
        }}
      />
    </div>
  )
}

export const KindFilter = memo(function KindFilter() {
  const { i18n } = useTranslation()
  const choice = useKindChoice()
  const railRef = useRef<HTMLDivElement>(null)
  const trackRef = useRef<HTMLDivElement>(null)

  useLayoutEffect(() => {
    const rail = railRef.current
    const track = trackRef.current
    if (!rail || !track) return

    const observer = new ResizeObserver(() => {
      syncRail(rail, true)
    })
    observer.observe(rail)
    observer.observe(track)
    return () => {
      observer.disconnect()
    }
  }, [])

  useLayoutEffect(() => {
    const rail = railRef.current
    if (!rail) return
    // Tab 快捷键只改查询；焦点原本在组内时才跟随，不能打断搜索输入。
    if (rail.contains(document.activeElement)) {
      rail.querySelector<HTMLElement>(checkedRadio)?.focus({ preventScroll: true })
    }
    syncRail(rail, true)
  }, [choice.value])

  return (
    <div
      className="panel-filters orava-no-scrollbar"
      ref={railRef}
      lang={i18n.resolvedLanguage}
      onKeyDown={(event) => {
        if (event.defaultPrevented || isImeComposing(event.nativeEvent)) return
        if (event.key !== 'Home' && event.key !== 'End') return
        event.preventDefault()
        const edge = event.key === 'Home' ? FILTER_ORDER[0] : FILTER_ORDER.at(-1)
        if (edge) choice.onChange(edge)
      }}
      onScroll={(event) => {
        syncRail(event.currentTarget, false)
      }}
      onWheel={(event) => {
        if (event.ctrlKey || event.shiftKey || Math.abs(event.deltaX) >= Math.abs(event.deltaY))
          return
        const rail = event.currentTarget
        const step = event.deltaMode === WheelEvent.DOM_DELTA_PIXEL ? 1 : rail.clientHeight
        rail.scrollLeft += event.deltaY * step
      }}
    >
      <div className="panel-track" ref={trackRef}>
        <GlassTabs className="panel-tabs" {...choice} />
      </div>
    </div>
  )
})
