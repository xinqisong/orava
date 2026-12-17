import {
  Cancel01Icon,
  Copy01Icon,
  PinIcon,
  Settings01Icon,
  ArrowExpand01Icon,
} from '@hugeicons/core-free-icons'
import { HugeiconsIcon, type IconSvgElement } from '@hugeicons/react'
import { listen } from '@tauri-apps/api/event'
import { useCallback, useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { clipThumbnailUrl } from '@/features/clips/clipImageUrl'
import { commands, type ClipSummaryDto_Serialize as Clip, type DockAction } from '@/lib/ipc'
import {
  onSettingsChanged,
  onClipsChanged,
  onClipsUpdated,
  onClipsRemoved,
  onClipsCleared,
  onClipsRestored,
  onClipsSensitiveChanged,
  onClipBlobArrived,
} from '@/lib/events'
import { useSettingsStore } from '@/stores/settings'
import {
  visibility,
  hoverTimers,
  dragDistance,
  display,
  pasteArgs,
  outcome,
  query,
  type Filter,
} from './logic'
import './dock.css'

const native = '__TAURI_INTERNALS__' in window
export function Dock() {
  const { t } = useTranslation()
  const s = useSettingsStore((x) => x.settings)
  const [anchor, setAnchor] = useState<number | null>(null)
  const [menu, setMenu] = useState(false)
  const [hint, setHint] = useState(false)
  const [pin, setPin] = useState(false)
  const [note, setNote] = useState('')
  const [busy, setBusy] = useState(false)
  const [filter, setFilter] = useState<Filter>('recent')
  const [items, setItems] = useState<Clip[] | null>(null)
  const start = useRef<number | null>(null)
  const inside = useRef(false)
  const open = anchor !== null
  const [timers] = useState(() =>
    hoverTimers(
      () => void resize(true),
      () => void resize(false),
    ),
  )
  const notice = useRef(0)
  function message(key: string) {
    setNote(key)
    clearTimeout(notice.current)
    notice.current = window.setTimeout(() => {
      setNote('')
    }, 2000)
  }
  function fail() {
    message('error')
  }
  const layout = useCallback(
    (y: number | null) => {
      setAnchor(y)
      if (y === null) {
        setMenu(false)
        setPin(false)
        setItems(null)
        setNote('')
        timers.cancel()
      }
    },
    [timers],
  )
  async function resize(expand: boolean, context = false) {
    timers.cancel()
    try {
      const next = native ? await commands.edgeDockExpand(expand) : expand ? 240 : null
      layout(next)
      setMenu(next !== null && context)
      if (next !== null && !inside.current) timers.leave(false)
    } catch {
      fail()
    }
  }
  useEffect(() => {
    const store = useSettingsStore.getState()
    void store.load()
    const offs = [
      onSettingsChanged((next) => {
        store.applyExternal(next)
        if (next.edgeDockEnabled) setHint(false)
      }),
    ]
    if (native)
      offs.push(
        listen<number | null>('dock_layout', (ev) => {
          layout(ev.payload)
        }),
        listen('dock_hint', () => {
          setHint(true)
        }),
      )
    return () => {
      timers.cancel()
      clearTimeout(notice.current)
      for (const off of offs)
        void off.then((fn) => {
          fn()
        })
    }
  }, [timers, layout])
  useEffect(() => {
    if (!open || menu) return
    let request = 0
    function reload() {
      const id = ++request
      void commands.clipsPage(...query(filter)).then(
        (page) => {
          if (request === id) setItems(page.items.slice(0, 20))
        },
        () => {
          if (request === id) {
            setItems([])
            setNote('error')
          }
        },
      )
    }
    reload()
    const offs = [
      onClipsChanged(reload),
      onClipsUpdated(reload),
      onClipsRemoved(reload),
      onClipsCleared(reload),
      onClipsRestored(reload),
      onClipsSensitiveChanged(() => {
        setItems(null)
        reload()
      }),
      onClipBlobArrived(() => {
        setItems(null)
        reload()
      }),
    ]
    return () => {
      request++
      for (const off of offs)
        void off.then((fn) => {
          fn()
        })
    }
  }, [open, filter, menu, s.showSensitivePreviews])
  useEffect(() => {
    if (open && !inside.current && !busy && !note && !pin) timers.leave(false)
  }, [busy, note, open, pin, timers])
  async function action(a: DockAction) {
    try {
      await commands.edgeDockAction(a)
      if (a === 'disable') {
        setHint(true)
        layout(null)
      } else if (a === 'hide') layout(null)
      else await resize(false)
    } catch {
      fail()
    }
  }
  async function paste(id: string, shift: boolean, copy = false) {
    if (busy) return
    timers.cancel()
    setBusy(true)
    try {
      const result = await commands.edgeDockPaste(...pasteArgs(id, shift, copy))
      const next = outcome(result, pin, copy)
      if (next === 'close') await resize(false)
      else if (next !== 'stay') message(next)
    } catch {
      fail()
    } finally {
      setBusy(false)
    }
  }
  function button(icon: IconSvgElement, key: string, run: () => void, pressed?: boolean) {
    const title = t('dock.' + key)
    return (
      <button title={title} aria-label={title} disabled={busy} aria-pressed={pressed} onClick={run}>
        <HugeiconsIcon icon={icon} size={17} strokeWidth={1.9} />
      </button>
    )
  }
  const state = display(s.edgeDockEnabled ?? true, s.paused, false, false)
  if (visibility(state.visible, hint) === 'restore')
    return <aside role="status">{t('dock.restore')}</aside>
  if (!state.visible) return null
  return (
    <main
      data-edge={s.edgeDockEdge}
      data-style={s.edgeDockStyle}
      data-open={open}
      onPointerEnter={(e) => {
        inside.current = true
        timers.enter(
          s.edgeDockHoverDelayMs ?? 250,
          open || !!(e.buttons & 1) || start.current !== null,
        )
      }}
      onPointerLeave={() => {
        inside.current = false
        timers.leave(!open || pin || busy || !!note || start.current !== null)
      }}
    >
      <button
        className="handle"
        title={t('dock.drag')}
        aria-label={t('dock.title')}
        data-muted={state.muted}
        data-style={open ? 'squirrel' : s.edgeDockStyle}
        style={{ top: anchor ?? '50%' }}
        onContextMenu={(e) => {
          e.preventDefault()
          void resize(true, true)
        }}
        onPointerDown={(e) => {
          timers.cancel()
          if (e.button === 0) {
            start.current = e.screenY
            e.currentTarget.setPointerCapture(e.pointerId)
          }
        }}
        onLostPointerCapture={() => {
          start.current = null
        }}
        onPointerUp={(e) => {
          if (start.current === null) return
          const delta = dragDistance(start.current, e.screenY)
          start.current = null
          if (delta) void commands.edgeDockDrag(delta).catch(fail)
          else if (open && menu) setMenu(false)
        }}
      >
        <i />
      </button>
      {open && (
        <section>
          <header>
            <i />
            Orava
            <span />
            {button(
              PinIcon,
              pin ? 'unpin' : 'pin',
              () => {
                setPin(!pin)
              },
              pin,
            )}
            {button(Settings01Icon, 'settings', () => void action('settings'))}
            {button(
              ArrowExpand01Icon,
              'panel',
              () =>
                void resize(false)
                  .then(() => commands.panelShow())
                  .catch(fail),
            )}
            {button(Cancel01Icon, 'disable', () => void action('disable'))}
          </header>
          {menu ? (
            <div className="actions">
              {(['hide', 'switch', 'settings', 'disable'] as const).map((a) => (
                <button key={a} onClick={() => void action(a)}>
                  {t('dock.' + a)}
                </button>
              ))}
            </div>
          ) : (
            <>
              <nav>
                {(['recent', 'pinned', 'image'] as const).map((k) => (
                  <button
                    key={k}
                    aria-pressed={k === filter}
                    onClick={() => {
                      if (k !== filter) {
                        setItems(null)
                        setFilter(k)
                      }
                    }}
                  >
                    {t('dock.' + k)}
                  </button>
                ))}
              </nav>
              <div className="history">
                {items?.length ? (
                  items.map((item) => {
                    const masked = display(
                      true,
                      s.paused,
                      item.sensitive,
                      s.showSensitivePreviews ?? false,
                    ).masked
                    return (
                      <article key={item.id}>
                        <button
                          className="paste"
                          disabled={busy}
                          onClick={(e) => void paste(item.id, e.shiftKey)}
                        >
                          {!masked && item.kind === 'image' && (
                            <img
                              loading="lazy"
                              src={clipThumbnailUrl(item.id)}
                              alt=""
                              onError={(e) => {
                                e.currentTarget.hidden = true
                              }}
                            />
                          )}
                          <span>
                            {masked
                              ? t('dock.masked')
                              : item.previewText ||
                                (item.kind === 'image' ? t('dock.image') : t('dock.blank'))}
                          </span>
                        </button>
                        {button(Copy01Icon, 'copy', () => void paste(item.id, false, true))}
                        {button(
                          PinIcon,
                          item.pinned ? 'unpin' : 'pin',
                          () => void commands.clipsSetPinned(item.id, !item.pinned).catch(fail),
                          item.pinned,
                        )}
                      </article>
                    )
                  })
                ) : (
                  <p>{t(items ? 'dock.empty' : 'dock.loading')}</p>
                )}
              </div>
            </>
          )}
          <footer role="status">{t('dock.' + (note || (busy ? 'loading' : 'desc')))}</footer>
        </section>
      )}
    </main>
  )
}
