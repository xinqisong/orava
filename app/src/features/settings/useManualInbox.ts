import { listen } from '@tauri-apps/api/event'
import { useCallback, useEffect, useRef, useState } from 'react'

import { commands } from '@/lib/ipc'
import { useSettingsStore } from '@/stores/settings'

type Entry = Awaited<ReturnType<typeof commands.manualSensitiveInbox>>[number]

// 事件仅用于失效通知。列表只有过期时间、来源名称及一次性句柄，绝不进入普通剪贴历史。
export function useManualInbox(enabled: boolean) {
  const [items, setItems] = useState<Entry[] | null>(null)
  const [unavailable, setUnavailable] = useState(false)
  const seq = useRef(0)

  const refresh = useCallback(async () => {
    const request = ++seq.current
    try {
      const list = await commands.manualSensitiveInbox()
      if (seq.current !== request) return
      const now = Date.now()
      setItems(list.filter((item) => item.inboxId && (item.expiresAtMs ?? 0) > now))
      setUnavailable(false)
    } catch {
      if (seq.current !== request) return
      setItems(null)
      setUnavailable(true)
    }
  }, [])

  useEffect(() => {
    if (!enabled) return
    let active = true
    let stop: (() => void) | undefined
    const reload = () => {
      if (active) void refresh()
    }
    void listen('manual_sensitive_changed', reload)
      .then((unlisten) => {
        if (!active) {
          unlisten()
          return
        }
        stop = unlisten
        reload()
      })
      .catch(() => {
        if (active) setUnavailable(true)
      })
    window.addEventListener('focus', reload)
    return () => {
      active = false
      seq.current += 1
      window.removeEventListener('focus', reload)
      stop?.()
    }
  }, [enabled, refresh])

  useEffect(
    () =>
      useSettingsStore.subscribe(({ settings }) => {
        if (settings.manualSensitiveEnabled === true && settings.syncEnabled !== false) return
        seq.current += 1
        setItems(null)
        setUnavailable(false)
      }),
    [],
  )

  useEffect(() => {
    if (!items?.length) return
    const expires = Math.min(...items.map((item) => item.expiresAtMs ?? 0))
    const timer = window.setTimeout(
      () => {
        const now = Date.now()
        setItems((current) => current?.filter((item) => (item.expiresAtMs ?? 0) > now) ?? null)
      },
      Math.max(0, expires - Date.now()),
    )
    return () => {
      window.clearTimeout(timer)
    }
  }, [items])

  return { items: enabled ? items : null, unavailable: enabled && unavailable, refresh }
}
