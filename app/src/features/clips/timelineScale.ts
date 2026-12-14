const DAY_MS = 86_400_000
const DAILY_DAYS = 7
const WEEKLY_DAYS = 35
const WEEK_DAYS = 7

export type TimelineBucket = {
  from: number
  through: number
  count: number
  tier: 'day' | 'week' | 'month'
  date: Date
  endDate: Date
}

export type TimelineModel = {
  count: number
  now: Date
  buckets: readonly TimelineBucket[]
}

export function calendarDay(date: Date): number {
  const utc = new Date(0)
  utc.setUTCFullYear(date.getFullYear(), date.getMonth(), date.getDate())
  return utc.valueOf() / DAY_MS
}

function dateOffset(date: Date, days: number): Date {
  const next = new Date(date)
  next.setDate(next.getDate() + days)
  return next
}

/** 以本地自然日分段，不用“过去 N×24 小时”或 UTC 日期做界线。 */
export function buildTimeline(times: readonly (number | null)[], now: Date): TimelineModel {
  const model: TimelineModel = { count: times.length, now, buckets: [] }
  const today = calendarDay(now)
  const buckets: TimelineBucket[] = []
  let previousDay = Infinity
  let previousKey = ''
  for (const [index, time] of times.entries()) {
    if (time === null || !Number.isFinite(time)) return model
    const date = new Date(time)
    const day = calendarDay(date)
    // 相关度排序、异常日期或未带时间的旧记录，仍可按原顺序滚动，不假装能按日期定位。
    if (!Number.isFinite(day) || day > previousDay) return model
    const age = today - day
    const tier = age < DAILY_DAYS ? 'day' : age < WEEKLY_DAYS ? 'week' : 'month'
    const start = tier === 'week' ? dateOffset(date, -((date.getDay() + 6) % WEEK_DAYS)) : date
    const key =
      tier === 'month'
        ? 'month:' + String(date.getFullYear()) + ':' + String(date.getMonth())
        : tier + ':' + String(calendarDay(start))
    const last = buckets.at(-1)
    if (last && key === previousKey) {
      last.through = index
      last.count += 1
      // 周/月边界与最近区间相接时，只描述这个分段中真实可访问的日期。
      last.date = date
    } else {
      buckets.push({ from: index, through: index, count: 1, tier, date, endDate: date })
      previousKey = key
    }
    previousDay = day
  }
  return { ...model, buckets }
}

function clamp(position: number): number {
  return Math.min(1, Math.max(0, position))
}

function bucketIndexFor(model: TimelineModel, index: number): number {
  const { buckets } = model
  let low = 0
  let high = buckets.length - 1
  while (low < high) {
    const middle = Math.ceil((low + high) / 2)
    if (buckets[middle].from <= index) low = middle
    else high = middle - 1
  }
  return low
}

export function timelineSpan(model: TimelineModel): number {
  const { buckets } = model
  return buckets.length > 1 && buckets.at(-1)?.count === 1 ? buckets.length - 1 : buckets.length
}

export function timelineBucket(model: TimelineModel, position: number): TimelineBucket | undefined {
  return model.buckets[
    Math.min(model.buckets.length - 1, Math.floor(clamp(position) * timelineSpan(model) + 1e-6))
  ]
}

export function positionForTimelineIndex(model: TimelineModel, index: number): number {
  const { buckets, count } = model
  if (count <= 1) return 0
  if (!buckets.length) return clamp(index / (count - 1))
  if (index >= count - 1) return 1
  const bucketIndex = bucketIndexFor(model, index)
  const bucket = buckets[bucketIndex]
  const end = buckets[bucketIndex + 1]?.from ?? count - 1
  const fraction = (index - bucket.from) / Math.max(1, end - bucket.from)
  return clamp((bucketIndex + fraction) / timelineSpan(model))
}

export function timelineIndexAt(model: TimelineModel, position: number): number {
  const { buckets, count } = model
  if (count <= 1) return 0
  const ratio = clamp(position)
  if (ratio === 1) return count - 1
  if (!buckets.length) return (count - 1) * ratio
  const segment = ratio * timelineSpan(model)
  const bucketIndex = Math.floor(segment)
  const bucket = buckets[bucketIndex]
  const end = buckets[bucketIndex + 1]?.from ?? count - 1
  return bucket.from + (segment - bucketIndex) * (end - bucket.from)
}

export function timelineStep(model: TimelineModel, position: number, direction: -1 | 1): number {
  const segments = timelineSpan(model)
  if (model.buckets.length <= 1)
    return positionForTimelineIndex(model, Math.round(timelineIndexAt(model, position)) + direction)
  const segment = clamp(position) * segments
  const next = direction > 0 ? Math.floor(segment + 0.005) + 1 : Math.ceil(segment - 0.005) - 1
  return clamp(next / segments)
}

export function settledTimelinePosition(
  model: TimelineModel,
  value: number,
  tolerance: number,
): number {
  const segments = timelineSpan(model)
  if (segments <= 1) return value
  const nearest = Math.round(value * segments) / segments
  return Math.abs(value - nearest) <= Math.min(tolerance, 0.25 / segments) ? nearest : value
}
