import { useCallback, useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { GlassButton, GlassCard, GlassSwitch, GlassTabs } from '@/components/glass'
import type { AppSettings } from '@/lib/ipc'
import { DOCK_SIZE_DEFAULT, DOCK_SIZE_MAX, DOCK_SIZE_MIN, isDockFloating } from '@/lib/edgeDock'

const SIZE_SAVE_INTERVAL_MS = 80

type Save = (patch: Partial<AppSettings>) => Promise<boolean>

function DockSizeControl({
  value,
  disabled,
  save,
}: {
  value: number
  disabled: boolean
  save: Save
}) {
  const { t } = useTranslation()
  const input = useRef<HTMLInputElement>(null)
  const [draft, setDraft] = useState<number | null>(null)
  const pending = useRef<(() => void) | null>(null)
  const timer = useRef<number | undefined>(undefined)
  const revision = useRef(0)
  const size = draft ?? value
  const display = t('dock.sizePx', { size })

  const flush = useCallback(() => {
    window.clearTimeout(timer.current)
    timer.current = undefined
    const commit = pending.current
    pending.current = null
    commit?.()
  }, [])

  useEffect(() => {
    // React 的 onChange 会合并 range 的 input 和 change，单独监听原生提交事件。
    const slider = input.current
    slider?.addEventListener('change', flush)
    return () => {
      slider?.removeEventListener('change', flush)
      flush()
    }
  }, [flush])

  function update(next: number, commit: boolean) {
    const request = ++revision.current
    setDraft(next)
    pending.current = () => {
      void save({ edgeDockSize: next }).then(() => {
        // 慢写入的回执不能覆盖后续拖动，最后一次失败时也回到已保存值。
        if (request === revision.current) setDraft(null)
      })
    }
    if (commit) flush()
    else timer.current ??= window.setTimeout(flush, SIZE_SAVE_INTERVAL_MS)
  }

  return (
    <div className="settings-row">
      <label className="settings-label" htmlFor="edge-dock-size">
        {t('dock.size')}
      </label>
      <div className="settings-dock-size">
        <input
          id="edge-dock-size"
          ref={input}
          type="range"
          min={DOCK_SIZE_MIN}
          max={DOCK_SIZE_MAX}
          step={2}
          value={size}
          aria-valuetext={display}
          disabled={disabled}
          onChange={(event) => {
            update(event.currentTarget.valueAsNumber, event.nativeEvent.type === 'change')
          }}
          onPointerUp={flush}
          onPointerCancel={flush}
          onBlur={flush}
        />
        <output htmlFor="edge-dock-size">{display}</output>
        <GlassButton
          size="sm"
          disabled={disabled || size === DOCK_SIZE_DEFAULT}
          onClick={() => {
            update(DOCK_SIZE_DEFAULT, true)
          }}
        >
          {t('dock.resetSize')}
        </GlassButton>
      </div>
    </div>
  )
}

export function EdgeDockSettings({
  settings,
  disabled,
  saving,
  save,
}: {
  settings: AppSettings
  disabled: boolean
  saving: boolean
  save: Save
}) {
  const { t } = useTranslation()
  const floating = isDockFloating(settings.edgeDockFloatX, settings.edgeDockFloatY)
  const locked = disabled || saving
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
        disabled={locked}
        items={options.map((option) => ({
          value: option,
          label: t('dock.' + option),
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
            disabled={locked}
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
        <DockSizeControl
          value={settings.edgeDockSize ?? DOCK_SIZE_DEFAULT}
          disabled={disabled}
          save={save}
        />
        {renderChoices(
          t('dock.edge'),
          floating ? '' : (settings.edgeDockEdge ?? 'right'),
          ['left', 'right'] as const,
          (edgeDockEdge) => {
            void save({ edgeDockEdge, edgeDockFloatX: null, edgeDockFloatY: null })
          },
          floating ? t('dock.floatingHint') : undefined,
        )}
        <div className="settings-row">
          <p className="settings-label">{t('dock.fullscreen')}</p>
          <GlassSwitch
            label={t('dock.fullscreen')}
            disabled={locked}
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
