import { useTranslation } from 'react-i18next'
import { GlassCard, GlassSwitch, GlassTabs } from '@/components/glass'
import type { AppSettings } from '@/lib/ipc'
import { isDockFloating } from '@/windows/edge-dock/logic'

export function EdgeDockSettings({
  settings,
  disabled,
  save,
}: {
  settings: AppSettings
  disabled: boolean
  save: (patch: Partial<AppSettings>) => unknown
}) {
  const { t } = useTranslation()
  const floating = isDockFloating(settings.edgeDockFloatX, settings.edgeDockFloatY)
  const renderChoices = <T extends string>(
    label: string,
    value: T | '',
    options: readonly T[],
    onChange: (next: T) => void,
    note?: string,
  ) => (
    <div className="settings-row">
      <div className="settings-label">
        <p>{label}</p>
        {note && <p className="settings-note">{note}</p>}
      </div>
      <GlassTabs
        label={label}
        value={value}
        disabled={disabled}
        items={options.map((option) => ({
          value: option,
          label: /^\d/.test(option) ? `${option} ms` : t('dock.' + option),
        }))}
        onChange={(nextValue) => {
          const found = options.find((option) => option === nextValue)
          if (found) onChange(found)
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
            checked={settings.edgeDockEnabled ?? true}
            onChange={(edgeDockEnabled) => {
              void save({ edgeDockEnabled })
            }}
          />
        </div>
        {renderChoices(
          t('dock.style'),
          settings.edgeDockStyle ?? 'squirrel',
          ['squirrel', 'tab', 'minimal'] as const,
          (edgeDockStyle) => {
            void save({ edgeDockStyle })
          },
        )}
        {renderChoices(
          t('dock.edge'),
          floating ? '' : (settings.edgeDockEdge ?? 'right'),
          ['left', 'right'] as const,
          (edgeDockEdge) => {
            void save({ edgeDockEdge, edgeDockFloatX: null, edgeDockFloatY: null })
          },
          floating ? t('dock.floatingHint') : undefined,
        )}
        {renderChoices(
          t('dock.delay'),
          String(settings.edgeDockHoverDelayMs ?? 250),
          ['150', '250', '400'] as const,
          (value) => {
            void save({ edgeDockHoverDelayMs: Number(value) })
          },
        )}
        <div className="settings-row">
          <p className="settings-label">{t('dock.fullscreen')}</p>
          <GlassSwitch
            label={t('dock.fullscreen')}
            disabled={disabled}
            checked={settings.edgeDockHideFullscreen ?? true}
            onChange={(edgeDockHideFullscreen) => {
              void save({ edgeDockHideFullscreen })
            }}
          />
        </div>
      </GlassCard>
    </section>
  )
}
