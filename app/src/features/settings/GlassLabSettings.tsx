import { useId, useState, type CSSProperties } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton, GlassCard, GlassSwitch, GlassTabs } from '@/components/glass'
import {
  COLOR_KEYS,
  GLASS_BASE_KEY,
  OPTICS,
  VALID_HEX,
  contrastRatio,
  mixColor,
  readGlassPresets,
  saveGlassPreset,
  type ColorKey,
  type GlassDraft,
  type GlassKey,
  type GlassMaterial,
  type GlassTheme,
  type OpticKey,
} from '@/components/glass/tuning'

import './glass-lab.css'

const THEMES = ['light', 'dark'] as const
const MATERIALS = ['clear', 'frosted'] as const
const OPTIC_KEYS = Object.keys(OPTICS) as OpticKey[]
const EDITABLE_COLORS = [...COLOR_KEYS, GLASS_BASE_KEY] as const

function defaultsFor(theme: GlassTheme, material: GlassMaterial) {
  const style = getComputedStyle(document.documentElement)
  const read = (key: string) => style.getPropertyValue('--glass-lab-' + theme + '-' + key).trim()
  const percent = (key: string) => Math.round(Number.parseFloat(read(key)) * 100)
  const card = read('card')
  const selected = read('selected')
  return {
    opacity: percent(material),
    line: percent('line'),
    glint: percent('glint'),
    shadow: percent('shadow'),
    ink: read('ink'),
    selected,
    selectedBg: mixColor(selected, card, 0.15),
    controlAccent: selected,
    glassBase: read(material === 'clear' ? 'clear-base' : 'base'),
    sheetCover: Number(
      style.getPropertyValue(
        material === 'clear' ? '--lg-lite-clear-clip-cover' : '--lg-lite-sheet-cover',
      ),
    ),
    card,
  }
}

type Defaults = ReturnType<typeof defaultsFor>

function resolved(draft: GlassDraft, defaults: Defaults): Defaults {
  const merged = { ...defaults, ...draft }
  for (const key of EDITABLE_COLORS) if (!VALID_HEX.test(merged[key])) merged[key] = defaults[key]
  return merged
}

function glassContrast(value: Defaults) {
  const cs = getComputedStyle(document.documentElement)
  // Estimate the real two-layer compositing against the light/dark stops of the fixed sample scene.
  // An arbitrary desktop backdrop can differ; this is a warning, not a promise or a replacement.
  const backdrops = ['--glass-lab-scene-sand', '--glass-lab-scene-blue'].map((token) =>
    cs.getPropertyValue(token).trim(),
  )
  return Math.min(
    ...backdrops.flatMap((backdrop) => {
      const shell = mixColor(value.glassBase, backdrop, value.opacity / 100)
      const sheet = mixColor(value.card, shell, value.sheetCover)
      return [
        contrastRatio(value.ink, shell),
        contrastRatio(value.ink, sheet),
        contrastRatio(value.controlAccent, shell),
        contrastRatio(value.controlAccent, sheet),
      ]
    }),
  )
}

function Sample({
  kind,
  value,
  name,
  sample,
  selected,
  accent,
}: {
  kind: GlassMaterial
  value: Defaults
  name: string
  sample: string
  selected: string
  accent: string
}) {
  const style = {
    '--glass-sample-base': value.glassBase,
    '--glass-sample-sheet-cover': value.sheetCover,
    '--glass-sample-opacity': value.opacity / 100,
    '--glass-sample-line': value.line / 100,
    '--glass-sample-glint': value.glint / 100,
    '--glass-sample-shadow': value.shadow / 100,
    '--glass-sample-ink': value.ink,
    '--glass-sample-selected': value.selected,
    '--glass-sample-selected-bg': value.selectedBg,
    '--glass-sample-control-accent': value.controlAccent,
  } as CSSProperties
  return (
    <div className="glass-lab-demo" data-lab-material={kind} style={style}>
      <div className="glass-lab-sample">
        <span className="glass-lab-sample-label">{name}</span>
        <div className="glass-lab-sample-body">
          <span>{sample}</span>
          <span className="glass-lab-sample-chip">{selected}</span>
          <span className="glass-lab-sample-accent">{accent}</span>
        </div>
      </div>
    </div>
  )
}

function PercentInput({
  label,
  value,
  min,
  max,
  onUpdate,
}: {
  label: string
  value: number
  min: number
  max: number
  onUpdate: (value: number) => void
}) {
  const [editing, setEditing] = useState<string | null>(null)
  return (
    <input
      type="number"
      min={min}
      max={max}
      value={editing ?? value}
      aria-label={label}
      onFocus={() => {
        setEditing(String(value))
      }}
      onBlur={() => {
        setEditing(null)
      }}
      onKeyDown={(event) => {
        if (event.key === 'Enter') {
          event.preventDefault()
          event.currentTarget.blur()
        }
      }}
      onChange={(event) => {
        setEditing(event.currentTarget.value)
        const next = event.currentTarget.valueAsNumber
        if (Number.isInteger(next) && next >= min && next <= max) onUpdate(next)
      }}
    />
  )
}

type OpticsProps = { theme: GlassTheme | 'system'; material: GlassMaterial }

export function GlassLabSettings({
  enabled,
  disabled,
  canTuneGlass,
  onChange,
  ...optics
}: OpticsProps & {
  enabled: boolean
  disabled: boolean
  canTuneGlass: boolean
  onChange: (enabled: boolean) => void
}) {
  const { t } = useTranslation()
  const title = t('settings.glassLab.effect')
  return (
    <>
      <GlassCard className="settings-surface" surface="group">
        <div className="settings-row">
          <div className="settings-label">
            <p>{title}</p>
            <p className="settings-note">{t('settings.glassLab.effectDesc')}</p>
          </div>
          <GlassSwitch
            native
            label={title}
            checked={enabled}
            disabled={disabled}
            onChange={onChange}
          />
        </div>
      </GlassCard>
      {canTuneGlass && enabled ? (
        <p className="settings-note">{t('settings.glassLab.inactive')}</p>
      ) : null}
      {canTuneGlass ? <GlassOptics {...optics} /> : null}
    </>
  )
}

function GlassOptics({ theme, material }: OpticsProps) {
  const { t } = useTranslation()
  const prefix = useId()
  const label = (key: string) => t('settings.glassLab.' + key)
  const [appearance, setAppearance] = useState<GlassTheme>(() =>
    theme === 'system'
      ? matchMedia('(prefers-color-scheme: dark)').matches
        ? 'dark'
        : 'light'
      : theme,
  )
  const [mode, setMode] = useState(material)
  const [saved, setSaved] = useState(readGlassPresets)
  const [drafts, setDrafts] = useState(readGlassPresets)
  const [status, setStatus] = useState<'saved' | 'resetDone' | 'failed' | null>(null)
  const key: GlassKey = (appearance + ':' + mode) as GlassKey
  const draft = drafts[key] ?? {}
  const baselines = defaultsFor(appearance, mode)
  const value = resolved(draft, baselines)
  const invalid = EDITABLE_COLORS.some((k) => draft[k] !== undefined && !VALID_HEX.test(draft[k]))
  const touchedColors = COLOR_KEYS.some((k) => draft[k] !== undefined)
  const ratio = Math.min(
    contrastRatio(value.ink, baselines.card),
    contrastRatio(value.selected, value.selectedBg),
  )
  const accentBlocked =
    draft.controlAccent !== undefined && contrastRatio(value.controlAccent, baselines.card) < 4.5
  const blocked = accentBlocked || (touchedColors && ratio < 3)
  const dirty = [...OPTIC_KEYS, ...EDITABLE_COLORS].some((k) => draft[k] !== saved[key]?.[k])
  const change = (patch: GlassDraft) => {
    setDrafts((previous) => ({ ...previous, [key]: { ...previous[key], ...patch } }))
    setStatus(null)
  }
  const save = (reset: boolean) => {
    try {
      const next = saveGlassPreset(key, reset ? {} : draft)
      setSaved(next)
      setDrafts((previous) => ({ ...previous, [key]: next[key] }))
      setStatus(reset ? 'resetDone' : 'saved')
    } catch {
      setStatus('failed')
    }
  }
  const compareGlassBase = draft.glassBase !== undefined && VALID_HEX.test(draft.glassBase)
  const backdropRisk = compareGlassBase ? glassContrast(value) < 4.5 : false
  const sample = (kind: GlassMaterial) =>
    resolved(drafts[(appearance + ':' + kind) as GlassKey] ?? {}, defaultsFor(appearance, kind))
  const renderColor = (name: ColorKey) => {
    const id = prefix + name
    const bad = draft[name] !== undefined && !VALID_HEX.test(draft[name])
    return (
      <div key={name} className="glass-lab-color">
        <label htmlFor={id}>{label(name)}</label>
        <input
          type="color"
          aria-label={t('settings.glassLab.picker', { label: label(name) })}
          value={value[name]}
          onChange={(event) => {
            change({ [name]: event.currentTarget.value })
          }}
        />
        <input
          id={id}
          type="text"
          maxLength={7}
          value={draft[name] ?? baselines[name]}
          autoComplete="off"
          spellCheck={false}
          aria-invalid={bad || undefined}
          aria-label={t('settings.glassLab.hex', { label: label(name) })}
          onChange={(event) => {
            change({ [name]: event.currentTarget.value })
          }}
        />
      </div>
    )
  }

  return (
    <GlassCard className="settings-surface glass-lab" surface="group">
      <div className="glass-lab-intro">
        <p>{label('hint')}</p>
        <p>{label('modeHint')}</p>
      </div>
      <div className="glass-lab-pickers">
        <div>
          <strong>{label('theme')}</strong>
          <GlassTabs
            label={label('theme')}
            value={appearance}
            items={THEMES.map((item) => ({ value: item, label: label(item) }))}
            onChange={(next) => {
              if (next === 'light' || next === 'dark') setAppearance(next)
              setStatus(null)
            }}
          />
        </div>
        <div>
          <strong>{label('material')}</strong>
          <GlassTabs
            label={label('material')}
            value={mode}
            items={MATERIALS.map((item) => ({ value: item, label: label(item) }))}
            onChange={(next) => {
              if (next === 'clear' || next === 'frosted') setMode(next)
              setStatus(null)
            }}
          />
        </div>
      </div>
      <section aria-label={label('preview')}>
        <h2>{label('preview')}</h2>
        <div className="glass-lab-preview" data-lab-theme={appearance}>
          {MATERIALS.map((item) => (
            <Sample
              key={item}
              kind={item}
              value={sample(item)}
              name={label(item)}
              sample={label('sample')}
              selected={label('sampleSelected')}
              accent={label('sampleAccent')}
            />
          ))}
        </div>
      </section>
      <section aria-label={label('glassBase')}>
        <h2>{label('glassBase')}</h2>
        <p className="glass-lab-note">{label('glassBaseHint')}</p>
        <div className="glass-lab-colors">{renderColor(GLASS_BASE_KEY)}</div>
        {backdropRisk ? (
          <p className="glass-lab-warning" role="status">
            {label('glassBaseContrastWarning')}
          </p>
        ) : null}
      </section>
      <div className="glass-lab-optics">
        {OPTIC_KEYS.map((name) => {
          const id = prefix + name
          const [min, max] = OPTICS[name]
          const update = (number: number) => {
            if (Number.isInteger(number) && number >= min && number <= max)
              change({ [name]: number })
          }
          return (
            <div className="glass-lab-field" key={name}>
              <label htmlFor={id}>{label(name)}</label>
              <input
                id={id}
                type="range"
                min={min}
                max={max}
                value={value[name]}
                onChange={(event) => {
                  update(event.currentTarget.valueAsNumber)
                }}
              />
              <PercentInput
                key={key + name}
                min={min}
                max={max}
                value={value[name]}
                label={label(name) + ' (%)'}
                onUpdate={update}
              />
            </div>
          )
        })}
      </div>
      <section aria-label={label('textHeading')}>
        <h2>{label('textHeading')}</h2>
        <p className="glass-lab-note">{label('textHint')}</p>
        <div className="glass-lab-colors">{COLOR_KEYS.map(renderColor)}</div>
      </section>
      {invalid || accentBlocked || (touchedColors && ratio < 4.5) ? (
        <p className="glass-lab-warning" role="status">
          {invalid
            ? label('invalid')
            : accentBlocked
              ? label('accentContrastBlocked')
              : blocked
                ? label('blocked')
                : t('settings.glassLab.lowContrast', { ratio: ratio.toFixed(1) })}
        </p>
      ) : null}
      <div className="glass-lab-actions">
        <GlassButton
          type="button"
          onClick={() => {
            save(false)
          }}
          disabled={invalid || blocked || !dirty}
        >
          {label('apply')}
        </GlassButton>
        <GlassButton
          type="button"
          variant="ghost"
          onClick={() => {
            save(true)
          }}
          disabled={!saved[key] && !dirty}
        >
          {label('reset')}
        </GlassButton>
        <span role="status" className="glass-lab-note">
          {status && label(status)}
        </span>
      </div>
    </GlassCard>
  )
}
