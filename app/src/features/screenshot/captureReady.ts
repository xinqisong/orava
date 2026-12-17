// decode() also waits for the image download. Leave time to cancel before READY_TTL (15s).
export function decodeCapture(
  img: HTMLImageElement,
  done: (ok: boolean) => void,
  w: Window = window,
) {
  let active = true
  const dispose = () => {
    active = false
    w.clearTimeout(timer)
  }
  const settle = (ok: boolean) => {
    if (!active) return
    dispose()
    done(ok)
  }
  const timer = w.setTimeout(() => {
    settle(false)
  }, 10000)
  void img.decode().then(
    () => {
      settle(true)
    },
    () => {
      settle(false)
    },
  )
  return dispose
}

// Allow a paint between frames. Some WebViews throttle rAF while transparent.
export function afterPaint(done: () => void, w: Window = window) {
  let active = true
  let frame: number
  const dispose = () => {
    active = false
    w.clearTimeout(timer)
    w.cancelAnimationFrame(frame)
  }
  const settle = () => {
    if (!active) return
    dispose()
    done()
  }
  const timer = w.setTimeout(settle, 300)
  frame = w.requestAnimationFrame(() => {
    if (active) frame = w.requestAnimationFrame(settle)
  })
  return dispose
}
