import { useTranslation } from 'react-i18next'
import { GlassCard, GlassSwitch, GlassTabs } from '@/components/glass'
import type { AppSettings } from '@/lib/ipc'

export function GeneralSettings({
  settings: s,
  disabled,
  save,
}: {
  settings: AppSettings
  disabled: boolean
  save: (patch: Partial<AppSettings>) => unknown
}) {
  const { t } = useTranslation()
  const choices = <T extends string>(
    label: string,
    value: T,
    options: readonly T[],
    change: (v: T) => void,
  ) => (
    <div className="settings-row">
      <p className="settings-label">{label}</p>
      <GlassTabs
        label={label}
        value={value}
        disabled={disabled}
        items={options.map((v) => ({
          value: v,
          label: /^\d/.test(v) ? v + ' ms' : t('dock.' + v),
        }))}
        onChange={(v) => {
          const found = options.find((x) => x === v)
          if (found) change(found)
        }}
      />
    </div>
  )
  return (
    <section id="edge-dock" className="mt-4 min-w-0">
      <GlassCard surface="group" className="settings-surface">
        <div className="settings-row">
          <div className="settings-label">
            <h2>{t('dock.title')}</h2>
            <p className="settings-note">{t('dock.desc')}</p>
          </div>
          <GlassSwitch
            label={t('dock.title')}
            disabled={disabled}
            checked={s.edgeDockEnabled ?? true}
            onChange={(edgeDockEnabled) => {
              void save({ edgeDockEnabled })
            }}
          />
        </div>
        {choices(
          t('dock.style'),
          s.edgeDockStyle ?? 'squirrel',
          ['squirrel', 'tab', 'minimal'] as const,
          (edgeDockStyle) => {
            void save({ edgeDockStyle })
          },
        )}
        {choices(
          t('dock.edge'),
          s.edgeDockEdge ?? 'right',
          ['left', 'right'] as const,
          (edgeDockEdge) => {
            void save({ edgeDockEdge })
          },
        )}
        {choices(
          t('dock.delay'),
          String(s.edgeDockHoverDelayMs ?? 250),
          ['150', '250', '400'],
          (v) => {
            void save({ edgeDockHoverDelayMs: Number(v) })
          },
        )}
        <div className="settings-row">
          <p className="settings-label">{t('dock.fullscreen')}</p>
          <GlassSwitch
            label={t('dock.fullscreen')}
            disabled={disabled}
            checked={s.edgeDockHideFullscreen ?? true}
            onChange={(edgeDockHideFullscreen) => {
              void save({ edgeDockHideFullscreen })
            }}
          />
        </div>
      </GlassCard>
    </section>
  )
}
