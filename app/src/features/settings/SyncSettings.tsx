import { Delete02Icon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { useCallback, useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton, GlassCard, GlassSelect, GlassSwitch } from '@/components/glass'
import { cn } from '@/lib/cn'
import { onSyncChanged } from '@/lib/events'
import {
  type AppSettings,
  commands,
  type PeerStateDto,
  type SyncModeDto,
  type SyncStatusDto_Serialize,
} from '@/lib/ipc'
import { useSettingsStore } from '@/stores/settings'

interface SyncSettingsProps {
  onApplySettings: (patch: Partial<AppSettings>) => Promise<void>
  onFeedback: (feedback: { kind: 'ok' | 'err'; text: string } | null) => void
}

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

function peerStateBadge(
  state: PeerStateDto,
  t: (key: string) => string,
): { label: string; className: string } {
  if (state === 'live') {
    return { label: t('settings.sync.stateLive'), className: 'settings-active' }
  }
  if (state === 'connecting' || state === 'handshaking' || state === 'catching_up') {
    return { label: t('settings.sync.stateSyncing'), className: 'settings-active' }
  }
  return { label: t('settings.sync.stateOffline'), className: 'settings-note' }
}

export function SyncSettings({ onApplySettings, onFeedback }: SyncSettingsProps) {
  const { t } = useTranslation()
  const settings = useSettingsStore((s) => s.settings)

  const loaded = useSettingsStore((s) => s.loaded)
  const [statusError, setStatusError] = useState(false)
  const [status, setStatus] = useState<SyncStatusDto_Serialize | null>(null)
  const [inviteToken, setInviteToken] = useState<string | null>(null)
  const [joinToken, setJoinToken] = useState('')
  const [operation, setOperation] = useState<'invite' | 'pair' | 'sync' | 'mode' | 'remove' | null>(
    null,
  )
  const busy = operation !== null

  const refreshStatus = useCallback(async () => {
    try {
      const next = await commands.syncStatus()
      setStatus(next)
      setStatusError(false)
    } catch {
      setStatusError(true)
    }
  }, [])

  useEffect(() => {
    let active = true
    let unlisten: (() => void) | null = null

    const fetchStatus = () => {
      void commands
        .syncStatus()
        .then((next) => {
          if (active) {
            setStatus(next)
            setStatusError(false)
          }
        })
        .catch(() => {
          if (active) setStatusError(true)
        })
    }

    fetchStatus()
    void onSyncChanged(() => {
      fetchStatus()
    }).then((fn) => {
      if (active) {
        unlisten = fn
      } else {
        fn()
      }
    })

    return () => {
      active = false
      unlisten?.()
    }
  }, [])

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

  const handleSyncNow = () => {
    setOperation('sync')
    onFeedback(null)
    void commands
      .syncNow()
      .then((count) => {
        onFeedback({ kind: 'ok', text: t('settings.sync.syncedPeers', { count }) })
        return refreshStatus()
      })
      .catch((err: unknown) => {
        onFeedback({ kind: 'err', text: errorMessage(err) })
      })
      .finally(() => {
        setOperation(null)
      })
  }

  const handleChangeMode = (deviceId: string, mode: SyncModeDto) => {
    setOperation('mode')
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
            checked={settings.syncEnabled ?? true}
            disabled={!loaded}
            onChange={(syncEnabled) => {
              void onApplySettings({ syncEnabled })
            }}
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
                <span className={cn('settings-badge', status.transportReady && 'settings-active')}>
                  {status.transportReady ? t('settings.sync.ready') : t('settings.sync.starting')}
                </span>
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
          <GlassButton size="sm" disabled={busy} onClick={handleCreateInvite}>
            {operation === 'invite' ? t('app.loading') : t('settings.sync.createInvite')}
          </GlassButton>
          {inviteToken ? (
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
        {inviteToken ? (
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
          <GlassButton size="sm" disabled={busy || !joinToken.trim()} onClick={handlePair}>
            {operation === 'pair' ? t('settings.sync.pairing') : t('settings.sync.pairAction')}
          </GlassButton>
        </div>
      </GlassCard>
      <GlassCard surface="group" className="settings-surface settings-block">
        <div className="settings-heading">
          <h2>{t('settings.sync.devicesTitle')}</h2>
          <GlassButton size="sm" variant="secondary" disabled={busy} onClick={handleSyncNow}>
            {operation === 'sync' ? t('app.loading') : t('settings.sync.syncNow')}
          </GlassButton>
        </div>
        {status?.devices.length ? (
          status.devices.map((dev) => {
            const badge = peerStateBadge(dev.state, t)
            return (
              <div key={dev.deviceId} className="settings-device">
                <div className="settings-label" data-glass-skip="">
                  <p>
                    {dev.name} <span className="settings-note">{dev.platform}</span>
                    <span className={cn('settings-badge', badge.className)}>{badge.label}</span>
                  </p>
                  <p className="settings-id settings-note">{dev.deviceId.slice(0, 16)}…</p>
                </div>
                <div className="settings-actions">
                  <GlassSelect
                    label={t('settings.sync.syncMode')}
                    items={SYNC_MODES.map(({ value, labelKey }) => ({ value, label: t(labelKey) }))}
                    value={dev.syncMode}
                    disabled={busy}
                    onChange={(value) => {
                      const mode = SYNC_MODES.find((m) => m.value === value)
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
