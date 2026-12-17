import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { afterPaint, decodeCapture } from './captureReady'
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
  const language = screenshotCopy()
  const { copy, locale } = language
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
    let active = true
    void screenshot
      .session()
      .then((meta) => {
        if (!active || closed.current) return
        if (meta) setSession(meta)
        else cancel()
      })
      .catch(() => {
        if (active && !closed.current) cancel()
      })
    const release = () => source.current?.removeAttribute('src')
    window.addEventListener('pagehide', cancel)
    return () => {
      active = false
      window.removeEventListener('pagehide', cancel)
      release()
    }
  }, [cancel])
  useLayoutEffect(() => {
    document.documentElement.lang = locale
  }, [locale])
  useLayoutEffect(() => {
    const img = source.current
    if (!session || !img) return
    return decodeCapture(img, (ok) => {
      if (closed.current || source.current !== img) return
      if (!ok || img.naturalWidth !== session.width || img.naturalHeight !== session.height) {
        cancel()
        return
      }
      setBitmap(img)
    })
  }, [session, cancel])
  useLayoutEffect(() => {
    if (!session || !bitmap) return
    const { id } = session
    return afterPaint(() => {
      if (closed.current || notified.current === id) return
      notified.current = id
      void screenshot.ready(id).catch(() => {
        if (source.current === bitmap) cancel()
      })
    })
  }, [session, bitmap, cancel])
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
