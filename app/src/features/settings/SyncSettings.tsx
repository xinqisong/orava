import { useCallback, useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { Button } from '@/components/ui/button'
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
    return { label: t('settings.sync.stateLive'), className: 'text-success' }
  }
  if (state === 'connecting' || state === 'handshaking' || state === 'catching_up') {
    return { label: t('settings.sync.stateSyncing'), className: 'text-accent' }
  }
  return { label: t('settings.sync.stateOffline'), className: 'text-text-tertiary' }
}

export function SyncSettings({ onApplySettings, onFeedback }: SyncSettingsProps) {
  const { t } = useTranslation()
  const settings = useSettingsStore((s) => s.settings)

  const [status, setStatus] = useState<SyncStatusDto_Serialize | null>(null)
  const [inviteToken, setInviteToken] = useState<string | null>(null)
  const [joinToken, setJoinToken] = useState('')
  const [busy, setBusy] = useState(false)

  const refreshStatus = useCallback(async () => {
    try {
      const next = await commands.syncStatus()
      setStatus(next)
    } catch {
      // 在非 Tauri 预览环境忽略
    }
  }, [])

  useEffect(() => {
    let active = true
    let unlisten: (() => void) | null = null

    const fetchStatus = () => {
      void commands
        .syncStatus()
        .then((next) => {
          if (active) setStatus(next)
        })
        .catch(() => {
          // 在非 Tauri 预览环境忽略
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
    setBusy(true)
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
        setBusy(false)
      })
  }

  const handleCopyInvite = () => {
    if (!inviteToken) {
      return
    }
    void navigator.clipboard.writeText(inviteToken).then(() => {
      onFeedback({ kind: 'ok', text: t('settings.sync.inviteCopied') })
    })
  }

  const handlePair = () => {
    const trimmed = joinToken.trim()
    if (!trimmed) {
      return
    }
    setBusy(true)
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
        setBusy(false)
      })
  }

  const handleSyncNow = () => {
    setBusy(true)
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
        setBusy(false)
      })
  }

  const handleChangeMode = (deviceId: string, mode: SyncModeDto) => {
    void commands
      .syncSetDeviceMode(deviceId, mode)
      .then(() => refreshStatus())
      .catch((err: unknown) => {
        onFeedback({ kind: 'err', text: errorMessage(err) })
      })
  }

  const handleRemoveDevice = (deviceId: string) => {
    void commands
      .syncRemoveDevice(deviceId)
      .then(() => refreshStatus())
      .catch((err: unknown) => {
        onFeedback({ kind: 'err', text: errorMessage(err) })
      })
  }

  return (
    <div className="flex flex-col gap-[var(--space-4)]">
      {/* 开关与本机身份 */}
      <div className="flex flex-col divide-y divide-border-subtle rounded-[var(--radius-card)] border border-border-subtle bg-surface-card">
        <div className="flex items-center justify-between gap-[var(--space-4)] p-[var(--space-4)]">
          <div>
            <p className="text-[length:var(--text-md)] font-medium text-text-primary">
              {t('settings.sync.enabled')}
            </p>
            <p className="text-[length:var(--text-sm)] text-text-secondary">
              {t('settings.sync.enabledDesc')}
            </p>
          </div>
          <Button
            size="sm"
            variant={settings.syncEnabled ? 'default' : 'secondary'}
            onClick={() => {
              void onApplySettings({ syncEnabled: !settings.syncEnabled })
            }}
          >
            {settings.syncEnabled ? t('settings.sync.on') : t('settings.sync.off')}
          </Button>
        </div>

        <div className="flex items-center justify-between gap-[var(--space-4)] p-[var(--space-4)]">
          <div>
            <p className="text-[length:var(--text-md)] font-medium text-text-primary">
              {t('settings.sync.universalClipboard')}
            </p>
            <p className="text-[length:var(--text-sm)] text-text-secondary">
              {t('settings.sync.universalClipboardDesc')}
            </p>
          </div>
          <Button
            size="sm"
            variant={settings.universalClipboard ? 'default' : 'secondary'}
            onClick={() => {
              void onApplySettings({ universalClipboard: !settings.universalClipboard })
            }}
          >
            {settings.universalClipboard ? t('settings.sync.on') : t('settings.sync.off')}
          </Button>
        </div>

        {status ? (
          <div className="flex items-center justify-between gap-[var(--space-4)] p-[var(--space-4)]">
            <div className="min-w-0">
              <div className="flex items-center gap-2">
                <p className="text-[length:var(--text-md)] font-medium text-text-primary">
                  {t('settings.sync.thisDevice')}: {status.deviceName}
                </p>
                <span
                  className={cn(
                    'rounded-[var(--radius-pill)] bg-surface-control px-2 py-0.5 text-[length:var(--text-xs)] font-medium',
                    status.transportReady ? 'text-success' : 'text-text-tertiary',
                  )}
                >
                  {status.transportReady ? t('settings.sync.ready') : t('settings.sync.starting')}
                </span>
              </div>
              <p className="truncate font-mono text-[length:var(--text-xs)] text-text-tertiary">
                {status.localDeviceId}
              </p>
            </div>
            <Button
              size="sm"
              variant="secondary"
              onClick={() => {
                void navigator.clipboard.writeText(status.localDeviceId)
              }}
            >
              {t('settings.sync.copyId')}
            </Button>
          </div>
        ) : null}
      </div>

      {/* 设备配对 */}
      <div className="flex flex-col gap-3 rounded-[var(--radius-card)] border border-border-subtle bg-surface-card p-[var(--space-4)]">
        <div>
          <p className="text-[length:var(--text-md)] font-medium text-text-primary">
            {t('settings.sync.pairTitle')}
          </p>
          <p className="text-[length:var(--text-sm)] text-text-secondary">
            {t('settings.sync.pairDesc')}
          </p>
        </div>

        <div className="flex items-center gap-2">
          <Button size="sm" disabled={busy} onClick={handleCreateInvite}>
            {t('settings.sync.createInvite')}
          </Button>
          {inviteToken ? (
            <Button size="sm" variant="secondary" onClick={handleCopyInvite}>
              {t('settings.sync.copyInvite')}
            </Button>
          ) : null}
        </div>

        {inviteToken ? (
          <textarea
            readOnly
            rows={2}
            value={inviteToken}
            className="w-full rounded-[var(--radius-control)] border border-border-subtle bg-surface-control p-2 font-mono text-[length:var(--text-xs)] text-text-secondary focus:outline-none"
          />
        ) : null}

        <div className="flex items-center gap-2 pt-1">
          <input
            type="text"
            value={joinToken}
            onChange={(e) => {
              setJoinToken(e.target.value)
            }}
            placeholder={t('settings.sync.tokenPlaceholder')}
            className="h-8 flex-1 rounded-[var(--radius-control)] border border-border-strong bg-surface-control px-2.5 font-mono text-[length:var(--text-xs)] text-text-primary placeholder:text-text-tertiary focus:border-accent focus:outline-none"
          />
          <Button size="sm" disabled={busy || joinToken.trim().length === 0} onClick={handlePair}>
            {busy ? t('settings.sync.pairing') : t('settings.sync.pairAction')}
          </Button>
        </div>
      </div>

      {/* 已配对设备列表 */}
      <div className="flex flex-col gap-3 rounded-[var(--radius-card)] border border-border-subtle bg-surface-card p-[var(--space-4)]">
        <div className="flex items-center justify-between">
          <p className="text-[length:var(--text-md)] font-medium text-text-primary">
            {t('settings.sync.devicesTitle')}
          </p>
          <Button size="sm" variant="secondary" disabled={busy} onClick={handleSyncNow}>
            {t('settings.sync.syncNow')}
          </Button>
        </div>

        {!status || status.devices.length === 0 ? (
          <p className="py-3 text-center text-[length:var(--text-sm)] text-text-tertiary">
            {t('settings.sync.noDevices')}
          </p>
        ) : (
          <div className="flex flex-col divide-y divide-border-subtle">
            {status.devices.map((dev) => {
              const badge = peerStateBadge(dev.state, t)
              return (
                <div
                  key={dev.deviceId}
                  className="flex items-center justify-between gap-3 py-2.5 first:pt-0 last:pb-0"
                >
                  <div className="min-w-0">
                    <div className="flex items-center gap-2">
                      <span className="truncate text-[length:var(--text-base)] font-medium text-text-primary">
                        {dev.name}
                      </span>
                      <span className="text-[length:var(--text-xs)] text-text-tertiary">
                        {dev.platform}
                      </span>
                      <span
                        className={cn('text-[length:var(--text-xs)] font-medium', badge.className)}
                      >
                        {badge.label}
                      </span>
                    </div>
                    <p className="truncate font-mono text-[length:var(--text-xs)] text-text-tertiary">
                      {dev.deviceId.slice(0, 16)}…
                    </p>
                  </div>

                  <div className="flex shrink-0 items-center gap-1">
                    {SYNC_MODES.map((m) => (
                      <Button
                        key={m.value}
                        size="sm"
                        variant={dev.syncMode === m.value ? 'default' : 'secondary'}
                        onClick={() => {
                          handleChangeMode(dev.deviceId, m.value)
                        }}
                      >
                        {t(m.labelKey)}
                      </Button>
                    ))}
                    <Button
                      size="sm"
                      variant="ghost"
                      onClick={() => {
                        handleRemoveDevice(dev.deviceId)
                      }}
                    >
                      {t('settings.sync.remove')}
                    </Button>
                  </div>
                </div>
              )
            })}
          </div>
        )}
      </div>
    </div>
  )
}
