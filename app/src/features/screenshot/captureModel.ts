export type Point = { x: number; y: number }
export type PixelRect = { x: number; y: number; width: number; height: number }
export type Size = { width: number; height: number }
export type AnnotationTool = 'rect' | 'pen' | 'line' | 'dash' | 'arrow' | 'mosaic' | 'cover'

export type Annotation = {
  tool: AnnotationTool
  color: string
  lineWidth: number
  mosaicSize?: number
  points: Point[]
}

export const MAX_ANNOTATIONS = 96
export const MAX_POINTS = 2048
const MAX_PREVIEW_EDGE = 1400
const MIN_POINT_STEP = 0.75

export function pointOnImage(point: Point, painted: PixelRect, image: Size): Point {
  const map = (value: number, start: number, visible: number, size: number) =>
    visible > 0 ? Math.max(0, Math.min(size, ((value - start) / visible) * size)) : 0
  return {
    x: map(point.x, painted.x, painted.width, image.width),
    y: map(point.y, painted.y, painted.height, image.height),
  }
}

/** Physical pixel edges, independent of the desktop origin, display scale or drag direction. */
export function pixelRect(from: Point, to: Point, bounds: Size): PixelRect {
  const x = Math.min(bounds.width, Math.max(0, Math.floor(Math.min(from.x, to.x))))
  const y = Math.min(bounds.height, Math.max(0, Math.floor(Math.min(from.y, to.y))))
  const right = Math.min(bounds.width, Math.ceil(Math.max(from.x, to.x)))
  const bottom = Math.min(bounds.height, Math.ceil(Math.max(from.y, to.y)))
  return { x, y, width: Math.max(0, right - x), height: Math.max(0, bottom - y) }
}

export function fitPreview(crop: Size): Size {
  const scale = Math.min(1, MAX_PREVIEW_EDGE / Math.max(crop.width, crop.height))
  return {
    width: Math.max(1, Math.round(crop.width * scale)),
    height: Math.max(1, Math.round(crop.height * scale)),
  }
}

export function addPoint(annotation: Annotation, point: Point) {
  const last = annotation.points.at(-1)
  if (annotation.tool !== 'pen') {
    annotation.points[1] = point
    return
  }
  if (last && Math.hypot(last.x - point.x, last.y - point.y) < MIN_POINT_STEP) return
  if (annotation.points.length >= MAX_POINTS) {
    // Keep a continuous stroke on very long gestures without unbounded point allocations.
    annotation.points = annotation.points.filter((_, index) => index % 2 === 0)
  }
  annotation.points.push(point)
}

export function usableAnnotation(annotation: Annotation | null): annotation is Annotation {
  if (!annotation?.points.length) return false
  if (annotation.tool === 'pen') return true
  const start = annotation.points.at(0)
  const end = annotation.points.at(1)
  if (!start || !end) return false
  if (annotation.tool === 'rect' || annotation.tool === 'mosaic' || annotation.tool === 'cover') {
    return Math.abs(end.x - start.x) >= 1 && Math.abs(end.y - start.y) >= 1
  }
  return Math.hypot(end.x - start.x, end.y - start.y) >= MIN_POINT_STEP
}

export const toolOrder = ['rect', 'arrow', 'pen', 'line', 'dash', 'mosaic', 'cover'] as const
export const toolKeys = ['B', 'A', 'P', 'L', 'D', 'M', 'R'] as const
export const colorKeys = ['red', 'blue', 'gold', 'white', 'green', 'cover'] as const
export const strokeWidth = { min: 1, max: 10, step: 1, initial: 3 } as const
export const mosaicSize = { min: 4, max: 32, step: 1, initial: 12 } as const
export function clampSetting(
  value: number,
  { min, max, step }: { min: number; max: number; step: number },
) {
  return Math.min(max, Math.max(min, min + Math.round((value - min) / step) * step))
}

export function positionSelection(rect: PixelRect, image: Size) {
  const percent = (part: number, base: number) => String((part / base) * 100) + '%'
  return {
    insetInlineStart: percent(rect.x, image.width),
    insetBlockStart: percent(rect.y, image.height),
    width: percent(rect.width, image.width),
    height: percent(rect.height, image.height),
  }
}
