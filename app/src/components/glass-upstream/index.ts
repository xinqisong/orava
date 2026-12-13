// Source: https://github.com/bilalgursen/liquid-glass (MIT, see app/vendor/orava-glass/LICENSE).
import type { ReactNode } from 'react'

export { getGlassEngine } from '#orava-glass/engine.ts'
export { GlassButton } from '#orava-glass/glass-button.tsx'
export { GlassCard } from '#orava-glass/glass-card.tsx'
export { GlassSearch } from '#orava-glass/glass-search.tsx'
export { GlassSelect } from '#orava-glass/glass-select.tsx'
export { GlassTabs } from '#orava-glass/glass-tabs.tsx'
export { Switch as GlassSwitch } from '#orava-glass/controls/Switch.tsx'

// Both renderers own module-level singletons; mounting another provider would duplicate work.
export function UpstreamRoot({ children }: { children: ReactNode }) {
  return children
}
