import { useId, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton, GlassTabs } from '@/components/glass'
import { contrastRatio, VALID_HEX } from '@/components/glass/tuning'
import type { AppSettings } from '@/lib/ipc'

import { readableTrayHex } from './tray-contrast'

import './tray-color.css'

type RGB = NonNullable<AppSettings['trayColor']>
const presets = ['chestnut', 'snow', 'graphite'] as const

function toHex(value: RGB) {
  return '#' + value.map((n) => n.toString(16).padStart(2, '0')).join('')
}

function toRgb(hex: string): RGB {
  const color = Number.parseInt(hex.slice(1), 16)
  return [color >> 16, (color >> 8) & 255, color & 255]
}

function palette() {
  const style = getComputedStyle(document.documentElement)
  const read = (key: string) =>
    style
      .getPropertyValue('--tray-' + key)
      .trim()
      .toLowerCase()
  return {
    chestnut: read('chestnut'),
    snow: read('snow'),
    graphite: read('graphite'),
    light: read('preview-light'),
    dark: read('preview-dark'),
    reference: { light: read('reference-light'), dark: read('reference-dark') },
    minContrast: Number(read('min-contrast')),
  }
}

export function TrayColorPicker({
  value,
  disabled,
  saving,
  contrastSafe = false,
  onChange,
}: {
  value: RGB | null
  disabled: boolean
  saving: boolean
  contrastSafe?: boolean
  onChange: (color: RGB | null) => void
}) {
  const { t } = useTranslation()
  const [colors] = useState(palette)
  const [draft, setDraft] = useState<string | null>(null)
  const hint = useId()
  const saved = value && toHex(value)
  const choice =
    draft !== null
      ? 'custom'
      : saved === null
        ? 'auto'
        : (presets.find((key) => colors[key] === saved) ?? 'custom')
  const text = draft ?? saved ?? colors.chestnut
  const hex = (text.startsWith('#') ? text : '#' + text).toLowerCase()
  const valid = VALID_HEX.test(hex)
  const preview = choice === 'custom' && valid ? hex : saved
  const faint =
    preview && (['light', 'dark'] as const).find((side) => contrastRatio(preview, colors[side]) < 3)
  const adjusted = (['light', 'dark'] as const).map((side) => ({
    side,
    ink:
      preview && contrastSafe
        ? readableTrayHex(preview, colors.reference[side], side === 'dark', colors.minContrast)
        : preview,
  }))
  const corrected = contrastSafe && adjusted.some(({ ink }) => ink !== preview)
  const canApply = !disabled && !saving && valid && saved !== hex
  const label = t('settings.general.tray.title')
  const select = (key: string) => {
    if (key === 'custom') {
      setDraft(saved ?? colors.chestnut)
      return
    }
    setDraft(null)
    if (key === 'auto') {
      if (saved !== null) onChange(null)
      return
    }
    const known = presets.find((name) => name === key)
    if (known && colors[known] !== saved && VALID_HEX.test(colors[known]))
      onChange(toRgb(colors[known]))
  }
  return (
    <div className="settings-row tray-picker">
      <div className="settings-label">
        <p>{label}</p>
        <p className="settings-note">{t('settings.general.tray.note')}</p>
      </div>
      <div
        className="tray-samples"
        role="img"
        aria-label={t('settings.general.tray.preview')}
        data-contrast-safe={contrastSafe || undefined}
      >
        {adjusted.map(({ side, ink }) => (
          <span key={side} data-side={side}>
            <i
              aria-hidden="true"
              style={{
                backgroundColor: ink ?? (side === 'dark' ? colors.snow : colors.graphite),
              }}
            />
            {t('settings.general.tray.' + side)}
          </span>
        ))}
      </div>
      <div className="tray-options">
        <GlassTabs
          label={label}
          value={choice}
          disabled={disabled}
          items={['auto', ...presets, 'custom'].map((key) => ({
            value: key,
            label: t('settings.general.tray.' + key),
          }))}
          onChange={select}
        />
        {choice === 'custom' ? (
          <div className="tray-fields">
            <input
              className="settings-field"
              type="color"
              value={valid ? hex : (saved ?? colors.chestnut)}
              aria-label={t('settings.general.tray.pick')}
              disabled={disabled}
              onChange={(event) => {
                setDraft(event.currentTarget.value)
              }}
            />
            <input
              className="settings-field"
              type="text"
              value={text}
              aria-label={t('settings.general.tray.hex')}
              aria-describedby={hint}
              aria-invalid={!valid}
              disabled={disabled}
              spellCheck={false}
              autoComplete="off"
              onChange={(event) => {
                setDraft(event.currentTarget.value)
              }}
              onKeyDown={(event) => {
                if (event.nativeEvent.isComposing || event.key === 'Process') return
                if (event.key === 'Enter' && canApply) onChange(toRgb(hex))
                if (event.key === 'Escape') setDraft(null)
              }}
            />
            <GlassButton
              size="sm"
              disabled={!canApply}
              onClick={() => {
                onChange(toRgb(hex))
              }}
            >
              {t('settings.general.tray.apply')}
            </GlassButton>
          </div>
        ) : null}
      </div>
      <p id={hint} className="settings-note tray-hint" aria-live="polite">
        {!valid
          ? t('settings.general.tray.invalid')
          : corrected
            ? t('settings.general.tray.adapted')
            : !contrastSafe && faint
              ? t('settings.general.tray.faint', { side: t('settings.general.tray.' + faint) })
              : null}
      </p>
    </div>
  )
}
