import { animate, useReducedMotion } from 'motion/react'
import {
  type CSSProperties,
  type KeyboardEvent,
  type PointerEvent,
  type ReactElement,
  type RefObject,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react'
import { useTranslation } from 'react-i18next'

import {
  type TimelineBucket,
  type TimelineModel,
  calendarDay,
  positionForTimelineIndex,
  settledTimelinePosition,
  timelineBucket,
  timelineIndexAt,
  timelineSpan,
  timelineStep,
} from './timelineScale'

import '@/styles/timeline.css'

type ClipTimelineProps = {
  list: boolean
  model: TimelineModel
  scrollRef: RefObject<HTMLDivElement | null>
  children: ReactElement
  more: boolean
  loading: boolean
  loadError: boolean
  onBrowse: () => void
  onCommit: (index: number) => void
  onEarlier: () => void
}

const SNAP_RADIUS = 12
const HORIZONTAL_LABEL_BUDGET = 54
const VERTICAL_LABEL_BUDGET = 25
const VISUAL_TICK_BUDGET = 8

function formatters(locale: string, now: Date) {
  const day = new Intl.DateTimeFormat(locale, { month: 'numeric', day: 'numeric' })
  const month = new Intl.DateTimeFormat(locale, { month: 'short' })
  const yearMonth = new Intl.DateTimeFormat(locale, { year: 'numeric', month: 'short' })
  const full = new Intl.DateTimeFormat(locale, { dateStyle: 'medium' })
  return {
    short: (bucket: TimelineBucket) => {
      if (bucket.tier === 'day') return day.format(bucket.date)
      if (bucket.tier === 'week') return day.format(bucket.date)
      return (bucket.date.getFullYear() === now.getFullYear() ? month : yearMonth).format(
        bucket.date,
      )
    },
    full: (bucket: TimelineBucket) => {
      if (bucket.tier === 'day') return full.format(bucket.date)
      if (bucket.tier === 'month') return yearMonth.format(bucket.date)
      if (calendarDay(bucket.date) === calendarDay(bucket.endDate)) return full.format(bucket.date)
      return typeof full.formatRange === 'function'
        ? full.formatRange(bucket.date, bucket.endDate)
        : full.format(bucket.date) + ' – ' + full.format(bucket.endDate)
    },
  }
}

function portion(position: number): CSSProperties {
  return { '--timeline-position': String(position * 100) + '%' } as CSSProperties
}

export function ClipTimeline({
  list,
  model,
  scrollRef,
  children,
  more,
  loading,
  loadError,
  onBrowse,
  onCommit,
  onEarlier,
}: ClipTimelineProps) {
  const { t, i18n } = useTranslation()
  const reducedMotion = useReducedMotion()
  const track = useRef<HTMLDivElement>(null)
  const animation = useRef<ReturnType<typeof animate> | undefined>(undefined)
  const pointer = useRef<number | null>(null)
  const frame = useRef(0)
  const [geometry, setGeometry] = useState({ offset: 0, extent: 0, railLength: 0 })
  const [held, setHeld] = useState(false)

  useLayoutEffect(() => {
    const viewport = scrollRef.current
    if (!viewport) return
    let reading = 0
    const read = () => {
      reading = 0
      const offset = list ? viewport.scrollTop : viewport.scrollLeft
      const extent = list
        ? viewport.scrollHeight - viewport.clientHeight
        : viewport.scrollWidth - viewport.clientWidth
      const length = track.current?.getBoundingClientRect()
      const railLength = list ? (length?.height ?? 0) : (length?.width ?? 0)
      setGeometry((current) =>
        current.offset === offset && current.extent === extent && current.railLength === railLength
          ? current
          : { offset, extent, railLength },
      )
    }
    const schedule = () => {
      if (!reading) reading = requestAnimationFrame(read)
    }
    const observer = new ResizeObserver(schedule)
    observer.observe(viewport)
    if (viewport.firstElementChild) observer.observe(viewport.firstElementChild)
    if (track.current) observer.observe(track.current)
    const cancelAnimation = () => animation.current?.stop()
    viewport.addEventListener('scroll', schedule, { passive: true })
    viewport.addEventListener('wheel', cancelAnimation, { passive: true })
    viewport.addEventListener('pointerdown', cancelAnimation, { passive: true })
    read()
    return () => {
      observer.disconnect()
      cancelAnimationFrame(reading)
      viewport.removeEventListener('scroll', schedule)
      viewport.removeEventListener('wheel', cancelAnimation)
      viewport.removeEventListener('pointerdown', cancelAnimation)
    }
  }, [list, scrollRef])

  useEffect(
    () => () => {
      cancelAnimationFrame(frame.current)
      animation.current?.stop()
    },
    [model],
  )

  const { buckets, count, now } = model
  const span = timelineSpan(model)
  const { offset, extent, railLength } = geometry
  const enabled = count > 1 && extent > 1
  const chrome = enabled || (more && count > 0)
  const position = enabled ? positionForTimelineIndex(model, (offset / extent) * (count - 1)) : 0
  const active = timelineBucket(
    model,
    positionForTimelineIndex(model, Math.round(timelineIndexAt(model, position))),
  )
  const locale = i18n.resolvedLanguage ?? i18n.language
  const dates = useMemo(() => formatters(locale, now), [locale, now])
  const short = (bucket: TimelineBucket) => {
    const age = calendarDay(now) - calendarDay(bucket.date)
    if (bucket.tier === 'day' && age <= 1 && age >= 0)
      return t(age === 0 ? 'timeline.today' : 'timeline.yesterday')
    return dates.short(bucket)
  }
  const label = active
    ? short(active)
    : t('timeline.position', { value: Math.round(position * 100) })
  const isRelativeDay =
    active?.tier === 'day' && [0, 1].includes(calendarDay(now) - calendarDay(active.date))
  const valueText = active ? (isRelativeDay ? label + ' · ' : '') + dates.full(active) : label
  const labelGap = Math.max(
    1,
    Math.ceil(
      (buckets.length * (list ? VERTICAL_LABEL_BUDGET : HORIZONTAL_LABEL_BUDGET)) /
        Math.max(1, railLength),
    ),
  )
  const tickGap = Math.max(
    1,
    Math.ceil((buckets.length * VISUAL_TICK_BUDGET) / Math.max(1, railLength)),
  )

  const setScroll = (value: number) => {
    const viewport = scrollRef.current
    if (!viewport) return
    const end = list
      ? viewport.scrollHeight - viewport.clientHeight
      : viewport.scrollWidth - viewport.clientWidth
    const distance =
      count < 2 ? 0 : (timelineIndexAt(model, value) / (count - 1)) * Math.max(0, end)
    if (list) viewport.scrollTop = distance
    else viewport.scrollLeft = distance
  }

  const scrub = (event: PointerEvent<HTMLDivElement>) => {
    const box = track.current?.getBoundingClientRect()
    if (!box) return 0
    const coordinate = list ? event.clientY - box.top : event.clientX - box.left
    return Math.min(1, Math.max(0, coordinate / Math.max(1, list ? box.height : box.width)))
  }

  function jump(value: number, smooth = false) {
    cancelAnimationFrame(frame.current)
    animation.current?.stop()
    const complete = () => {
      onCommit(Math.round(timelineIndexAt(model, value)))
    }
    if (smooth && !reducedMotion) {
      // 只在确认吸附的短距离内收住，不对普通滚轮和拖动加惯性。
      const viewport = scrollRef.current
      const current = viewport ? (list ? viewport.scrollTop : viewport.scrollLeft) : offset
      const from = positionForTimelineIndex(model, (current / Math.max(1, extent)) * (count - 1))
      animation.current = animate(from, value, {
        type: 'spring',
        stiffness: 540,
        damping: 42,
        onUpdate: setScroll,
        onComplete: complete,
      })
    } else {
      setScroll(value)
      complete()
    }
  }

  function advance(event: KeyboardEvent<HTMLDivElement>) {
    if (!enabled || event.ctrlKey || event.altKey || event.metaKey || event.nativeEvent.isComposing)
      return
    let next: number
    switch (event.key) {
      case 'ArrowUp':
      case 'ArrowLeft':
        next = timelineStep(model, position, -1)
        break
      case 'ArrowDown':
      case 'ArrowRight':
        next = timelineStep(model, position, 1)
        break
      case 'PageUp':
        next = Math.max(0, position - 0.2)
        break
      case 'PageDown':
        next = Math.min(1, position + 0.2)
        break
      case 'Home':
        next = 0
        break
      case 'End':
        next = 1
        break
      default:
        return
    }
    event.preventDefault()
    onBrowse()
    jump(next)
  }

  return (
    <div
      className="clip-timeline-wrap"
      data-orientation={list ? 'vertical' : 'horizontal'}
      data-timeline-visible={chrome}
    >
      {children}
      <div className="clip-timeline" data-glass-skip="" hidden={!chrome}>
        <div
          className="clip-timeline-slider"
          data-timeline-focus=""
          data-held={held}
          data-enabled={enabled}
          role="slider"
          aria-label={t('timeline.title')}
          aria-orientation={list ? 'vertical' : 'horizontal'}
          aria-keyshortcuts="F7"
          aria-describedby="clip-timeline-help"
          aria-controls="clip-history"
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={Math.round(position * 100)}
          aria-valuetext={valueText}
          aria-disabled={!enabled}
          tabIndex={enabled ? 0 : -1}
          title={t('timeline.keyboard')}
          onKeyDown={advance}
          onPointerDown={(event) => {
            if (!enabled || !event.isPrimary || event.button !== 0 || pointer.current !== null)
              return
            event.preventDefault()
            const slider = event.currentTarget
            slider.focus({ preventScroll: true })
            slider.setPointerCapture(event.pointerId)
            pointer.current = event.pointerId
            animation.current?.stop()
            onBrowse()
            setHeld(true)
            setScroll(scrub(event))
          }}
          onPointerMove={(event) => {
            if (event.pointerId !== pointer.current) return
            const next = scrub(event)
            cancelAnimationFrame(frame.current)
            frame.current = requestAnimationFrame(() => {
              setScroll(next)
            })
          }}
          onPointerUp={(event) => {
            if (event.pointerId !== pointer.current) return
            const raw = scrub(event)
            const value =
              !list && !reducedMotion
                ? settledTimelinePosition(model, raw, SNAP_RADIUS / Math.max(1, railLength))
                : raw
            pointer.current = null
            setHeld(false)
            jump(value, value !== raw)
            if (raw >= 1 && more) onEarlier()
          }}
          onLostPointerCapture={() => {
            pointer.current = null
            setHeld(false)
            cancelAnimationFrame(frame.current)
          }}
        >
          <div
            className="clip-timeline-track"
            ref={track}
            style={portion(position)}
            aria-hidden="true"
          >
            <div className="clip-timeline-fill" />
            {buckets.map((bucket, index) => {
              if (index % tickGap !== 0) return null
              const show = index % labelGap === 0 && (index + 1 < buckets.length || index === 0)
              return (
                <span
                  key={bucket.from}
                  className="clip-timeline-mark"
                  data-tier={bucket.tier}
                  style={portion(index / span)}
                >
                  {show ? <span>{short(bucket)}</span> : null}
                </span>
              )
            })}
            <div className="clip-timeline-thumb" />
          </div>
          <div className="clip-timeline-bubble" style={portion(position)} aria-hidden="true">
            {valueText}
          </div>
        </div>
        <span id="clip-timeline-help" className="sr-only">
          {t(more ? 'timeline.loadedOnly' : 'timeline.complete')}
        </span>
        {more ? (
          <button
            type="button"
            className="clip-timeline-earlier"
            aria-keyshortcuts="F7"
            aria-busy={loading}
            aria-disabled={loading}
            onClick={() => {
              if (loading) return
              onBrowse()
              onEarlier()
            }}
            title={t('timeline.loadedOnly')}
          >
            {t(loading ? 'timeline.loading' : 'timeline.earlier')}
          </button>
        ) : null}
        {loadError ? (
          <span className="clip-timeline-error" role="status">
            {t('timeline.loadError')}
          </span>
        ) : null}
      </div>
    </div>
  )
}
