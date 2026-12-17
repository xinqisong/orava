/** Local appearance settings only: no IPC, clipboard or sync data. */
export type GlassTheme = 'light' | 'dark'
export type GlassMaterial = 'clear' | 'frosted'
export type GlassKey = `${GlassTheme}:${GlassMaterial}`
export const OPTICS = {
  opacity: [45, 100],
  line: [0, 45],
  glint: [0, 100],
  shadow: [0, 55],
} as const
export const COLOR_KEYS = ['ink', 'selected', 'selectedBg', 'controlAccent'] as const
export type OpticKey = keyof typeof OPTICS
export const GLASS_BASE_KEY = 'glassBase'
export type ColorKey = (typeof COLOR_KEYS)[number] | typeof GLASS_BASE_KEY
export type GlassDraft = Partial<Record<OpticKey, number> & Record<ColorKey, string>>
export type GlassPresets = Partial<Record<GlassKey, GlassDraft>>

// Both the frontend build and the native host must opt in to the packaged preview.
export const glassTuningAvailable =
  import.meta.env.DEV ||
  (import.meta.env.VITE_ORAVA_DEV_PREVIEW_GLASS === '1' && '__ORAVA_DEV_GLASS_TUNING__' in window)

const STORAGE =
  import.meta.env.DEV || import.meta.env.VITE_ORAVA_DEV_PREVIEW_GLASS === '1'
    ? 'orava.light-glass-tuning.v1'
    : ''
const CHANGED = 'orava:glass-tuning-changed'
let devAuthorized = false
const PRESETS = ['light:clear', 'light:frosted', 'dark:clear', 'dark:frosted'] as const
const OPTIC_KEYS = Object.keys(OPTICS) as OpticKey[]
export const VALID_HEX = /^#[0-9a-f]{6}$/i

export function normalizeDraft(value: unknown): GlassDraft {
  if (!value || typeof value !== 'object') return {}
  const record = value as Record<string, unknown>
  const result: GlassDraft = {}
  for (const key of OPTIC_KEYS) {
    const sample = record[key]
    const [min, max] = OPTICS[key]
    if (typeof sample === 'number' && Number.isInteger(sample) && sample >= min && sample <= max)
      result[key] = sample
  }
  for (const key of [...COLOR_KEYS, GLASS_BASE_KEY] as const) {
    const sample = record[key]
    if (typeof sample === 'string' && VALID_HEX.test(sample)) result[key] = sample.toLowerCase()
  }
  return result
}

export function readGlassPresets(): GlassPresets {
  if (!glassTuningAvailable || !devAuthorized) return {}
  try {
    const raw = localStorage.getItem(STORAGE)
    if (!raw || raw.length > 2048) return {}
    const parsed: unknown = JSON.parse(raw)
    if (!parsed || typeof parsed !== 'object') return {}
    const value = parsed as Record<GlassKey, unknown>
    const result: GlassPresets = {}
    for (const key of PRESETS) {
      const draft = normalizeDraft(value[key])
      if (Object.keys(draft).length > 0) result[key] = draft
    }
    return result
  } catch {
    return {}
  }
}

export function saveGlassPreset(key: GlassKey, value: GlassDraft) {
  if (!glassTuningAvailable || !devAuthorized) throw new Error('Glass tuning is unavailable')
  const previous = readGlassPresets()
  const presets: GlassPresets = {}
  for (const preset of PRESETS) {
    if (preset !== key && previous[preset]) presets[preset] = previous[preset]
  }
  const clean = normalizeDraft(value)
  if (Object.keys(clean).length > 0) presets[key] = clean
  if (Object.keys(presets).length) localStorage.setItem(STORAGE, JSON.stringify(presets))
  else localStorage.removeItem(STORAGE)
  window.dispatchEvent(new Event(CHANGED))
  return presets
}

export function authorizeGlassTuning(isDev: boolean) {
  if (!glassTuningAvailable) return
  devAuthorized = isDev
  window.dispatchEvent(new Event(CHANGED))
}

export function installGlassTuning(root: HTMLElement, darkScheme: MediaQueryList) {
  const update = () => {
    const theme = root.dataset.theme || (darkScheme.matches ? 'dark' : 'light')
    const material = root.dataset.material === 'clear' ? 'clear' : 'frosted'
    const key: GlassKey = `${theme === 'dark' ? 'dark' : 'light'}:${material}`
    const preset =
      devAuthorized && root.dataset.glassRenderer === 'lightweight'
        ? readGlassPresets()[key]
        : undefined
    const set = (name: string, value: string | undefined) => {
      if (value === undefined) root.style.removeProperty(name)
      else root.style.setProperty(name, value)
    }
    for (const k of OPTIC_KEYS) {
      const value = preset?.[k]
      set('--lg-tuned-' + k, value === undefined ? undefined : String(value / 100))
    }
    set('--lg-tuned-base', preset?.glassBase)
    set('--lg-tuned-ink', preset?.ink)
    root.toggleAttribute('data-glass-tuned-ink', !!preset?.ink)
    set('--lg-tuned-selected', preset?.selected)
    set('--lg-tuned-selected-bg', preset?.selectedBg)
    const controlAccent = preset?.controlAccent
    set('--lg-tuned-control-accent', controlAccent)
    set(
      '--lg-tuned-control-knob',
      controlAccent
        ? (luminance(controlAccent) + 0.05) / 0.05 >= 4.5
          ? 'var(--lg-control-knob-dark)'
          : 'var(--lg-control-knob-light)'
        : undefined,
    )
    root.toggleAttribute(
      'data-glass-tuned-colors',
      Boolean(preset?.glassBase) || COLOR_KEYS.some((name) => !!preset?.[name]),
    )
  }
  const observer = new MutationObserver(update)
  observer.observe(root, {
    attributes: true,
    attributeFilter: ['data-theme', 'data-material', 'data-glass-renderer'],
  })
  const onStorage = (event: StorageEvent) => {
    if (event.key === STORAGE || event.key === null) update()
  }
  window.addEventListener('storage', onStorage)
  window.addEventListener(CHANGED, update)
  window.addEventListener('focus', update)
  darkScheme.addEventListener('change', update)
  update()
  return () => {
    observer.disconnect()
    window.removeEventListener('storage', onStorage)
    window.removeEventListener(CHANGED, update)
    window.removeEventListener('focus', update)
    darkScheme.removeEventListener('change', update)
  }
}

function rgb(hex: string): [number, number, number] {
  return [1, 3, 5].map((i) => Number.parseInt(hex.slice(i, i + 2), 16)) as [number, number, number]
}
export function mixColor(base: string, other: string, alpha: number) {
  const under = rgb(other)
  return (
    '#' +
    rgb(base)
      .map((channel, i) =>
        Math.round(channel * alpha + under[i] * (1 - alpha))
          .toString(16)
          .padStart(2, '0'),
      )
      .join('')
  )
}
function luminance(hex: string) {
  const [r, g, b] = rgb(hex).map((n) => {
    const c = n / 255
    return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4
  })
  return 0.2126 * r + 0.7152 * g + 0.0722 * b
}

export function contrastRatio(a: string, b: string) {
  const [aLum, bLum] = [luminance(a), luminance(b)]
  return (Math.max(aLum, bLum) + 0.05) / (Math.min(aLum, bLum) + 0.05)
}
