import { AlertCircleIcon, PauseIcon, Settings01Icon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { AnimatePresence, motion, useReducedMotion } from 'motion/react'
import { useCallback, useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { ClipStrip } from '@/features/clips/ClipStrip'
import { useClipKeyboard } from '@/features/clips/useClipKeyboard'
import { KindFilter } from '@/features/search/KindFilter'
import { SearchBox } from '@/features/search/SearchBox'
import {
  onClipsChanged,
  onClipsCleared,
  onClipsRemoved,
  onClipsUpdated,
  onPanelShown,
  onSettingsChanged,
} from '@/lib/events'
import { commands } from '@/lib/ipc'
import { modKeyLabel } from '@/lib/time'
import { useClipsStore } from '@/stores/clips'
import { filterToQueryParams, useQueryStore } from '@/stores/query'
import { useSelectionStore } from '@/stores/selection'
import { useSettingsStore } from '@/stores/settings'

export function Panel() {
  const { t } = useTranslation()
  const prefersReducedMotion = useReducedMotion()
  const searchInputRef = useRef<HTMLInputElement | null>(null)
  const [shortcutError, setShortcutError] = useState<string | null>(null)
  const [animKey, setAnimKey] = useState(0)

  const searchText = useQueryStore((s) => s.searchText)
  const filter = useQueryStore((s) => s.filter)
  const idsLength = useClipsStore((s) => s.ids.length)
  const paused = useSettingsStore((s) => s.settings.paused)
  const toast = useSelectionStore((s) => s.toast)

  const refreshClips = useCallback(async () => {
    const { searchText: q, filter: f } = useQueryStore.getState()
    const { kind, pinnedOnly } = filterToQueryParams(f)
    await useClipsStore.getState().refresh({ query: q, kind, pinnedOnly })
  }, [])

  // 初始加载设置、应用元信息与第一屏剪贴历史
  useEffect(() => {
    void useSettingsStore.getState().load()
    void commands
      .appInfo()
      .then((info) => {
        setShortcutError(info.shortcutError)
      })
      .catch(() => {})
  }, [])

  // 搜索或筛选变化时立即刷新（0 ms 防抖，Rust 端查询 < 16 ms）
  useEffect(() => {
    const { kind, pinnedOnly } = filterToQueryParams(filter)
    useSelectionStore.getState().setActiveIndex(0)
    void useClipsStore.getState().refresh({ query: searchText, kind, pinnedOnly })
  }, [filter, searchText])

  // 列表长度变化时把选中索引收紧到合法范围
  useEffect(() => {
    useSelectionStore.getState().clampIndex(idsLength)
  }, [idsLength])

  // 订阅后端实时推送事件：新剪贴入库、置顶变更、删除、面板呼出、设置更新
  useEffect(() => {
    const unlisteners: (() => void)[] = []
    let active = true

    const subscribe = async () => {
      const fns = await Promise.all([
        onClipsChanged(({ summary }) => {
          const { searchText: q, filter: f } = useQueryStore.getState()
          const { kind, pinnedOnly } = filterToQueryParams(f)
          useClipsStore.getState().applyChanged(summary, { query: q, kind, pinnedOnly })
        }),
        onClipsUpdated(({ id, pinned }) => {
          const { pinnedOnly } = filterToQueryParams(useQueryStore.getState().filter)
          useClipsStore.getState().applyUpdated(id, pinned, pinnedOnly)
        }),
        onClipsRemoved(({ id }) => {
          useClipsStore.getState().applyRemoved(id)
        }),
        onClipsCleared(() => {
          void refreshClips()
        }),
        onPanelShown(() => {
          useSelectionStore.getState().setActiveIndex(0)
          setAnimKey((n) => n + 1)
          void refreshClips()
        }),
        onSettingsChanged((next) => {
          useSettingsStore.getState().applyExternal(next)
          void commands
            .appInfo()
            .then((info) => {
              setShortcutError(info.shortcutError)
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
      for (const fn of unlisteners) {
        fn()
      }
    }
  }, [refreshClips])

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
          const { pinnedOnly } = filterToQueryParams(useQueryStore.getState().filter)
          useClipsStore.getState().applyUpdated(id, nextPinned, pinnedOnly)
          useSelectionStore
            .getState()
            .showToast(nextPinned ? t('toast.pinned') : t('toast.unpinned'))
        })
        .catch(() => {})
    },
    [t],
  )

  const handleDelete = useCallback(
    (id: string) => {
      void commands
        .clipsDelete(id)
        .then(() => {
          useClipsStore.getState().applyRemoved(id)
          useSelectionStore.getState().showToast(t('toast.deleted'))
        })
        .catch(() => {})
    },
    [t],
  )

  const handleHidePanel = useCallback(() => {
    void commands.panelHide().catch(() => {})
  }, [])

  const handleResumeRecording = useCallback(() => {
    const current = useSettingsStore.getState().settings
    void useSettingsStore
      .getState()
      .save({ ...current, paused: false })
      .catch(() => {})
  }, [])

  useClipKeyboard({
    searchInputRef,
    onPaste: handlePaste,
    onCopy: handleCopy,
    onTogglePin: handleTogglePin,
    onDelete: handleDelete,
    onHidePanel: handleHidePanel,
  })

  return (
    <div className="flex h-screen w-screen flex-col justify-end p-[var(--space-3)]">
      <motion.main
        key={animKey}
        initial={prefersReducedMotion ? { opacity: 0.6 } : { opacity: 0.6, y: 16 }}
        animate={{ opacity: 1, y: 0 }}
        transition={{
          duration: prefersReducedMotion ? 0.08 : 0.18,
          ease: [0.2, 0, 0, 1],
        }}
        className="relative flex w-full flex-col gap-[var(--space-2)] rounded-[var(--radius-panel)] border border-border-subtle bg-bg-app-solid px-[var(--panel-pad)] pt-[var(--space-3)] pb-[var(--space-3)] shadow-elevation-panel"
      >
        {shortcutError ? (
          <div className="flex items-center justify-between gap-[var(--space-2)] rounded-[var(--radius-control)] border border-danger/30 bg-surface-control px-[var(--space-3)] py-1.5 text-[length:var(--text-sm)] text-danger">
            <div className="flex items-center gap-1.5">
              <HugeiconsIcon icon={AlertCircleIcon} size={14} strokeWidth={1.9} />
              <span>{t('state.shortcutConflict', { message: shortcutError })}</span>
            </div>
            <button
              type="button"
              onClick={() => {
                void commands.settingsOpen()
              }}
              className="shrink-0 cursor-pointer font-medium text-accent underline-offset-2 hover:underline"
            >
              {t('settings.nav.shortcuts')}
            </button>
          </div>
        ) : null}

        {/* 顶栏（48 px）：搜索框 · 类型筛选 · 状态区 · 设置按钮 */}
        <header
          data-tauri-drag-region
          className="flex h-[var(--topbar-h)] shrink-0 items-center gap-[var(--space-3)]"
        >
          <SearchBox
            inputRef={searchInputRef}
            onMoveToStrip={() => {
              searchInputRef.current?.blur()
            }}
            onEdgeArrow={(dir) => {
              const len = useClipsStore.getState().ids.length
              useSelectionStore.getState().moveBy(dir, len)
            }}
          />

          <KindFilter />

          <div className="flex shrink-0 items-center gap-[var(--space-2)]">
            {paused ? (
              <button
                type="button"
                onClick={handleResumeRecording}
                className="flex cursor-pointer items-center gap-1 rounded-[var(--radius-pill)] bg-surface-control px-2.5 py-1 text-[length:var(--text-xs)] font-medium text-warning transition-colors duration-[var(--duration-instant)] hover:bg-accent-soft"
              >
                <HugeiconsIcon icon={PauseIcon} size={12} strokeWidth={1.9} />
                <span>{t('state.pausedBadge')}</span>
              </button>
            ) : null}

            <button
              type="button"
              title={t('settings.title')}
              aria-label={t('settings.title')}
              onClick={() => {
                void commands.settingsOpen().catch(() => {})
              }}
              className="flex size-8 cursor-pointer items-center justify-center rounded-[var(--radius-control)] text-text-secondary transition-colors duration-[var(--duration-instant)] hover:bg-surface-control hover:text-text-primary"
            >
              <HugeiconsIcon icon={Settings01Icon} size={17} strokeWidth={1.9} />
            </button>
          </div>
        </header>

        {/* 横向虚拟化卡片条 */}
        <ClipStrip
          onPaste={handlePaste}
          onCopy={handleCopy}
          onTogglePin={handleTogglePin}
          onDelete={handleDelete}
          onResumeRecording={handleResumeRecording}
          onRetry={() => {
            void refreshClips()
          }}
        />

        {/* 轻提示气泡 */}
        <AnimatePresence>
          {toast ? (
            <motion.div
              initial={{ opacity: 0, y: 6 }}
              animate={{ opacity: 1, y: 0 }}
              exit={{ opacity: 0, y: 4 }}
              transition={{ duration: 0.12 }}
              className="pointer-events-none absolute right-[var(--panel-pad)] bottom-[var(--space-3)] rounded-[var(--radius-pill)] border border-border-subtle bg-surface-card px-3 py-1 text-[length:var(--text-xs)] font-medium text-text-primary shadow-elevation-card-hover"
            >
              {toast}
            </motion.div>
          ) : null}
        </AnimatePresence>
      </motion.main>
    </div>
  )
}
