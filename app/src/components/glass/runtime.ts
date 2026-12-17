import { createContext, useContext } from 'react'

import { glassTuningAvailable, installGlassTuning } from './tuning'

type Registry = typeof import('@/components/glass-upstream')

const displayQuery =
  '(forced-colors: active), (prefers-contrast: more), (prefers-reduced-motion: reduce), (prefers-reduced-transparency: reduce)'
const display = matchMedia(displayQuery)
const darkScheme = matchMedia('(prefers-color-scheme: dark)')
const root = document.documentElement
root.dataset.glassRenderer ??= 'lightweight'
if (glassTuningAvailable) {
  const teardown = installGlassTuning(root, darkScheme)
  if (import.meta.hot) import.meta.hot.dispose(teardown)
}

export function useLightweight() {
  return useContext(GlassContext)?.lightweight ?? false
}

export function subscribe(update: () => void) {
  const observer = new MutationObserver(update)
  observer.observe(root, {
    attributes: true,
    attributeFilter: ['data-theme', 'data-material', 'data-glass-renderer'],
  })
  for (const media of [display, darkScheme]) media.addEventListener('change', update)
  return () => {
    observer.disconnect()
    for (const media of [display, darkScheme]) media.removeEventListener('change', update)
  }
}

export function snapshot() {
  const dark = root.dataset.theme ? root.dataset.theme === 'dark' : darkScheme.matches
  return [
    display.matches ? 'solid' : root.dataset.glassRenderer === 'glass' ? 'glass' : 'lightweight',
    dark ? 'dark' : 'light',
    root.dataset.material === 'clear' ? 'clear' : 'frost',
  ].join('/')
}

// 只取本窗原件的单例；没有 WebGL2 时不再创建探测画布。离屏引擎自己处理上下文丢失。
let pending: Promise<Registry | null> | undefined
export function loadRegistry() {
  pending ??= import('@/components/glass-upstream')
    .then((api) => (api.getGlassEngine() ? api : null))
    .catch(() => {
      console.warn('Glass renderer unavailable; using accessible controls')
      return null
    })
  return pending
}

export function readAppearance(mode: string, registry: Registry | null) {
  const [profile, scheme, material] = mode.split('/')
  const styles = getComputedStyle(root)
  const read = (token: string) => styles.getPropertyValue('--lg-' + token).trim()
  return {
    api: profile === 'glass' ? registry : null,
    lightweight: profile === 'lightweight',
    dark: scheme === 'dark',
    switchColor: read('switch-bg'),
    // 设置分组已有独立细分隔，避免原件深色亮边与之叠加。
    sectionOptics: { borderAlpha: Number(read('section-rim')), outlineAlpha: 0 },
    shell: {
      tint: Number(read(material + '-tint')),
      blur: Number.parseFloat(read(material + '-blur')),
    },
    content: { tint: Number(read('clip-tint')), blur: Number.parseFloat(read('clip-blur')) },
  }
}

export const GlassContext = createContext<ReturnType<typeof readAppearance> | null>(null)
