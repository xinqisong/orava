import { commands } from '@/lib/ipc'

const normalStep = 10
const maxBurst = 80
const precisionPixels = 35
const quietPeriod = 180
const center = { x: 0.5, y: 0.5 }

type Anchor = typeof center
type Change = { step: number | null; anchor: Anchor; dx: number; dy: number }

export function nativeScale(width: number, height: number) {
  const ratio = Math.min(window.innerWidth / width, window.innerHeight / height)
  return Math.max(1, Math.round(ratio * window.devicePixelRatio * 100))
}

// 每帧最多提交一次，窗口调整还没完成时合并后续输入，不累积无界队列。
export function bindPinControls(host: HTMLElement, id: string, onError: () => void) {
  let active = true
  let frame = 0
  let busy = false
  let pending: Change | null = null
  let carry = 0
  let lastWheel = -Infinity
  let lastFine = false

  function schedule() {
    if (active && pending && !busy && !frame) frame = requestAnimationFrame(send)
  }

  function send() {
    frame = 0
    if (!active || !pending) return
    const { step, anchor, dx, dy } = pending
    pending = null
    busy = true
    void commands
      .screenshotPinTransform(id, step, anchor.x, anchor.y, dx, dy)
      .catch(() => {
        if (active) onError()
      })
      .finally(() => {
        busy = false
        schedule()
      })
  }

  function change(step: number | null, anchor = center, dx = 0, dy = 0) {
    if (!active) return
    const current = pending ?? { step: null, anchor, dx: 0, dy: 0 }
    if (step !== null) {
      if (step === 0) {
        current.step = 0
        carry = 0
      } else if (current.step !== 0) {
        const combined = (current.step ?? 0) + step
        current.step = Math.max(-maxBurst, Math.min(maxBurst, combined)) || null
      }
      current.anchor = anchor
    }
    current.dx = Math.max(-10, Math.min(10, current.dx + dx))
    current.dy = Math.max(-10, Math.min(10, current.dy + dy))
    pending = current.step !== null || current.dx || current.dy ? current : null
    schedule()
  }

  function wheel(event: WheelEvent) {
    event.preventDefault()
    if (!event.deltaY || event.ctrlKey || event.metaKey) return
    const delta = -event.deltaY
    if (event.timeStamp - lastWheel > quietPeriod || lastFine !== event.altKey || carry * delta < 0)
      carry = 0
    lastWheel = event.timeStamp
    lastFine = event.altKey
    // 鼠标的一格立即响应；触控板小量位移累积到一次刻度。
    let ticks = Math.sign(delta)
    if (event.deltaMode === WheelEvent.DOM_DELTA_PIXEL && Math.abs(delta) < precisionPixels) {
      carry += delta
      ticks = Math.trunc(carry / precisionPixels)
      carry -= ticks * precisionPixels
    } else {
      carry = 0
    }
    if (!ticks) return
    const bounds = host.getBoundingClientRect()
    const x = Math.max(0, Math.min(1, (event.clientX - bounds.left) / bounds.width))
    const y = Math.max(0, Math.min(1, (event.clientY - bounds.top) / bounds.height))
    change(ticks * (event.altKey ? 1 : normalStep), { x, y })
  }

  function key(event: KeyboardEvent) {
    if (event.isComposing || event.defaultPrevented || event.metaKey || event.ctrlKey) return
    const step = event.altKey ? 1 : normalStep
    switch (event.key) {
      case 'ArrowLeft':
        change(null, center, -1, 0)
        break
      case 'ArrowRight':
        change(null, center, 1, 0)
        break
      case 'ArrowUp':
        change(null, center, 0, -1)
        break
      case 'ArrowDown':
        change(null, center, 0, 1)
        break
      case '+':
      case '=':
        change(step)
        break
      case '-':
        change(-step)
        break
      case '0':
        change(0)
        break
      default:
        return
    }
    event.preventDefault()
  }

  host.addEventListener('wheel', wheel, { passive: false })
  window.addEventListener('keydown', key)
  return {
    zoom: (direction: -1 | 0 | 1) => {
      change(direction * normalStep)
    },
    dispose() {
      active = false
      host.removeEventListener('wheel', wheel)
      window.removeEventListener('keydown', key)
      if (frame) cancelAnimationFrame(frame)
    },
  }
}
