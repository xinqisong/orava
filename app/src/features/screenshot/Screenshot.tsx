import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { CaptureEditor } from './CaptureEditor'
import { screenshotCopy } from './screenshotCopy'
import { type CaptureSession, screenshot } from './screenshotIpc'

export function Screenshot() {
  const source = useRef<HTMLImageElement>(null)
  const closed = useRef(false)
  const notified = useRef<string | null>(null)
  const [session, setSession] = useState<CaptureSession | null>(null)
  const [bitmap, setBitmap] = useState<HTMLImageElement | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [retired, setRetired] = useState(false)
  const ready = Boolean(bitmap),
    failed = Boolean(error)
  const language = screenshotCopy()
  const { copy, locale } = language
  useEffect(() => {
    let active = true
    void screenshot
      .session()
      .then((meta) => {
        if (!active || closed.current) return
        if (meta) setSession(meta)
        else setError(copy.noSession)
      })
      .catch(() => {
        if (active && !closed.current) setError(copy.noSession)
      })
    const release = () => source.current?.removeAttribute('src')
    window.addEventListener('pagehide', release)
    return () => {
      active = false
      window.removeEventListener('pagehide', release)
      release()
    }
  }, [copy.noSession])
  useLayoutEffect(() => {
    document.documentElement.lang = locale
  }, [locale])
  useLayoutEffect(() => {
    const id = session?.id
    if (!id || (!ready && !failed)) return
    let cancelled = false
    const notify = () => {
      if (cancelled || closed.current || notified.current === id) return
      notified.current = id
      void screenshot.ready(id).catch(() => {
        if (!closed.current && !failed) setError(copy.noSession)
      })
    }
    if (failed) {
      notify()
      return () => {
        cancelled = true
      }
    }
    // 窗口已以透明状态显示，等待两帧 rAF 确保首帧 GPU 合成提交后再显形，并设 120ms 超时兜底。
    let firstFrame = 0
    let secondFrame = 0
    const fallbackTimer = window.setTimeout(notify, 120)
    firstFrame = window.requestAnimationFrame(() => {
      secondFrame = window.requestAnimationFrame(() => {
        window.clearTimeout(fallbackTimer)
        notify()
      })
    })
    return () => {
      cancelled = true
      window.clearTimeout(fallbackTimer)
      if (firstFrame) window.cancelAnimationFrame(firstFrame)
      if (secondFrame) window.cancelAnimationFrame(secondFrame)
    }
  }, [session?.id, ready, failed, copy.noSession])
  const finish = useCallback(() => {
    closed.current = true
    source.current?.removeAttribute('src')
    setBitmap(null)
    setSession(null)
    setRetired(true)
  }, [])
  const cancel = useCallback(() => {
    if (closed.current) return
    finish()
    void screenshot.cancel().catch(() => {
      closed.current = false
      setRetired(false)
      setError(copy.closeFailed)
    })
  }, [copy.closeFailed, finish])
  useEffect(() => {
    if (bitmap && !error) return
    const key = (e: KeyboardEvent) => {
      if (e.key === 'Escape') cancel()
    }
    window.addEventListener('keydown', key)
    return () => {
      window.removeEventListener('keydown', key)
    }
  }, [bitmap, error, cancel])
  if (retired) return null
  return (
    <main
      className="capture-window"
      aria-label={copy.title}
      onContextMenu={(e) => {
        e.preventDefault()
      }}
    >
      {session && !error ? (
        <img
          ref={source}
          className="capture-source"
          crossOrigin="anonymous"
          alt=""
          src={session.imageUrl}
          draggable={false}
          onLoad={(event) => {
            const img = event.currentTarget
            const expectedWidth = session.width
            const expectedHeight = session.height
            void img
              .decode()
              .catch(() => undefined)
              .then(() => {
                if (closed.current || source.current !== img) return
                if (img.naturalWidth !== expectedWidth || img.naturalHeight !== expectedHeight)
                  setError(copy.loadFailed)
                else setBitmap(img)
              })
          }}
          onError={() => {
            if (!closed.current) setError(copy.loadFailed)
          }}
        />
      ) : null}
      {session && bitmap && !error ? (
        <CaptureEditor
          image={session}
          source={bitmap}
          language={language}
          onCancel={cancel}
          onFinished={finish}
        />
      ) : (
        <div
          className="capture-status"
          data-capture-stage={error ? 'error' : 'loading'}
          role={error ? 'alert' : 'status'}
        >
          {error ?? copy.loading}
          <button className="capture-button" type="button" onClick={cancel}>
            {copy.cancel}
          </button>
        </div>
      )}
    </main>
  )
}
