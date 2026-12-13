import { useTranslation } from 'react-i18next'

import { GlassTabs } from '@/components/glass'
import type { GlassMaterial } from '@/lib/ipc'

export function GlassMaterialPicker({
  value,
  disabled,
  onChange,
}: {
  value: GlassMaterial
  disabled: boolean
  onChange: (material: GlassMaterial) => void
}) {
  const { t } = useTranslation()
  const title = t('settings.general.glassTitle')
  return (
    <div className="settings-row settings-material">
      <div className="settings-label">
        <p>{title}</p>
        <p className="settings-note">{t('settings.general.glassNote')}</p>
        <p className="settings-note settings-reduced">{t('settings.general.glassReduced')}</p>
      </div>
      <GlassTabs
        label={title}
        items={[
          { value: 'frosted', label: t('settings.general.glassFrosted') },
          { value: 'clear', label: t('settings.general.glassClear') },
        ]}
        value={value}
        disabled={disabled}
        onChange={(next) => {
          if (next === 'frosted' || next === 'clear') onChange(next)
        }}
      />
    </div>
  )
}
