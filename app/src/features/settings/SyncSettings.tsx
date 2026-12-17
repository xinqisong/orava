import { Delete02Icon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton, GlassCard, GlassSwitch, GlassTabs } from '@/components/glass'
import { LightSelect } from '@/features/search/LightKindSelect'
import { cn } from '@/lib/cn'
import { onSyncChanged } from '@/lib/events'
import {
  type AppSettings,
  commands,
  type RelayModeSetting,
  type RelayTestDto_Serialize,
  type SyncDeviceDto_Serialize,
  type SyncModeDto,
  type SyncNowDto,
  type SyncProbeDto,
  type SyncStatusDto_Serialize,
} from '@/lib/ipc'
import { isImeComposing } from '@/lib/time'
import { useSettingsStore } from '@/stores/settings'

interface SyncSettingsProps {
  onApplySettings: (patch: Partial<AppSettings>) => Promise<boolean>
  onFeedback: (feedback: { kind: 'ok' | 'err'; text: string } | null) => void
}

const PROBE_PATH = {
  direct: 'routeDirect',
  relay: 'routeRelay',
  mixed: 'routeMixed',
  unknown: 'probePathUnknown',
} as const

const SYNC_MODES: readonly { value: SyncModeDto; labelKey: string }[] = [
  { value: 'both', labelKey: 'settings.sync.modeBoth' },
  { value: 'send', labelKey: 'settings.sync.modeSend' },
  { value: 'recv', labelKey: 'settings.sync.modeRecv' },
  { value: 'off', labelKey: 'settings.sync.modeOff' },
]

const RELAY_MODES: readonly { value: RelayModeSetting; labelKey: string }[] = [
  { value: 'default', labelKey: 'settings.sync.relayModeDefault' },
  { value: 'custom', labelKey: 'settings.sync.relayModeCustom' },
  { value: 'disabled', labelKey: 'settings.sync.relayModeDisabled' },
]

const RELAY_MODE_LABEL: Record<RelayModeSetting, string> = {
  default: 'settings.sync.relayModeDefault',
  custom: 'settings.sync.relayModeCustom',
  disabled: 'settings.sync.relayModeDisabled',
}

const MAX_MANUAL_DIRECT_ADDRS = 8

function errorMessage(err: unknown): string {
  if (
    typeof err === 'object' &&
    err !== null &&
    'message' in err &&
    typeof err.message === 'string'
  ) {
    return err.message
  }
  return err instanceof Error ? err.message : String(err)
}

const PAIR_ERRORS = new Set([
  'pairRelayDisabled',
  'pairTimeout',
  'pairExpired',
  'pairInvalidated',
  'pairVerification',
  'pairMalformed',
  'pairSelf',
  'pairFailed',
])

function useSaveFocus(saving: boolean) {
  const restore = useRef<(() => void) | null>(null)
  useLayoutEffect(() => {
    if (saving || !restore.current) return
    if (document.activeElement === document.body) restore.current()
    restore.current = null
  }, [saving])

  return () => {
    const active = document.activeElement
    if (!(active instanceof HTMLElement)) return
    const row = active.closest('.settings-sync-manual-box, .settings-row')
    if (!row) return
    // 禁用时玻璃分段控件会换成原生控件，保存后须重新查找选中项。
    const tabs = active.closest('.lg-tabs')
    restore.current = () => {
      const target = tabs
        ? row.querySelector<HTMLElement>('[aria-checked="true"], [aria-selected="true"]')
        : active.isConnected && !active.matches(':disabled')
          ? active
          : row.querySelector<HTMLElement>('input, [role="switch"]')
      target?.focus({ preventScroll: true })
    }
  }
}

function isValidCustomRelayUrl(raw: string): boolean {
  if (
    !raw.startsWith('https://') ||
    raw.length > 256 ||
    new TextEncoder().encode(raw).length > 256 ||
    /[\s\p{Cc}\\"<>^{}|#`]|%(?![\da-fA-F]{2})/u.test(raw)
  )
    return false
  const authority = raw.slice('https://'.length).split(/[/?]/, 1)[0]
  if (!authority || authority.includes('@')) return false
  try {
    return new URL(raw).hostname.length > 0
  } catch {
    return false
  }
}

function isValidDirectSocketAddr(raw: string): boolean {
  const trimmed = raw.trim()
  if (!trimmed) return false
  if (trimmed.startsWith('[')) {
    const closeIdx = trimmed.indexOf(']:')
    if (closeIdx <= 1) return false
    const host = trimmed.slice(1, closeIdx)
    const portStr = trimmed.slice(closeIdx + 2)
    if (!/^[0-9a-fA-F:]+$/.test(host) || !host.includes(':')) return false
    const lower = host.toLowerCase()
    if (lower === '::' || lower === '::1' || lower.startsWith('ff')) return false
    if (!/^\d+$/.test(portStr)) return false
    const port = Number(portStr)
    return Number.isInteger(port) && port >= 1 && port <= 65535
  }
  const parts = trimmed.split(':')
  if (parts.length !== 2) return false
  const [host, portStr] = parts
  const octets = host.split('.')
  if (octets.length !== 4) return false
  const nums: number[] = []
  for (const octet of octets) {
    if (!/^\d{1,3}$/.test(octet)) return false
    const value = Number(octet)
    if (value < 0 || value > 255) return false
    nums.push(value)
  }
  const [o0, o1, o2, o3] = nums
  if (
    o0 === 127 ||
    (o0 === 0 && o1 === 0 && o2 === 0 && o3 === 0) ||
    (o0 >= 224 && o0 <= 239) ||
    (o0 === 255 && o1 === 255 && o2 === 255 && o3 === 255)
  ) {
    return false
  }
  if (!/^\d+$/.test(portStr)) return false
  const port = Number(portStr)
  return Number.isInteger(port) && port >= 1 && port <= 65535
}

type ServiceState = 'paused' | 'starting' | 'statusStartFailed' | 'statusUnknown' | null

function serviceState(
  enabled: boolean,
  status: SyncStatusDto_Serialize | null,
  error: boolean,
): ServiceState {
  if (!enabled || status?.enabled === false) return 'paused'
  if (error) return 'statusUnknown'
  if (!status) return 'starting'
  if (status.transportStartFailed) return 'statusStartFailed'
  return status.transportReady ? null : 'starting'
}

function peerStatus(dev: SyncDeviceDto_Serialize, service: ServiceState) {
  if (dev.syncMode === 'off' || service === 'paused') return { connection: 'paused', data: null }
  if (service) return { connection: 'statusUnknown', data: 'exchangeWaiting' }

  // 连接阶段和交换结果是两个快照。重连中可能仍带着上次失败标志或更早的确认时间。
  switch (dev.state) {
    case 'connecting':
    case 'handshaking':
      return {
        connection: dev.state === 'connecting' ? 'stateConnecting' : 'stateHandshaking',
        data: dev.exchangeFailed || dev.lastExchangeMs ? 'exchangeRecovering' : 'exchangeWaiting',
      }
    case 'backoff':
      return {
        connection: 'stateBackoff',
        data: dev.exchangeFailed ? 'exchangeRetry' : 'exchangeBackoff',
      }
    case 'catching_up':
      return { connection: 'stateCatchingUp', data: 'exchangeWorking' }
    case 'idle':
    case 'live':
      return {
        connection: dev.state === 'live' ? 'stateLive' : 'stateOffline',
        data: dev.exchangeFailed
          ? 'exchangeFailed'
          : dev.state === 'live' && dev.lastExchangeMs
            ? 'exchangeDone'
            : 'exchangeWaiting',
      }
  }
}

// The badge describes current ordinary synchronization only, never a historical exchange.
function currentRoute(dev: SyncDeviceDto_Serialize, service: ServiceState, applying: boolean) {
  const path: unknown = dev.transportPath
  if (service || !dev.trusted || dev.syncMode === 'off' || path === undefined) return null
  if (dev.state === 'idle' || dev.state === 'backoff') return 'routeNoConnection'
  if (applying || dev.state !== 'live') return 'routePending'
  switch (path) {
    case 'direct':
      return 'routeDirect'
    case 'relay':
      return 'routeRelay'
    case 'mixed':
      return 'routeMixed'
    default:
      return 'routePending'
  }
}

type ManualAddrFeedback = { kind: 'ok' | 'err'; key: string }
type RelayTest = { pending: true } | { pending: false; result: RelayTestDto_Serialize }

export function SyncSettings({ onApplySettings, onFeedback }: SyncSettingsProps) {
  const { t, i18n } = useTranslation()
  const settings = useSettingsStore((s) => s.settings)
  const loaded = useSettingsStore((s) => s.loaded)

  const [statusError, setStatusError] = useState(false)
  const [status, setStatus] = useState<SyncStatusDto_Serialize | null>(null)
  const [manualResult, setManualResult] = useState<SyncNowDto | null>(null)
  const [inviteToken, setInviteToken] = useState<string | null>(null)
  const [pairError, setPairError] = useState<string | null>(null)
  const [joinToken, setJoinToken] = useState('')
  const [operation, setOperation] = useState<
    'invite' | 'pair' | 'sync' | 'mode' | 'remove' | 'reconnect' | null
  >(null)

  const savedRelayMode: RelayModeSetting =
    settings.relayMode ?? (settings.allowRelay === false ? 'disabled' : 'default')
  const savedCustomRelayUrl = settings.customRelayUrl ?? ''
  const savedSyncPortText = settings.syncPort != null ? String(settings.syncPort) : ''
  const [relayTest, setRelayTest] = useState<RelayTest | null>(null)
  const relayTesting = relayTest?.pending === true
  const relayTestResult = relayTest && !relayTest.pending ? relayTest.result : null
  const [customRelayError, setCustomRelayError] = useState<string | null>(null)

  const [relayModeDraft, setRelayModeDraft] = useState<RelayModeSetting>(savedRelayMode)
  const [prevSavedRelayMode, setPrevSavedRelayMode] = useState<RelayModeSetting>(savedRelayMode)
  if (prevSavedRelayMode !== savedRelayMode) {
    setPrevSavedRelayMode(savedRelayMode)
    setRelayModeDraft(savedRelayMode)
    setRelayTest(null)
    setCustomRelayError(null)
  }

  const [customRelayUrlDraft, setCustomRelayUrlDraft] = useState(savedCustomRelayUrl)
  const [prevSavedCustomRelayUrl, setPrevSavedCustomRelayUrl] = useState(savedCustomRelayUrl)
  if (prevSavedCustomRelayUrl !== savedCustomRelayUrl) {
    setPrevSavedCustomRelayUrl(savedCustomRelayUrl)
    setCustomRelayUrlDraft(savedCustomRelayUrl)
    setRelayTest(null)
    setCustomRelayError(null)
  }

  const [portDraft, setPortDraft] = useState(savedSyncPortText)
  const [prevSavedSyncPortText, setPrevSavedSyncPortText] = useState(savedSyncPortText)
  if (prevSavedSyncPortText !== savedSyncPortText) {
    setPrevSavedSyncPortText(savedSyncPortText)
    setPortDraft(savedSyncPortText)
  }

  const [relaySaving, setRelaySaving] = useState(false)
  const [lanSaving, setLanSaving] = useState(false)
  const [portSaving, setPortSaving] = useState(false)
  const [portError, setPortError] = useState<string | null>(null)

  const [checkingRoute, setCheckingRoute] = useState(false)
  const [routeFeedback, setRouteFeedback] = useState<'routeRefreshFailed' | null>(null)
  const [probing, setProbing] = useState<string | null>(null)
  const [probeResults, setProbeResults] = useState<Record<string, SyncProbeDto>>({})
  const [reconnectingPeer, setReconnectingPeer] = useState<string | null>(null)

  const [manualAddrInputs, setManualAddrInputs] = useState<Record<string, string>>({})
  const [manualAddrSaving, setManualAddrSaving] = useState<string | null>(null)
  const [manualAddrFeedback, setManualAddrFeedback] = useState<
    Record<string, ManualAddrFeedback | undefined>
  >({})

  const [nowMs, setNowMs] = useState(() => Date.now())

  const probingRef = useRef(false)
  const routeRead = useRef(false)
  const relayWrite = useRef(false)

  const busy = operation !== null || relaySaving || lanSaving || portSaving
  const rememberFocus = useSaveFocus(relaySaving || lanSaving || portSaving)
  const rememberAddressFocus = useSaveFocus(manualAddrSaving !== null)
  const rememberTestFocus = useSaveFocus(relayTesting)
  const syncEnabled = settings.syncEnabled ?? true
  const networkDisabled = !loaded || !syncEnabled

  const [previousSyncEnabled, setPreviousSyncEnabled] = useState(syncEnabled)
  if (previousSyncEnabled !== syncEnabled) {
    setPreviousSyncEnabled(syncEnabled)
    setManualResult(null)
    setRelayTest(null)
    if (!syncEnabled) setInviteToken(null)
  }

  const requestSeq = useRef(0)
  const refreshStatus = useCallback(async () => {
    const seq = ++requestSeq.current
    let deadline: ReturnType<typeof setTimeout> | undefined
    try {
      const next = await Promise.race([
        commands.syncStatus(),
        new Promise<never>((_, reject) => {
          deadline = setTimeout(() => {
            reject(new Error('Sync state read timed out'))
          }, 5000)
        }),
      ])
      if (seq === requestSeq.current) {
        setStatus(next)
        setStatusError(false)
        setNowMs(Date.now())
      }
      return true
    } catch {
      if (seq === requestSeq.current) setStatusError(true)
      return false
    } finally {
      if (deadline !== undefined) clearTimeout(deadline)
    }
  }, [])

  useEffect(() => {
    let active = true
    let unlisten: (() => void) | null = null

    const fetchStatus = () => {
      if (active) void refreshStatus()
    }

    fetchStatus()
    window.addEventListener('focus', fetchStatus)
    void onSyncChanged(() => {
      fetchStatus()
    }).then((fn) => {
      if (active) {
        unlisten = fn
        fetchStatus()
      } else {
        fn()
      }
    })

    return () => {
      active = false
      requestSeq.current += 1
      window.removeEventListener('focus', fetchStatus)
      unlisten?.()
    }
  }, [refreshStatus])

  const service = serviceState(syncEnabled, status, statusError)
  // 只为页面正在显示的未来重试时间计时，过期快照不能让计时器常驻。
  const hasActiveBackoff =
    service === null &&
    status?.devices.some(
      (dev) =>
        dev.syncMode !== 'off' &&
        dev.state === 'backoff' &&
        dev.nextRetryMs != null &&
        dev.nextRetryMs > nowMs,
    )
  useEffect(() => {
    if (!hasActiveBackoff) return
    const timer = setInterval(() => {
      setNowMs(Date.now())
    }, 1000)
    return () => {
      clearInterval(timer)
    }
  }, [hasActiveBackoff])

  const handleRelayModeChange = (value: string) => {
    const nextMode = RELAY_MODES.find((item) => item.value === value)?.value
    if (!nextMode || relayWrite.current || busy) return
    setRelayTest(null)
    setCustomRelayError(null)
    setRelayModeDraft(nextMode)
    if (nextMode === 'custom') return
    rememberFocus()
    relayWrite.current = true
    setRelaySaving(true)
    setManualResult(null)
    void onApplySettings({
      relayMode: nextMode,
      allowRelay: nextMode !== 'disabled',
    })
      .then((saved) => {
        if (saved) return refreshStatus()
        setRelayModeDraft(savedRelayMode)
      })
      .finally(() => {
        relayWrite.current = false
        setRelaySaving(false)
      })
  }

  const changeRelayUrl = (value: string) => {
    setCustomRelayUrlDraft(value)
    setCustomRelayError(null)
    setRelayTest(null)
  }

  const handleTestCustomRelay = () => {
    if (networkDisabled || busy || relayTesting) return
    if (!isValidCustomRelayUrl(customRelayUrlDraft)) {
      setCustomRelayError('customRelayInvalid')
      return
    }
    rememberTestFocus()
    setCustomRelayError(null)
    // 每次测活使用独立对象，改回同一个地址也不能接收旧请求的结果。
    const request: RelayTest = { pending: true }
    setRelayTest(request)
    void commands
      .syncTestRelay(customRelayUrlDraft)
      .catch((): RelayTestDto_Serialize => ({
        reachable: false,
        rttMs: null,
        error: 'relay_unreachable',
      }))
      .then((result) => {
        setRelayTest((current) => (current === request ? { pending: false, result } : current))
      })
  }

  const handleApplyCustomRelay = () => {
    if (relayWrite.current || busy) return
    setRelayTest(null)
    if (!isValidCustomRelayUrl(customRelayUrlDraft)) {
      setCustomRelayError('customRelayInvalid')
      return
    }
    rememberFocus()
    setCustomRelayError(null)
    relayWrite.current = true
    setRelaySaving(true)
    setManualResult(null)
    void onApplySettings({
      relayMode: 'custom',
      allowRelay: true,
      customRelayUrl: customRelayUrlDraft,
    })
      .then((saved) => {
        if (!saved) {
          setCustomRelayError('relaySaveError')
          return
        }
        onFeedback({ kind: 'ok', text: t('settings.sync.customRelaySaved') })
        return refreshStatus()
      })
      .finally(() => {
        relayWrite.current = false
        setRelaySaving(false)
      })
  }

  const handleLanDiscovery = (lanDiscovery: boolean) => {
    if (busy) return
    rememberFocus()
    setLanSaving(true)
    void onApplySettings({ lanDiscovery })
      .then((saved) => saved && refreshStatus())
      .finally(() => {
        setLanSaving(false)
      })
  }

  const handleSavePort = () => {
    if (busy) return
    const trimmed = portDraft.trim()
    const nextPort = trimmed === '' ? null : Number(trimmed)
    if (nextPort !== null && (!/^\d+$/.test(trimmed) || nextPort < 1024 || nextPort > 65535)) {
      setPortError('syncPortInvalid')
      return
    }
    rememberFocus()
    setPortError(null)
    setPortSaving(true)
    void onApplySettings({ syncPort: nextPort })
      .then((saved) => {
        if (!saved) {
          setPortError('saveError')
          return
        }
        setPortDraft(nextPort === null ? '' : String(nextPort))
        onFeedback({ kind: 'ok', text: t('settings.sync.syncPortSaved') })
        return refreshStatus()
      })
      .finally(() => {
        setPortSaving(false)
      })
  }

  const handleCreateInvite = () => {
    setOperation('invite')
    onFeedback(null)
    void commands
      .syncCreateInvite()
      .then((res) => {
        setInviteToken(res.token)
      })
      .catch((err: unknown) => {
        onFeedback({ kind: 'err', text: errorMessage(err) })
      })
      .finally(() => {
        setOperation(null)
      })
  }

  const copyValue = async (value: string, message: string) => {
    try {
      await navigator.clipboard.writeText(value)
      onFeedback({ kind: 'ok', text: message })
    } catch {
      onFeedback({ kind: 'err', text: t('settings.sync.copyError') })
    }
  }

  const handlePair = () => {
    const trimmed = joinToken.trim()
    if (!trimmed) {
      return
    }
    setPairError(null)
    setOperation('pair')
    setManualResult(null)
    onFeedback(null)
    void commands
      .syncPairWithToken(trimmed)
      .then((dev) => {
        setJoinToken('')
        onFeedback({ kind: 'ok', text: t('settings.sync.pairedSuccess', { name: dev.name }) })
        return refreshStatus()
      })
      .catch((err: unknown) => {
        const code = errorMessage(err)
        setPairError(PAIR_ERRORS.has(code) ? code : 'pairFailed')
      })
      .finally(() => {
        setOperation(null)
      })
  }

  const handleRefreshRoute = () => {
    if (routeRead.current) return
    routeRead.current = true
    setCheckingRoute(true)
    setRouteFeedback(null)
    void refreshStatus().then((ok) => {
      setRouteFeedback(ok ? null : 'routeRefreshFailed')
      setCheckingRoute(false)
      routeRead.current = false
    })
  }

  const handleReconnectAll = () => {
    if (busy) return
    setOperation('reconnect')
    onFeedback(null)
    void commands
      .syncReconnectDevice(null)
      .then(() => {
        onFeedback({ kind: 'ok', text: t('settings.sync.reconnectAllTriggered') })
        return refreshStatus()
      })
      .catch(() => {
        onFeedback({ kind: 'err', text: t('settings.sync.reconnectError') })
      })
      .finally(() => {
        setOperation(null)
      })
  }

  const handleReconnectPeer = (deviceId: string, deviceName: string) => {
    if (busy || reconnectingPeer !== null) return
    setReconnectingPeer(deviceId)
    onFeedback(null)
    void commands
      .syncReconnectDevice(deviceId)
      .then(() => {
        onFeedback({
          kind: 'ok',
          text: t('settings.sync.reconnectTriggered', { name: deviceName }),
        })
        return refreshStatus()
      })
      .catch(() => {
        onFeedback({ kind: 'err', text: t('settings.sync.reconnectError') })
      })
      .finally(() => {
        setReconnectingPeer(null)
      })
  }

  const handleProbe = (deviceId: string, trigger: HTMLButtonElement) => {
    const details = trigger.closest('.settings-device')?.querySelector('details')
    if (details) details.open = true
    if (probingRef.current) return
    probingRef.current = true
    setProbing(deviceId)
    void commands
      .syncProbeDevice(deviceId)
      .catch((): SyncProbeDto => ({ status: 'undetermined' }))
      .then((result) => {
        setProbeResults((results) => ({ ...results, [deviceId]: result }))
      })
      .finally(() => {
        probingRef.current = false
        setProbing(null)
      })
  }

  const handleSyncNow = () => {
    setOperation('sync')
    setManualResult(null)
    onFeedback(null)
    void commands
      .syncNow()
      .then((result) => {
        setManualResult(result)
      })
      .catch(() => {
        onFeedback({ kind: 'err', text: t('settings.sync.syncActionError') })
      })
      .finally(() => {
        setOperation(null)
        void refreshStatus()
      })
  }

  const handleChangeMode = (deviceId: string, mode: SyncModeDto) => {
    setOperation('mode')
    setManualResult(null)
    void commands
      .syncSetDeviceMode(deviceId, mode)
      .then(() => refreshStatus())
      .catch((err: unknown) => {
        onFeedback({ kind: 'err', text: errorMessage(err) })
      })
      .finally(() => {
        setOperation(null)
      })
  }

  const handleRemoveDevice = (deviceId: string) => {
    setOperation('remove')
    setManualResult(null)
    void commands
      .syncRemoveDevice(deviceId)
      .then(() => refreshStatus())
      .catch((err: unknown) => {
        onFeedback({ kind: 'err', text: errorMessage(err) })
      })
      .finally(() => {
        setOperation(null)
      })
  }

  const saveManualAddrs = (deviceId: string, addrs: string[], adding: boolean) => {
    rememberAddressFocus()
    setManualAddrSaving(deviceId)
    setManualAddrFeedback((prev) => ({ ...prev, [deviceId]: undefined }))
    void commands
      .syncSetDeviceManualAddrs(deviceId, addrs)
      .then((normalized) => {
        // 写命令返回规范化后的完整列表，即使重新读取状态失败也不能继续用旧列表覆盖它。
        setStatus(
          (prev) =>
            prev && {
              ...prev,
              devices: prev.devices.map((dev) =>
                dev.deviceId === deviceId ? { ...dev, manualDirectAddrs: normalized } : dev,
              ),
            },
        )
        if (adding) setManualAddrInputs((prev) => ({ ...prev, [deviceId]: '' }))
        setManualAddrFeedback((prev) => ({
          ...prev,
          [deviceId]: {
            kind: 'ok',
            key: adding ? 'manualAddrsSaved' : 'manualAddrsRemoved',
          },
        }))
        return refreshStatus()
      })
      .catch(() => {
        setManualAddrFeedback((prev) => ({
          ...prev,
          [deviceId]: { kind: 'err', key: 'manualAddrsSaveError' },
        }))
      })
      .finally(() => {
        setManualAddrSaving(null)
      })
  }

  const handleAddManualAddr = (dev: SyncDeviceDto_Serialize) => {
    if (manualAddrSaving !== null) return
    const raw = (manualAddrInputs[dev.deviceId] ?? '').trim()
    const existing = dev.manualDirectAddrs
    const error = !isValidDirectSocketAddr(raw)
      ? 'manualAddrsInvalid'
      : existing.includes(raw)
        ? 'manualAddrsDuplicate'
        : existing.length >= MAX_MANUAL_DIRECT_ADDRS
          ? 'manualAddrsLimit'
          : null
    if (error) {
      setManualAddrFeedback((prev) => ({
        ...prev,
        [dev.deviceId]: { kind: 'err', key: error },
      }))
      return
    }
    saveManualAddrs(dev.deviceId, [...existing, raw], true)
  }

  const handleRemoveManualAddr = (dev: SyncDeviceDto_Serialize, addrToRemove: string) => {
    if (manualAddrSaving !== null) return
    const nextAddrs = dev.manualDirectAddrs.filter((addr) => addr !== addrToRemove)
    saveManualAddrs(dev.deviceId, nextAddrs, false)
  }

  const effectiveRelayMode = status?.effectiveRelayMode ?? null
  const relayReady =
    service === null &&
    effectiveRelayMode === savedRelayMode &&
    (savedRelayMode !== 'custom' || status?.effectiveCustomRelayUrl === savedCustomRelayUrl)

  const relayHint = relaySaving
    ? 'relaySaving'
    : !syncEnabled
      ? 'relayPaused'
      : statusError
        ? 'relayUnconfirmed'
        : status?.transportStartFailed
          ? 'relayFailed'
          : !relayReady
            ? 'relayApplying'
            : savedRelayMode === 'disabled'
              ? 'relayDirectOnly'
              : null

  const portChanged = portDraft.trim() !== savedSyncPortText
  const localDirectAddrs = status?.localDirectAddrs ?? []
  const devices =
    status?.devices.map((dev) => ({
      dev,
      ...peerStatus(dev, service),
      route: currentRoute(dev, service, relaySaving || !relayReady),
    })) ?? []
  const peers = devices.filter(({ dev }) => dev.syncMode !== 'off')

  return (
    <>
      <GlassCard className="settings-surface" surface="group">
        <div className="settings-row">
          <div className="settings-label">
            <p>{t('settings.sync.enabled')}</p>
            <p className="settings-note">{t('settings.sync.enabledDesc')}</p>
          </div>
          <GlassSwitch
            label={t('settings.sync.enabled')}
            checked={syncEnabled}
            disabled={!loaded}
            onChange={(nextEnabled) => {
              void onApplySettings({ syncEnabled: nextEnabled })
            }}
          />
        </div>

        <div className="settings-row" data-sync-relay="">
          <div className="settings-sync-stack">
            <div className="settings-device-status-row">
              <div className="settings-label">
                <p>
                  {t('settings.sync.relayPolicy')}
                  {effectiveRelayMode && service === null ? (
                    <span className="settings-badge settings-active">
                      {t('settings.sync.relayEffective', {
                        mode: t(RELAY_MODE_LABEL[effectiveRelayMode]),
                      })}
                    </span>
                  ) : null}
                </p>
              </div>
              <GlassTabs
                label={t('settings.sync.relayPolicy')}
                items={RELAY_MODES.map(({ value, labelKey }) => ({
                  value,
                  label: t(labelKey),
                }))}
                value={relayModeDraft}
                disabled={!loaded || busy}
                onChange={handleRelayModeChange}
              />
            </div>

            <p className="settings-note" aria-live="polite">
              {t(RELAY_MODE_LABEL[relayModeDraft] + 'Desc')}
            </p>
            {relayModeDraft === 'custom' ? (
              <div className="settings-sync-stack">
                <div className="settings-sync-inline">
                  <input
                    type="url"
                    data-glass-skip=""
                    className="settings-field settings-sync-input"
                    aria-label={t('settings.sync.customRelayUrl')}
                    placeholder={t('settings.sync.customRelayPlaceholder')}
                    spellCheck={false}
                    autoComplete="off"
                    value={customRelayUrlDraft}
                    disabled={!loaded || busy}
                    onChange={(e) => {
                      changeRelayUrl(e.target.value)
                    }}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' && !isImeComposing(e.nativeEvent)) {
                        e.preventDefault()
                        handleApplyCustomRelay()
                      }
                    }}
                  />
                  <GlassButton
                    size="sm"
                    variant="secondary"
                    disabled={
                      networkDisabled || busy || relayTesting || !customRelayUrlDraft.trim()
                    }
                    onClick={handleTestCustomRelay}
                  >
                    {t(
                      relayTesting
                        ? 'settings.sync.customRelayTesting'
                        : 'settings.sync.customRelayTest',
                    )}
                  </GlassButton>
                  <GlassButton
                    size="sm"
                    disabled={!loaded || busy || !customRelayUrlDraft.trim()}
                    onClick={handleApplyCustomRelay}
                  >
                    {t(
                      relaySaving
                        ? 'settings.sync.customRelayApplying'
                        : 'settings.sync.customRelayApply',
                    )}
                  </GlassButton>
                </div>
                <p className="settings-note">{t('settings.sync.customRelayHint')}</p>
                {customRelayError ? (
                  <p role="alert" className="settings-note settings-error">
                    {t('settings.sync.' + customRelayError)}
                  </p>
                ) : null}
                {relayTestResult ? (
                  <p
                    role="status"
                    className={cn(
                      'settings-note',
                      relayTestResult.reachable ? 'settings-sync-success' : 'settings-error',
                    )}
                  >
                    {relayTestResult.reachable
                      ? t('settings.sync.customRelayReachable', {
                          rtt: relayTestResult.rttMs ?? 0,
                        })
                      : t(
                          relayTestResult.error === 'relay_timeout'
                            ? 'settings.sync.customRelayTimeout'
                            : 'settings.sync.customRelayUnreachable',
                        )}
                  </p>
                ) : null}
              </div>
            ) : null}

            {relayHint ? (
              <p
                role={relayHint === 'relayFailed' ? 'alert' : 'status'}
                className={cn('settings-note', relayHint === 'relayFailed' && 'settings-error')}
              >
                {t('settings.sync.' + relayHint)}
              </p>
            ) : null}
          </div>
        </div>

        <div className="settings-row">
          <div className="settings-label">
            <p>{t('settings.sync.lanDiscovery')}</p>
            <p className="settings-note">{t('settings.sync.lanDiscoveryDesc')}</p>
          </div>
          <GlassSwitch
            label={t('settings.sync.lanDiscovery')}
            checked={settings.lanDiscovery ?? true}
            disabled={!loaded || busy}
            onChange={handleLanDiscovery}
          />
        </div>

        <div className="settings-row">
          <div className="settings-label">
            <p>{t('settings.sync.syncPort')}</p>
            <p className="settings-note">{t('settings.sync.syncPortDesc')}</p>
            {portError ? (
              <p role="alert" className="settings-note settings-error">
                {t('settings.sync.' + portError)}
              </p>
            ) : null}
          </div>
          <div className="settings-actions">
            <input
              type="text"
              inputMode="numeric"
              data-glass-skip=""
              className="settings-field settings-sync-port-input"
              aria-label={t('settings.sync.syncPort')}
              placeholder={t('settings.sync.syncPortPlaceholder')}
              spellCheck={false}
              autoComplete="off"
              value={portDraft}
              disabled={!loaded || busy}
              onChange={(e) => {
                setPortDraft(e.target.value)
                setPortError(null)
              }}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !isImeComposing(e.nativeEvent) && portChanged) {
                  e.preventDefault()
                  handleSavePort()
                }
              }}
            />
            <GlassButton
              size="sm"
              variant="secondary"
              disabled={!loaded || busy || !portChanged}
              onClick={handleSavePort}
            >
              {t(portSaving ? 'settings.sync.syncPortSaving' : 'settings.sync.syncPortSave')}
            </GlassButton>
          </div>
        </div>

        <div className="settings-row">
          <div className="settings-label">
            <p>{t('settings.sync.universalClipboard')}</p>
            <p className="settings-note">{t('settings.sync.universalClipboardDesc')}</p>
          </div>
          <GlassSwitch
            label={t('settings.sync.universalClipboard')}
            checked={settings.universalClipboard ?? false}
            disabled={!loaded}
            onChange={(universalClipboard) => {
              void onApplySettings({ universalClipboard })
            }}
          />
        </div>

        {status ? (
          <div className="settings-row settings-sync-local-row">
            <div className="settings-label" data-glass-skip="">
              <p>
                {t('settings.sync.thisDevice')}: {status.deviceName}
                {service ? (
                  <span className="settings-badge">{t('settings.sync.' + service)}</span>
                ) : null}
              </p>
              <p className="settings-note settings-id">{status.localDeviceId}</p>
              <div className="settings-sync-local-addrs">
                <p className="settings-note">
                  {t('settings.sync.localDirectAddrs')}:{' '}
                  {localDirectAddrs.length > 0 ? (
                    <span className="settings-sync-addr-chip">{localDirectAddrs[0]}</span>
                  ) : (
                    t('settings.sync.localDirectAddrsEmpty')
                  )}
                </p>
                {localDirectAddrs.length > 1 ? (
                  <details className="settings-device-details settings-sync-local-details">
                    <summary>
                      {t('settings.sync.moreDirectAddrs', { count: localDirectAddrs.length })}
                    </summary>
                    <div className="settings-sync-local-list">
                      {localDirectAddrs.map((addr) => (
                        <div key={addr} className="settings-sync-local-item">
                          <span className="settings-sync-addr-chip">{addr}</span>
                          <GlassButton
                            size="sm"
                            variant="secondary"
                            onClick={() => {
                              void copyValue(addr, t('settings.sync.directAddrCopied'))
                            }}
                          >
                            {t('settings.sync.copyDirectAddr')}
                          </GlassButton>
                        </div>
                      ))}
                    </div>
                  </details>
                ) : null}
              </div>
            </div>
            <div className="settings-actions">
              {localDirectAddrs.length > 0 ? (
                <GlassButton
                  size="sm"
                  variant="secondary"
                  onClick={() => {
                    void copyValue(localDirectAddrs[0], t('settings.sync.directAddrCopied'))
                  }}
                >
                  {t('settings.sync.copyDirectAddr')}
                </GlassButton>
              ) : null}
              <GlassButton
                size="sm"
                variant="secondary"
                onClick={() => {
                  void copyValue(status.localDeviceId, t('toast.copied'))
                }}
              >
                {t('settings.sync.copyId')}
              </GlassButton>
            </div>
          </div>
        ) : null}

        {statusError ? (
          <div className="settings-row">
            <p role="alert" className="settings-error">
              {t('settings.sync.statusError')}
            </p>
            <GlassButton
              size="sm"
              variant="secondary"
              onClick={() => {
                void refreshStatus()
              }}
            >
              {t('app.retry')}
            </GlassButton>
          </div>
        ) : null}
      </GlassCard>

      <GlassCard surface="group" className="settings-surface settings-block">
        <div className="settings-label">
          <h2>{t('settings.sync.pairTitle')}</h2>
          <p className="settings-note">{t('settings.sync.pairDesc')}</p>
        </div>
        <div className="settings-actions settings-leading">
          <GlassButton size="sm" disabled={busy || networkDisabled} onClick={handleCreateInvite}>
            {operation === 'invite' ? t('app.loading') : t('settings.sync.createInvite')}
          </GlassButton>
          {syncEnabled && inviteToken ? (
            <GlassButton
              size="sm"
              variant="secondary"
              onClick={() => {
                void copyValue(inviteToken, t('settings.sync.inviteCopied'))
              }}
            >
              {t('settings.sync.copyInvite')}
            </GlassButton>
          ) : null}
        </div>
        {syncEnabled && inviteToken ? (
          <textarea
            readOnly
            data-glass-skip=""
            aria-label={t('settings.sync.createInvite')}
            rows={2}
            value={inviteToken}
            className="settings-field"
          />
        ) : null}
        <div className="settings-pair">
          <input
            type="text"
            data-glass-skip=""
            className="settings-field settings-pair-input"
            aria-label={t('settings.sync.tokenPlaceholder')}
            placeholder={t('settings.sync.tokenPlaceholder')}
            spellCheck={false}
            autoComplete="off"
            value={joinToken}
            onChange={(e) => {
              setPairError(null)
              setJoinToken(e.target.value)
            }}
            onKeyDown={(e) => {
              if (
                e.key === 'Enter' &&
                !isImeComposing(e.nativeEvent) &&
                !busy &&
                !networkDisabled &&
                joinToken.trim()
              ) {
                e.preventDefault()
                handlePair()
              }
            }}
          />
          <GlassButton
            size="sm"
            disabled={busy || networkDisabled || !joinToken.trim()}
            onClick={handlePair}
          >
            {operation === 'pair' ? t('settings.sync.pairing') : t('settings.sync.pairAction')}
          </GlassButton>
        </div>
        {pairError ? (
          <p role="alert" className="settings-feedback settings-error" data-glass-skip="">
            {t('settings.sync.' + pairError)}
          </p>
        ) : null}
      </GlassCard>

      <GlassCard surface="group" className="settings-surface settings-block">
        <div className="settings-heading">
          <h2>{t('settings.sync.devicesTitle')}</h2>
          <div className="settings-actions">
            <GlassButton
              size="sm"
              variant="secondary"
              disabled={!loaded || !syncEnabled || checkingRoute}
              onClick={handleRefreshRoute}
            >
              {t(checkingRoute ? 'settings.sync.routeRefreshing' : 'settings.sync.refreshRoute')}
            </GlassButton>
            <GlassButton
              size="sm"
              variant="secondary"
              disabled={busy || !loaded || service !== null || peers.length === 0}
              onClick={handleReconnectAll}
            >
              {t(
                operation === 'reconnect'
                  ? 'settings.sync.reconnectingAll'
                  : 'settings.sync.reconnectAll',
              )}
            </GlassButton>
          </div>
        </div>
        <div className="settings-device-status-row" data-sync-global-data="">
          <strong>{t('settings.sync.dataGroup')}</strong>
          <GlassButton
            size="sm"
            variant="secondary"
            disabled={busy || !loaded || service !== null || peers.length === 0}
            onClick={handleSyncNow}
          >
            {operation === 'sync'
              ? t('settings.sync.statusWorking')
              : t('settings.sync.syncAllExplicit')}
          </GlassButton>
        </div>
        {routeFeedback && syncEnabled ? (
          <p role="status" className="settings-note settings-error">
            {t('settings.sync.' + routeFeedback)}
          </p>
        ) : null}
        {manualResult && !service ? (
          <>
            <span className="sr-only" role="status">
              {t('settings.sync.manualRunFinished')}
            </span>
            <details className="settings-device-details">
              <summary>{t('settings.sync.lastManualRun')}</summary>
              <p className="settings-note">
                {manualResult.attempted
                  ? t('settings.sync.syncResult', {
                      attempted: manualResult.attempted,
                      exchanged: manualResult.exchanged,
                    })
                  : t('settings.sync.syncNoTargets')}
              </p>
            </details>
          </>
        ) : null}
        {devices.length ? (
          devices.map(({ dev, connection, data, route }) => {
            const probe =
              dev.syncMode !== 'off' && service === null ? probeResults[dev.deviceId] : undefined

            const lastEvidence =
              dev.lastReceivedMs != null
                ? { label: 'receivedLast', value: dev.lastReceivedMs }
                : dev.lastExchangeMs != null
                  ? { label: 'exchangeLast', value: dev.lastExchangeMs }
                  : null
            const formatEvidenceTime = (value: number) =>
              new Intl.DateTimeFormat(i18n.language, {
                dateStyle: 'short',
                timeStyle: 'medium',
              }).format(value)

            const retrySeconds =
              connection === 'stateBackoff' && dev.nextRetryMs != null
                ? Math.max(0, Math.ceil((dev.nextRetryMs - nowMs) / 1000))
                : null

            const connectionLabel =
              retrySeconds != null && retrySeconds > 0
                ? t('settings.sync.stateBackoffCountdown', { seconds: retrySeconds })
                : t('settings.sync.' + connection)

            const showRouteRttBadge =
              dev.state === 'live' &&
              service === null &&
              (route === 'routeDirect' || route === 'routeRelay' || route === 'routeMixed')

            const routeRttLabel = showRouteRttBadge
              ? dev.rttMs != null
                ? t('settings.sync.routeWithRtt', {
                    route: t('settings.sync.' + route),
                    rtt: dev.rttMs,
                  })
                : t('settings.sync.' + route)
              : null

            const addrInput = manualAddrInputs[dev.deviceId] ?? ''
            const addrFeedback = manualAddrFeedback[dev.deviceId]
            const addrBusy = manualAddrSaving === dev.deviceId

            return (
              <div key={dev.deviceId} className="settings-device settings-device-compact">
                <div className="settings-device-name">
                  <strong>{dev.name}</strong>
                  <span className="settings-note">{dev.platform}</span>
                </div>
                <div className="settings-device-status-row" data-sync-connection="">
                  <div className="settings-device-status-label">
                    <strong>{t('settings.sync.connectionGroup')}</strong>
                    <span
                      className={cn(
                        'settings-badge',
                        (connection === 'stateLive' || connection === 'stateCatchingUp') &&
                          'settings-active',
                      )}
                    >
                      {connectionLabel}
                    </span>
                    {routeRttLabel ? (
                      <span className="settings-badge" data-sync-route-rtt="">
                        {routeRttLabel}
                      </span>
                    ) : null}
                  </div>
                  <div className="settings-actions">
                    <GlassButton
                      size="sm"
                      variant="secondary"
                      disabled={
                        busy || service !== null || dev.syncMode === 'off' || probing !== null
                      }
                      onClick={(event) => {
                        handleProbe(dev.deviceId, event.currentTarget)
                      }}
                    >
                      {t(
                        probing === dev.deviceId
                          ? 'settings.sync.probeWorking'
                          : 'settings.sync.probeDevice',
                      )}
                    </GlassButton>
                    <GlassButton
                      size="sm"
                      variant="secondary"
                      disabled={
                        busy ||
                        service !== null ||
                        dev.syncMode === 'off' ||
                        reconnectingPeer !== null
                      }
                      onClick={() => {
                        handleReconnectPeer(dev.deviceId, dev.name)
                      }}
                    >
                      {t(
                        reconnectingPeer === dev.deviceId
                          ? 'settings.sync.reconnectingDevice'
                          : 'settings.sync.reconnectDevice',
                      )}
                    </GlassButton>
                  </div>
                </div>
                <div className="settings-device-status-row" data-sync-data="">
                  <div className="settings-device-status-label">
                    <strong>{t('settings.sync.dataGroup')}</strong>
                    <span
                      className="settings-note"
                      data-sync-evidence={lastEvidence ? '' : undefined}
                    >
                      {lastEvidence
                        ? t('settings.sync.' + lastEvidence.label, {
                            time: formatEvidenceTime(lastEvidence.value),
                          })
                        : t('settings.sync.dataUnverified')}
                    </span>
                  </div>
                </div>
                <details className="settings-device-details">
                  <summary aria-label={t('settings.sync.deviceDetails', { name: dev.name })}>
                    {t('settings.sync.detailsLabel')}
                  </summary>
                  <div className="settings-device-extra">
                    <p className="settings-note">
                      {t('settings.sync.peerIdentity', { id: dev.deviceId.slice(-8) })}
                    </p>
                    {dev.diagnosticAlias ? (
                      <p className="settings-note">
                        {t('settings.about.diagnosticPeer', { id: dev.diagnosticAlias })}
                      </p>
                    ) : null}
                    {data && data !== 'exchangeWaiting' && data !== 'exchangeDone' ? (
                      <p className="settings-note">{t('settings.sync.' + data)}</p>
                    ) : null}
                    {route ? (
                      <p className="settings-note" data-sync-route="">
                        {t('settings.sync.pathBadge', { state: t('settings.sync.' + route) })}
                      </p>
                    ) : null}
                    {probe && probing !== dev.deviceId ? (
                      <p className="settings-note" role="status">
                        {probe.status === 'reached'
                          ? t('settings.sync.probeResult', {
                              path: t('settings.sync.' + PROBE_PATH[probe.path]),
                            })
                          : t(
                              'settings.sync.' +
                                (probe.status === 'unsupported'
                                  ? 'probeUnsupported'
                                  : 'probeUndetermined'),
                            )}
                      </p>
                    ) : null}
                    {dev.lastReceivedMs != null && dev.lastExchangeMs != null ? (
                      <p className="settings-note">
                        {t('settings.sync.exchangeLast', {
                          time: formatEvidenceTime(dev.lastExchangeMs),
                        })}
                      </p>
                    ) : null}

                    <div className="settings-sync-manual-box">
                      <p className="settings-sync-manual-title">
                        {t('settings.sync.manualAddrsTitle')}
                      </p>
                      <p className="settings-note">{t('settings.sync.manualAddrsDesc')}</p>
                      {dev.manualDirectAddrs.length > 0 ? (
                        <div className="settings-sync-addr-chips">
                          {dev.manualDirectAddrs.map((addr) => (
                            <span key={addr} className="settings-sync-addr-chip">
                              <span>{addr}</span>
                              <button
                                type="button"
                                className="settings-sync-addr-remove"
                                aria-label={t('settings.sync.manualAddrsRemove', { addr })}
                                disabled={addrBusy}
                                onClick={() => {
                                  handleRemoveManualAddr(dev, addr)
                                }}
                              >
                                ×
                              </button>
                            </span>
                          ))}
                        </div>
                      ) : (
                        <p className="settings-note">{t('settings.sync.manualAddrsEmpty')}</p>
                      )}
                      <div className="settings-sync-inline">
                        <input
                          type="text"
                          data-glass-skip=""
                          className="settings-field settings-sync-input"
                          aria-label={t('settings.sync.manualAddrsTitle')}
                          placeholder={t('settings.sync.manualAddrsPlaceholder')}
                          spellCheck={false}
                          autoComplete="off"
                          value={addrInput}
                          disabled={addrBusy}
                          onChange={(e) => {
                            const val = e.target.value
                            setManualAddrInputs((prev) => ({ ...prev, [dev.deviceId]: val }))
                            setManualAddrFeedback((prev) =>
                              prev[dev.deviceId] ? { ...prev, [dev.deviceId]: undefined } : prev,
                            )
                          }}
                          onKeyDown={(e) => {
                            if (
                              e.key === 'Enter' &&
                              !isImeComposing(e.nativeEvent) &&
                              addrInput.trim()
                            ) {
                              e.preventDefault()
                              handleAddManualAddr(dev)
                            }
                          }}
                        />
                        <GlassButton
                          size="sm"
                          variant="secondary"
                          disabled={addrBusy || !addrInput.trim()}
                          onClick={() => {
                            handleAddManualAddr(dev)
                          }}
                        >
                          {t(
                            addrBusy
                              ? 'settings.sync.manualAddrsSaving'
                              : 'settings.sync.manualAddrsAdd',
                          )}
                        </GlassButton>
                      </div>
                      {addrFeedback ? (
                        <p
                          role={addrFeedback.kind === 'err' ? 'alert' : 'status'}
                          className={cn(
                            'settings-note',
                            addrFeedback.kind === 'err'
                              ? 'settings-error'
                              : 'settings-sync-success',
                          )}
                        >
                          {t('settings.sync.' + addrFeedback.key)}
                        </p>
                      ) : null}

                      {dev.lastDirectAddrs.length > 0 ? (
                        <div className="settings-sync-stack">
                          <p className="settings-note">{t('settings.sync.lastDirectAddrsTitle')}</p>
                          <div className="settings-sync-addr-chips">
                            {dev.lastDirectAddrs.map((addr) => (
                              <span
                                key={addr}
                                className="settings-sync-addr-chip settings-sync-addr-chip-muted"
                              >
                                {addr}
                              </span>
                            ))}
                          </div>
                          <p className="settings-note">{t('settings.sync.lastDirectAddrsHint')}</p>
                        </div>
                      ) : null}
                    </div>

                    <div className="settings-actions">
                      <LightSelect
                        label={t('settings.sync.syncMode')}
                        items={SYNC_MODES.map(({ value, labelKey }) => ({
                          value,
                          label: t(labelKey),
                        }))}
                        value={dev.syncMode}
                        disabled={busy}
                        onChange={(value) => {
                          const mode = SYNC_MODES.find((item) => item.value === value)
                          if (mode) handleChangeMode(dev.deviceId, mode.value)
                        }}
                      />
                      <GlassButton
                        variant="destructive"
                        size="sm"
                        disabled={busy}
                        onClick={() => {
                          handleRemoveDevice(dev.deviceId)
                        }}
                      >
                        <HugeiconsIcon icon={Delete02Icon} strokeWidth={1.9} aria-hidden="true" />
                        {t('settings.sync.remove')}
                      </GlassButton>
                    </div>
                  </div>
                </details>
              </div>
            )
          })
        ) : !statusError ? (
          <p className="settings-note settings-empty">
            {status ? t('settings.sync.noDevices') : t('app.loading')}
          </p>
        ) : null}
      </GlassCard>
    </>
  )
}
