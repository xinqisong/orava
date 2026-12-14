import { useLayoutEffect, useRef } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassSelect, GlassTabs } from '@/components/glass'
import { isImeComposing } from '@/lib/time'
import { FILTER_ORDER, useQueryStore } from '@/stores/query'

const checkedRadio = '[role="radio"][aria-checked="true"]'

function updateEdges(rail: HTMLElement) {
  rail.toggleAttribute('data-overflow-start', rail.scrollLeft > 0)
  rail.toggleAttribute(
    'data-overflow-end',
    Math.round(rail.scrollLeft) + rail.clientWidth < rail.scrollWidth,
  )
}

// 只滚动筛选轨，不用 scrollIntoView 牵动外壳或下方的卡片条。
function reveal(rail: HTMLElement, animate: boolean) {
  const selected = rail.querySelector<HTMLElement>(checkedRadio)
  if (!selected) return
  const inset = Number.parseFloat(getComputedStyle(rail).scrollPaddingInlineStart)
  const start = selected.offsetLeft - inset
  const end = selected.offsetLeft + selected.offsetWidth + inset
  const left = Math.min(start, Math.max(rail.scrollLeft, end - rail.clientWidth))
  const smooth = animate && !window.matchMedia('(prefers-reduced-motion: reduce)').matches
  rail.scrollTo({ left, behavior: smooth ? 'smooth' : 'auto' })
}

// 两种布局共享同一个筛选值、顺序与快捷键，不在换布局或重新呼出时重置。
function useKindChoice() {
  const { t } = useTranslation()
  const value = useQueryStore((s) => s.filter)
  const setFilter = useQueryStore((s) => s.setFilter)
  return {
    label: t('search.filter'),
    value,
    items: FILTER_ORDER.map((item) => ({ value: item, label: t(`kind.${item}`) })),
    onChange: (next: string) => {
      const key = FILTER_ORDER.find((name) => name === next)
      if (key) setFilter(key)
    },
  }
}

export function KindSelect({ onPick }: { onPick: () => void }) {
  const choice = useKindChoice()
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

export function KindFilter() {
  const { i18n } = useTranslation()
  const choice = useKindChoice()
  const railRef = useRef<HTMLDivElement>(null)
  const trackRef = useRef<HTMLDivElement>(null)

  useLayoutEffect(() => {
    const rail = railRef.current
    const track = trackRef.current
    if (!rail || !track) return

    const observer = new ResizeObserver(() => {
      reveal(rail, false)
      updateEdges(rail)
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
    reveal(rail, true)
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
        updateEdges(event.currentTarget)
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
}
