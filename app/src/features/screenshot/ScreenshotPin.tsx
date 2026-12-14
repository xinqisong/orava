import { Cancel01Icon, MinusSignIcon, PlusSignIcon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'

import { bindPinControls, nativeScale } from './pinControls'
import { screenshotCopy } from './screenshotCopy'
import { type CaptureSession, screenshot } from './screenshotIpc'

const labels = {
  zh: {
    controls: '钉图操作',
    hint: '拖动移动，方向键微调，滚轮缩放，Alt 加滚轮精调，中键复位，Esc 关闭',
    reset: '恢复原始大小（最大适配屏幕）',
    zoomIn: '放大',
    zoomOut: '缩小',
    failed: '未能调整钉图。请重试。',
  },
  en: {
    controls: 'Pinned image controls',
    hint: 'Drag to move, arrows to nudge, scroll to zoom, Alt and scroll to fine-tune, middle click to reset, Escape to close',
    reset: 'Reset to actual size, limited to the screen',
    zoomIn: 'Zoom in',
    zoomOut: 'Zoom out',
    failed: 'Could not adjust the pin. Please retry.',
  },
} as const

export function ScreenshotPin() {
  const [session, setSession] = useState<CaptureSession | null>(null)
  const [ready, setReady] = useState(false)
  const [failed, setFailed] = useState(false)
  const [closeFailed, setCloseFailed] = useState(false)
  const [transformFailed, setTransformFailed] = useState(false)
  const [percent, setPercent] = useState(100)
  const host = useRef<HTMLElement>(null)
  const source = useRef<HTMLImageElement>(null)
  const dock = useRef<HTMLDivElement>(null)
  const controls = useRef<ReturnType<typeof bindPinControls> | null>(null)
  const closing = useRef(false)
  const { copy, locale } = screenshotCopy()
  const text = labels[locale]

  const close = useCallback(() => {
    if (closing.current) return
    closing.current = true
    setCloseFailed(false)
    void screenshot
      .pinClose()
      .then(() => {
        controls.current?.dispose()
        source.current?.removeAttribute('src')
        setSession(null)
      })
      .catch(() => {
        closing.current = false
        setCloseFailed(true)
      })
  }, [])

  useLayoutEffect(() => {
    document.documentElement.lang = locale
    document.title = copy.pinTitle
  }, [locale, copy.pinTitle])

  useEffect(() => {
    let active = true
    void screenshot
      .pinSession()
      .then((data) => {
        if (!active) return
        if (data) setSession(data)
        else setFailed(true)
      })
      .catch(() => {
        if (active) setFailed(true)
      })
    const keyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || event.key !== 'Escape') return
      event.preventDefault()
      close()
    }
    const dispose = () => source.current?.removeAttribute('src')
    window.addEventListener('keydown', keyDown)
    window.addEventListener('pagehide', dispose)
    return () => {
      active = false
      window.removeEventListener('keydown', keyDown)
      window.removeEventListener('pagehide', dispose)
      dispose()
    }
  }, [close])

  useLayoutEffect(() => {
    if (!session || (!ready && !failed)) return
    // 原生窗口在就绪前不可见，不能依赖 requestAnimationFrame 唤醒。
    void screenshot.pinReady(session.id).catch(close)
    if (!ready || !host.current) return
    const update = () => {
      setPercent(nativeScale(session.width, session.height))
      setTransformFailed(false)
    }
    const input = bindPinControls(host.current, session.id, () => {
      setTransformFailed(true)
    })
    controls.current = input
    update()
    window.addEventListener('resize', update)
    return () => {
      window.removeEventListener('resize', update)
      input.dispose()
      controls.current = null
    }
  }, [session, ready, failed, close])

  const message = closeFailed
    ? copy.closeFailed
    : failed
      ? copy.loadFailed
      : transformFailed
        ? text.failed
        : !ready
          ? copy.loading
          : null

  return (
    <main
      className="pin-frame"
      ref={host}
      data-capture-pin=""
      aria-label={copy.pinTitle}
      aria-description={text.hint}
      data-error={failed || closeFailed || transformFailed || undefined}
      onContextMenu={(event) => {
        event.preventDefault()
        dock.current?.focus()
      }}
    >
      {session && !failed ? (
        <img
          ref={source}
          src={session.imageUrl}
          className="pin-image"
          crossOrigin="anonymous"
          alt={copy.pinTitle}
          draggable={false}
          onLoad={(event) => {
            const image = event.currentTarget
            if (image.naturalWidth === session.width && image.naturalHeight === session.height)
              setReady(true)
            else setFailed(true)
          }}
          onError={() => {
            setFailed(true)
          }}
        />
      ) : null}
      <div
        className="pin-move"
        data-tauri-drag-region=""
        onPointerDown={(event) => {
          if (event.button === 1) {
            event.preventDefault()
            controls.current?.zoom(0)
          }
        }}
      />
      {message ? (
        <p
          className="pin-message"
          role={failed || closeFailed || transformFailed ? 'alert' : 'status'}
        >
          {message}
        </p>
      ) : null}
      <div
        ref={dock}
        tabIndex={-1}
        className="pin-dock"
        role="group"
        aria-label={text.controls}
        onPointerDown={(event) => {
          event.preventDefault()
        }}
      >
        {ready && (
          <>
            <button
              type="button"
              className="pin-step"
              aria-label={text.zoomOut}
              title={text.zoomOut + ' (−)'}
              aria-keyshortcuts="-"
              onClick={() => controls.current?.zoom(-1)}
            >
              <HugeiconsIcon icon={MinusSignIcon} size={18} strokeWidth={1.9} aria-hidden="true" />
            </button>
            <button
              type="button"
              className="pin-zoom"
              aria-label={text.reset + ' · ' + String(percent) + '%'}
              title={text.reset + ' (0)'}
              aria-keyshortcuts="0"
              onClick={() => controls.current?.zoom(0)}
            >
              {percent}%
            </button>
            <button
              type="button"
              className="pin-step"
              aria-label={text.zoomIn}
              title={text.zoomIn + ' (+)'}
              aria-keyshortcuts="Plus"
              onClick={() => controls.current?.zoom(1)}
            >
              <HugeiconsIcon icon={PlusSignIcon} size={18} strokeWidth={1.9} aria-hidden="true" />
            </button>
            <span className="pin-divider" aria-hidden="true" />
          </>
        )}
        <button
          type="button"
          className="pin-close"
          data-capture-pin-close=""
          title={copy.closePin + ' (Esc)'}
          aria-label={copy.closePin}
          aria-keyshortcuts="Escape"
          onClick={close}
        >
          <HugeiconsIcon icon={Cancel01Icon} size={18} strokeWidth={1.9} aria-hidden="true" />
        </button>
      </div>
    </main>
  )
}
