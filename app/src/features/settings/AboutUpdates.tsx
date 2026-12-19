import { AlertCircleIcon, Download04Icon, LinkSquare02Icon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { useTranslation } from 'react-i18next'
import { GlassButton, GlassCard, GlassSwitch } from '@/components/glass'
import type { useUpdates } from './useUpdates'
import './about-updates.css'

interface Props {
  updates: ReturnType<typeof useUpdates>
  version?: string
  auto: boolean
  disabled: boolean
  onAuto: (value: boolean) => void
}

function mb(bytes: number) {
  return (bytes / 1024 / 1024).toFixed(1)
}

export function AboutUpdates({ updates, version, auto, disabled, onAuto }: Props) {
  const { t, i18n } = useTranslation()
  const { release, checking, progress, error, check, install, open } = updates
  const date = Date.parse(release?.publishedAt ?? '')
  const available = release?.status === 'available'
  return (
    <GlassCard surface="group" className="settings-surface settings-block about-updates">
      <div className="settings-row">
        <div className="settings-label" role="status">
          <h2>{version ? t('app.versionLabel', { version }) : t('app.name')}</h2>
          {release?.status === 'up_to_date' && (
            <p className="settings-note">{t('settings.updates.current')}</p>
          )}
          {available && (
            <p>{t('settings.updates.available', { version: release.latestVersion })}</p>
          )}
        </div>
        <GlassButton
          size="sm"
          variant="secondary"
          disabled={checking || !!progress}
          onClick={() => void check()}
        >
          {t(checking ? 'settings.updates.checking' : 'settings.updates.check')}
        </GlassButton>
      </div>
      {error && (
        <div className="settings-actions update-error" role="alert">
          <HugeiconsIcon
            icon={AlertCircleIcon}
            strokeWidth={1.9}
            className="update-error-icon"
            aria-hidden="true"
          />
          <p className="settings-error">{t('settings.updates.' + error)}</p>
          <GlassButton
            size="sm"
            variant="secondary"
            onClick={() => void (error === 'browserError' ? open() : check())}
          >
            {t('app.retry')}
          </GlassButton>
        </div>
      )}
      {available && (
        <>
          <div className="settings-actions settings-leading settings-note">
            {Number.isFinite(date) && (
              <time dateTime={release.publishedAt ?? undefined}>
                {new Date(date).toLocaleDateString(i18n.language, { dateStyle: 'medium' })}
              </time>
            )}
            {release.assetSizeBytes != null && (
              <span>{t('settings.updates.size', { size: mb(release.assetSizeBytes) })}</span>
            )}
          </div>
          {release.releaseNotes && (
            <div
              className="update-notes"
              role="region"
              tabIndex={0}
              aria-label={t('settings.updates.notes')}
            >
              {release.releaseNotes}
            </div>
          )}
          {progress ? (
            <div role="status">
              <div className="settings-row">
                <span>{t('settings.updates.' + progress.phase)}</span>
                <span>
                  {t('settings.updates.progress', {
                    done: mb(progress.downloadedBytes),
                    total: mb(progress.totalBytes),
                  })}
                </span>
              </div>
              <progress
                aria-label={t('settings.updates.' + progress.phase)}
                max={progress.totalBytes || 1}
                value={progress.downloadedBytes}
              />
            </div>
          ) : (
            <>
              {release.canAutoInstall && (
                <p className="settings-note">{t('settings.updates.restart')}</p>
              )}
              <div className="settings-actions settings-leading">
                {release.canAutoInstall && (
                  <GlassButton size="sm" onClick={() => void install()}>
                    <HugeiconsIcon icon={Download04Icon} strokeWidth={1.9} aria-hidden="true" />
                    {t('settings.updates.install')}
                  </GlassButton>
                )}
                <GlassButton size="sm" variant="secondary" onClick={() => void open()}>
                  {t('settings.updates.browser')}
                  <HugeiconsIcon icon={LinkSquare02Icon} strokeWidth={1.9} aria-hidden="true" />
                </GlassButton>
              </div>
            </>
          )}
        </>
      )}
      <div className="settings-row update-auto">
        <div className="settings-label">
          <p>{t('settings.updates.auto')}</p>
          <p className="settings-note">{t('settings.updates.privacy')}</p>
        </div>
        <GlassSwitch
          checked={auto}
          label={t('settings.updates.auto')}
          disabled={disabled}
          onChange={onAuto}
        />
      </div>
    </GlassCard>
  )
}
