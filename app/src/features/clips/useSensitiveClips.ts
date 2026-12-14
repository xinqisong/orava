import { useCallback, useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { onPanelHidden } from '@/lib/events'
import { commands } from '@/lib/ipc'
import { useClipsStore } from '@/stores/clips'
import { useQueryStore } from '@/stores/query'
import { useSelectionStore } from '@/stores/selection'
import { useSettingsStore } from '@/stores/settings'

const REVEAL_MS = 30_000

type Mode = 'confirm' | 'loading' | 'revealed' | 'unmark' | 'unmarking'
type Dialog = {
  id: string
  mode: Mode
  picture: boolean
  error?: boolean
  direct?: boolean
  text?: string
  imageToken?: string
  until?: number
}

export function useSensitiveClips(refresh: () => Promise<void>) {
  const { t } = useTranslation()
  const [dialog, setDialog] = useState<Dialog | null>(null)
  const active = useRef<{ id: string; mode: Mode } | null>(null)
  const generation = useRef(0)
  const markLock = useRef(new Set<string>())
  const imagePermit = useRef<string | null>(null)

  const releaseImage = useCallback(() => {
    const token = imagePermit.current
    imagePermit.current = null
    if (token) void commands.clipsCancelSensitiveImage(token).catch(() => {})
  }, [])

  const close = useCallback(() => {
    generation.current += 1
    active.current = null
    setDialog(null)
    releaseImage()
  }, [releaseImage])

  useEffect(() => {
    let mounted = true
    let stopHidden: (() => void) | undefined
    void onPanelHidden(close)
      .then((stop) => {
        if (mounted) stopHidden = stop
        else stop()
      })
      .catch(() => {})
    const onHidden = () => {
      if (document.hidden) close()
    }
    const onQuery = useQueryStore.subscribe((current, previous) => {
      if (current.filter !== previous.filter || current.searchText !== previous.searchText) close()
    })
    const onLayout = useSettingsStore.subscribe((current, previous) => {
      if (
        current.settings.panelLayout !== previous.settings.panelLayout ||
        current.settings.showSensitivePreviews !== previous.settings.showSensitivePreviews
      )
        close()
    })
    window.addEventListener('blur', close)
    window.addEventListener('pagehide', close)
    document.addEventListener('visibilitychange', onHidden)
    return () => {
      generation.current += 1
      active.current = null
      mounted = false
      stopHidden?.()
      releaseImage()
      onQuery()
      onLayout()
      window.removeEventListener('blur', close)
      window.removeEventListener('pagehide', close)
      document.removeEventListener('visibilitychange', onHidden)
    }
  }, [close, releaseImage])

  useEffect(() => {
    if (dialog?.until === undefined) return
    const timer = window.setTimeout(close, Math.max(0, dialog.until - Date.now()))
    return () => {
      window.clearTimeout(timer)
    }
  }, [dialog?.until, close])

  const invalidate = useCallback(
    (id: string) => {
      if (active.current?.id === id) close()
    },
    [close],
  )

  const open = (id: string, mode: 'confirm' | 'unmark') => {
    if (
      active.current ||
      document.hidden ||
      !useClipsStore.getState().byId[id]?.sensitive ||
      markLock.current.has(id)
    )
      return
    generation.current += 1
    active.current = { id, mode }
    if (mode === 'confirm' && useSettingsStore.getState().settings.showSensitivePreviews === true) {
      confirm(true)
      return
    }
    setDialog({ id, mode, picture: useClipsStore.getState().byId[id]?.kind === 'image' })
  }

  const mask = (id: string) => {
    if (markLock.current.has(id) || useClipsStore.getState().byId[id]?.sensitive) return
    markLock.current.add(id)
    const store = useClipsStore.getState()
    store.beginMask(id, Boolean(useQueryStore.getState().searchText.trim()))
    void commands
      .clipsSetSensitive(id, true)
      .then(() => {
        useSelectionStore.getState().showToast(t('sensitive.marked'))
      })
      .catch(() => {
        useSelectionStore.getState().showToast(t('sensitive.markError'))
      })
      .finally(() => {
        markLock.current.delete(id)
        store.endMask(id)
        void refresh()
      })
  }

  const confirm = (direct = false) => {
    const state = active.current
    if (!state || document.hidden || (state.mode !== 'confirm' && state.mode !== 'unmark')) return
    const { id, mode } = state
    const item = useClipsStore.getState().byId[id]
    if (!item?.sensitive) {
      close()
      return
    }
    const picture = item.kind === 'image'
    const seq = ++generation.current
    const unmark = mode === 'unmark'
    const pendingMode = unmark ? 'unmarking' : 'loading'
    const current = () =>
      generation.current === seq && active.current?.id === id && !document.hidden
    active.current = { id, mode: pendingMode }
    setDialog({ id, mode: pendingMode, picture, direct })
    if (unmark) {
      void commands
        .clipsSetSensitive(id, false)
        .then(() => {
          if (current()) {
            if (picture) useClipsStore.getState().applySensitivity(id, false, false)
            close()
          }
          void refresh()
        })
        .catch(() => {
          if (!current()) return
          active.current = { id, mode }
          setDialog({ id, mode, picture, error: true })
        })
      return
    }
    if (picture) {
      void commands
        .clipsRevealSensitiveImage(id)
        .then((token) => {
          if (!current()) {
            void commands.clipsCancelSensitiveImage(token).catch(() => {})
            return
          }
          imagePermit.current = token
          active.current = { id, mode: 'revealed' }
          setDialog({
            id,
            mode: 'revealed',
            picture,
            imageToken: token,
            until: Date.now() + REVEAL_MS,
          })
        })
        .catch(() => {
          if (!current()) return
          active.current = { id, mode }
          setDialog({ id, mode, picture, error: true, direct })
        })
      return
    }
    void commands
      .clipsRevealSensitive(id)
      .then((text) => {
        if (!current()) return
        // Full content only lives in this dialog; the list can hold only clipped previews.
        active.current = { id, mode: 'revealed' }
        setDialog({ id, mode: 'revealed', picture, text, until: Date.now() + REVEAL_MS })
      })
      .catch(() => {
        if (!current()) return
        active.current = { id, mode }
        setDialog({ id, mode, picture, error: true, direct })
      })
  }

  return { dialog, close, invalidate, confirm, mask, open }
}
