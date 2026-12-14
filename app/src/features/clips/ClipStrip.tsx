import { AlertCircleIcon, PauseIcon, PlayIcon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { useVirtualizer } from '@tanstack/react-virtual'
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import emptyHistoryUrl from '@/assets/empty-history.svg'
import noResultsUrl from '@/assets/no-results.svg'
import { GlassButton, GlassCard } from '@/components/glass'
import { ClipCard } from '@/features/clips/ClipCard'
import { ClipTimeline } from '@/features/clips/ClipTimeline'
import { buildTimeline } from '@/features/clips/timelineScale'
import { formatShortcutDisplay } from '@/lib/time'
import { useClipsStore } from '@/stores/clips'
import { filterToQueryParams, useQueryStore } from '@/stores/query'
import { useSelectionStore } from '@/stores/selection'
import { useSettingsStore } from '@/stores/settings'

interface ClipStripProps {
  list: boolean
  rowGap: number
  card: { width: number; gap: number; row: number }
  onPaste: (id: string, plainTextOnly: boolean) => void
  onCopy: (id: string) => void
  onTogglePin: (id: string) => void
  onDelete: (id: string) => void
  onMask: (id: string) => void
  onReveal: (id: string) => void
  onUnmark: (id: string) => void
  onResumeRecording: () => void
  onRetry: () => void
}

export function ClipStrip({
  list,
  rowGap,
  card,
  onPaste,
  onCopy,
  onTogglePin,
  onDelete,
  onMask,
  onReveal,
  onUnmark,
  onResumeRecording,
  onRetry,
}: ClipStripProps) {
  const { t } = useTranslation()
  const scrollRef = useRef<HTMLDivElement | null>(null)
  const manualPaging = useRef(false)
  const scrubbedIndex = useRef<number | null>(null)
  const [earlierError, setEarlierError] = useState<string | null>(null)

  const ids = useClipsStore((s) => s.ids)
  const byId = useClipsStore((s) => s.byId)
  const loading = useClipsStore((s) => s.loading)
  const error = useClipsStore((s) => s.error)
  const nextCursor = useClipsStore((s) => s.nextCursor)
  const loadingMore = useClipsStore((s) => s.loadingMore)
  const loadMore = useClipsStore((s) => s.loadMore)

  const searchText = useQueryStore((s) => s.searchText)
  const filter = useQueryStore((s) => s.filter)
  const clearFilters = useQueryStore((s) => s.clearFilters)

  const activeIndex = useSelectionStore((s) => s.activeIndex)
  const setActiveIndex = useSelectionStore((s) => s.setActiveIndex)

  const paused = useSettingsStore((s) => s.settings.paused)
  const shortcut = useSettingsStore((s) => s.settings.shortcut)
  const showSensitivePreviews = useSettingsStore((s) => s.settings.showSensitivePreviews === true)

  const queryKey = filter + ':' + searchText
  const timeline = useMemo(
    () =>
      buildTimeline(
        ids.map((id) => byId[id]?.sortAtMs ?? byId[id]?.createdAtMs ?? null),
        new Date(),
      ),
    [byId, ids],
  )
  const loadEarlier = () => {
    const before = useClipsStore.getState()
    if (!before.nextCursor || before.loadingMore || searchText.trim()) return
    setEarlierError(null)
    const { kind, pinnedOnly } = filterToQueryParams(filter)
    void loadMore({ kind, pinnedOnly }).then(() => {
      if (before.nextCursor === useClipsStore.getState().nextCursor) setEarlierError(queryKey)
    })
  }

  // 暂停态在最左端插入一张提示卡片，仍允许正常浏览与粘贴已有历史
  const leadingOffset = paused ? 1 : 0
  const totalCount = ids.length + leadingOffset

  // eslint-disable-next-line react-hooks/incompatible-library
  const virtualizer = useVirtualizer({
    horizontal: !list,
    count: totalCount,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => (list ? card.row : card.width),
    gap: list ? rowGap : card.gap,
    overscan: 4,
  })

  useLayoutEffect(() => {
    virtualizer.measure()
  }, [list, rowGap, card, virtualizer])

  // 查询变更时恢复普通分页；追加一页不拉回原选中项。
  useLayoutEffect(() => {
    manualPaging.current = false
    scrubbedIndex.current = null
    scrollRef.current?.scrollTo({ left: 0, top: 0 })
  }, [queryKey])

  const selectedId = ids[activeIndex]
  const step = list ? card.row + rowGap : card.width + card.gap
  useEffect(() => {
    if (!selectedId) return
    if (scrubbedIndex.current === activeIndex) return
    scrubbedIndex.current = null
    virtualizer.scrollToIndex(activeIndex + leadingOffset, { align: 'auto' })
  }, [activeIndex, leadingOffset, queryKey, selectedId, step, virtualizer])

  // 水平或垂直滚动接近末尾时，走同一分页查询。
  const virtualItems = virtualizer.getVirtualItems()
  useEffect(() => {
    const last = virtualItems.at(-1)
    if (manualPaging.current || !last || !nextCursor || searchText.trim().length > 0) {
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
    if (!list && Math.abs(event.deltaY) > Math.abs(event.deltaX)) {
      el.scrollLeft += event.deltaY
    }
  }

  if (loading && ids.length === 0) {
    return (
      <div className="clip-loading flex h-[calc(var(--card-h)+var(--space-4))] items-center gap-[var(--card-gap)] overflow-hidden py-[var(--space-2)]">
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
      <div className="clip-state flex h-[calc(var(--card-h)+var(--space-4))] flex-col items-center justify-center gap-[var(--space-2)] text-center">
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
      <div className="clip-state flex h-[calc(var(--card-h)+var(--space-4))] flex-col items-center justify-center gap-[var(--space-2)] text-center">
        <img
          src={hasFilter ? noResultsUrl : emptyHistoryUrl}
          alt=""
          className="size-12"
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

  const history = (
    <div
      id="clip-history"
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
      aria-orientation={list ? 'vertical' : 'horizontal'}
      onPointerDown={() => {
        manualPaging.current = false
      }}
      onWheel={(event) => {
        if (!event.ctrlKey) manualPaging.current = false
        handleWheel(event)
      }}
      className={
        list
          ? 'clip-list orava-no-scrollbar relative w-full overflow-x-hidden overflow-y-auto'
          : 'orava-no-scrollbar relative h-[calc(var(--card-h)+var(--space-4))] w-full overflow-x-auto overflow-y-hidden py-[var(--space-2)]'
      }
    >
      <div
        className={list ? 'relative w-full' : 'relative h-[var(--card-h)]'}
        style={
          list ? { height: virtualizer.getTotalSize() } : { width: virtualizer.getTotalSize() }
        }
      >
        {virtualItems.map((virtualItem) => {
          const transform = `translate${list ? 'Y' : 'X'}(${String(virtualItem.start)}px)`
          if (paused && virtualItem.index === 0) {
            return (
              <div
                key="paused-notice"
                className="clip-position absolute top-0 left-0"
                style={{ transform }}
              >
                <GlassCard surface="clip" className="clip-paused">
                  <div className="flex items-center gap-2 text-warning">
                    <HugeiconsIcon icon={PauseIcon} size={18} strokeWidth={1.9} />
                    <span className="text-[length:var(--text-md)] font-semibold text-text-primary">
                      {t('state.pausedCardTitle')}
                    </span>
                  </div>
                  {!list ? (
                    <p className="text-[length:var(--text-sm)] leading-[var(--leading-base)] text-text-secondary">
                      {t('state.pausedCardDesc')}
                    </p>
                  ) : null}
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
            <div key={clipId} className="clip-position absolute top-0 left-0" style={{ transform }}>
              <ClipCard
                showSensitivePreviews={showSensitivePreviews}
                list={list}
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
                onMask={() => {
                  onMask(clipId)
                }}
                onReveal={() => {
                  setActiveIndex(clipIndex)
                  onReveal(clipId)
                }}
                onUnmark={() => {
                  onUnmark(clipId)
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

  return (
    <ClipTimeline
      list={list}
      model={timeline}
      scrollRef={scrollRef}
      more={nextCursor !== null && !searchText.trim()}
      loading={loadingMore}
      loadError={earlierError === queryKey}
      onBrowse={() => {
        manualPaging.current = true
      }}
      onCommit={(index) => {
        scrubbedIndex.current = index
        setActiveIndex(index)
      }}
      onEarlier={loadEarlier}
    >
      {history}
    </ClipTimeline>
  )
}
