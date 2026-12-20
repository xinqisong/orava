import { AlertCircleIcon, CropIcon, PauseIcon, Settings01Icon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { AnimatePresence, motion } from 'motion/react'
import {
  type CSSProperties,
  type PointerEvent,
  useCallback,
  useEffect,
  useRef,
  useState,
} from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton } from '@/components/glass'
import { snapshot } from '@/components/glass/runtime'
import { authorizeGlassTuning } from '@/components/glass/tuning'
import { ClipStrip } from '@/features/clips/ClipStrip'
import { SensitiveClipDialog } from '@/features/clips/SensitiveClipDialog'
import { useSensitiveClips } from '@/features/clips/useSensitiveClips'
import { useClipKeyboard } from '@/features/clips/useClipKeyboard'
import { useScreenshotLauncher } from '@/features/screenshot/useScreenshotLauncher'
import { KindFilter, KindSelect } from '@/features/search/KindFilter'
import { SearchBox } from '@/features/search/SearchBox'
import {
  onClipBlobArrived,
  onClipsChanged,
  onClipsCleared,
  onClipsRemoved,
  onClipsRestored,
  onClipsSensitiveChanged,
  onClipsUpdated,
  onPanelHidden,
  onPanelShown,
  onSettingsChanged,
} from '@/lib/events'
import { commands } from '@/lib/ipc'
import { modKeyLabel } from '@/lib/time'
import { useClipsStore } from '@/stores/clips'
import { filterToQueryParams, useQueryStore } from '@/stores/query'
import { useSelectionStore } from '@/stores/selection'
import { useSettingsStore } from '@/stores/settings'
import { usePanelLayout } from '@/windows/panel/usePanelLayout'
import { createPanelVisibilityController } from '@/windows/panel/visibilityRefresh'

import '@/styles/panel.css'

export function Panel() {
  const { t } = useTranslation()
  const searchInputRef = useRef<HTMLInputElement | null>(null)
  const [shortcutError, setShortcutError] = useState<string | null>(null)
  const [screenshotSupported, setScreenshotSupported] = useState(false)

  const idsLength = useClipsStore((s) => s.ids.length)
  const moreClips = useClipsStore((s) => s.nextCursor !== null)
  const screenshotShortcut = useSettingsStore((s) => s.settings.screenshotShortcut)
  const paused = useSettingsStore((s) => s.settings.paused)
  const {
    card,
    list,
    rowGap,
    panelWidth,
    animateWidth,
    settingsReady,
    compact,
    collapsed,
    slim,
    frameRef,
    reducedMotion: prefersReducedMotion,
  } = usePanelLayout(idsLength + Number(paused))
  const toast = useSelectionStore((s) => s.toast)
  const refreshClips = useCallback(async (keepSelection = true) => {
    const { searchText: q, filter: f } = useQueryStore.getState()
    const { kind, pinnedOnly } = filterToQueryParams(f)
    await useClipsStore.getState().refresh({ query: q, kind, pinnedOnly, keepSelection })
  }, [])

  const queuedRefresh = useRef<ReturnType<typeof window.setTimeout> | null>(null)
  const cancelQueuedRefresh = useCallback(() => {
    if (queuedRefresh.current === null) return false
    window.clearTimeout(queuedRefresh.current)
    queuedRefresh.current = null
    return true
  }, [])
  const scheduleRefresh = useCallback(() => {
    useClipsStore.getState().invalidateRequests(true)
    if (queuedRefresh.current !== null) return
    queuedRefresh.current = window.setTimeout(() => {
      queuedRefresh.current = null
      void refreshClips()
    }, 80)
  }, [refreshClips])
  // 首屏或筛选查询被事件打断时，按当前筛选条件补拉，避免停留在上一组结果。
  const applyUpdated = useCallback(
    (id: string, pinned: boolean) => {
      const { pinnedOnly } = filterToQueryParams(useQueryStore.getState().filter)
      const clips = useClipsStore.getState()
      clips.applyUpdated(id, pinned, pinnedOnly)
      if (clips.refreshing || (pinnedOnly && pinned && !clips.ids.includes(id))) scheduleRefresh()
    },
    [scheduleRefresh],
  )
  const applyRemoved = useCallback(
    (id: string) => {
      const clips = useClipsStore.getState()
      clips.applyRemoved(id)
      if (clips.refreshing) scheduleRefresh()
    },
    [scheduleRefresh],
  )
  const sensitive = useSensitiveClips(refreshClips)
  const { close: closeSensitive, invalidate: invalidateSensitive } = sensitive

  const { launching, start } = useScreenshotLauncher({
    disabled: !screenshotSupported,
    beforeStart: closeSensitive,
    onError: async (error) => {
      // The native launcher has already hidden this window on capture/setup failures.
      // Don't raise the panel over a capture that another entry has already started.
      if (error === 'panelHideFailed' || error === 'captureFailed' || error === 'windowFailed') {
        await commands.panelShow().catch(() => {})
      }
      useSelectionStore.getState().showToast(t('settings.screenshot.' + error))
    },
  })

  // 初始加载设置、应用元信息与第一屏剪贴历史
  useEffect(() => {
    void useSettingsStore.getState().load()
    void commands
      .appInfo()
      .then((info) => {
        authorizeGlassTuning(info.isDev)
        setShortcutError(info.shortcutError)
        setScreenshotSupported(info.screenshotSupported)
      })
      .catch(() => {})
  }, [])

  // 列表长度变化时把选中索引收紧到合法范围
  useEffect(() => {
    useSelectionStore.getState().clampIndex(idsLength)
  }, [idsLength])

  // 订阅后端实时推送事件：新剪贴入库、置顶变更、删除、面板隐藏/呼出、设置更新
  useEffect(() => {
    const unlisteners: (() => void)[] = []
    let active = true
    const controller = createPanelVisibilityController(
      {
        scheduleRefresh,
        cancelQueuedRefresh,
        refreshNow: (keepSelection = true) => {
          void refreshClips(keepSelection)
        },
        applyUpdated,
        applyRemoved,
        bumpImageRevision: (clipIds) => {
          useClipsStore.getState().bumpImageRevision(clipIds)
        },
        applySensitivity: (id, hidden) => {
          useClipsStore
            .getState()
            .applySensitivity(id, hidden, Boolean(useQueryStore.getState().searchText.trim()))
        },
        applyPreviewPolicy: (enabled) => {
          useClipsStore.getState().applyPreviewPolicy(enabled)
        },
        clearAll: () => {
          useClipsStore.getState().clearAll()
        },
        invalidateSensitive,
        closeSensitive,
        suspendRequests: () => {
          const clips = useClipsStore.getState()
          if (!clips.refreshing && !clips.loadingMore) return false
          clips.invalidateRequests()
          return true
        },
        isListReady: () => {
          const { initialized, error } = useClipsStore.getState()
          return initialized && error === null
        },
      },
      typeof document !== 'undefined' && document.hidden,
    )
    // 查询切换也走同一可见性控制器。隐藏期间的切换只在显示时按最新条件补拉。
    const changeQuery = () => {
      useSelectionStore.getState().setActiveIndex(0)
      controller.onQueryChanged()
    }
    const unsubscribeQuery = useQueryStore.subscribe((next, previous) => {
      if (next.searchText !== previous.searchText || next.filter !== previous.filter) changeQuery()
    })
    changeQuery()
    const onVisibilityChange = () => {
      controller.onDocumentVisibilityChange(document.hidden)
    }
    document.addEventListener('visibilitychange', onVisibilityChange)
    const unsubscribePreviewPolicy = useSettingsStore.subscribe((current, previous) => {
      const enabled = current.settings.showSensitivePreviews === true
      if (enabled === (previous.settings.showSensitivePreviews === true)) return
      controller.onSensitivePreviewPolicyChanged(enabled)
    })

    const subscribe = async () => {
      const fns = await Promise.all([
        onClipsChanged(() => {
          controller.onClipsChanged()
        }),
        onClipBlobArrived(({ clipIds }) => {
          controller.onClipBlobArrived(clipIds)
        }),
        onClipsRestored(() => {
          controller.onClipsRestored()
        }),
        onClipsSensitiveChanged(({ id, sensitive: hidden }) => {
          controller.onClipsSensitiveChanged(id, hidden)
        }),
        onClipsUpdated(({ id, pinned }) => {
          controller.onClipsUpdated(id, pinned)
        }),
        onClipsRemoved(({ id }) => {
          controller.onClipsRemoved(id)
        }),
        onClipsCleared(() => {
          controller.onClipsCleared()
        }),
        onPanelHidden(() => {
          controller.onPanelHidden()
        }),
        onPanelShown(() => {
          // 重开选第一条，不能在加载到新截图后又恢复到上一次选择的 ID。
          const lightweight = snapshot().startsWith('lightweight/')
          useSelectionStore.getState().setActiveIndex(0)
          controller.onPanelShown(!lightweight)
        }),
        onSettingsChanged((next) => {
          useSettingsStore.getState().applyExternal(next)
          void commands
            .appInfo()
            .then((info) => {
              authorizeGlassTuning(info.isDev)
              setShortcutError(info.shortcutError)
              setScreenshotSupported(info.screenshotSupported)
            })
            .catch(() => {})
        }),
      ])
      if (active) {
        unlisteners.push(...fns)
      } else {
        for (const fn of fns) {
          fn()
        }
      }
    }

    void subscribe()
    return () => {
      active = false
      unsubscribeQuery()
      unsubscribePreviewPolicy()
      document.removeEventListener('visibilitychange', onVisibilityChange)
      cancelQueuedRefresh()
      for (const fn of unlisteners) {
        fn()
      }
    }
  }, [
    applyUpdated,
    applyRemoved,
    refreshClips,
    scheduleRefresh,
    cancelQueuedRefresh,
    closeSensitive,
    invalidateSensitive,
  ])

  const handlePaste = useCallback(
    (id: string, plainTextOnly: boolean) => {
      void commands
        .clipsPaste(id, plainTextOnly)
        .then((res) => {
          useSelectionStore
            .getState()
            .showToast(
              res.pasted
                ? t('toast.pasted')
                : t('toast.copiedFallback', { shortcut: `${modKeyLabel()}V` }),
            )
        })
        .catch(() => {})
    },
    [t],
  )

  const handleCopy = useCallback(
    (id: string) => {
      void commands
        .clipsCopy(id, false)
        .then(() => {
          useSelectionStore.getState().showToast(t('toast.copied'))
        })
        .catch(() => {})
    },
    [t],
  )

  const handleTogglePin = useCallback(
    (id: string) => {
      const existing = useClipsStore.getState().byId[id]
      if (!existing) {
        return
      }
      const nextPinned = !existing.pinned
      void commands
        .clipsSetPinned(id, nextPinned)
        .then(() => {
          applyUpdated(id, nextPinned)
          useSelectionStore
            .getState()
            .showToast(nextPinned ? t('toast.pinned') : t('toast.unpinned'))
        })
        .catch(() => {})
    },
    [applyUpdated, t],
  )

  const handleDelete = useCallback(
    (id: string) => {
      void commands
        .clipsDelete(id)
        .then(() => {
          applyRemoved(id)
          useSelectionStore.getState().showToast(t('toast.deleted'))
        })
        .catch(() => {})
    },
    [applyRemoved, t],
  )

  const handleHidePanel = useCallback(() => {
    closeSensitive()
    void commands.panelHide().catch(() => {})
  }, [closeSensitive])

  const handleBackdropPointerDown = useCallback(
    (event: PointerEvent<HTMLDivElement>) => {
      if (!list && event.button === 0 && event.target === event.currentTarget) {
        handleHidePanel()
      }
    },
    [handleHidePanel, list],
  )

  const handleResumeRecording = useCallback(() => {
    void useSettingsStore
      .getState()
      .save({ paused: false })
      .catch(() => {})
  }, [])

  useClipKeyboard({
    list,
    sensitiveDialogOpen: sensitive.dialog !== null,
    searchInputRef,
    onPaste: handlePaste,
    onCopy: handleCopy,
    onTogglePin: handleTogglePin,
    onDelete: handleDelete,
    onHidePanel: handleHidePanel,
  })

  // 首屏等到本机偏好确定，避免居中窗口先闪出一行横卡。
  if (!settingsReady) return null

  const panelStyle =
    !list && panelWidth !== null
      ? ({ '--panel-target-w': `${String(panelWidth)}px` } as CSSProperties)
      : undefined

  return (
    <div className="orava-panel-window" ref={frameRef} onPointerDown={handleBackdropPointerDown}>
      <main
        className="orava-panel"
        style={panelStyle}
        data-view={list ? 'list' : 'cards'}
        data-animate-width={animateWidth ? 'true' : 'false'}
        data-compact={compact}
        data-slim={slim}
        data-collapsed={collapsed}
      >
        <div className="lg-card lg-dom lg-shell orava-panel-shell">
          {shortcutError ? (
            <div className="flex items-center justify-between gap-[var(--space-2)] rounded-[var(--radius-control)] border border-danger/30 bg-surface-control px-[var(--space-3)] py-1.5 text-[length:var(--text-sm)] text-danger">
              <div className="flex items-center gap-1.5">
                <HugeiconsIcon icon={AlertCircleIcon} size={14} strokeWidth={1.9} />
                <span>{t('state.shortcutConflict', { message: shortcutError })}</span>
              </div>
              <GlassButton
                type="button"
                onClick={() => {
                  closeSensitive()
                  void commands.settingsOpen()
                }}
                variant="ghost"
                size="sm"
                className="shrink-0"
              >
                {t('settings.nav.shortcuts')}
              </GlassButton>
            </div>
          ) : null}

          <header data-tauri-drag-region className="panel-toolbar">
            <div className="panel-primary">
              <SearchBox
                list={list}
                inputRef={searchInputRef}
                onMoveToStrip={() => {
                  frameRef.current
                    ?.querySelector<HTMLElement>('[role="listbox"][aria-orientation]')
                    ?.focus({ preventScroll: true })
                }}
                onEdgeArrow={(dir) => {
                  const len = useClipsStore.getState().ids.length
                  useSelectionStore.getState().moveBy(dir, len)
                }}
              />

              {!list ? <KindFilter /> : null}
              {list ? (
                <KindSelect onPick={() => searchInputRef.current?.focus({ preventScroll: true })} />
              ) : null}
            </div>

            <div className="panel-status">
              {!collapsed && idsLength > 0 ? (
                <span>{t('search.results', { count: idsLength, more: moreClips ? '+' : '' })}</span>
              ) : null}
              {paused ? (
                <GlassButton
                  type="button"
                  onClick={handleResumeRecording}
                  aria-label={t('state.resume')}
                  size={collapsed ? 'icon' : 'sm'}
                  variant="ghost"
                  className="panel-paused"
                >
                  <HugeiconsIcon icon={PauseIcon} size={12} strokeWidth={1.9} />
                  {!collapsed ? <span>{t('state.pausedBadge')}</span> : null}
                </GlassButton>
              ) : null}

              {screenshotSupported ? (
                <GlassButton
                  type="button"
                  title={
                    launching
                      ? t('settings.screenshot.starting')
                      : [t('settings.screenshot.start'), screenshotShortcut]
                          .filter(Boolean)
                          .join(' · ')
                  }
                  aria-label={t(
                    launching ? 'settings.screenshot.starting' : 'settings.screenshot.start',
                  )}
                  aria-keyshortcuts="F8"
                  aria-busy={launching}
                  disabled={launching}
                  size="icon"
                  className="panel-screenshot"
                  onClick={() => {
                    void start()
                  }}
                >
                  <HugeiconsIcon icon={CropIcon} size={17} strokeWidth={1.9} aria-hidden="true" />
                </GlassButton>
              ) : null}
              <GlassButton
                type="button"
                title={t('settings.title')}
                aria-label={t('settings.title')}
                onClick={() => {
                  closeSensitive()
                  void commands.settingsOpen().catch(() => {})
                }}
                size="icon"
                className="panel-settings"
              >
                <HugeiconsIcon icon={Settings01Icon} size={17} strokeWidth={1.9} />
              </GlassButton>
            </div>
          </header>

          <ClipStrip
            key={list ? 'list' : 'cards'}
            list={list}
            rowGap={rowGap}
            card={card}
            onPaste={handlePaste}
            onCopy={handleCopy}
            onTogglePin={handleTogglePin}
            onDelete={handleDelete}
            onMask={sensitive.mask}
            onReveal={(id) => {
              sensitive.open(id, 'confirm')
            }}
            onUnmark={(id) => {
              sensitive.open(id, 'unmark')
            }}
            onResumeRecording={handleResumeRecording}
            onRetry={() => {
              void refreshClips()
            }}
          />
          {sensitive.dialog ? (
            <SensitiveClipDialog
              state={sensitive.dialog}
              onClose={sensitive.close}
              onConfirm={sensitive.confirm}
            />
          ) : null}

          {/* 轻提示气泡 */}
          <AnimatePresence>
            {toast ? (
              <motion.div
                role="status"
                initial={{ opacity: 0, y: prefersReducedMotion ? 0 : 6 }}
                animate={{ opacity: 1, y: 0 }}
                exit={{ opacity: 0, y: prefersReducedMotion ? 0 : 4 }}
                transition={{ duration: 0.12 }}
                className="pointer-events-none absolute right-[var(--panel-pad)] bottom-[var(--space-3)] rounded-[var(--radius-pill)] border border-border-subtle bg-surface-card px-3 py-1 text-[length:var(--text-xs)] font-medium text-text-primary shadow-elevation-card-hover"
              >
                {toast}
              </motion.div>
            ) : null}
          </AnimatePresence>
        </div>
      </main>
    </div>
  )
}
