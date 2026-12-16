import { Delete02Icon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton, GlassCard, GlassSwitch } from '@/components/glass'
import { LightSelect } from '@/features/search/LightKindSelect'
import { cn } from '@/lib/cn'
import { onSyncChanged } from '@/lib/events'
import {
  type AppSettings,
  commands,
  type SyncDeviceDto_Serialize,
  type SyncModeDto,
  type SyncProbeDto,
  type SyncNowDto,
  type SyncStatusDto_Serialize,
} from '@/lib/ipc'
import { useSettingsStore } from '@/stores/settings'

interface SyncSettingsProps {
  onApplySettings: (patch: Partial<AppSettings>) => Promise<void>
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
      return { connection: 'stateLive', data: 'exchangeWorking' }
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

export function SyncSettings({ onApplySettings, onFeedback }: SyncSettingsProps) {
  const { t, i18n } = useTranslation()
  const settings = useSettingsStore((s) => s.settings)

  const loaded = useSettingsStore((s) => s.loaded)
  const [statusError, setStatusError] = useState(false)
  const [status, setStatus] = useState<SyncStatusDto_Serialize | null>(null)
  const [manualResult, setManualResult] = useState<SyncNowDto | null>(null)
  const [inviteToken, setInviteToken] = useState<string | null>(null)
  const [joinToken, setJoinToken] = useState('')
  const [operation, setOperation] = useState<'invite' | 'pair' | 'sync' | 'mode' | 'remove' | null>(
    null,
  )
  const [relaySaving, setRelaySaving] = useState(false)
  const [checkingRoute, setCheckingRoute] = useState(false)
  const [routeFeedback, setRouteFeedback] = useState<'routeRefreshFailed' | null>(null)
  const [probing, setProbing] = useState<string | null>(null)
  const [probeResults, setProbeResults] = useState<Record<string, SyncProbeDto>>({})
  const probingRef = useRef(false)
  const routeRead = useRef(false)
  const relayWrite = useRef(false)
  const relayControl = useRef<HTMLDivElement>(null)
  const returnRelayFocus = useRef(false)
  useLayoutEffect(() => {
    if (relaySaving || !returnRelayFocus.current) return
    returnRelayFocus.current = false
    if (document.activeElement === document.body) {
      relayControl.current
        ?.querySelector<HTMLElement>('[role="switch"]')
        ?.focus({ preventScroll: true })
    }
  }, [relaySaving])
  const busy = operation !== null || relaySaving
  const syncEnabled = settings.syncEnabled ?? true
  const networkDisabled = !loaded || !syncEnabled

  const [previousSyncEnabled, setPreviousSyncEnabled] = useState(syncEnabled)
  if (previousSyncEnabled !== syncEnabled) {
    setPreviousSyncEnabled(syncEnabled)
    setManualResult(null)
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

  const handleRelay = (allowRelay: boolean) => {
    if (relayWrite.current || busy) return
    relayWrite.current = true
    returnRelayFocus.current = relayControl.current?.contains(document.activeElement) ?? false
    setRelaySaving(true)
    setManualResult(null)
    // Apply the persisted preference, then reread effective policy from the current endpoint.
    void onApplySettings({ allowRelay }).finally(() => {
      void refreshStatus().finally(() => {
        relayWrite.current = false
        setRelaySaving(false)
      })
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
        onFeedback({ kind: 'err', text: errorMessage(err) })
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

  const service = serviceState(syncEnabled, status, statusError)
  const savedRelay: unknown = settings.allowRelay
  const effectiveRelay: unknown = status?.effectiveAllowRelay
  const allowRelay = typeof savedRelay === 'boolean' ? savedRelay : true
  const relaySupported =
    typeof savedRelay === 'boolean' &&
    (typeof effectiveRelay === 'boolean' || effectiveRelay === null)
  const relayReady =
    relaySupported && service === null && status?.effectiveAllowRelay === allowRelay
  const relayHint = relaySaving
    ? 'relaySaving'
    : !relaySupported
      ? status && loaded
        ? 'relayUnsupported'
        : null
      : !syncEnabled
        ? 'relayPaused'
        : statusError
          ? 'relayUnconfirmed'
          : status?.transportStartFailed
            ? 'relayFailed'
            : !relayReady
              ? 'relayApplying'
              : allowRelay
                ? null
                : 'relayDirectOnly'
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
            onChange={(syncEnabled) => {
              void onApplySettings({ syncEnabled })
            }}
          />
        </div>
        <div className="settings-row" data-sync-relay="" ref={relayControl}>
          <div className="settings-label">
            <p>{t('settings.sync.relayAllowed')}</p>
            <p className="settings-note">{t('settings.sync.relayDesc')}</p>
            {relayHint ? (
              <p
                role={relayHint === 'relayFailed' ? 'alert' : 'status'}
                className={cn('settings-note', relayHint === 'relayFailed' && 'settings-error')}
              >
                {t('settings.sync.' + relayHint)}
              </p>
            ) : null}
          </div>
          <GlassSwitch
            // The vendor switch has optimistic internal state. Recreate this instance at the
            // transaction boundary so it always reflects the actual saved preference.
            key={relaySaving ? 'saving' : 'settled'}
            label={t('settings.sync.relayAllowed')}
            checked={allowRelay}
            disabled={!loaded || !relaySupported || busy}
            onChange={handleRelay}
          />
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
          <div className="settings-row">
            <div className="settings-label" data-glass-skip="">
              <p>
                {t('settings.sync.thisDevice')}: {status.deviceName}
                {service ? (
                  <span className="settings-badge">{t('settings.sync.' + service)}</span>
                ) : null}
              </p>
              <p className="settings-note settings-id">{status.localDeviceId}</p>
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
              setJoinToken(e.target.value)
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
                        connection === 'stateLive' && 'settings-active',
                      )}
                    >
                      {t('settings.sync.' + connection)}
                    </span>
                  </div>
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
