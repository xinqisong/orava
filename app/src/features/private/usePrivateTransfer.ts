import { useCallback, useEffect, useRef, useState } from 'react'

import { useManualInbox } from '@/features/settings/useManualInbox'
import { onPanelShown, onPrivateSessionRevoked, onSyncChanged } from '@/lib/events'
import { commands, type SyncStatusDto_Serialize } from '@/lib/ipc'
import { useSettingsStore } from '@/stores/settings'

type Session = { id: string; peerId: string; name: string; expires: number }
type Action = 'arming' | 'preparing' | 'sending' | 'cancelling' | 'copy' | 'discard'
type Notice = { key: string; error?: boolean }

function permitted() {
  const { settings, loaded } = useSettingsStore.getState()
  return (
    loaded &&
    /Windows/i.test(navigator.userAgent) &&
    settings.manualSensitiveEnabled === true &&
    settings.syncEnabled !== false
  )
}

function targetsOf(status: SyncStatusDto_Serialize | null) {
  return (status?.devices ?? []).filter(
    (d) =>
      d.deviceId !== status?.localDeviceId &&
      d.trusted &&
      (d.syncMode === 'both' || d.syncMode === 'send'),
  )
}

export function displayPrivateName(name: string) {
  return name
    .replace(/[\p{Bidi_Control}\p{Cc}]/gu, '')
    .trim()
    .slice(0, 36)
}

function errorCode(err: unknown) {
  return err && typeof err === 'object' && 'message' in err ? err.message : err
}

function errorNotice(err: unknown, action: Action): Notice {
  const code = errorCode(err)
  if (action === 'sending') {
    if (code === 'clipboard_changed') return { key: 'changed', error: true }
    // 发送请求已经发出；即使超时或连接中断，也不能断言另一端没收到。
    return { key: 'unconfirmed', error: true }
  }
  switch (code) {
    case 'expired':
      return { key: 'expired', error: true }
    case 'protected_or_unavailable':
      return { key: 'noFreshText', error: true }
    case 'clipboard_changed':
      return { key: 'changed', error: true }
  }
  return {
    key:
      action === 'cancelling'
        ? 'cancelError'
        : action === 'copy' || action === 'discard'
          ? 'inboxError'
          : 'unavailable',
    error: true,
  }
}

/** Mount above the panel animation key. Native blur only hides the WebView. */
export function usePrivateTransfer(enabled: boolean) {
  const { items, unavailable: inboxUnavailable, refresh: refreshInbox } = useManualInbox(enabled)
  const [status, setStatus] = useState<SyncStatusDto_Serialize | null>(null)
  const [statusError, setStatusError] = useState(false)
  const [open, setOpen] = useState(false)
  const [chosenId, setChosenId] = useState<string | null>(null)
  const [session, setSession] = useState<Session | null>(null)
  const [action, setAction] = useState<Action | null>(null)
  const [revoked, setRevoked] = useState(false)
  const [notice, setNotice] = useState<Notice | null>(null)
  const draft = useRef<Session | null>(null)
  const busy = useRef<Action | null>(null)
  const revokedId = useRef<string | null>(null)
  const beginSeq = useRef(0)
  const cancelledBegin = useRef<number | null>(null)
  const version = useRef(0)
  const request = useRef(0)
  const latestStatus = useRef<SyncStatusDto_Serialize | null>(null)
  const mounted = useRef(false)
  const targets = targetsOf(status)
  const peer = targets.length === 1 ? targets[0] : targets.find((d) => d.deviceId === chosenId)
  const isReady = status?.enabled === true && status.transportReady && !statusError

  const release = useCallback((id: string) => commands.manualSensitiveCancel(id), [])
  const abort = useCallback(
    (key: string) => {
      // 已进入 confirm 时不能承诺撤回；原生会自行停止或完成。
      if (busy.current === 'sending') return
      const seq = ++version.current
      const current = draft.current
      const wasRevoked = current?.id === revokedId.current
      draft.current = null
      revokedId.current = null
      setSession(null)
      setRevoked(false)
      setNotice({ key, error: key !== 'cancelled' })
      if (!current) {
        if (key === 'cancelled' && busy.current === 'arming')
          cancelledBegin.current = beginSeq.current
        return
      }
      // 被撤销的会话由原生超时释放；只有用户明确取消才手动解除。
      if (wasRevoked && key !== 'cancelled') return
      // 先锁定再取消，避免开始下一轮与旧会话释放交错。
      busy.current = 'cancelling'
      setAction('cancelling')
      void release(current.id)
        .catch(() => {
          if (mounted.current && version.current === seq)
            setNotice({ key: 'cancelError', error: true })
        })
        .finally(() => {
          if (mounted.current && version.current === seq) {
            busy.current = null
            setAction(null)
          }
        })
    },
    [release],
  )

  const markRevoked = useCallback((sessionId: string, completed = false) => {
    if (draft.current?.id !== sessionId) {
      // 原生可能在 begin 回包抵达前撤销；保留该句柄直到回包，再按 ID 对比。
      if (!draft.current && busy.current === 'arming') revokedId.current = sessionId
      return
    }
    revokedId.current = sessionId
    setRevoked(true)
    if (busy.current === 'preparing' || (busy.current === 'sending' && completed)) {
      // 撤销发送授权不等于退出私密模式。保留原生保护至到期或显式取消。
      version.current += 1
      busy.current = null
      setAction(null)
    }
  }, [])

  const refreshStatus = useCallback(async () => {
    const seq = ++request.current
    try {
      const value = await commands.syncStatus()
      if (seq !== request.current || !permitted()) return
      latestStatus.current = value
      setStatus(value)
      setStatusError(false)
    } catch {
      if (seq === request.current && permitted()) setStatusError(true)
    }
  }, [])

  const checkExpiry = useCallback(() => {
    const current = draft.current
    if (current && current.expires <= Date.now()) abort('expired')
  }, [abort])

  useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
      version.current += 1
      // WebView 销毁不是用户明确取消；原生有自己的期限，保护不能提前解除。
      draft.current = null
    }
  }, [])

  useEffect(() => {
    if (!enabled) return
    let active = true
    const cleanup: (() => void)[] = []
    const add = (fn: () => void) => {
      if (active) cleanup.push(fn)
      else fn()
    }
    queueMicrotask(() => {
      if (active) void refreshStatus()
    })
    void onPrivateSessionRevoked((id) => {
      if (active) markRevoked(id)
    })
      .then(add)
      .catch(() => {})
    void onSyncChanged(() => {
      if (active) void refreshStatus()
    })
      .then(add)
      .catch(() => {})
    void onPanelShown(() => {
      if (!active) return
      checkExpiry()
      void refreshStatus()
      void refreshInbox()
    })
      .then(add)
      .catch(() => {})
    return () => {
      active = false
      request.current += 1
      for (const fn of cleanup) fn()
    }
  }, [enabled, checkExpiry, refreshStatus, refreshInbox, markRevoked])

  useEffect(
    () =>
      useSettingsStore.subscribe(() => {
        if (permitted()) return
        version.current += 1
        latestStatus.current = null
        busy.current = null
        revokedId.current = null
        setRevoked(false)
        draft.current = null
        // 清除关闭前的选择、提示和收发状态，避免下次启用带入旧目标。
        setOpen(false)
        setChosenId(null)
        setNotice(null)
        setSession(null)
        setAction(null)
        setStatus(null)
        setStatusError(false)
      }),
    [],
  )

  useEffect(() => {
    if (!session || action === 'sending') return
    const timer = window.setTimeout(checkExpiry, Math.max(0, session.expires - Date.now()))
    return () => {
      window.clearTimeout(timer)
    }
  }, [action, session, checkExpiry])

  const isCurrent = (seq: number) => mounted.current && version.current === seq && permitted()

  const setBusy = (next: Action | null) => {
    busy.current = next
    setAction(next)
  }

  const begin = () => {
    if (!peer || !isReady || busy.current || draft.current || !permitted()) return
    const id = peer.deviceId
    const seq = ++version.current
    setNotice(null)
    beginSeq.current = seq
    cancelledBegin.current = null
    revokedId.current = null
    setRevoked(false)
    setBusy('arming')
    void commands
      .manualSensitiveBegin(id)
      .then(async (result) => {
        if (!isCurrent(seq)) {
          if (result.sessionId && cancelledBegin.current === seq)
            await release(result.sessionId).catch(() => {})
          return
        }
        if (!result.sessionId || !result.expiresAtMs || result.expiresAtMs <= Date.now()) {
          setNotice({ key: 'expired', error: true })
          return
        }
        const next = {
          id: result.sessionId,
          peerId: id,
          name: displayPrivateName(result.targetName),
          expires: result.expiresAtMs,
        }
        draft.current = next
        setSession(next)
        if (
          revokedId.current === next.id ||
          !targetsOf(latestStatus.current).some((d) => d.deviceId === id)
        )
          markRevoked(next.id)
      })
      .catch((err: unknown) => {
        if (isCurrent(seq)) setNotice(errorNotice(err, 'arming'))
      })
      .finally(() => {
        // Cancel while waiting for begin; keep the lock until its late response is handled.
        if (mounted.current && busy.current === 'arming' && beginSeq.current === seq) setBusy(null)
      })
  }

  const send = () => {
    const current = draft.current
    if (!current || busy.current || !permitted() || revokedId.current === current.id) return
    if (current.expires <= Date.now()) {
      abort('expired')
      return
    }
    const seq = ++version.current
    let invoked = false
    setNotice(null)
    setBusy('preparing')
    void (async () => {
      try {
        const prepared = await commands.manualSensitivePrepare(current.id)
        if (!isCurrent(seq) || draft.current !== current) return
        if (!targetsOf(latestStatus.current).some((d) => d.deviceId === current.peerId)) {
          markRevoked(current.id)
          return
        }
        if (
          !prepared.confirmationId ||
          !prepared.expiresAtMs ||
          Math.min(prepared.expiresAtMs, current.expires) <= Date.now()
        ) {
          abort('expired')
          return
        }
        if (displayPrivateName(prepared.targetName) !== current.name) {
          abort('unavailable')
          return
        }
        invoked = true
        setBusy('sending')
        const receipt = await commands.manualSensitiveConfirm(prepared.confirmationId)
        if (!isCurrent(seq)) return
        const acknowledged: unknown = receipt.accepted
        setNotice(acknowledged === true ? { key: 'accepted' } : { key: 'unconfirmed', error: true })
      } catch (err: unknown) {
        if (isCurrent(seq)) {
          if (errorCode(err) === 'revoked') {
            markRevoked(current.id, true)
            if (invoked) setNotice({ key: 'unconfirmed', error: true })
          } else {
            setNotice(errorNotice(err, invoked ? 'sending' : 'preparing'))
          }
        }
      } finally {
        if (isCurrent(seq)) {
          draft.current = null
          setSession(null)
          revokedId.current = null
          setRevoked(false)
          if (!invoked) {
            try {
              await release(current.id)
            } catch {
              if (version.current === seq) setNotice({ key: 'cancelError', error: true })
            }
          }
          if (isCurrent(seq)) {
            setChosenId(null)
            setBusy(null)
          }
        }
      }
    })()
  }

  const inboxAction = (kind: 'copy' | 'discard', id: string) => {
    if (busy.current || draft.current || !permitted()) return
    if (!items?.some((item) => item.inboxId === id && (item.expiresAtMs ?? 0) > Date.now())) {
      setNotice({ key: 'inboxError', error: true })
      return
    }
    const seq = ++version.current
    setBusy(kind)
    setNotice(null)
    void (kind === 'copy' ? commands.manualSensitiveCopy(id) : commands.manualSensitiveDiscard(id))
      .then(() => {
        if (isCurrent(seq)) setNotice({ key: kind === 'copy' ? 'copied' : 'discarded' })
      })
      .catch((err: unknown) => {
        if (isCurrent(seq)) setNotice(errorNotice(err, kind))
      })
      .finally(() => {
        if (isCurrent(seq)) {
          void refreshInbox()
          setBusy(null)
        }
      })
  }

  const cancel = () => {
    if (draft.current || busy.current === 'arming') abort('cancelled')
  }
  const back = () => {
    if (busy.current || draft.current) return
    setOpen(false)
    setChosenId(null)
    setNotice(null)
  }
  const show = () => {
    setOpen(true)
    setNotice(null)
    void refreshStatus()
  }

  return {
    enabled,
    open: enabled && open,
    targets,
    peer,
    isReady,
    statusError,
    session,
    revoked,
    action,
    notice,
    items,
    inboxUnavailable,
    choose: (id: string) => {
      setChosenId(id)
      setNotice(null)
    },
    begin,
    send,
    cancel,
    back,
    show,
    inboxAction,
    refreshStatus,
    refreshInbox,
  }
}
