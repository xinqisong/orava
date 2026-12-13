import { useEffect, useMemo, useState, useSyncExternalStore, type ReactNode } from 'react'

import { GlassContext, loadRegistry, readAppearance, snapshot, subscribe } from './runtime'

export function GlassRoot({ children }: { children: ReactNode }) {
  const mode = useSyncExternalStore(subscribe, snapshot)
  const [registry, setRegistry] = useState<Awaited<ReturnType<typeof loadRegistry>>>(null)
  const canRender = mode.startsWith('glass/')
  useEffect(() => {
    if (!canRender) return
    let stopped = false
    void loadRegistry().then((next) => {
      if (!stopped) setRegistry(next)
    })
    return () => {
      stopped = true
    }
  }, [canRender])
  const appearance = useMemo(() => readAppearance(mode, registry), [mode, registry])
  return <GlassContext.Provider value={appearance}>{children}</GlassContext.Provider>
}
