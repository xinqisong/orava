import { ArrowExpand01Icon, Cancel01Icon, Settings01Icon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { animate, motion, useReducedMotion } from 'motion/react'
import { type CSSProperties, useCallback, useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton, GlassCard, GlassTabs } from '@/components/glass'
import { authorizeGlassTuning } from '@/components/glass/tuning'
import { Skeleton } from '@/components/ui/Skeleton'
import { dockSizeVariables, isDockFloating } from '@/lib/edgeDock'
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
  type DockLayoutPayload,
} from '@/lib/events'
import {
  commands,
  type ClipSummaryDto_Serialize as Clip,
  type DockAction,
  type DockSurfaceMode,
} from '@/lib/ipc'
import { useSettingsStore } from '@/stores/settings'
import { DockClipItem } from './DockClipItem'
import {
  BROWSER_PREVIEW_ANCHOR,
  CLOSE_FADE_MS,
  LEAVE_FADE_DELAY_MS,
  NOTICE_DURATION_MS,
  drawerRefreshTimer,
  menuLeaveTimer,
  outcome,
  resolveClipQuery,
  resolveDockSwitchLabelKey,
  resolveDockViewState,
  resolveFloatingExpandEdge,
  resolvePasteParams,
  visibility,
  type Filter,
} from './logic'
import './dock.css'

const SKELETON_ROWS = [0, 1, 2, 3] as const

function blurActiveElement() {
  const active = document.activeElement
  if (active instanceof HTMLElement && document.contains(active)) {
    active.blur()
  }
}

export function Dock() {
  const { t } = useTranslation()
  const loaded = useSettingsStore((state) => state.loaded)
  const edgeDockEnabled = useSettingsStore((state) => state.settings.edgeDockEnabled ?? true)
  const edgeDockEdge = useSettingsStore((state) => state.settings.edgeDockEdge ?? 'right')
  const edgeDockSize = useSettingsStore((state) => state.settings.edgeDockSize)
  const edgeDockStyle = useSettingsStore((state) => state.settings.edgeDockStyle ?? 'squirrel')
  const edgeDockFloatX = useSettingsStore((state) => state.settings.edgeDockFloatX ?? null)
  const edgeDockFloatY = useSettingsStore((state) => state.settings.edgeDockFloatY ?? null)
  const paused = useSettingsStore((state) => state.settings.paused)
  const showSensitivePreviews = useSettingsStore(
    (state) => state.settings.showSensitivePreviews ?? false,
  )

  const surface = useRef<HTMLDivElement>(null)
  const reducedMotion = useReducedMotion()
  const [closing, setClosing] = useState(false)
  const [anchor, setAnchor] = useState<number | null>(null)
  const [layoutMeta, setLayoutMeta] = useState<Pick<DockLayoutPayload, 'floating' | 'edge'> | null>(
    null,
  )
  const [surfaceMode, setSurfaceMode] = useState<DockSurfaceMode>('collapsed')
  const [hovered, setHovered] = useState(false)
  const [restoreHint, setRestoreHint] = useState(false)
  const [statusKey, setStatusKey] = useState('')
  const [busy, setBusy] = useState(false)
  const [filter, setFilter] = useState<Filter>('recent')
  const [items, setItems] = useState<Clip[] | null>(null)
  const [dragState, setDragState] = useState<DockDragPayload | null>(null)

  const draggingRef = useRef(false)
  const pointerInsideRef = useRef(false)
  const noticeTimerRef = useRef(0)
  const surfaceSeqRef = useRef(0)
  const fadeControlRef = useRef<ReturnType<typeof animate> | null>(null)
  const timersRef = useRef<ReturnType<typeof menuLeaveTimer> | null>(null)

  const open = anchor !== null && surfaceMode !== 'collapsed'
  const settingsFloating = isDockFloating(edgeDockFloatX, edgeDockFloatY)
  const fallbackFloatingEdge =
    settingsFloating && typeof edgeDockFloatX === 'number'
      ? resolveFloatingExpandEdge(edgeDockFloatX)
      : edgeDockEdge
  const effectiveFloating = dragState?.dragging
    ? dragState.floating
    : open && layoutMeta
      ? layoutMeta.floating
      : settingsFloating
  const effectiveEdge = dragState?.dragging
    ? dragState.edge
    : open && layoutMeta
      ? layoutMeta.edge
      : fallbackFloatingEdge

  const showNotice = useCallback((key: string) => {
    setStatusKey(key)
    clearTimeout(noticeTimerRef.current)
    noticeTimerRef.current = window.setTimeout(() => {
      setStatusKey('')
    }, NOTICE_DURATION_MS)
  }, [])

  const showError = useCallback(() => {
    showNotice('error')
  }, [showNotice])

  const cancelFade = useCallback(() => {
    surfaceSeqRef.current += 1
    fadeControlRef.current?.stop()
    fadeControlRef.current = null
    if (surface.current) {
      void animate(surface.current, { opacity: 1 }, { duration: 0 })
    }
  }, [])

  const applyLayout = useCallback((payload: DockLayoutPayload, nextMode?: DockSurfaceMode) => {
    setAnchor(payload.anchor)
    setLayoutMeta({ floating: payload.floating, edge: payload.edge })
    if (payload.anchor === null) {
      setSurfaceMode('collapsed')
      setHovered(false)
      pointerInsideRef.current = false
      setItems(null)
      setStatusKey('')
      timersRef.current?.cancel()
      blurActiveElement()
    } else if (nextMode) {
      setSurfaceMode(nextMode)
    }
  }, [])

  const resize = useCallback(
    async (mode: DockSurfaceMode) => {
      if (mode !== 'collapsed') {
        cancelFade()
        timersRef.current?.cancel()
      }
      try {
        const nextLayout: DockLayoutPayload = isTauriEnvironment()
          ? await commands.edgeDockExpand(mode)
          : {
              anchor:
                mode === 'drawer'
                  ? BROWSER_PREVIEW_ANCHOR.drawer
                  : mode === 'menu'
                    ? BROWSER_PREVIEW_ANCHOR.menu
                    : null,
              floating: settingsFloating,
              edge: fallbackFloatingEdge,
            }
        applyLayout(nextLayout, nextLayout.anchor !== null ? mode : 'collapsed')
        if (mode === 'menu' && nextLayout.anchor !== null && !pointerInsideRef.current) {
          timersRef.current?.leave(false)
        }
      } catch {
        timersRef.current?.cancel()
        if (surface.current) void animate(surface.current, { opacity: 1 }, { duration: 0 })
        showError()
      }
    },
    [applyLayout, cancelFade, fallbackFloatingEdge, settingsFloating, showError],
  )

  useEffect(() => {
    const timers = menuLeaveTimer(() => void resize('collapsed'), setClosing)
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
      .catch(() => {
        console.warn('Unable to authorize edge dock glass tuning')
      })

    const resetHover = () => {
      pointerInsideRef.current = false
      setHovered(false)
    }
    window.addEventListener('blur', resetHover)
    window.addEventListener('pointercancel', resetHover)

    const unlisteners = [
      onSettingsChanged((next) => {
        store.applyExternal(next)
        if (next.edgeDockEnabled) setRestoreHint(false)
      }),
      onDockLayout((payload) => {
        applyLayout(payload)
      }),
      onDockDrag((payload) => {
        setHovered(false)
        pointerInsideRef.current = false
        setDragState(payload.dragging ? payload : null)
      }),
      onDockHint(() => {
        if (!useSettingsStore.getState().settings.edgeDockEnabled) setRestoreHint(true)
      }),
    ]
    return () => {
      window.removeEventListener('blur', resetHover)
      window.removeEventListener('pointercancel', resetHover)
      timersRef.current?.cancel()
      fadeControlRef.current?.stop()
      fadeControlRef.current = null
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
    let active = true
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
    const refresh = drawerRefreshTimer(reload, () => {
      setItems(null)
    })
    function schedule() {
      if (!active) return
      requestSeq++
      refresh.schedule()
    }
    const unlisteners = [
      onClipsChanged(schedule),
      onClipsUpdated(schedule),
      onClipsRemoved(schedule),
      onClipsCleared(schedule),
      onClipsRestored(schedule),
      onClipsSensitiveChanged(() => {
        refresh.sensitive()
      }),
      onClipBlobArrived(() => {
        if (!active) return
        // 重新挂载此前加载失败后被隐藏的缩略图。
        requestSeq++
        refresh.maskAndSchedule()
      }),
    ]
    reload()
    return () => {
      active = false
      requestSeq++
      refresh.dispose()
      for (const unlisten of unlisteners) {
        void unlisten
          .then((fn) => {
            fn()
          })
          .catch(() => {})
      }
    }
  }, [anchor, filter, showSensitivePreviews, surfaceMode])

  useEffect(() => {
    if (surfaceMode === 'menu' && open && !pointerInsideRef.current && !busy && !statusKey) {
      timersRef.current?.leave(false)
    }
  }, [busy, open, statusKey, surfaceMode])

  // 主动收起不经过移出缓冲，等外壳淡出后再把原生窗口缩回热区；若中途被新展开打断则中止。
  async function closeSurface() {
    setHovered(false)
    pointerInsideRef.current = false
    timersRef.current?.cancel()
    const seq = ++surfaceSeqRef.current
    fadeControlRef.current?.stop()
    fadeControlRef.current = null
    const node = surface.current
    if (node && !reducedMotion) {
      const anim = animate(node, { opacity: 0 }, { duration: CLOSE_FADE_MS / 1000 })
      fadeControlRef.current = anim
      await anim
      if (fadeControlRef.current === anim) fadeControlRef.current = null
      if (surfaceSeqRef.current !== seq || node !== surface.current) return
    }
    await resize('collapsed')
  }

  async function runAction(dockAction: DockAction) {
    try {
      if (dockAction === 'switch') {
        await closeSurface()
        await commands.edgeDockAction(dockAction)
        return
      }
      await commands.edgeDockAction(dockAction)
      if (dockAction === 'disable' && !useSettingsStore.getState().settings.edgeDockEnabled) {
        setRestoreHint(true)
      }
      applyLayout({ anchor: null, floating: settingsFloating, edge: fallbackFloatingEdge })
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
      const next = outcome(result, copyOnly)
      if (next !== 'stay') showNotice(next)
    } catch {
      showError()
    } finally {
      setBusy(false)
    }
  }

  function togglePin(id: string, nextPinned: boolean) {
    void commands.clipsSetPinned(id, nextPinned).catch(showError)
  }

  async function startNativeDrag() {
    if (draggingRef.current) return
    const modeAtStart = surfaceMode
    draggingRef.current = true
    setHovered(false)
    pointerInsideRef.current = false
    timersRef.current?.cancel()
    try {
      const moved = isTauriEnvironment() ? await commands.edgeDockDragStart() : false
      if (!moved) {
        if (modeAtStart === 'collapsed') {
          await resize('drawer')
        } else if (modeAtStart === 'menu') {
          await closeSurface()
        }
      }
    } catch {
      showError()
    } finally {
      draggingRef.current = false
      setHovered(false)
      pointerInsideRef.current = false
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
  if (!loaded || !viewState.visible) return null

  return (
    <main
      style={open ? undefined : (dockSizeVariables(edgeDockSize) as CSSProperties)}
      data-edge={effectiveEdge}
      data-floating={effectiveFloating ? 'true' : 'false'}
      data-style={edgeDockStyle}
      data-open={open}
      data-closing={closing || undefined}
      onKeyDown={(event) => {
        if (event.key === 'Escape' && open) void closeSurface()
      }}
      data-mode={surfaceMode}
      data-hovered={hovered ? 'true' : undefined}
      data-dragging={dragState?.dragging ? 'true' : undefined}
      onContextMenu={(event) => {
        event.preventDefault()
      }}
      onPointerEnter={() => {
        pointerInsideRef.current = true
        setHovered(true)
        timersRef.current?.cancel()
      }}
      onPointerLeave={() => {
        pointerInsideRef.current = false
        setHovered(false)
        blurActiveElement()
        if (surfaceMode === 'menu' && open) {
          timersRef.current?.leave(busy || !!statusKey || draggingRef.current)
        }
      }}
    >
      {surfaceMode !== 'drawer' && (
        <button
          type="button"
          className="handle"
          title={t('dock.drag')}
          aria-label={t('dock.title')}
          aria-expanded={open}
          onClick={(event) => {
            if (event.detail === 0) {
              void (open ? closeSurface() : resize('drawer'))
            }
          }}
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
      )}

      {surfaceMode === 'collapsed' && (
        <button
          type="button"
          className="handle-close"
          title={t('dock.disable')}
          aria-label={t('dock.disable')}
          onPointerDown={(event) => {
            event.stopPropagation()
          }}
          onClick={(event) => {
            event.stopPropagation()
            void runAction('disable')
          }}
        >
          <span className="handle-close-dot" aria-hidden="true">
            <HugeiconsIcon icon={Cancel01Icon} size={8} strokeWidth={1.9} />
          </span>
        </button>
      )}

      {open && (
        <motion.div
          ref={surface}
          className="dock-surface"
          initial={false}
          animate={{ opacity: closing && !reducedMotion ? 0 : 1 }}
          transition={{
            duration: reducedMotion ? 0 : CLOSE_FADE_MS / 1000,
            delay: closing && !reducedMotion ? LEAVE_FADE_DELAY_MS / 1000 : 0,
          }}
        >
          {surfaceMode === 'menu' && (
            <GlassCard surface="shell" className="dock-shell dock-menu-shell">
              <section
                className="context-menu"
                role="menu"
                aria-label={t('dock.title')}
                onKeyDown={(event) => {
                  const step = event.key === 'ArrowDown' ? 1 : event.key === 'ArrowUp' ? -1 : 0
                  if (!step) return
                  event.preventDefault()
                  const buttons = Array.from(event.currentTarget.querySelectorAll('button'))
                  const index = buttons.findIndex((button) => button === event.target)
                  buttons[(index + step + buttons.length) % buttons.length]?.focus()
                }}
              >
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
                      {dockAction === 'switch'
                        ? t(resolveDockSwitchLabelKey(settingsFloating, edgeDockEdge))
                        : t('dock.' + dockAction)}
                    </GlassButton>
                  ))}
                </div>
              </section>
            </GlassCard>
          )}

          {surfaceMode === 'drawer' && (
            <GlassCard surface="shell" className="dock-shell dock-drawer-shell">
              <section className="dock-drawer">
                <header
                  className="dock-header"
                  title={t('dock.dragHeader')}
                  onPointerDown={(event) => {
                    if (event.button !== 0) return
                    if ((event.target as HTMLElement | null)?.closest('button')) return
                    void startNativeDrag()
                  }}
                >
                  <i className="dock-brand-icon" aria-hidden="true" />
                  <span className="dock-brand-title">Orava</span>
                  <span className="dock-header-spacer" />
                  <GlassButton
                    type="button"
                    size="icon"
                    variant="ghost"
                    className="dock-header-btn"
                    title={t('dock.panel')}
                    aria-label={t('dock.panel')}
                    disabled={busy}
                    onPointerDown={(event) => {
                      event.stopPropagation()
                    }}
                    onClick={() =>
                      void closeSurface()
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
                    title={t('settings.title')}
                    aria-label={t('settings.title')}
                    disabled={busy}
                    onPointerDown={(event) => {
                      event.stopPropagation()
                    }}
                    onClick={() =>
                      void closeSurface()
                        .then(() => commands.settingsOpen())
                        .catch(showError)
                    }
                  >
                    <HugeiconsIcon icon={Settings01Icon} size={15} strokeWidth={1.9} />
                  </GlassButton>
                  <GlassButton
                    type="button"
                    size="icon"
                    variant="ghost"
                    className="dock-header-btn"
                    title={t('dock.collapse')}
                    aria-label={t('dock.collapse')}
                    disabled={busy}
                    onPointerDown={(event) => {
                      event.stopPropagation()
                    }}
                    onClick={() => void closeSurface()}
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
                        <div key={row} className="skeleton-card lg-card lg-dom lg-clip">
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
                        <DockClipItem
                          key={item.id}
                          item={item}
                          masked={masked}
                          busy={busy}
                          onPaste={(id, shiftKey, copyOnly) => {
                            void pasteClip(id, shiftKey, copyOnly)
                          }}
                          onTogglePin={togglePin}
                        />
                      )
                    })
                  ) : (
                    <p className="dock-empty">{t('dock.empty')}</p>
                  )}
                </div>

                <footer role="status">
                  {t('dock.' + (statusKey || (busy ? 'loading' : 'desc')))}
                </footer>
              </section>
            </GlassCard>
          )}
        </motion.div>
      )}
    </main>
  )
}
