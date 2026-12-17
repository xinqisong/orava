import {
  ArrowExpand01Icon,
  Cancel01Icon,
  ColorPickerIcon,
  Copy01Icon,
  File01Icon,
  Image01Icon,
  Link01Icon,
  PinIcon,
  SourceCodeIcon,
  TextFontIcon,
  TextIcon,
} from '@hugeicons/core-free-icons'
import { HugeiconsIcon, type IconSvgElement } from '@hugeicons/react'
import { useCallback, useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton, GlassCard, GlassTabs } from '@/components/glass'
import { authorizeGlassTuning } from '@/components/glass/tuning'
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
  onDockDrag,
  onDockHint,
  onDockLayout,
  onSettingsChanged,
  type DockDragPayload,
} from '@/lib/events'
import {
  commands,
  type ClipKindDto,
  type ClipSummaryDto_Serialize as Clip,
  type DockAction,
  type DockSurfaceMode,
} from '@/lib/ipc'
import { formatAppLabel, formatBytes, formatRelativeTime, parseLinkParts } from '@/lib/time'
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

const KIND_META: Record<ClipKindDto, { icon: IconSvgElement; colorClass: string }> = {
  text: { icon: TextIcon, colorClass: 'text-kind-text' },
  rich_text: { icon: TextFontIcon, colorClass: 'text-kind-rich' },
  link: { icon: Link01Icon, colorClass: 'text-kind-link' },
  code: { icon: SourceCodeIcon, colorClass: 'text-kind-code' },
  image: { icon: Image01Icon, colorClass: 'text-kind-image' },
  files: { icon: File01Icon, colorClass: 'text-kind-file' },
  color: { icon: ColorPickerIcon, colorClass: 'text-accent' },
}

export function Dock() {
  const { t, i18n } = useTranslation()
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
  const [dragState, setDragState] = useState<DockDragPayload | null>(null)

  const draggingRef = useRef(false)
  const pointerInsideRef = useRef(false)
  const noticeTimerRef = useRef(0)
  const timersRef = useRef<ReturnType<typeof hoverTimers> | null>(null)

  const open = anchor !== null && surfaceMode !== 'collapsed'
  const effectiveEdge = dragState?.dragging ? dragState.edge : edgeDockEdge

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
    void commands
      .appInfo()
      .then((info) => {
        authorizeGlassTuning(info.isDev)
      })
      .catch(() => {})

    const unlisteners = [
      onSettingsChanged((next) => {
        store.applyExternal(next)
        if (next.edgeDockEnabled) setRestoreHint(false)
        void commands
          .appInfo()
          .then((info) => {
            authorizeGlassTuning(info.isDev)
          })
          .catch(() => {})
      }),
      onDockLayout((nextAnchor) => {
        applyLayout(nextAnchor)
      }),
      onDockDrag((payload) => {
        setDragState(payload.dragging ? payload : null)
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
      setDragState(null)
    }
  }

  const viewState = resolveDockViewState(edgeDockEnabled, paused, false, false)
  if (visibility(viewState.visible, restoreHint) === 'restore') {
    return (
      <aside className="dock-restore" role="status">
        {t('dock.restore')}
      </aside>
    )
  }
  if (!viewState.visible) return null

  return (
    <main
      data-edge={effectiveEdge}
      data-style={edgeDockStyle}
      data-open={open}
      data-mode={surfaceMode}
      data-dragging={dragState?.dragging ? 'true' : undefined}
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
        <GlassCard surface="shell" className="dock-shell dock-menu-shell">
          <section className="context-menu" role="menu" aria-label={t('dock.title')}>
            <div className="actions">
              {(['hide', 'switch', 'disable'] as const).map((dockAction) => (
                <GlassButton
                  key={dockAction}
                  type="button"
                  role="menuitem"
                  variant="ghost"
                  size="sm"
                  className="dock-menu-item"
                  onClick={() => void runAction(dockAction)}
                >
                  {t('dock.' + dockAction)}
                </GlassButton>
              ))}
            </div>
          </section>
        </GlassCard>
      )}

      {open && surfaceMode === 'drawer' && (
        <GlassCard surface="shell" className="dock-shell dock-drawer-shell">
          <section className="dock-drawer">
            <header className="dock-header">
              <i className="dock-brand-icon" aria-hidden="true" />
              <span className="dock-brand-title">Orava</span>
              <span className="dock-header-spacer" />
              <GlassButton
                type="button"
                size="icon"
                variant="ghost"
                className="dock-header-btn"
                title={t('dock.' + (drawerPinned ? 'unpin' : 'pin'))}
                aria-label={t('dock.' + (drawerPinned ? 'unpin' : 'pin'))}
                aria-pressed={drawerPinned}
                disabled={busy}
                onClick={() => {
                  setDrawerPinned((prev) => !prev)
                }}
              >
                <HugeiconsIcon icon={PinIcon} size={15} strokeWidth={1.9} />
              </GlassButton>
              <GlassButton
                type="button"
                size="icon"
                variant="ghost"
                className="dock-header-btn"
                title={t('dock.panel')}
                aria-label={t('dock.panel')}
                disabled={busy}
                onClick={() =>
                  void resize('collapsed')
                    .then(() => commands.panelShow())
                    .catch(showError)
                }
              >
                <HugeiconsIcon icon={ArrowExpand01Icon} size={15} strokeWidth={1.9} />
              </GlassButton>
              <GlassButton
                type="button"
                size="icon"
                variant="ghost"
                className="dock-header-btn"
                title={t('dock.disable')}
                aria-label={t('dock.disable')}
                disabled={busy}
                onClick={() => void runAction('disable')}
              >
                <HugeiconsIcon icon={Cancel01Icon} size={15} strokeWidth={1.9} />
              </GlassButton>
            </header>

            <nav className="dock-nav">
              <GlassTabs
                className="dock-tabs"
                label={t('search.filter')}
                value={filter}
                items={[
                  { value: 'recent', label: t('dock.recent') },
                  { value: 'pinned', label: t('dock.pinned') },
                  { value: 'image', label: t('dock.image') },
                ]}
                onChange={(next) => {
                  if (next !== filter) {
                    setItems(null)
                    setFilter(next as Filter)
                  }
                }}
              />
            </nav>

            <div className="history" data-glass-skip="">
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
                  const meta = KIND_META[item.kind]
                  const appLabel =
                    formatAppLabel(item.sourceApp?.split(/[\\/]/).pop() ?? null) ??
                    t('card.unknownApp')
                  const relTime =
                    typeof item.sortAtMs === 'number' && Number.isFinite(item.sortAtMs)
                      ? formatRelativeTime(item.sortAtMs, i18n.language)
                      : ''
                  return (
                    <article
                      key={item.id}
                      className="dock-clip"
                      data-pinned={item.pinned ? 'true' : undefined}
                    >
                      <button
                        type="button"
                        className="paste"
                        disabled={busy}
                        onClick={(event) => void pasteClip(item.id, event.shiftKey)}
                      >
                        <div className="dock-clip-head">
                          <HugeiconsIcon
                            icon={meta.icon}
                            size={13}
                            strokeWidth={1.9}
                            className={meta.colorClass}
                          />
                          <span className="dock-clip-app">
                            {masked ? t('sensitive.masked') : appLabel}
                          </span>
                          <span className="dock-clip-meta">
                            {item.pinned ? (
                              <HugeiconsIcon
                                icon={PinIcon}
                                size={12}
                                strokeWidth={1.9}
                                className="dock-clip-pin-icon"
                              />
                            ) : null}
                            {relTime ? <span className="dock-clip-time">{relTime}</span> : null}
                          </span>
                        </div>
                        <div className="dock-clip-body">
                          {masked ? (
                            <span className="dock-clip-masked">{t('dock.masked')}</span>
                          ) : item.kind === 'color' ? (
                            <div className="dock-clip-color">
                              <span
                                className="dock-clip-swatch"
                                style={{ backgroundColor: item.previewText.trim() }}
                              />
                              <span className="dock-clip-code-val">{item.previewText.trim()}</span>
                            </div>
                          ) : item.kind === 'image' ? (
                            <div className="dock-clip-image">
                              <img
                                loading="lazy"
                                src={clipThumbnailUrl(item.id)}
                                alt=""
                                onError={(event) => {
                                  event.currentTarget.hidden = true
                                }}
                              />
                              <span className="dock-clip-image-info">
                                {item.previewText ||
                                  (typeof item.totalSize === 'number' && item.totalSize > 0
                                    ? `${t('dock.image')} · ${formatBytes(item.totalSize)}`
                                    : t('dock.image'))}
                              </span>
                            </div>
                          ) : item.kind === 'code' ? (
                            <pre className="dock-clip-code">
                              {item.previewText || t('dock.blank')}
                            </pre>
                          ) : item.kind === 'link' ? (
                            <span className="dock-clip-text">
                              {parseLinkParts(item.previewText).domain ||
                                item.previewText ||
                                t('dock.blank')}
                            </span>
                          ) : (
                            <span className="dock-clip-text">
                              {item.previewText || t('dock.blank')}
                            </span>
                          )}
                        </div>
                      </button>
                      <div className="dock-clip-actions">
                        <GlassButton
                          type="button"
                          size="icon"
                          variant="ghost"
                          className="dock-chip-btn"
                          title={t('dock.copy')}
                          aria-label={t('dock.copy')}
                          disabled={busy}
                          onClick={() => void pasteClip(item.id, false, true)}
                        >
                          <HugeiconsIcon icon={Copy01Icon} size={14} strokeWidth={1.9} />
                        </GlassButton>
                        <GlassButton
                          type="button"
                          size="icon"
                          variant="ghost"
                          className="dock-chip-btn"
                          title={t('dock.' + (item.pinned ? 'unpin' : 'pin'))}
                          aria-label={t('dock.' + (item.pinned ? 'unpin' : 'pin'))}
                          aria-pressed={item.pinned}
                          disabled={busy}
                          onClick={() =>
                            void commands.clipsSetPinned(item.id, !item.pinned).catch(showError)
                          }
                        >
                          <HugeiconsIcon icon={PinIcon} size={14} strokeWidth={1.9} />
                        </GlassButton>
                      </div>
                    </article>
                  )
                })
              ) : (
                <p className="dock-empty">{t('dock.empty')}</p>
              )}
            </div>

            <footer role="status">{t('dock.' + (statusKey || (busy ? 'loading' : 'desc')))}</footer>
          </section>
        </GlassCard>
      )}
    </main>
  )
}
