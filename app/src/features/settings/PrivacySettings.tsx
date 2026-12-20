import { Delete02Icon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { useEffect, useLayoutEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton, GlassCard, GlassSwitch } from '@/components/glass'
import { BackupSettings } from '@/features/settings/BackupSettings'
import {
  type AppSettings,
  commands,
  type SettingsPatch_Deserialize,
  type StorageStatsDto,
} from '@/lib/ipc'
import { formatBytes } from '@/lib/time'

interface PrivacySettingsProps {
  settings: AppSettings
  loaded: boolean
  saving: boolean
  onApplyPartial: (patch: SettingsPatch_Deserialize) => Promise<boolean>
  onFeedback: (feedback: { kind: 'ok' | 'err'; text: string } | null) => void
}

export function PrivacySettings({
  settings,
  loaded,
  saving,
  onApplyPartial,
  onFeedback,
}: PrivacySettingsProps) {
  const { t } = useTranslation()
  const [stats, setStats] = useState<StorageStatsDto | null>(null)
  const [statsFailed, setStatsFailed] = useState(false)
  const [maxItemsDraft, setMaxItemsDraft] = useState<string>()
  const [maxAgeDraft, setMaxAgeDraft] = useState<string>()
  const [ignoredDraft, setIgnoredDraft] = useState<string>()
  const [savingSensitivePreview, setSavingSensitivePreview] = useState(false)
  const [clearing, setClearing] = useState(false)
  const [confirmClear, setConfirmClear] = useState(false)
  const previewControl = useRef<HTMLDivElement>(null)
  const refocusPreview = useRef(false)
  const previewSave = useRef(false)

  useEffect(() => {
    let active = true
    void commands
      .storageStats()
      .then((value) => {
        if (active) setStats(value)
      })
      .catch(() => {
        if (active) setStatsFailed(true)
      })
    return () => {
      active = false
    }
  }, [])

  useLayoutEffect(() => {
    if (savingSensitivePreview || !refocusPreview.current) return
    refocusPreview.current = false
    if (document.activeElement === document.body) {
      previewControl.current
        ?.querySelector<HTMLElement>('[role="switch"]')
        ?.focus({ preventScroll: true })
    }
  }, [savingSensitivePreview])

  const handleSensitivePreviews = (showSensitivePreviews: boolean) => {
    if (previewSave.current) return
    previewSave.current = true
    refocusPreview.current = previewControl.current?.contains(document.activeElement) ?? false
    setSavingSensitivePreview(true)
    void onApplyPartial({ showSensitivePreviews }).finally(() => {
      previewSave.current = false
      setSavingSensitivePreview(false)
    })
  }

  const handleSavePrivacy = () => {
    // 未编辑的控件直接显示最新快照，绝不把旧草稿回填到其他字段。
    const patch: SettingsPatch_Deserialize = {}
    const limit = (draft: string) =>
      draft === '' ? null : Math.max(0, Number.parseInt(draft, 10) || 0)
    if (maxItemsDraft !== undefined) patch.maxItems = limit(maxItemsDraft)
    if (maxAgeDraft !== undefined) patch.maxAgeDays = limit(maxAgeDraft)
    if (ignoredDraft !== undefined)
      patch.ignoredApps = ignoredDraft
        .split('\n')
        .map((s) => s.trim())
        .filter(Boolean)
    if (!Object.keys(patch).length) return
    void onApplyPartial(patch).then((ok) => {
      if (!ok) return
      setMaxItemsDraft((d) => (d === maxItemsDraft ? undefined : d))
      setMaxAgeDraft((d) => (d === maxAgeDraft ? undefined : d))
      setIgnoredDraft((d) => (d === ignoredDraft ? undefined : d))
    })
  }

  const handleClearHistory = () => {
    if (!confirmClear) {
      setConfirmClear(true)
      return
    }
    setConfirmClear(false)
    setClearing(true)
    void commands
      .clipsClearHistory(true)
      .then((count) => {
        onFeedback({ kind: 'ok', text: t('settings.privacy.clearedCount', { count }) })
        return commands.storageStats()
      })
      .then((value) => {
        setStats(value)
        setStatsFailed(false)
      })
      .catch((err: unknown) => {
        onFeedback({ kind: 'err', text: String(err) })
      })
      .finally(() => {
        setClearing(false)
      })
  }

  return (
    <>
      <GlassCard surface="group" className="settings-surface">
        <div className="settings-row">
          <div className="settings-label">
            <p>{t('settings.privacy.paused')}</p>
            <p className="settings-note">{t('settings.privacy.pausedDesc')}</p>
          </div>
          <GlassSwitch
            label={t('settings.privacy.paused')}
            checked={settings.paused}
            disabled={!loaded}
            onChange={(paused) => {
              void onApplyPartial({ paused })
            }}
          />
        </div>
        <div className="settings-row">
          <div className="settings-label">
            <p>{t('settings.privacy.sensitivePreview')}</p>
            <p className="settings-note">{t('settings.privacy.sensitivePreviewDesc')}</p>
          </div>
          <div ref={previewControl} data-sensitive-preview-setting="">
            <GlassSwitch
              key={savingSensitivePreview ? 'saving' : 'saved'}
              label={t('settings.privacy.sensitivePreview')}
              checked={settings.showSensitivePreviews === true}
              disabled={
                !loaded || savingSensitivePreview || settings.showSensitivePreviews === undefined
              }
              onChange={handleSensitivePreviews}
            />
          </div>
        </div>
        <div className="settings-row">
          <div className="settings-label">
            <p>{t('settings.privacy.maxItems')}</p>
            <p className="settings-note">{t('settings.privacy.maxItemsDesc')}</p>
          </div>
          <input
            type="number"
            min={0}
            max={100000}
            className="settings-field settings-number"
            disabled={!loaded}
            aria-label={t('settings.privacy.maxItems')}
            value={maxItemsDraft ?? String(settings.maxItems)}
            onChange={(e) => {
              setMaxItemsDraft(e.target.value)
            }}
          />
        </div>
        <div className="settings-row">
          <div className="settings-label">
            <p>{t('settings.privacy.maxAgeDays')}</p>
            <p className="settings-note">{t('settings.privacy.maxAgeDaysDesc')}</p>
          </div>
          <input
            type="number"
            min={0}
            max={3650}
            className="settings-field settings-number"
            disabled={!loaded}
            aria-label={t('settings.privacy.maxAgeDays')}
            value={maxAgeDraft ?? String(settings.maxAgeDays)}
            onChange={(e) => {
              setMaxAgeDraft(e.target.value)
            }}
          />
        </div>
        <div className="settings-block">
          <div className="settings-label">
            <label htmlFor="ignored-apps">{t('settings.privacy.ignoredApps')}</label>
            <p className="settings-note">{t('settings.privacy.ignoredAppsDesc')}</p>
          </div>
          <textarea
            id="ignored-apps"
            data-glass-skip=""
            rows={3}
            value={ignoredDraft ?? settings.ignoredApps.join('\n')}
            className="settings-field"
            disabled={!loaded}
            onChange={(e) => {
              setIgnoredDraft(e.target.value)
            }}
          />
          <div className="settings-actions">
            <GlassButton size="sm" onClick={handleSavePrivacy} disabled={!loaded || saving}>
              {t('settings.privacy.save')}
            </GlassButton>
          </div>
        </div>
      </GlassCard>

      <GlassCard surface="group" className="settings-surface settings-block">
        <h2>{t('settings.privacy.storageTitle')}</h2>
        {stats ? (
          <dl className="settings-details">
            <div>
              <dt>{t('settings.privacy.recordCount')}</dt>
              <dd>{stats.count}</dd>
            </div>
            <div>
              <dt>{t('settings.privacy.diskUsage')}</dt>
              <dd>{formatBytes(stats.totalBytes)}</dd>
            </div>
            <div>
              <dt>{t('settings.privacy.dataDir')}</dt>
              <dd data-glass-skip="">{stats.dataDir}</dd>
            </div>
          </dl>
        ) : (
          <p className="settings-note">
            {statsFailed ? t('settings.privacy.readingError') : t('app.loading')}
          </p>
        )}

        <div className="settings-actions">
          {confirmClear ? (
            <GlassButton
              size="sm"
              variant="ghost"
              onClick={() => {
                setConfirmClear(false)
              }}
            >
              {t('settings.privacy.cancelClear')}
            </GlassButton>
          ) : null}
          <GlassButton
            size="sm"
            variant={confirmClear ? 'destructive' : 'secondary'}
            disabled={clearing || !loaded}
            onClick={handleClearHistory}
          >
            <HugeiconsIcon icon={Delete02Icon} strokeWidth={1.9} aria-hidden="true" />
            {clearing
              ? t('settings.privacy.clearing')
              : confirmClear
                ? t('settings.privacy.clearConfirm')
                : t('settings.privacy.clearHistory')}
          </GlassButton>
        </div>
      </GlassCard>

      <BackupSettings
        disabled={!loaded}
        onImported={() => {
          void commands
            .storageStats()
            .then((value) => {
              setStats(value)
              setStatsFailed(false)
            })
            .catch(() => {
              setStatsFailed(true)
            })
        }}
      />
    </>
  )
}
