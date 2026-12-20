import { AlertCircleIcon, Delete02Icon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton, GlassCard, GlassSwitch, GlassTabs } from '@/components/glass'
import { LightSelect } from '@/features/search/LightKindSelect'
import { MailboxSettings } from '@/features/settings/MailboxSettings'
import { cn } from '@/lib/cn'
import { onSyncChanged } from '@/lib/events'
import {
  type SettingsPatch_Deserialize,
  commands,
  type MailboxStatusDto_Serialize,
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
  saving: boolean
  feedback: { kind: 'ok' | 'err'; text: string } | null
  onApplySettings: (patch: SettingsPatch_Deserialize) => Promise<boolean>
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

const UCB_WINDOWS: readonly { value: number; labelKey: string }[] = [
  { value: 15, labelKey: 'settings.sync.ucbWindow15' },
  { value: 30, labelKey: 'settings.sync.ucbWindow30' },
  { value: 60, labelKey: 'settings.sync.ucbWindow60' },
]

const IMAGE_LIMITS: readonly { value: number; labelKey: string }[] = [
  { value: 5, labelKey: 'settings.sync.imageLimit5' },
  { value: 16, labelKey: 'settings.sync.imageLimit16' },
  { value: 32, labelKey: 'settings.sync.imageLimit32' },
  { value: 0, labelKey: 'settings.sync.imageLimitManual' },
]

const PAIR_TABS = [
  { value: 'join', labelKey: 'settings.sync.pairTabJoin' },
  { value: 'create', labelKey: 'settings.sync.pairTabCreate' },
] as const

const MAX_MANUAL_DIRECT_ADDRS = 8

function shortDeviceId(id: string): string {
  if (id.length <= 16) return id
  return `${id.slice(0, 8)}…${id.slice(-8)}`
}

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
    const row = active.closest('.settings-sync-manual-box, .settings-sync-subrow, .settings-row')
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

export function SyncSettings({ saving, feedback, onApplySettings, onFeedback }: SyncSettingsProps) {
  const { t, i18n } = useTranslation()
  const settings = useSettingsStore((s) => s.settings)
  const loaded = useSettingsStore((s) => s.loaded)

  const [statusError, setStatusError] = useState(false)
  const [status, setStatus] = useState<SyncStatusDto_Serialize | null>(null)
  const [mailboxStatus, setMailboxStatus] = useState<MailboxStatusDto_Serialize | null>(null)
  const [manualResult, setManualResult] = useState<SyncNowDto | null>(null)

  const [pairOpen, setPairOpen] = useState(false)
  const [pairTab, setPairTab] = useState<'join' | 'create'>('join')
  const [inviteToken, setInviteToken] = useState<string | null>(null)
  const [pairError, setPairError] = useState<string | null>(null)
  const [joinToken, setJoinToken] = useState('')
  const [operation, setOperation] = useState<'invite' | 'pair' | 'sync' | 'mode' | 'remove' | null>(
    null,
  )

  const [expandedDevices, setExpandedDevices] = useState<Record<string, boolean | undefined>>({})
  const [confirmRemoveDeviceId, setConfirmRemoveDeviceId] = useState<string | null>(null)
  const [advancedOpen, setAdvancedOpen] = useState(false)

  const savedRelayMode: RelayModeSetting =
    settings.relayMode ?? (settings.allowRelay === false ? 'disabled' : 'default')
  const savedCustomRelayUrl = settings.customRelayUrl ?? ''
  const savedSyncPortText = settings.syncPort != null ? String(settings.syncPort) : ''
  const savedUcbWindow = settings.universalClipboardWindowSecs ?? 30
  const savedImageLimitMb = settings.autoFetchImageMaxMb ?? 16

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
  const [contentSaving, setContentSaving] = useState(false)
  const [portError, setPortError] = useState<string | null>(null)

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
  const relayWrite = useRef(false)

  const busy = operation !== null || relaySaving || lanSaving || portSaving || contentSaving
  const rememberFocus = useSaveFocus(relaySaving || lanSaving || portSaving || contentSaving)
  const rememberAddressFocus = useSaveFocus(manualAddrSaving !== null)
  const rememberTestFocus = useSaveFocus(relayTesting)
  const syncEnabled = settings.syncEnabled ?? true
  const universalClipboard = settings.universalClipboard ?? false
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

    // 订阅完成后的快照覆盖注册期间的变化，StrictMode 已卸载的实例不读状态。
    const subscribe = async () => {
      try {
        const fn = await onSyncChanged(() => {
          if (unlisten) fetchStatus()
        })
        if (!active) {
          fn()
          return
        }
        unlisten = fn
      } catch {
        console.warn('Unable to subscribe to sync changes')
      }
      if (!active) return
      window.addEventListener('focus', fetchStatus)
      fetchStatus()
    }
    void subscribe()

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

  const handleUcbWindowChange = (value: string) => {
    const option = UCB_WINDOWS.find((item) => String(item.value) === value)
    if (!option || busy || option.value === savedUcbWindow) return
    rememberFocus()
    setContentSaving(true)
    void onApplySettings({ universalClipboardWindowSecs: option.value }).finally(() => {
      setContentSaving(false)
    })
  }

  const handleImageLimitChange = (value: string) => {
    const option = IMAGE_LIMITS.find((item) => String(item.value) === value)
    if (!option || busy || option.value === savedImageLimitMb) return
    rememberFocus()
    setContentSaving(true)
    void onApplySettings({ autoFetchImageMaxMb: option.value }).finally(() => {
      setContentSaving(false)
    })
  }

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

  const handleProbe = (deviceId: string) => {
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
      .then(() => {
        setConfirmRemoveDeviceId(null)
        return refreshStatus()
      })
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
  const onlineCount =
    status?.onlineCount ?? devices.filter(({ dev }) => dev.state === 'live').length

  const statusBadgeText =
    service === 'paused'
      ? t('settings.sync.badgePaused')
      : service === 'starting'
        ? t('settings.sync.badgeStarting')
        : service === 'statusStartFailed'
          ? t('settings.sync.badgeStartFailed')
          : service === 'statusUnknown'
            ? t('settings.sync.statusUnknown')
            : onlineCount === 1
              ? t('settings.sync.badgeOnlineOne')
              : t('settings.sync.badgeOnline', { count: onlineCount })

  const formatSyncTime = (value: number) =>
    new Intl.DateTimeFormat(i18n.language, {
      dateStyle: 'short',
      timeStyle: 'short',
    }).format(value)

  return (
    <>
      <div className="settings-heading" data-sync-heading="">
        <div className="settings-heading-main">
          <h1>{t('settings.nav.sync')}</h1>
          <span
            className={cn(
              'settings-badge',
              'settings-sync-status-pill',
              service === null && 'settings-active',
              (service === 'statusStartFailed' || service === 'statusUnknown') && 'settings-error',
            )}
            data-sync-status-badge=""
          >
            {statusBadgeText}
          </span>
        </div>
        <span
          data-glass-skip=""
          role="status"
          className={cn('settings-feedback', feedback?.kind === 'err' && 'settings-error')}
        >
          {!loaded ? t('app.loading') : saving ? t('settings.saving') : feedback?.text}
        </span>
      </div>

      {/* 分组 1 · 常规 */}
      <section className="settings-sync-section" data-sync-section="general">
        <div className="settings-sync-section-header">
          <h2 className="settings-sync-section-title">{t('settings.sync.sectionGeneral')}</h2>
        </div>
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

          {status ? (
            <div className="settings-row">
              <div className="settings-label" data-glass-skip="">
                <p>
                  {t('settings.sync.localIdentity')} · {status.deviceName}
                </p>
                <p className="settings-note settings-id" title={status.localDeviceId}>
                  {shortDeviceId(status.localDeviceId)}
                </p>
              </div>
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
      </section>

      {/* 分组 2 · 已配对设备 */}
      <section className="settings-sync-section" data-sync-section="devices">
        <div className="settings-sync-section-header">
          <h2 className="settings-sync-section-title">{t('settings.sync.sectionDevices')}</h2>
          <div className="settings-actions">
            <GlassButton
              size="sm"
              variant="secondary"
              disabled={busy || !loaded || service !== null || peers.length === 0}
              onClick={handleSyncNow}
            >
              {operation === 'sync' ? t('settings.sync.statusWorking') : t('settings.sync.syncNow')}
            </GlassButton>
            <GlassButton
              size="sm"
              data-sync-pair-toggle=""
              aria-expanded={pairOpen}
              disabled={!loaded}
              onClick={() => {
                setPairOpen((prev) => !prev)
                setPairError(null)
              }}
            >
              {t('settings.sync.addDevice')}
            </GlassButton>
          </div>
        </div>

        {pairOpen ? (
          <GlassCard surface="group" className="settings-surface settings-block">
            <div className="settings-sync-stack" data-sync-pair-panel="">
              <div className="settings-sync-pair-header">
                <GlassTabs
                  label={t('settings.sync.pairTitle')}
                  items={PAIR_TABS.map(({ value, labelKey }) => ({
                    value,
                    label: t(labelKey),
                  }))}
                  value={pairTab}
                  onChange={(value) => {
                    if (value === 'join' || value === 'create') {
                      setPairTab(value)
                      setPairError(null)
                    }
                  }}
                />
                <GlassButton
                  size="sm"
                  variant="secondary"
                  onClick={() => {
                    setPairOpen(false)
                    setPairError(null)
                  }}
                >
                  {t('settings.sync.collapse')}
                </GlassButton>
              </div>

              {pairTab === 'join' ? (
                <>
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
                      {operation === 'pair'
                        ? t('settings.sync.pairing')
                        : t('settings.sync.pairAction')}
                    </GlassButton>
                  </div>
                  {pairError ? (
                    <p role="alert" className="settings-feedback settings-error" data-glass-skip="">
                      {t('settings.sync.' + pairError)}
                    </p>
                  ) : null}
                </>
              ) : (
                <>
                  <p className="settings-note">{t('settings.sync.pairDesc')}</p>
                  <div className="settings-actions settings-leading">
                    <GlassButton
                      size="sm"
                      disabled={busy || networkDisabled}
                      onClick={handleCreateInvite}
                    >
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
                </>
              )}
            </div>
          </GlassCard>
        ) : null}

        <GlassCard surface="group" className="settings-surface settings-block">
          {manualResult && !service ? (
            <p className="settings-note" role="status">
              {manualResult.attempted
                ? t('settings.sync.syncResult', {
                    attempted: manualResult.attempted,
                    exchanged: manualResult.exchanged,
                  })
                : t('settings.sync.syncNoTargets')}
            </p>
          ) : null}

          {devices.length ? (
            devices.map(({ dev, connection, data, route }) => {
              const isExpanded = expandedDevices[dev.deviceId] ?? false
              const probe =
                dev.syncMode !== 'off' && service === null ? probeResults[dev.deviceId] : undefined

              const lastSyncMs = dev.lastReceivedMs ?? dev.lastExchangeMs ?? null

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

              const showMailboxFallback =
                settings.mailboxEnabled === true &&
                mailboxStatus?.enabled &&
                mailboxStatus.configured &&
                !mailboxStatus.circuitBroken &&
                dev.trusted &&
                dev.syncMode !== 'off' &&
                (dev.state === 'idle' || dev.state === 'backoff')

              return (
                <div key={dev.deviceId} className="settings-device settings-device-compact">
                  <div className="settings-sync-device-row">
                    <div className="settings-sync-device-main">
                      <div className="settings-sync-device-title">
                        <strong>{dev.name}</strong>
                        <span
                          className={cn(
                            'settings-badge',
                            (connection === 'stateLive' || connection === 'stateCatchingUp') &&
                              'settings-active',
                          )}
                        >
                          {connectionLabel}
                        </span>
                        {showMailboxFallback ? (
                          <span
                            className="settings-badge settings-active"
                            data-sync-mailbox-fallback=""
                          >
                            {t('settings.sync.mailboxFallbackBadge')}
                          </span>
                        ) : null}
                        {routeRttLabel ? (
                          <span className="settings-badge" data-sync-route-rtt="">
                            {routeRttLabel}
                          </span>
                        ) : null}
                      </div>
                      <div className="settings-sync-device-meta">
                        <span className="settings-note">{dev.platform}</span>
                        <span className="settings-note" aria-hidden="true">
                          ·
                        </span>
                        <span className="settings-note">
                          {lastSyncMs != null
                            ? t('settings.sync.lastSyncAt', { time: formatSyncTime(lastSyncMs) })
                            : t('settings.sync.noSyncYet')}
                        </span>
                      </div>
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
                        size="sm"
                        variant="secondary"
                        data-sync-device-details-toggle=""
                        aria-expanded={isExpanded}
                        onClick={() => {
                          setExpandedDevices((prev) => ({
                            ...prev,
                            [dev.deviceId]: !prev[dev.deviceId],
                          }))
                        }}
                      >
                        {isExpanded
                          ? t('settings.sync.collapse')
                          : t('settings.sync.connectionDetails')}
                      </GlassButton>
                    </div>
                  </div>

                  {isExpanded ? (
                    <div className="settings-sync-device-panel" data-sync-device-details="">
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
                      </div>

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
                            <p className="settings-note">
                              {t('settings.sync.lastDirectAddrsTitle')}
                            </p>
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
                          </div>
                        ) : null}
                      </div>

                      <div className="settings-actions">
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
                              : 'settings.sync.reconnectNow',
                          )}
                        </GlassButton>
                        <GlassButton
                          size="sm"
                          variant="secondary"
                          disabled={
                            busy || service !== null || dev.syncMode === 'off' || probing !== null
                          }
                          onClick={() => {
                            handleProbe(dev.deviceId)
                          }}
                        >
                          {t(
                            probing === dev.deviceId
                              ? 'settings.sync.probeWorking'
                              : 'settings.sync.probeLink',
                          )}
                        </GlassButton>
                        <GlassButton
                          variant="destructive"
                          size="sm"
                          data-sync-remove-trigger=""
                          disabled={busy}
                          onClick={() => {
                            setConfirmRemoveDeviceId((cur) =>
                              cur === dev.deviceId ? null : dev.deviceId,
                            )
                          }}
                        >
                          <HugeiconsIcon icon={Delete02Icon} strokeWidth={1.9} aria-hidden="true" />
                          {t('settings.sync.removeDevice')}
                        </GlassButton>
                      </div>

                      {confirmRemoveDeviceId === dev.deviceId ? (
                        <div className="settings-mailbox-confirm" data-sync-remove-confirm="">
                          <p className="settings-mailbox-banner-title">
                            {t('settings.sync.removeConfirmTitle', { name: dev.name })}
                          </p>
                          <p className="settings-note">{t('settings.sync.removeConfirmDesc')}</p>
                          {settings.mailboxEverSyncedConfig ? (
                            <div
                              role="alert"
                              data-sync-token-rotation-warning=""
                              className="settings-mailbox-banner settings-mailbox-banner-danger"
                            >
                              <HugeiconsIcon
                                icon={AlertCircleIcon}
                                strokeWidth={1.9}
                                className="settings-mailbox-banner-icon"
                                aria-hidden="true"
                              />
                              <div className="settings-mailbox-banner-body">
                                <p className="settings-note settings-error">
                                  {t('settings.sync.removeTokenRotationWarning')}
                                </p>
                              </div>
                            </div>
                          ) : null}
                          <div className="settings-actions">
                            <GlassButton
                              size="sm"
                              variant="secondary"
                              disabled={busy}
                              onClick={() => {
                                setConfirmRemoveDeviceId(null)
                              }}
                            >
                              {t('settings.sync.removeCancel')}
                            </GlassButton>
                            <GlassButton
                              size="sm"
                              variant="destructive"
                              data-sync-remove-confirm-btn=""
                              disabled={busy}
                              onClick={() => {
                                handleRemoveDevice(dev.deviceId)
                              }}
                            >
                              {t('settings.sync.removeConfirmAction')}
                            </GlassButton>
                          </div>
                        </div>
                      ) : null}
                    </div>
                  ) : null}
                </div>
              )
            })
          ) : !statusError ? (
            <p className="settings-note settings-empty">
              {status ? t('settings.sync.noDevices') : t('app.loading')}
            </p>
          ) : null}
        </GlassCard>
      </section>

      {/* 分组 3 · 内容与附件 */}
      <section className="settings-sync-section" data-sync-section="content">
        <div className="settings-sync-section-header">
          <h2 className="settings-sync-section-title">{t('settings.sync.sectionContent')}</h2>
        </div>
        <GlassCard className="settings-surface" surface="group">
          <div className="settings-row">
            <div className="settings-label">
              <p>{t('settings.sync.universalClipboard')}</p>
              <p className="settings-note">{t('settings.sync.universalClipboardDesc')}</p>
            </div>
            <GlassSwitch
              label={t('settings.sync.universalClipboard')}
              checked={universalClipboard}
              disabled={!loaded || busy}
              onChange={(nextValue) => {
                void onApplySettings({ universalClipboard: nextValue })
              }}
            />
          </div>

          {universalClipboard ? (
            <div className="settings-row" data-sync-ucb-window="">
              <div className="settings-label">
                <p>{t('settings.sync.ucbWindow')}</p>
              </div>
              <GlassTabs
                label={t('settings.sync.ucbWindow')}
                items={UCB_WINDOWS.map(({ value, labelKey }) => ({
                  value: String(value),
                  label: t(labelKey),
                }))}
                value={String(savedUcbWindow)}
                disabled={!loaded || busy}
                onChange={handleUcbWindowChange}
              />
            </div>
          ) : null}

          <div className="settings-row" data-sync-image-limit="">
            <div className="settings-sync-stack">
              <div className="settings-device-status-row">
                <div className="settings-label">
                  <p>{t('settings.sync.imageLimit')}</p>
                </div>
                <GlassTabs
                  label={t('settings.sync.imageLimit')}
                  items={IMAGE_LIMITS.map(({ value, labelKey }) => ({
                    value: String(value),
                    label: t(labelKey),
                  }))}
                  value={String(savedImageLimitMb)}
                  disabled={!loaded || busy}
                  onChange={handleImageLimitChange}
                />
              </div>
              <p className="settings-note" aria-live="polite">
                {savedImageLimitMb === 0
                  ? t('settings.sync.imageLimitDescManual')
                  : t('settings.sync.imageLimitDescMb', { mb: savedImageLimitMb })}
              </p>
            </div>
          </div>
        </GlassCard>
      </section>

      {/* 分组 4 · 网络与连接 */}
      <section className="settings-sync-section" data-sync-section="network">
        <div className="settings-sync-section-header">
          <h2 className="settings-sync-section-title">{t('settings.sync.sectionNetwork')}</h2>
        </div>
        <GlassCard className="settings-surface" surface="group">
          <div className="settings-row" data-sync-relay="">
            <div className="settings-sync-stack">
              <div className="settings-device-status-row">
                <div className="settings-label">
                  <p>{t('settings.sync.connectionPolicy')}</p>
                </div>
                <GlassTabs
                  label={t('settings.sync.connectionPolicy')}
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
                          : 'settings.sync.customRelaySave',
                      )}
                    </GlassButton>
                  </div>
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

          <div className="settings-row" data-sync-advanced-network="">
            <div className="settings-sync-stack">
              <div className="settings-device-status-row">
                <div className="settings-label">
                  <p>{t('settings.sync.advancedNetwork')}</p>
                  <p className="settings-note">{t('settings.sync.advancedNetworkDesc')}</p>
                </div>
                <GlassButton
                  size="sm"
                  variant="secondary"
                  data-sync-advanced-toggle=""
                  aria-expanded={advancedOpen}
                  onClick={() => {
                    setAdvancedOpen((prev) => !prev)
                  }}
                >
                  {advancedOpen ? t('settings.sync.collapse') : t('settings.sync.expand')}
                </GlassButton>
              </div>

              {advancedOpen ? (
                <div className="settings-sync-advanced-panel" data-sync-advanced-panel="">
                  <div className="settings-sync-subrow">
                    <div className="settings-label">
                      <p>{t('settings.sync.preferredUdpPort')}</p>
                      <p className="settings-note">{t('settings.sync.preferredUdpPortDesc')}</p>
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
                        aria-label={t('settings.sync.preferredUdpPort')}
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
                        {t(
                          portSaving
                            ? 'settings.sync.syncPortSaving'
                            : 'settings.sync.syncPortSave',
                        )}
                      </GlassButton>
                    </div>
                  </div>

                  <div className="settings-sync-subrow">
                    <div className="settings-label" data-glass-skip="">
                      <p>{t('settings.sync.localListenAddrs')}</p>
                      {localDirectAddrs.length > 0 ? (
                        <div className="settings-sync-addr-chips">
                          {localDirectAddrs.map((addr) => (
                            <span key={addr} className="settings-sync-addr-chip">
                              {addr}
                            </span>
                          ))}
                        </div>
                      ) : (
                        <p className="settings-note">{t('settings.sync.localDirectAddrsEmpty')}</p>
                      )}
                    </div>
                    {localDirectAddrs.length > 0 ? (
                      <GlassButton
                        size="sm"
                        variant="secondary"
                        onClick={() => {
                          void copyValue(
                            localDirectAddrs.join('\n'),
                            t('settings.sync.directAddrCopied'),
                          )
                        }}
                      >
                        {t('settings.sync.copyAddr')}
                      </GlassButton>
                    ) : null}
                  </div>
                </div>
              ) : null}
            </div>
          </div>
        </GlassCard>
      </section>

      {/* 分组 5 · 离线加密信箱 */}
      <MailboxSettings
        onFeedback={onFeedback}
        status={mailboxStatus}
        setStatus={setMailboxStatus}
      />
    </>
  )
}
