import { useTranslation } from 'react-i18next'

import appIconUrl from '@/assets/app-icon-128.png'
import { GlassCard } from '@/components/glass'
import { AboutSupport } from '@/features/settings/AboutSupport'
import { AboutUpdates } from '@/features/settings/AboutUpdates'
import type { useUpdates } from '@/features/settings/useUpdates'
import type { AppInfo_Serialize } from '@/lib/ipc'

interface AboutSettingsProps {
  updates: ReturnType<typeof useUpdates>
  appInfo: AppInfo_Serialize | null
  appInfoFailed: boolean
  autoCheckUpdates: boolean
  disabled: boolean
  onAutoCheckUpdates: (enabled: boolean) => void
}

export function AboutSettings({
  updates,
  appInfo,
  appInfoFailed,
  autoCheckUpdates,
  disabled,
  onAutoCheckUpdates,
}: AboutSettingsProps) {
  const { t } = useTranslation()

  return (
    <>
      <AboutUpdates
        updates={updates}
        version={appInfo?.version}
        auto={autoCheckUpdates}
        disabled={disabled}
        onAuto={onAutoCheckUpdates}
      />
      <GlassCard surface="group" className="settings-surface settings-block settings-about">
        <img src={appIconUrl} alt="" />
        <h2>
          {appInfo?.name ?? t('app.name')}
          {appInfo?.isDev ? <span className="settings-badge">{t('app.devBadge')}</span> : null}
        </h2>
        {!appInfo && !appInfoFailed ? <p className="settings-note">{t('app.loading')}</p> : null}
        <p>{t('settings.about.tagline')}</p>
        <dl className="settings-details">
          <div>
            <dt>{t('settings.about.license')}</dt>
            <dd>{t('settings.about.licenseValue')}</dd>
          </div>
          <div>
            <dt>{t('settings.about.repository')}</dt>
            <dd>github.com/xinqisong/orava</dd>
          </div>
        </dl>
        {appInfo?.aboutSupportAvailable ? <AboutSupport /> : null}
      </GlassCard>
    </>
  )
}
