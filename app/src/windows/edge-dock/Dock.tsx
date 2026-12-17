import { ArrowExpand01Icon, Cancel01Icon, Copy01Icon, PinIcon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon, type IconSvgElement } from '@hugeicons/react'
import { useCallback, useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Skeleton } from '@/components/ui/Skeleton'
import { clipThumbnailUrl } from '@/features/clips/clipImageUrl'
import {
  isTauriEnvironment,
  onClipBlobArrived,
  onClipsChanged,
  onClipsCleared,
  onClipsRemoved,
  onClipsRestored,
  onClipsSensitiveChanged,
  onClipsUpdated,
  onDockHint,
  onDockLayout,
  onSettingsChanged,
} from '@/lib/events'
import {
  commands,
  type ClipSummaryDto_Serialize as Clip,
  type DockAction,
  type DockSurfaceMode,
} from '@/lib/ipc'
import { useSettingsStore } from '@/stores/settings'
import {
  hoverTimers,
  outcome,
  resolveClipQuery,
  resolveDockViewState,
  resolvePasteParams,
  visibility,
  type Filter,
} from './logic'
import './dock.css'

const SKELETON_ROWS = [0, 1, 2, 3] as const

function DockIconButton({
  icon,
  title,
  disabled,
  pressed,
  onClick,
}: {
  icon: IconSvgElement
  title: string
  disabled: boolean
  pressed?: boolean
  onClick: () => void
}) {
  return (
    <button
      type="button"
      title={title}
      aria-label={title}
      disabled={disabled}
      aria-pressed={pressed}
      onClick={onClick}
    >
      <HugeiconsIcon icon={icon} size={17} strokeWidth={1.9} />
    </button>
  )
}

export function Dock() {
  const { t } = useTranslation()
  const edgeDockEnabled = useSettingsStore((state) => state.settings.edgeDockEnabled ?? true)
  const edgeDockEdge = useSettingsStore((state) => state.settings.edgeDockEdge ?? 'right')
  const edgeDockStyle = useSettingsStore((state) => state.settings.edgeDockStyle ?? 'squirrel')
  const edgeDockHoverDelayMs = useSettingsStore(
    (state) => state.settings.edgeDockHoverDelayMs ?? 250,
  )
  const paused = useSettingsStore((state) => state.settings.paused)
  const showSensitivePreviews = useSettingsStore(
    (state) => state.settings.showSensitivePreviews ?? false,
  )

  const [anchor, setAnchor] = useState<number | null>(null)
  const [surfaceMode, setSurfaceMode] = useState<DockSurfaceMode>('collapsed')
  const [restoreHint, setRestoreHint] = useState(false)
  const [drawerPinned, setDrawerPinned] = useState(false)
  const [statusKey, setStatusKey] = useState('')
  const [busy, setBusy] = useState(false)
  const [filter, setFilter] = useState<Filter>('recent')
  const [items, setItems] = useState<Clip[] | null>(null)

  const draggingRef = useRef(false)
  const pointerInsideRef = useRef(false)
  const noticeTimerRef = useRef(0)
  const timersRef = useRef<ReturnType<typeof hoverTimers> | null>(null)

  const open = anchor !== null && surfaceMode !== 'collapsed'

  const showNotice = useCallback((key: string) => {
    setStatusKey(key)
    clearTimeout(noticeTimerRef.current)
    noticeTimerRef.current = window.setTimeout(() => {
      setStatusKey('')
    }, 2000)
  }, [])

  const showError = useCallback(() => {
    showNotice('error')
  }, [showNotice])

  const applyLayout = useCallback((nextAnchor: number | null, nextMode?: DockSurfaceMode) => {
    setAnchor(nextAnchor)
    if (nextAnchor === null) {
      setSurfaceMode('collapsed')
      setDrawerPinned(false)
      setItems(null)
      setStatusKey('')
      timersRef.current?.cancel()
    } else if (nextMode) {
      setSurfaceMode(nextMode)
    }
  }, [])

  const resize = useCallback(
    async (mode: DockSurfaceMode) => {
      timersRef.current?.cancel()
      try {
        const nextAnchor = isTauriEnvironment()
          ? await commands.edgeDockExpand(mode)
          : mode === 'drawer'
            ? 240
            : mode === 'menu'
              ? 74
              : null
        applyLayout(nextAnchor, nextAnchor !== null ? mode : 'collapsed')
        if (nextAnchor !== null && !pointerInsideRef.current) {
          timersRef.current?.leave(false)
        }
      } catch {
        showError()
      }
    },
    [applyLayout, showError],
  )

  useEffect(() => {
    const timers = hoverTimers(
      () => void resize('drawer'),
      () => void resize('collapsed'),
    )
    timersRef.current = timers
    return () => {
      timers.cancel()
      if (timersRef.current === timers) timersRef.current = null
    }
  }, [resize])

  useEffect(() => {
    const store = useSettingsStore.getState()
    void store.load()
    const unlisteners = [
      onSettingsChanged((next) => {
        store.applyExternal(next)
        if (next.edgeDockEnabled) setRestoreHint(false)
      }),
      onDockLayout((nextAnchor) => {
        applyLayout(nextAnchor)
      }),
      onDockHint(() => {
        setRestoreHint(true)
      }),
    ]
    return () => {
      timersRef.current?.cancel()
      clearTimeout(noticeTimerRef.current)
      for (const unlisten of unlisteners) {
        void unlisten.then((fn) => {
          fn()
        })
      }
    }
  }, [applyLayout])

  useEffect(() => {
    if (surfaceMode !== 'drawer' || anchor === null) return
    let requestSeq = 0
    function reload() {
      const id = ++requestSeq
      const query = resolveClipQuery(filter)
      void commands.clipsPage(query.cursor, query.limit, query.kind, query.pinnedOnly).then(
        (page) => {
          if (requestSeq === id) setItems(page.items.slice(0, 20))
        },
        () => {
          if (requestSeq === id) {
            setItems([])
            setStatusKey('error')
          }
        },
      )
    }
    reload()
    const unlisteners = [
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
      requestSeq++
      for (const unlisten of unlisteners) {
        void unlisten.then((fn) => {
          fn()
        })
      }
    }
  }, [anchor, filter, showSensitivePreviews, surfaceMode])

  useEffect(() => {
    if (open && !pointerInsideRef.current && !busy && !statusKey && !drawerPinned) {
      timersRef.current?.leave(false)
    }
  }, [busy, drawerPinned, open, statusKey])

  async function runAction(dockAction: DockAction) {
    try {
      await commands.edgeDockAction(dockAction)
      if (dockAction === 'disable') {
        setRestoreHint(true)
        applyLayout(null)
      } else if (dockAction === 'hide') {
        applyLayout(null)
      } else {
        await resize('collapsed')
      }
    } catch {
      showError()
    }
  }

  async function pasteClip(id: string, shiftKey: boolean, copyOnly = false) {
    if (busy) return
    timersRef.current?.cancel()
    setBusy(true)
    try {
      const params = resolvePasteParams(id, shiftKey, copyOnly)
      const result = await commands.edgeDockPaste(params.id, params.plainText, params.copyOnly)
      const next = outcome(result, drawerPinned, copyOnly)
      if (next === 'close') await resize('collapsed')
      else if (next !== 'stay') showNotice(next)
    } catch {
      showError()
    } finally {
      setBusy(false)
    }
  }

  async function startNativeDrag() {
    if (draggingRef.current) return
    draggingRef.current = true
    timersRef.current?.cancel()
    try {
      const moved = isTauriEnvironment() ? await commands.edgeDockDragStart() : false
      if (!moved && surfaceMode === 'menu') {
        await resize('collapsed')
      }
    } catch {
      showError()
    } finally {
      draggingRef.current = false
    }
  }

  const viewState = resolveDockViewState(edgeDockEnabled, paused, false, false)
  if (visibility(viewState.visible, restoreHint) === 'restore') {
    return <aside role="status">{t('dock.restore')}</aside>
  }
  if (!viewState.visible) return null

  return (
    <main
      data-edge={edgeDockEdge}
      data-style={edgeDockStyle}
      data-open={open}
      data-mode={surfaceMode}
      onContextMenu={(event) => {
        event.preventDefault()
      }}
      onPointerEnter={(event) => {
        pointerInsideRef.current = true
        timersRef.current?.enter(
          edgeDockHoverDelayMs,
          open || !!(event.buttons & 1) || draggingRef.current,
        )
      }}
      onPointerLeave={() => {
        pointerInsideRef.current = false
        timersRef.current?.leave(
          !open || drawerPinned || busy || !!statusKey || draggingRef.current,
        )
      }}
    >
      <button
        type="button"
        className="handle"
        title={t('dock.drag')}
        aria-label={t('dock.title')}
        data-muted={viewState.muted}
        data-style={open ? 'squirrel' : edgeDockStyle}
        style={{ top: anchor ?? '50%' }}
        onContextMenu={(event) => {
          event.preventDefault()
          event.stopPropagation()
          void resize('menu')
        }}
        onPointerDown={(event) => {
          timersRef.current?.cancel()
          if (event.button === 0) {
            void startNativeDrag()
          }
        }}
      >
        <i />
      </button>

      {open && surfaceMode === 'menu' && (
        <section className="context-menu" role="menu" aria-label={t('dock.title')}>
          <div className="actions">
            {(['hide', 'switch', 'disable'] as const).map((dockAction) => (
              <button
                key={dockAction}
                type="button"
                role="menuitem"
                onClick={() => void runAction(dockAction)}
              >
                {t('dock.' + dockAction)}
              </button>
            ))}
          </div>
        </section>
      )}

      {open && surfaceMode === 'drawer' && (
        <section>
          <header>
            <i />
            Orava
            <span />
            <DockIconButton
              icon={PinIcon}
              title={t('dock.' + (drawerPinned ? 'unpin' : 'pin'))}
              disabled={busy}
              pressed={drawerPinned}
              onClick={() => {
                setDrawerPinned((prev) => !prev)
              }}
            />
            <DockIconButton
              icon={ArrowExpand01Icon}
              title={t('dock.panel')}
              disabled={busy}
              onClick={() =>
                void resize('collapsed')
                  .then(() => commands.panelShow())
                  .catch(showError)
              }
            />
            <DockIconButton
              icon={Cancel01Icon}
              title={t('dock.disable')}
              disabled={busy}
              onClick={() => void runAction('disable')}
            />
          </header>

          <nav>
            {(['recent', 'pinned', 'image'] as const).map((nextFilter) => (
              <button
                key={nextFilter}
                type="button"
                aria-pressed={nextFilter === filter}
                onClick={() => {
                  if (nextFilter !== filter) {
                    setItems(null)
                    setFilter(nextFilter)
                  }
                }}
              >
                {t('dock.' + nextFilter)}
              </button>
            ))}
          </nav>

          <div className="history">
            {items === null ? (
              <div className="skeleton-list" role="status" aria-label={t('dock.loading')}>
                {SKELETON_ROWS.map((row) => (
                  <div key={row} className="skeleton-card">
                    <Skeleton className="h-3.5 w-3/4" />
                    <Skeleton className="mt-2 h-3 w-1/2" />
                  </div>
                ))}
              </div>
            ) : items.length ? (
              items.map((item) => {
                const masked = resolveDockViewState(
                  true,
                  paused,
                  item.sensitive,
                  showSensitivePreviews,
                ).masked
                return (
                  <article key={item.id}>
                    <button
                      type="button"
                      className="paste"
                      disabled={busy}
                      onClick={(event) => void pasteClip(item.id, event.shiftKey)}
                    >
                      {!masked && item.kind === 'image' && (
                        <img
                          loading="lazy"
                          src={clipThumbnailUrl(item.id)}
                          alt=""
                          onError={(event) => {
                            event.currentTarget.hidden = true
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
                    <DockIconButton
                      icon={Copy01Icon}
                      title={t('dock.copy')}
                      disabled={busy}
                      onClick={() => void pasteClip(item.id, false, true)}
                    />
                    <DockIconButton
                      icon={PinIcon}
                      title={t('dock.' + (item.pinned ? 'unpin' : 'pin'))}
                      disabled={busy}
                      pressed={item.pinned}
                      onClick={() =>
                        void commands.clipsSetPinned(item.id, !item.pinned).catch(showError)
                      }
                    />
                  </article>
                )
              })
            ) : (
              <p>{t('dock.empty')}</p>
            )}
          </div>

          <footer role="status">{t('dock.' + (statusKey || (busy ? 'loading' : 'desc')))}</footer>
        </section>
      )}
    </main>
  )
}
