import { useState } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassCard, GlassSwitch } from '@/components/glass'
import type { AppSettings } from '@/lib/ipc'

interface Props {
  enabled: boolean | undefined
  ready: boolean
  busy: boolean
  onApplySettings: (patch: Partial<AppSettings>) => Promise<void>
}

export function ManualSensitive({ enabled, ready, busy, onApplySettings }: Props) {
  const { t } = useTranslation()
  const [saving, setSaving] = useState(false)
  const available = /Windows/i.test(navigator.userAgent) && enabled !== undefined
  return (
    <GlassCard surface="group" className="settings-surface settings-private">
      <div className="settings-row">
        <div className="settings-label">
          <p>{t('settings.private.title')}</p>
          <p className="settings-note">{t('settings.private.description')}</p>
          {available && enabled ? (
            <p className="settings-note">{t('panel.private.openHint')}</p>
          ) : null}
          {!available || !ready ? (
            <p className="settings-note">
              {t(available ? 'settings.private.needSync' : 'settings.private.unsupported')}
            </p>
          ) : null}
        </div>
        <GlassSwitch
          label={t('settings.private.title')}
          checked={enabled === true}
          disabled={!available || busy || saving || (!enabled && !ready)}
          onChange={(manualSensitiveEnabled) => {
            setSaving(true)
            void onApplySettings({ manualSensitiveEnabled }).finally(() => {
              setSaving(false)
            })
          }}
        />
      </div>
    </GlassCard>
  )
}
