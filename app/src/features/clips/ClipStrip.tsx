import { AlertCircleIcon, PauseIcon, PlayIcon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { useVirtualizer } from '@tanstack/react-virtual'
import { useEffect, useLayoutEffect, useRef } from 'react'
import { useTranslation } from 'react-i18next'

import logoDarkUrl from '@/assets/logo-dark.svg'
import logoLightUrl from '@/assets/logo.svg'
import { GlassButton, GlassCard } from '@/components/glass'
import { ClipCard } from '@/features/clips/ClipCard'
import { formatShortcutDisplay } from '@/lib/time'
import { useClipsStore } from '@/stores/clips'
import { filterToQueryParams, useQueryStore } from '@/stores/query'
import { useSelectionStore } from '@/stores/selection'
import { useSettingsStore } from '@/stores/settings'

interface ClipStripProps {
  card: { width: number; gap: number }
  onPaste: (id: string, plainTextOnly: boolean) => void
  onCopy: (id: string) => void
  onTogglePin: (id: string) => void
  onDelete: (id: string) => void
  onResumeRecording: () => void
  onRetry: () => void
}

export function ClipStrip({
  card,
  onPaste,
  onCopy,
  onTogglePin,
  onDelete,
  onResumeRecording,
  onRetry,
}: ClipStripProps) {
  const { t } = useTranslation()
  const scrollRef = useRef<HTMLDivElement | null>(null)

  const ids = useClipsStore((s) => s.ids)
  const byId = useClipsStore((s) => s.byId)
  const loading = useClipsStore((s) => s.loading)
  const error = useClipsStore((s) => s.error)
  const nextCursor = useClipsStore((s) => s.nextCursor)
  const loadMore = useClipsStore((s) => s.loadMore)

  const searchText = useQueryStore((s) => s.searchText)
  const filter = useQueryStore((s) => s.filter)
  const clearFilters = useQueryStore((s) => s.clearFilters)

  const activeIndex = useSelectionStore((s) => s.activeIndex)
  const setActiveIndex = useSelectionStore((s) => s.setActiveIndex)

  const paused = useSettingsStore((s) => s.settings.paused)
  const shortcut = useSettingsStore((s) => s.settings.shortcut)

  // 暂停态在最左端插入一张提示卡片，仍允许正常浏览与粘贴已有历史
  const leadingOffset = paused ? 1 : 0
  const totalCount = ids.length + leadingOffset

  // eslint-disable-next-line react-hooks/incompatible-library
  const virtualizer = useVirtualizer({
    horizontal: true,
    count: totalCount,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => card.width,
    gap: card.gap,
    overscan: 4,
  })

  useLayoutEffect(() => {
    virtualizer.measure()
  }, [card, virtualizer])

  // 选中索引变化时自动滚入可视区
  useEffect(() => {
    if (ids.length === 0) {
      return
    }
    const targetIdx = Math.min(activeIndex, ids.length - 1) + leadingOffset
    virtualizer.scrollToIndex(targetIdx, { align: 'auto' })
  }, [activeIndex, ids.length, leadingOffset, card, virtualizer])

  // 滚到右端时自动翻页加载更多
  const virtualItems = virtualizer.getVirtualItems()
  useEffect(() => {
    const last = virtualItems.at(-1)
    if (!last || !nextCursor || searchText.trim().length > 0) {
      return
    }
    if (last.index >= totalCount - 5) {
      const { kind, pinnedOnly } = filterToQueryParams(filter)
      void loadMore({ kind, pinnedOnly })
    }
  }, [filter, loadMore, nextCursor, searchText, totalCount, virtualItems])

  // 鼠标滚轮纵向滚动自动转为横向滚动（见 docs/ui-design.md §6.2）
  const handleWheel = (event: React.WheelEvent<HTMLDivElement>) => {
    const el = scrollRef.current
    if (!el || event.ctrlKey || event.shiftKey) {
      return
    }
    if (Math.abs(event.deltaY) > Math.abs(event.deltaX)) {
      el.scrollLeft += event.deltaY
    }
  }

  if (loading && ids.length === 0) {
    return (
      <div className="flex h-[calc(var(--card-h)+var(--space-4))] items-center gap-[var(--card-gap)] overflow-hidden py-[var(--space-2)]">
        {Array.from({ length: 5 }).map((_, idx) => (
          <div
            key={idx}
            className="flex h-[var(--card-h)] w-[var(--card-w)] shrink-0 flex-col justify-between rounded-[var(--radius-card)] border border-border-subtle bg-surface-card p-[var(--space-3)]"
          >
            <div className="h-4 w-24 animate-pulse rounded bg-surface-control" />
            <div className="flex flex-col gap-2">
              <div className="h-3.5 w-full animate-pulse rounded bg-surface-control" />
              <div className="h-3.5 w-4/5 animate-pulse rounded bg-surface-control" />
              <div className="h-3.5 w-3/5 animate-pulse rounded bg-surface-control" />
            </div>
            <div className="h-3 w-20 animate-pulse rounded bg-surface-control" />
          </div>
        ))}
      </div>
    )
  }

  if (error) {
    return (
      <div className="flex h-[calc(var(--card-h)+var(--space-4))] flex-col items-center justify-center gap-[var(--space-2)] text-center">
        <HugeiconsIcon icon={AlertCircleIcon} size={28} strokeWidth={1.9} className="text-danger" />
        <p className="text-[length:var(--text-md)] font-medium text-[color:var(--lg-ink)]">
          {t('state.errorTitle')}
        </p>
        <p data-glass-skip="" className="text-[length:var(--text-sm)] text-[color:var(--lg-muted)]">
          {error}
        </p>
        <GlassButton variant="secondary" size="sm" onClick={onRetry}>
          {t('app.retry')}
        </GlassButton>
      </div>
    )
  }

  if (ids.length === 0 && !paused) {
    const hasFilter = searchText.trim().length > 0 || filter !== 'all'
    return (
      <div className="flex h-[calc(var(--card-h)+var(--space-4))] flex-col items-center justify-center gap-[var(--space-2)] text-center">
        <img
          src={logoLightUrl}
          alt={t('app.name')}
          className="orava-logo-light size-12 opacity-90"
          draggable={false}
        />
        <img
          src={logoDarkUrl}
          alt={t('app.name')}
          className="orava-logo-dark size-12 opacity-90"
          draggable={false}
        />
        <p
          data-glass-skip=""
          className="text-[length:var(--text-md)] font-medium text-[color:var(--lg-ink)]"
        >
          {hasFilter
            ? t('state.noResults', { query: searchText.trim() || t(`kind.${filter}`) })
            : t('state.emptyTitle')}
        </p>
        {hasFilter ? (
          <GlassButton variant="secondary" size="sm" onClick={clearFilters}>
            {t('search.clearFilters')}
          </GlassButton>
        ) : (
          <p className="text-[length:var(--text-sm)] text-[color:var(--lg-muted)]">
            {t('state.emptyHint', { shortcut: formatShortcutDisplay(shortcut) })}
          </p>
        )}
      </div>
    )
  }

  return (
    <div
      ref={scrollRef}
      role="listbox"
      data-glass-skip=""
      tabIndex={0}
      aria-activedescendant={
        virtualItems.some((item) => item.index === activeIndex + leadingOffset)
          ? `clip-option-${String(activeIndex)}`
          : undefined
      }
      aria-label={t('search.placeholder')}
      aria-orientation="horizontal"
      onWheel={handleWheel}
      className="orava-no-scrollbar relative h-[calc(var(--card-h)+var(--space-4))] w-full overflow-x-auto overflow-y-hidden py-[var(--space-2)]"
    >
      <div
        className="relative h-[var(--card-h)]"
        style={{ width: `${String(virtualizer.getTotalSize())}px` }}
      >
        {virtualItems.map((virtualItem) => {
          if (paused && virtualItem.index === 0) {
            return (
              <div
                key="paused-notice"
                className="clip-position absolute top-0 left-0"
                style={{ transform: `translateX(${String(virtualItem.start)}px)` }}
              >
                <GlassCard surface="clip" className="clip-paused">
                  <div className="flex items-center gap-2 text-warning">
                    <HugeiconsIcon icon={PauseIcon} size={18} strokeWidth={1.9} />
                    <span className="text-[length:var(--text-md)] font-semibold text-text-primary">
                      {t('state.pausedCardTitle')}
                    </span>
                  </div>
                  <p className="text-[length:var(--text-sm)] leading-[var(--leading-base)] text-text-secondary">
                    {t('state.pausedCardDesc')}
                  </p>
                  <GlassButton variant="default" size="sm" onClick={onResumeRecording}>
                    <HugeiconsIcon icon={PlayIcon} size={14} strokeWidth={1.9} />
                    {t('state.resume')}
                  </GlassButton>
                </GlassCard>
              </div>
            )
          }

          const clipIndex = virtualItem.index - leadingOffset
          const clipId = ids[clipIndex]
          if (!clipId) {
            return null
          }
          const clip = byId[clipId]
          if (!clip) {
            return null
          }

          return (
            <div
              key={clipId}
              className="clip-position absolute top-0 left-0"
              style={{ transform: `translateX(${String(virtualItem.start)}px)` }}
            >
              <ClipCard
                clip={clip}
                index={clipIndex}
                selected={clipIndex === activeIndex}
                onSelect={() => {
                  setActiveIndex(clipIndex)
                }}
                onPaste={(plain) => {
                  onPaste(clipId, plain)
                }}
                onCopy={() => {
                  onCopy(clipId)
                }}
                onTogglePin={() => {
                  onTogglePin(clipId)
                }}
                onDelete={() => {
                  onDelete(clipId)
                }}
              />
            </div>
          )
        })}
      </div>
    </div>
  )
}
