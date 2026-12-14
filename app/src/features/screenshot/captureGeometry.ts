import { pixelRect, type PixelRect, type Point, type Size } from './captureModel'

export const handles = ['nw', 'n', 'ne', 'e', 'se', 's', 'sw', 'w'] as const
export type Handle = (typeof handles)[number]
export type Action = Handle | 'move' | 'select'
export type Drag = { id: number; at: Point; action: Action; before: PixelRect | null }
export const MIN_EDGE = 3

function clamp(v: number, min: number, max: number) {
  return Math.max(min, Math.min(v, max))
}

// Work in physical coordinates. Marks are anchored to the source, never rescaled with the selection.
export function adjustRect(d: Drag, p: Point, size: Size, shift = false): PixelRect {
  const { action, before: b, at } = d
  if (action === 'select' || !b) {
    if (!shift) return pixelRect(at, p, size)
    const sx = p.x < at.x ? -1 : 1
    const sy = p.y < at.y ? -1 : 1
    const a = { x: Math.round(at.x), y: Math.round(at.y) }
    const side = Math.min(
      sx < 0 ? a.x : size.width - a.x,
      sy < 0 ? a.y : size.height - a.y,
      Math.round(Math.max(Math.abs(p.x - at.x), Math.abs(p.y - at.y))),
    )
    return pixelRect(a, { x: a.x + sx * side, y: a.y + sy * side }, size)
  }
  let dx = Math.round(p.x - at.x),
    dy = Math.round(p.y - at.y)
  if (action === 'move') {
    if (shift) {
      if (Math.abs(dx) > Math.abs(dy)) dy = 0
      else dx = 0
    }
    return {
      ...b,
      x: clamp(b.x + dx, 0, size.width - b.width),
      y: clamp(b.y + dy, 0, size.height - b.height),
    }
  }
  const right = b.x + b.width,
    bottom = b.y + b.height
  const x = action.includes('w') ? clamp(b.x + dx, 0, right - MIN_EDGE) : b.x
  const y = action.includes('n') ? clamp(b.y + dy, 0, bottom - MIN_EDGE) : b.y
  const r = action.includes('e') ? clamp(right + dx, b.x + MIN_EDGE, size.width) : right
  const s = action.includes('s') ? clamp(bottom + dy, b.y + MIN_EDGE, size.height) : bottom
  if (shift && action.length === 2) {
    const side = Math.min(r - x, s - y)
    return {
      x: action.includes('w') ? r - side : x,
      y: action.includes('n') ? s - side : y,
      width: side,
      height: side,
    }
  }
  return { x, y, width: r - x, height: s - y }
}

const keys = { ArrowUp: 'n', ArrowDown: 's', ArrowLeft: 'w', ArrowRight: 'e' } as const
export function nudge(crop: PixelRect, size: Size, key: string, grow: boolean, shrink: boolean) {
  if (!Object.hasOwn(keys, key)) return null
  const edge = keys[key as keyof typeof keys]
  const dir = shrink ? -1 : 1
  const step = {
    x: edge === 'w' ? -dir : edge === 'e' ? dir : 0,
    y: edge === 'n' ? -dir : edge === 's' ? dir : 0,
  }
  return adjustRect(
    { before: crop, at: { x: 0, y: 0 }, id: 0, action: grow || shrink ? edge : 'move' },
    step,
    size,
  )
}

export function scaleRect(crop: PixelRect, source: Size, viewport: Size) {
  const sx = viewport.width / source.width,
    sy = viewport.height / source.height
  return { x: crop.x * sx, y: crop.y * sy, width: crop.width * sx, height: crop.height * sy }
}

// Reserve the options strip even when idle to prevent tool changes from moving the main buttons.
export function placeDock(
  rect: PixelRect,
  screen: Size,
  bar: Size,
  options: Size,
  gap: number,
  safe: number,
) {
  const reserve = bar.height + gap + options.height
  const below = screen.height - rect.y - rect.height - gap - safe
  const above = rect.y - gap - safe
  const flip = below < reserve && above > below
  let left = clamp(rect.x + rect.width - bar.width, safe, screen.width - safe - bar.width)
  let top = flip ? rect.y - gap - bar.height : rect.y + rect.height + gap
  const available = flip ? above : below
  let reverse = flip
  let side = flip ? 'top' : 'bottom'
  if (available < reserve) {
    if (
      rect.x >= bar.width + gap + safe ||
      screen.width - rect.x - rect.width >= bar.width + gap + safe
    ) {
      const onLeft = rect.x >= bar.width + gap + safe
      left = onLeft ? rect.x - gap - bar.width : rect.x + rect.width + gap
      top = clamp(rect.y + rect.height - bar.height, safe, screen.height - safe - bar.height)
      reverse = top + reserve + safe > screen.height
      side = onLeft ? 'left' : 'right'
    } else {
      // Fullscreen crops have no exterior margin. Keep the strip near the bottom and its options inward.
      top = screen.height - safe - bar.height
      reverse = true
      side = 'inside'
    }
  }
  return { left: Math.round(left), top: Math.round(top), reverse, side }
}
