import {
  AlertCircleIcon,
  Delete02Icon,
  Shield01Icon,
  ViewIcon,
  ViewOffSlashIcon,
} from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { useCallback, useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton, GlassCard, GlassSwitch, GlassTabs } from '@/components/glass'
import { cn } from '@/lib/cn'
import { onMailboxStatusChanged } from '@/lib/events'
import {
  commands,
  type MailboxProviderSetting,
  type MailboxStatusDto_Serialize,
  type MailboxTestResultDto_Serialize,
} from '@/lib/ipc'
import { isImeComposing } from '@/lib/time'
import { useSettingsStore } from '@/stores/settings'

interface MailboxSettingsProps {
  onFeedback: (feedback: { kind: 'ok' | 'err'; text: string } | null) => void
}

const PROVIDERS: readonly { value: MailboxProviderSetting; labelKey: string }[] = [
  { value: 'r2', labelKey: 'settings.mailbox.providerR2' },
  { value: 'custom_s3', labelKey: 'settings.mailbox.providerCustomS3' },
]

const RETENTION_OPTIONS: readonly { value: number; labelKey: string }[] = [
  { value: 7, labelKey: 'settings.mailbox.retention7' },
  { value: 30, labelKey: 'settings.mailbox.retention30' },
  { value: 90, labelKey: 'settings.mailbox.retention90' },
]

const POLL_OPTIONS: readonly { value: number; labelKey: string }[] = [
  { value: 30, labelKey: 'settings.mailbox.poll30' },
  { value: 60, labelKey: 'settings.mailbox.poll60' },
  { value: 180, labelKey: 'settings.mailbox.poll180' },
  { value: 300, labelKey: 'settings.mailbox.poll300' },
]

const KNOWN_ERROR_CODES = new Set([
  'mailbox_invalid_config',
  'mailbox_auth_failed',
  'mailbox_bucket_not_found',
  'mailbox_group_key_mismatch',
  'mailbox_rate_limited',
  'mailbox_server_error',
  'mailbox_timeout',
  'mailbox_network_error',
  'mailbox_storage_error',
  'mailbox_protocol_error',
  'mailbox_disabled',
])

function extractErrorCode(err: unknown): string {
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

function errorKeyForCode(code: string | null | undefined): string {
  if (code && KNOWN_ERROR_CODES.has(code)) {
    return `settings.mailbox.errors.${code}`
  }
  return 'settings.mailbox.errors.unknown'
}

export function MailboxSettings({ onFeedback }: MailboxSettingsProps) {
  const { t, i18n } = useTranslation()
  const settings = useSettingsStore((s) => s.settings)
  const loaded = useSettingsStore((s) => s.loaded)

  const savedProvider: MailboxProviderSetting = settings.mailboxProvider ?? 'r2'
  const savedAccountId = settings.mailboxAccountId ?? ''
  const savedEndpoint = settings.mailboxEndpoint ?? ''
  const savedRegion = settings.mailboxRegion ?? 'auto'
  const savedBucket = settings.mailboxBucket ?? ''
  const savedPrefix = settings.mailboxPrefix ?? 'orava/'
  const savedPathStyle = settings.mailboxPathStyle ?? true
  const savedRetentionDays = settings.mailboxRetentionDays ?? 30
  const savedPollIntervalSecs = settings.mailboxPollIntervalSecs ?? 60
  const savedSyncConfig = settings.mailboxSyncConfig ?? true
  const savedEnabled = settings.mailboxEnabled ?? false

  const [status, setStatus] = useState<MailboxStatusDto_Serialize | null>(null)
  const [provider, setProvider] = useState<MailboxProviderSetting>(savedProvider)
  const [accountId, setAccountId] = useState(savedAccountId)
  const [endpoint, setEndpoint] = useState(savedEndpoint)
  const [region, setRegion] = useState(savedRegion)
  const [bucket, setBucket] = useState(savedBucket)
  const [prefix, setPrefix] = useState(savedPrefix)
  const [pathStyle, setPathStyle] = useState(savedPathStyle)
  const [retentionDays, setRetentionDays] = useState(savedRetentionDays)
  const [pollIntervalSecs, setPollIntervalSecs] = useState(savedPollIntervalSecs)
  const [syncConfig, setSyncConfig] = useState(savedSyncConfig)

  // 凭据输入框始终默认空白；Rust 绝不回传钥匙串明文。
  const [accessKeyId, setAccessKeyId] = useState('')
  const [secretAccessKey, setSecretAccessKey] = useState('')
  const [showAk, setShowAk] = useState(false)
  const [showSk, setShowSk] = useState(false)

  const [operation, setOperation] = useState<'test' | 'save' | 'disable' | 'clear' | 'sync' | null>(
    null,
  )
  const [testResult, setTestResult] = useState<MailboxTestResultDto_Serialize | null>(null)
  const [actionErrorCode, setActionErrorCode] = useState<string | null>(null)
  const [syncMessage, setSyncMessage] = useState<string | null>(null)
  const [confirmClear, setConfirmClear] = useState(false)
  const [nowMs, setNowMs] = useState(() => Date.now())

  // 当远端 orava-cfg/1 同步来新配置或 settings 刷新时同步草稿字段
  const settingsFingerprint = JSON.stringify([
    savedProvider,
    savedAccountId,
    savedEndpoint,
    savedRegion,
    savedBucket,
    savedPrefix,
    savedPathStyle,
    savedRetentionDays,
    savedPollIntervalSecs,
    savedSyncConfig,
    savedEnabled,
  ])
  const [prevFingerprint, setPrevFingerprint] = useState(settingsFingerprint)
  if (prevFingerprint !== settingsFingerprint) {
    setPrevFingerprint(settingsFingerprint)
    setProvider(savedProvider)
    setAccountId(savedAccountId)
    setEndpoint(savedEndpoint)
    setRegion(savedRegion)
    setBucket(savedBucket)
    setPrefix(savedPrefix)
    setPathStyle(savedPathStyle)
    setRetentionDays(savedRetentionDays)
    setPollIntervalSecs(savedPollIntervalSecs)
    setSyncConfig(savedSyncConfig)
    setTestResult(null)
    setActionErrorCode(null)
  }

  const requestSeq = useRef(0)
  const refreshStatus = useCallback(async () => {
    const seq = ++requestSeq.current
    try {
      const next = await commands.mailboxStatus()
      if (seq === requestSeq.current) {
        setStatus(next)
        setNowMs(Date.now())
      }
    } catch {
      // 保留上次快照，避免短暂 IPC 抖动清空界面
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
    void onMailboxStatusChanged(() => {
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

  const hasActiveBackoff =
    status?.enabled === true &&
    status.state === 'backoff' &&
    status.nextRetryMs != null &&
    status.nextRetryMs > nowMs
  useEffect(() => {
    if (!hasActiveBackoff) return
    const timer = setInterval(() => {
      setNowMs(Date.now())
    }, 1000)
    return () => {
      clearInterval(timer)
    }
  }, [hasActiveBackoff])

  const busy = operation !== null
  const hasSavedCreds = status?.configured === true
  const credPlaceholder = hasSavedCreds
    ? t('settings.mailbox.credentialsPlaceholderSaved')
    : t('settings.mailbox.credentialsPlaceholderNew')

  const formatTime = (value: number) =>
    new Intl.DateTimeFormat(i18n.language, {
      dateStyle: 'short',
      timeStyle: 'short',
    }).format(value)

  const currentState = status?.state ?? (savedEnabled ? 'idle' : 'disabled')
  const retrySeconds =
    currentState === 'backoff' && status?.nextRetryMs != null
      ? Math.max(0, Math.ceil((status.nextRetryMs - nowMs) / 1000))
      : null

  const statusBadgeLabel =
    currentState === 'disabled'
      ? t('settings.mailbox.statusDisabled')
      : currentState === 'syncing'
        ? t('settings.mailbox.statusSyncing')
        : currentState === 'circuit_broken'
          ? t('settings.mailbox.statusCircuitBroken')
          : currentState === 'backoff'
            ? retrySeconds != null && retrySeconds > 0
              ? t('settings.mailbox.statusBackoffCountdown', { seconds: retrySeconds })
              : t('settings.mailbox.statusBackoff')
            : t('settings.mailbox.statusIdle')

  const activeErrorCode = actionErrorCode ?? status?.lastErrorCode ?? null

  const buildConfigInput = () => ({
    provider,
    accountId: provider === 'r2' ? accountId.trim() || null : null,
    endpoint: provider === 'custom_s3' ? endpoint.trim() || null : null,
    region: provider === 'r2' ? 'auto' : region.trim() || 'us-east-1',
    bucket: bucket.trim(),
    prefix: prefix.trim(),
    pathStyle: provider === 'r2' ? true : pathStyle,
    retentionDays,
    accessKeyId: accessKeyId.trim() || null,
    secretAccessKey: secretAccessKey.trim() || null,
  })

  const handleTestConnection = () => {
    if (!loaded || busy) return
    setOperation('test')
    setTestResult(null)
    setActionErrorCode(null)
    setSyncMessage(null)
    void commands
      .mailboxTestConnection(buildConfigInput())
      .then((res) => {
        setTestResult(res)
        if (!res.ok && res.errorCode) {
          setActionErrorCode(res.errorCode)
        }
      })
      .catch((err: unknown) => {
        setActionErrorCode(extractErrorCode(err))
      })
      .finally(() => {
        setOperation(null)
      })
  }

  const handleSaveAndEnable = () => {
    if (!loaded || busy) return
    setOperation('save')
    setTestResult(null)
    setActionErrorCode(null)
    setSyncMessage(null)
    onFeedback(null)
    void commands
      .mailboxSaveConfig({
        ...buildConfigInput(),
        enabled: true,
        bucket: bucket.trim() || null,
        pollIntervalSecs,
        syncConfig,
        clearCredentials: false,
      })
      .then((nextStatus) => {
        setStatus(nextStatus)
        setAccessKeyId('')
        setSecretAccessKey('')
        setShowAk(false)
        setShowSk(false)
        setConfirmClear(false)
        onFeedback({ kind: 'ok', text: t('settings.mailbox.savedEnabled') })
        return useSettingsStore.getState().load()
      })
      .catch((err: unknown) => {
        const code = extractErrorCode(err)
        setActionErrorCode(code)
        onFeedback({ kind: 'err', text: t(errorKeyForCode(code)) })
      })
      .finally(() => {
        setOperation(null)
      })
  }

  const handleDisable = () => {
    if (!loaded || busy) return
    setOperation('disable')
    setActionErrorCode(null)
    setSyncMessage(null)
    onFeedback(null)
    void commands
      .mailboxSaveConfig({
        ...buildConfigInput(),
        enabled: false,
        bucket: bucket.trim() || null,
        pollIntervalSecs,
        syncConfig,
        accessKeyId: null,
        secretAccessKey: null,
        clearCredentials: false,
      })
      .then((nextStatus) => {
        setStatus(nextStatus)
        onFeedback({ kind: 'ok', text: t('settings.mailbox.disabledSuccess') })
        return useSettingsStore.getState().load()
      })
      .catch((err: unknown) => {
        const code = extractErrorCode(err)
        setActionErrorCode(code)
        onFeedback({ kind: 'err', text: t(errorKeyForCode(code)) })
      })
      .finally(() => {
        setOperation(null)
      })
  }

  const handleClearCredentials = () => {
    if (!loaded || busy) return
    setOperation('clear')
    setActionErrorCode(null)
    setTestResult(null)
    setSyncMessage(null)
    onFeedback(null)
    void commands
      .mailboxSaveConfig({
        enabled: false,
        provider,
        accountId: null,
        endpoint: null,
        region: 'auto',
        bucket: null,
        prefix: 'orava/',
        pathStyle: true,
        retentionDays,
        pollIntervalSecs,
        syncConfig,
        accessKeyId: null,
        secretAccessKey: null,
        clearCredentials: true,
      })
      .then((nextStatus) => {
        setStatus(nextStatus)
        setAccountId('')
        setEndpoint('')
        setBucket('')
        setAccessKeyId('')
        setSecretAccessKey('')
        setShowAk(false)
        setShowSk(false)
        setConfirmClear(false)
        onFeedback({ kind: 'ok', text: t('settings.mailbox.clearedSuccess') })
        return useSettingsStore.getState().load()
      })
      .catch((err: unknown) => {
        const code = extractErrorCode(err)
        setActionErrorCode(code)
        onFeedback({ kind: 'err', text: t(errorKeyForCode(code)) })
      })
      .finally(() => {
        setOperation(null)
      })
  }

  const handleSyncNow = () => {
    if (!loaded || busy) return
    setOperation('sync')
    setActionErrorCode(null)
    setSyncMessage(null)
    onFeedback(null)
    void commands
      .mailboxSyncNow()
      .then((summary) => {
        setSyncMessage(
          summary.pushedOps > 0 || summary.pulledOps > 0
            ? t('settings.mailbox.syncNowDone', {
                pushed: summary.pushedOps,
                pulled: summary.pulledOps,
              })
            : t('settings.mailbox.syncNowUpToDate'),
        )
        return refreshStatus()
      })
      .catch((err: unknown) => {
        const code = extractErrorCode(err)
        setActionErrorCode(code)
        onFeedback({ kind: 'err', text: t(errorKeyForCode(code)) })
        return refreshStatus()
      })
      .finally(() => {
        setOperation(null)
      })
  }

  const canClear = hasSavedCreds || Boolean(savedBucket || savedAccountId || savedEndpoint)

  return (
    <section className="settings-sync-section" data-sync-section="mailbox">
      <div className="settings-sync-section-header">
        <h2 className="settings-sync-section-title">{t('settings.mailbox.sectionTitle')}</h2>
      </div>

      <GlassCard className="settings-surface" surface="group">
        {/* 状态观测条 */}
        <div className="settings-row" data-mailbox-status-bar="">
          <div className="settings-mailbox-status-bar">
            <div className="settings-mailbox-status-main">
              <div className="settings-mailbox-status-line">
                <strong className="settings-mailbox-title">
                  {t('settings.mailbox.sectionTitle')}
                </strong>
                <span
                  data-mailbox-state-badge=""
                  className={cn(
                    'settings-badge',
                    (currentState === 'idle' || currentState === 'syncing') && 'settings-active',
                    currentState === 'backoff' && 'settings-warning',
                    currentState === 'circuit_broken' && 'settings-error',
                  )}
                >
                  {statusBadgeLabel}
                </span>
                {status?.enabled ? (
                  <span className="settings-badge" data-mailbox-pending-badge="">
                    {t('settings.mailbox.pendingOps', { count: status.pendingOpsCount })}
                  </span>
                ) : null}
              </div>
              <p className="settings-note">
                {status?.enabled
                  ? status.lastSyncMs != null
                    ? t('settings.mailbox.lastSyncAt', { time: formatTime(status.lastSyncMs) })
                    : t('settings.mailbox.noSyncYet')
                  : t('settings.mailbox.description')}
              </p>
            </div>

            <GlassButton
              size="sm"
              variant="secondary"
              data-mailbox-sync-now=""
              disabled={!loaded || busy || !status?.enabled || status.circuitBroken}
              onClick={handleSyncNow}
            >
              {operation === 'sync'
                ? t('settings.mailbox.syncingNow')
                : t('settings.mailbox.syncNow')}
            </GlassButton>
          </div>

          {syncMessage ? (
            <p role="status" className="settings-note settings-sync-success">
              {syncMessage}
            </p>
          ) : null}

          {activeErrorCode ? (
            <div
              role="alert"
              data-mailbox-error=""
              className={cn(
                'settings-mailbox-banner',
                status?.circuitBroken
                  ? 'settings-mailbox-banner-danger'
                  : 'settings-mailbox-banner-warn',
              )}
            >
              <HugeiconsIcon
                icon={AlertCircleIcon}
                strokeWidth={1.9}
                className="settings-mailbox-banner-icon"
                aria-hidden="true"
              />
              <div className="settings-mailbox-banner-body">
                <p className="settings-note settings-error">
                  {t(errorKeyForCode(activeErrorCode))}
                </p>
              </div>
            </div>
          ) : null}
        </div>

        {/* 后端预设 + 最小权限提醒 + 表单字段 */}
        <div className="settings-row">
          <div className="settings-sync-stack">
            <div className="settings-device-status-row" data-mailbox-provider="">
              <div className="settings-label">
                <p>{t('settings.mailbox.provider')}</p>
              </div>
              <GlassTabs
                label={t('settings.mailbox.provider')}
                items={PROVIDERS.map(({ value, labelKey }) => ({
                  value,
                  label: t(labelKey),
                }))}
                value={provider}
                disabled={!loaded || busy}
                onChange={(val) => {
                  if (val === 'r2' || val === 'custom_s3') {
                    setProvider(val)
                    setTestResult(null)
                    setActionErrorCode(null)
                    if (val === 'r2' && !region.trim()) {
                      setRegion('auto')
                    }
                  }
                }}
              />
            </div>

            {/* 路线 A 保护 2：最小权限 Token 提醒横幅 */}
            <div
              className="settings-mailbox-banner settings-mailbox-banner-warn"
              data-mailbox-min-perm-banner=""
            >
              <HugeiconsIcon
                icon={Shield01Icon}
                strokeWidth={1.9}
                className="settings-mailbox-banner-icon"
                aria-hidden="true"
              />
              <div className="settings-mailbox-banner-body">
                <p className="settings-mailbox-banner-title">
                  {t('settings.mailbox.minPermTitle')}
                </p>
                <p className="settings-note">{t('settings.mailbox.minPermDesc')}</p>
              </div>
            </div>

            <div className="settings-mailbox-form-grid">
              {provider === 'r2' ? (
                <label className="settings-mailbox-field">
                  <span className="settings-mailbox-field-label">
                    {t('settings.mailbox.accountId')}
                  </span>
                  <input
                    type="text"
                    data-glass-skip=""
                    data-mailbox-field="accountId"
                    className="settings-field"
                    placeholder={t('settings.mailbox.accountIdPlaceholder')}
                    spellCheck={false}
                    autoComplete="off"
                    value={accountId}
                    disabled={!loaded || busy}
                    onChange={(e) => {
                      setAccountId(e.target.value)
                      setActionErrorCode(null)
                      setTestResult(null)
                    }}
                  />
                </label>
              ) : (
                <>
                  <label className="settings-mailbox-field settings-mailbox-field-full">
                    <span className="settings-mailbox-field-label">
                      {t('settings.mailbox.endpoint')}
                    </span>
                    <input
                      type="url"
                      data-glass-skip=""
                      data-mailbox-field="endpoint"
                      className="settings-field"
                      placeholder={t('settings.mailbox.endpointPlaceholder')}
                      spellCheck={false}
                      autoComplete="off"
                      value={endpoint}
                      disabled={!loaded || busy}
                      onChange={(e) => {
                        setEndpoint(e.target.value)
                        setActionErrorCode(null)
                        setTestResult(null)
                      }}
                    />
                  </label>
                  <label className="settings-mailbox-field">
                    <span className="settings-mailbox-field-label">
                      {t('settings.mailbox.region')}
                    </span>
                    <input
                      type="text"
                      data-glass-skip=""
                      data-mailbox-field="region"
                      className="settings-field"
                      placeholder={t('settings.mailbox.regionPlaceholder')}
                      spellCheck={false}
                      autoComplete="off"
                      value={region}
                      disabled={!loaded || busy}
                      onChange={(e) => {
                        setRegion(e.target.value)
                        setActionErrorCode(null)
                        setTestResult(null)
                      }}
                    />
                  </label>
                </>
              )}

              <label className="settings-mailbox-field">
                <span className="settings-mailbox-field-label">{t('settings.mailbox.bucket')}</span>
                <input
                  type="text"
                  data-glass-skip=""
                  data-mailbox-field="bucket"
                  className="settings-field"
                  placeholder={t('settings.mailbox.bucketPlaceholder')}
                  spellCheck={false}
                  autoComplete="off"
                  value={bucket}
                  disabled={!loaded || busy}
                  onChange={(e) => {
                    setBucket(e.target.value)
                    setActionErrorCode(null)
                    setTestResult(null)
                  }}
                />
              </label>

              <div className="settings-mailbox-field">
                <label className="settings-mailbox-field-label" htmlFor="mailbox-access-key-id">
                  {t('settings.mailbox.accessKeyId')}
                </label>
                <div className="settings-mailbox-secret-wrap">
                  <input
                    id="mailbox-access-key-id"
                    type={showAk ? 'text' : 'password'}
                    data-glass-skip=""
                    data-mailbox-field="accessKeyId"
                    className="settings-field settings-mailbox-secret-input"
                    placeholder={credPlaceholder}
                    spellCheck={false}
                    autoComplete="off"
                    value={accessKeyId}
                    disabled={!loaded || busy}
                    onChange={(e) => {
                      setAccessKeyId(e.target.value)
                      setActionErrorCode(null)
                      setTestResult(null)
                    }}
                  />
                  <button
                    type="button"
                    className="settings-mailbox-secret-toggle"
                    aria-label={t(
                      showAk ? 'settings.mailbox.hideSecret' : 'settings.mailbox.showSecret',
                    )}
                    disabled={!loaded || busy}
                    onClick={() => {
                      setShowAk((v) => !v)
                    }}
                  >
                    <HugeiconsIcon
                      icon={showAk ? ViewOffSlashIcon : ViewIcon}
                      strokeWidth={1.9}
                      className="settings-mailbox-secret-icon"
                      aria-hidden="true"
                    />
                  </button>
                </div>
              </div>

              <div className="settings-mailbox-field">
                <label className="settings-mailbox-field-label" htmlFor="mailbox-secret-access-key">
                  {t('settings.mailbox.secretAccessKey')}
                </label>
                <div className="settings-mailbox-secret-wrap">
                  <input
                    id="mailbox-secret-access-key"
                    type={showSk ? 'text' : 'password'}
                    data-glass-skip=""
                    data-mailbox-field="secretAccessKey"
                    className="settings-field settings-mailbox-secret-input"
                    placeholder={credPlaceholder}
                    spellCheck={false}
                    autoComplete="off"
                    value={secretAccessKey}
                    disabled={!loaded || busy}
                    onChange={(e) => {
                      setSecretAccessKey(e.target.value)
                      setActionErrorCode(null)
                      setTestResult(null)
                    }}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' && !isImeComposing(e.nativeEvent)) {
                        e.preventDefault()
                        handleSaveAndEnable()
                      }
                    }}
                  />
                  <button
                    type="button"
                    className="settings-mailbox-secret-toggle"
                    aria-label={t(
                      showSk ? 'settings.mailbox.hideSecret' : 'settings.mailbox.showSecret',
                    )}
                    disabled={!loaded || busy}
                    onClick={() => {
                      setShowSk((v) => !v)
                    }}
                  >
                    <HugeiconsIcon
                      icon={showSk ? ViewOffSlashIcon : ViewIcon}
                      strokeWidth={1.9}
                      className="settings-mailbox-secret-icon"
                      aria-hidden="true"
                    />
                  </button>
                </div>
              </div>

              <label className="settings-mailbox-field settings-mailbox-field-full">
                <span className="settings-mailbox-field-label">{t('settings.mailbox.prefix')}</span>
                <input
                  type="text"
                  data-glass-skip=""
                  data-mailbox-field="prefix"
                  className="settings-field"
                  placeholder={t('settings.mailbox.prefixPlaceholder')}
                  spellCheck={false}
                  autoComplete="off"
                  value={prefix}
                  disabled={!loaded || busy}
                  onChange={(e) => {
                    setPrefix(e.target.value)
                    setActionErrorCode(null)
                    setTestResult(null)
                  }}
                />
              </label>
            </div>

            {provider === 'custom_s3' ? (
              <div className="settings-sync-subrow" data-mailbox-path-style="">
                <div className="settings-label">
                  <p>{t('settings.mailbox.pathStyle')}</p>
                  <p className="settings-note">{t('settings.mailbox.pathStyleDesc')}</p>
                </div>
                <GlassSwitch
                  label={t('settings.mailbox.pathStyle')}
                  checked={pathStyle}
                  disabled={!loaded || busy}
                  onChange={(next) => {
                    setPathStyle(next)
                    setTestResult(null)
                  }}
                />
              </div>
            ) : null}
          </div>
        </div>

        {/* 保留时长、后台轮询与路线 A 配置同步开关 */}
        <div className="settings-row" data-mailbox-retention="">
          <div className="settings-sync-stack">
            <div className="settings-device-status-row">
              <div className="settings-label">
                <p>{t('settings.mailbox.retentionDays')}</p>
              </div>
              <GlassTabs
                label={t('settings.mailbox.retentionDays')}
                items={RETENTION_OPTIONS.map(({ value, labelKey }) => ({
                  value: String(value),
                  label: t(labelKey),
                }))}
                value={String(retentionDays)}
                disabled={!loaded || busy}
                onChange={(val) => {
                  const found = RETENTION_OPTIONS.find((item) => String(item.value) === val)
                  if (found) setRetentionDays(found.value)
                }}
              />
            </div>
            <p className="settings-note">{t('settings.mailbox.retentionDaysDesc')}</p>
          </div>
        </div>

        <div className="settings-row" data-mailbox-poll="">
          <div className="settings-sync-stack">
            <div className="settings-device-status-row">
              <div className="settings-label">
                <p>{t('settings.mailbox.pollInterval')}</p>
              </div>
              <GlassTabs
                label={t('settings.mailbox.pollInterval')}
                items={POLL_OPTIONS.map(({ value, labelKey }) => ({
                  value: String(value),
                  label: t(labelKey),
                }))}
                value={String(pollIntervalSecs)}
                disabled={!loaded || busy}
                onChange={(val) => {
                  const found = POLL_OPTIONS.find((item) => String(item.value) === val)
                  if (found) setPollIntervalSecs(found.value)
                }}
              />
            </div>
          </div>
        </div>

        <div className="settings-row" data-mailbox-sync-config="">
          <div className="settings-label">
            <p>{t('settings.mailbox.syncConfig')}</p>
            <p className="settings-note">{t('settings.mailbox.syncConfigDesc')}</p>
          </div>
          <GlassSwitch
            label={t('settings.mailbox.syncConfig')}
            checked={syncConfig}
            disabled={!loaded || busy}
            onChange={setSyncConfig}
          />
        </div>

        {/* 操作按钮区 */}
        <div className="settings-row">
          <div className="settings-sync-stack">
            {testResult?.ok ? (
              <p
                role="status"
                className="settings-note settings-sync-success"
                data-mailbox-test-ok=""
              >
                {t('settings.mailbox.testSuccess', { ms: testResult.latencyMs ?? 0 })}
              </p>
            ) : null}

            <div className="settings-mailbox-actions">
              <div className="settings-actions settings-leading">
                <GlassButton
                  size="sm"
                  variant="secondary"
                  data-mailbox-test=""
                  disabled={!loaded || busy}
                  onClick={handleTestConnection}
                >
                  {operation === 'test'
                    ? t('settings.mailbox.testingConnection')
                    : t('settings.mailbox.testConnection')}
                </GlassButton>
                <GlassButton
                  size="sm"
                  data-mailbox-save=""
                  disabled={!loaded || busy}
                  onClick={handleSaveAndEnable}
                >
                  {operation === 'save'
                    ? t('settings.mailbox.saving')
                    : t('settings.mailbox.saveAndEnable')}
                </GlassButton>
                {savedEnabled ? (
                  <GlassButton
                    size="sm"
                    variant="secondary"
                    data-mailbox-disable=""
                    disabled={!loaded || busy}
                    onClick={handleDisable}
                  >
                    {t('settings.mailbox.disable')}
                  </GlassButton>
                ) : null}
              </div>

              {canClear && !confirmClear ? (
                <GlassButton
                  size="sm"
                  variant="destructive"
                  data-mailbox-clear=""
                  disabled={!loaded || busy}
                  onClick={() => {
                    setConfirmClear(true)
                  }}
                >
                  <HugeiconsIcon icon={Delete02Icon} strokeWidth={1.9} aria-hidden="true" />
                  {t('settings.mailbox.clearCredentials')}
                </GlassButton>
              ) : null}
            </div>

            {confirmClear ? (
              <div className="settings-mailbox-confirm" data-mailbox-clear-confirm="">
                <p className="settings-mailbox-banner-title">
                  {t('settings.mailbox.clearConfirmTitle')}
                </p>
                <p className="settings-note">{t('settings.mailbox.clearConfirmDesc')}</p>
                <div className="settings-actions">
                  <GlassButton
                    size="sm"
                    variant="secondary"
                    disabled={busy}
                    onClick={() => {
                      setConfirmClear(false)
                    }}
                  >
                    {t('settings.mailbox.clearCancel')}
                  </GlassButton>
                  <GlassButton
                    size="sm"
                    variant="destructive"
                    data-mailbox-clear-confirm-btn=""
                    disabled={busy}
                    onClick={handleClearCredentials}
                  >
                    {t('settings.mailbox.clearConfirmAction')}
                  </GlassButton>
                </div>
              </div>
            ) : null}
          </div>
        </div>
      </GlassCard>
    </section>
  )
}
