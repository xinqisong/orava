import { type PointerEvent, useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { CaptureChrome } from './CaptureChrome'
import {
  type Annotation,
  type AnnotationTool,
  type PixelRect,
  type Point,
  MAX_ANNOTATIONS,
  colorKeys,
  strokeWidth,
  mosaicSize,
  clampSetting,
  toolKeys,
  toolOrder,
  positionSelection,
  addPoint,
  fitPreview,
  pointOnImage,
  usableAnnotation,
} from './captureModel'
import {
  type Action,
  type Drag,
  handles,
  adjustRect,
  scaleRect,
  nudge,
  MIN_EDGE,
} from './captureGeometry'
import { capturePng, paintCapture } from './paintCapture'
import { type CaptureAction, type CaptureSession, screenshot } from './screenshotIpc'
import type { screenshotCopy } from './screenshotCopy'

function ink(key: string) {
  return getComputedStyle(document.documentElement)
    .getPropertyValue('--capture-' + key)
    .trim()
}
const viewport = () => ({ width: window.innerWidth, height: window.innerHeight })
type CaptureProps = {
  image: CaptureSession
  source: HTMLImageElement
  language: ReturnType<typeof screenshotCopy>
  onCancel: () => void
  onFinished: () => void
}

// Physical pixels, relative to this frozen image. A suggestion is not an editable crop.
const CLICK_SLOP = 3 // CSS pixels, independent of the frozen image DPI.
type SelectionDrag = Drag & { click?: { start: Point; moved: boolean } }
const contains = (r: PixelRect, p: Point) =>
  p.x >= r.x && p.x <= r.x + r.width && p.y >= r.y && p.y <= r.y + r.height

function initialSuggestion(image: CaptureSession): PixelRect | null {
  const r = image.initialSelection
  if (
    !r ||
    ![r.x, r.y, r.width, r.height].every(Number.isSafeInteger) ||
    r.x < 0 ||
    r.y < 0 ||
    r.width < MIN_EDGE ||
    r.height < MIN_EDGE ||
    r.x + r.width > image.width ||
    r.y + r.height > image.height
  )
    return null
  return r
}

export function CaptureEditor({ image, source, language, onCancel, onFinished }: CaptureProps) {
  const { copy } = language
  const [screen, setScreen] = useState(viewport)
  const [tool, setTool] = useState<AnnotationTool | 'move'>('move')
  const [color, setColor] = useState<(typeof colorKeys)[number]>('red')
  const [line, setLine] = useState<number>(strokeWidth.initial)
  const [mosaic, setMosaic] = useState<number>(mosaicSize.initial)
  const [marks, setMarks] = useState<Annotation[]>([])
  const [undone, setUndone] = useState<Annotation[]>([])
  const [draft, setDraft] = useState<PixelRect | null>(null)
  const [suggestion, setSuggestion] = useState<PixelRect | null>(() => initialSuggestion(image))
  const [crop, setCrop] = useState<PixelRect | null>(null)
  const [busy, setBusy] = useState(false)
  const [hidden, setHidden] = useState(false)
  const [peek, setPeek] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [cover] = useState(() => ink('cover'))
  const [outline] = useState(() => ink('outline'))
  const canvas = useRef<HTMLCanvasElement>(null)
  const frame = useRef(0)
  const drag = useRef<SelectionDrag | null>(null)
  // The same mouse click that confirms a suggestion must not arm double-click copy.
  const confirmationClick = useRef<'pending' | 'blocked' | null>(null)
  const drawing = useRef<{ id: number; mark: Annotation } | null>(null)
  const saving = useRef(false)
  const available = useRef(true)
  const region = draft ?? crop
  const visible = region && scaleRect(region, image, screen)
  const preview = region && fitPreview(region)

  const redraw = useCallback(() => {
    if (!canvas.current || !region || !source.naturalWidth || !region.width || !region.height)
      return
    paintCapture(
      canvas.current,
      source,
      region,
      marks,
      { cover, outline },
      drawing.current?.mark,
      true,
    )
  }, [cover, marks, outline, region, source])
  const queue = () => {
    if (frame.current) return
    frame.current = requestAnimationFrame(() => {
      frame.current = 0
      redraw()
    })
  }
  useLayoutEffect(() => {
    redraw()
  }, [redraw])
  useLayoutEffect(() => {
    const resize = () => {
      setScreen(viewport())
    }
    window.addEventListener('resize', resize)
    return () => {
      available.current = false
      cancelAnimationFrame(frame.current)
      drawing.current = null
      drag.current = null
      window.removeEventListener('resize', resize)
    }
  }, [])

  const change = (next: AnnotationTool | 'move') => {
    setTool(next)
    setError(null)
  }
  const undo = useCallback(() => {
    const last = marks.at(-1)
    if (!last) return
    setUndone([...undone, last])
    setMarks(marks.slice(0, -1))
    setError(null)
  }, [marks, undone])
  const commitSelection = useCallback((next: PixelRect) => {
    setSuggestion(null)
    setCrop(next)
    setHidden(false)
  }, [])
  const reselect = useCallback(() => {
    if (drag.current || drawing.current || saving.current) return
    setSuggestion(null)
    confirmationClick.current = null
    setCrop(null)
    setDraft(null)
    setTool('move')
    setHidden(false)
    setError(null)
  }, [])
  const redo = useCallback(() => {
    const last = undone.at(-1)
    if (!last) return
    setMarks([...marks, last])
    setUndone(undone.slice(0, -1))
    setError(null)
  }, [marks, undone])

  const finish = useCallback(
    async (action: CaptureAction) => {
      if (!crop || saving.current || drawing.current || drag.current) return
      saving.current = true
      setBusy(true)
      setError(null)
      const stillOpen = () => available.current
      let png: ArrayBuffer | undefined
      try {
        png = await capturePng(source, crop, marks, { cover })
        if (!available.current) return
        await screenshot.finish(image.id, action, png)
        if (stillOpen()) onFinished()
      } catch {
        if (!available.current) return
        saving.current = false
        setBusy(false)
        setError(copy.finishFailed)
      } finally {
        if (png) new Uint8Array(png).fill(0)
      }
    },
    [copy.finishFailed, cover, crop, image.id, marks, onFinished, source],
  )
  useEffect(() => {
    const keyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.isComposing || saving.current || e.altKey) return
      const key = e.key.toUpperCase()
      const mod = e.ctrlKey || e.metaKey
      if (
        !mod &&
        e.target instanceof HTMLInputElement &&
        e.target.type === 'range' &&
        (e.key.startsWith('Arrow') || e.key === 'Home' || e.key === 'End')
      )
        return
      if (key === 'ESCAPE') {
        e.preventDefault()
        onCancel()
        return
      }
      if (drag.current || drawing.current) return
      if (mod && key === 'A') {
        e.preventDefault()
        commitSelection({ x: 0, y: 0, width: image.width, height: image.height })
        return
      }
      if (!mod && key === 'S' && (crop || suggestion)) {
        e.preventDefault()
        if (!e.repeat) reselect()
        return
      }
      if (!crop) {
        if (suggestion && !mod && key === 'ENTER') {
          e.preventDefault()
          if (!e.repeat) commitSelection(suggestion)
        } else if (mod && (key === 'C' || key === 'T')) e.preventDefault()
        return
      }
      const next = nudge(crop, image, e.key, mod, e.shiftKey)
      if (next) {
        e.preventDefault()
        setCrop(next)
        return
      }
      if (mod) {
        if (key === 'Z' || key === 'Y') {
          e.preventDefault()
          if (key === 'Y' || e.shiftKey) redo()
          else undo()
        } else if (key === 'C' || key === 'T') {
          e.preventDefault()
          if (!e.repeat) void finish(key === 'T' ? 'pin' : 'clipboard')
        }
        return
      }
      if (
        (key === 'ENTER' || key === ' ') &&
        e.target instanceof Element &&
        e.target.closest('button')
      )
        return
      if (key === ' ') {
        e.preventDefault()
        setPeek(true)
        return
      }
      if (e.repeat) return
      if (key === 'ENTER') {
        e.preventDefault()
        void finish('clipboard')
        return
      }
      if (key === 'H') {
        e.preventDefault()
        setHidden((v) => !v)
        return
      }
      if (key === 'V') {
        e.preventDefault()
        change('move')
        return
      }
      const mapped = toolOrder.find((_, index) => toolKeys[index] === key)
      if (mapped) {
        e.preventDefault()
        change(mapped)
      }
    }
    const keyUp = (e: KeyboardEvent) => {
      if (e.key === ' ') setPeek(false)
    }
    const blur = () => {
      drag.current = null
      drawing.current = null
      setDraft(null)
      setPeek(false)
      cancelAnimationFrame(frame.current)
      frame.current = 0
      redraw()
    }
    window.addEventListener('keydown', keyDown)
    window.addEventListener('keyup', keyUp)
    window.addEventListener('blur', blur)
    return () => {
      window.removeEventListener('keydown', keyDown)
      window.removeEventListener('keyup', keyUp)
      window.removeEventListener('blur', blur)
    }
  }, [commitSelection, crop, finish, image, onCancel, redo, redraw, reselect, suggestion, undo])

  function point(e: PointerEvent<HTMLDivElement>): Point {
    return pointOnImage(
      { x: e.clientX, y: e.clientY },
      e.currentTarget.getBoundingClientRect(),
      image,
    )
  }
  function start(e: PointerEvent<HTMLDivElement>) {
    if (!e.isPrimary || e.button !== 0 || saving.current || drawing.current || drag.current) return
    const at = point(e)
    const edge =
      e.target instanceof HTMLElement ? (e.target.dataset.handle as Action | undefined) : undefined
    const inside = crop && contains(crop, at)
    const stage = e.currentTarget
    stage.setPointerCapture(e.pointerId)
    stage.focus({ preventScroll: true })
    setError(null)
    if (!edge && inside && tool !== 'move') {
      if (marks.length >= MAX_ANNOTATIONS) {
        setError(copy.limit)
        return
      }
      drawing.current = {
        id: e.pointerId,
        mark: { tool, color: ink(color), lineWidth: line, mosaicSize: mosaic, points: [at] },
      }
      queue()
    } else {
      const action = edge ?? (inside ? 'move' : 'select')
      const click =
        !crop && suggestion && contains(suggestion, at)
          ? { start: { x: e.clientX, y: e.clientY }, moved: false }
          : undefined
      drag.current = { id: e.pointerId, at, action, before: crop, click }
      // Keep the suggestion stable through a simple click, but never use its bounds for a drag.
      if (!click) setDraft(adjustRect(drag.current, at, image, e.shiftKey))
    }
  }
  function update(e: PointerEvent<HTMLDivElement>, done: boolean) {
    const current = drag.current,
      pen = drawing.current
    if (current?.id === e.pointerId) {
      const pixel = point(e)
      const click = current.click
      if (click) {
        click.moved ||=
          Math.hypot(e.clientX - click.start.x, e.clientY - click.start.y) >= CLICK_SLOP
        if (!click.moved) {
          if (done) {
            drag.current = null
            if (suggestion && contains(suggestion, pixel)) {
              confirmationClick.current = 'pending'
              commitSelection(suggestion)
            }
          }
          return
        }
      }
      const next = adjustRect(current, pixel, image, e.shiftKey)
      if (!done) {
        setDraft(next)
        return
      }
      drag.current = null
      setDraft(null)
      if (Math.min(next.width, next.height) >= MIN_EDGE) {
        commitSelection(next)
        if (current.action === 'select') {
          confirmationClick.current = null
          change('move')
        }
      }
    } else if (pen?.id === e.pointerId) {
      const p = point(e)
      if (crop) {
        p.x = Math.max(crop.x, Math.min(p.x, crop.x + crop.width))
        p.y = Math.max(crop.y, Math.min(p.y, crop.y + crop.height))
      }
      addPoint(pen.mark, p)
      if (!done) {
        queue()
        return
      }
      drawing.current = null
      cancelAnimationFrame(frame.current)
      frame.current = 0
      if (usableAnnotation(pen.mark)) {
        setMarks([...marks, pen.mark])
        setUndone([])
      } else redraw()
    }
  }

  function cancelPointer(e: PointerEvent<HTMLDivElement>) {
    if (drag.current?.id === e.pointerId) {
      drag.current = null
      setDraft(null)
    }
    if (drawing.current?.id === e.pointerId) {
      drawing.current = null
      queue()
    }
  }

  const show = crop && !draft && !peek && !hidden
  const hint = !region && suggestion
  return (
    <div
      className="capture-stage"
      data-capture-stage={crop ? 'edit' : 'select'}
      data-mode={tool}
      tabIndex={-1}
      aria-label={copy.select}
      onPointerDown={start}
      onPointerMove={(e) => {
        update(e, false)
      }}
      onPointerUp={(e) => {
        update(e, true)
      }}
      onLostPointerCapture={cancelPointer}
      onPointerCancel={cancelPointer}
      onClick={(e) => {
        if (confirmationClick.current === 'pending') confirmationClick.current = 'blocked'
        else if (e.detail === 1) confirmationClick.current = null
      }}
      onContextMenu={(e) => {
        if (
          !saving.current &&
          !(e.target instanceof Element && e.target.closest('.capture-chrome'))
        )
          onCancel()
      }}
      onDoubleClick={(e) => {
        if (confirmationClick.current) {
          confirmationClick.current = null
          return
        }
        if (
          !(e.target instanceof Element && e.target.closest('.capture-chrome')) &&
          visible &&
          tool === 'move' &&
          e.clientX >= visible.x &&
          e.clientX <= visible.x + visible.width &&
          e.clientY >= visible.y &&
          e.clientY <= visible.y + visible.height
        )
          void finish('clipboard')
      }}
      onWheel={(e) => {
        if (
          !crop ||
          busy ||
          tool === 'move' ||
          tool === 'cover' ||
          !e.deltaY ||
          e.ctrlKey ||
          e.metaKey
        )
          return
        if (tool === 'mosaic') {
          setMosaic((value) =>
            clampSetting(value - Math.sign(e.deltaY) * mosaicSize.step, mosaicSize),
          )
        } else {
          setLine((value) =>
            clampSetting(value - Math.sign(e.deltaY) * strokeWidth.step, strokeWidth),
          )
        }
      }}
    >
      {region && visible && preview && region.width && region.height ? (
        <div
          className="capture-selection"
          data-capture-selection=""
          style={positionSelection(region, image)}
        >
          {tool !== 'move' || marks.length ? (
            <canvas
              width={preview.width}
              height={preview.height}
              ref={canvas}
              aria-label={copy.preview}
            />
          ) : null}
          {show
            ? handles.map((edge) => (
                <div
                  key={edge}
                  data-handle={edge}
                  style={{ cursor: edge + '-resize' }}
                  aria-hidden="true"
                />
              ))
            : null}
        </div>
      ) : hint ? (
        <div
          aria-hidden="true"
          className="capture-suggestion"
          data-capture-suggestion=""
          style={positionSelection(hint, image)}
        />
      ) : (
        <div className="capture-shade" />
      )}
      {region && visible && !peek && !hidden && region.width > 0 && region.height > 0 ? (
        <span
          className="capture-size"
          style={{
            left:
              'var(--badge-x,' +
              String(Math.max(0, Math.min(visible.x, screen.width - 128))) +
              'px)',
            top:
              'var(--badge-y,' + String(visible.y >= 40 ? visible.y - 34 : visible.y + 10) + 'px)',
          }}
        >
          {region.width} × {region.height}
          <small>px</small>
        </span>
      ) : null}
      {show && visible ? (
        <CaptureChrome
          rect={visible}
          copy={copy}
          tool={tool}
          color={color}
          line={line}
          mosaic={mosaic}
          onMosaic={setMosaic}
          canUndo={marks.length > 0}
          canRedo={undone.length > 0}
          busy={busy}
          onTool={change}
          onLine={setLine}
          onColor={setColor}
          onUndo={undo}
          onRedo={redo}
          onReselect={reselect}
          onOutput={(action) => {
            void finish(action)
          }}
          onCancel={onCancel}
        />
      ) : null}
      {!region ? (
        <span className="capture-hint" role="status">
          {hint ? copy.confirmHint : copy.selectHint}
        </span>
      ) : null}
      {hidden && !peek ? (
        <button
          type="button"
          className="capture-restore"
          onPointerDown={(e) => {
            e.stopPropagation()
          }}
          onClick={() => {
            setHidden(false)
          }}
        >
          {copy.expand} · H
        </button>
      ) : null}
      {error || busy ? (
        <span className="capture-status" role={error ? 'alert' : 'status'}>
          {error ?? copy.working}
        </span>
      ) : null}
    </div>
  )
}
