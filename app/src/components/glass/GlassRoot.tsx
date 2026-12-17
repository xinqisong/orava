import {
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type ReactNode,
} from 'react'

import { useSettingsStore } from '@/stores/settings'

import { GlassContext, loadRegistry, readAppearance, snapshot, subscribe } from './runtime'

type Registry = Awaited<ReturnType<typeof loadRegistry>>
const SETTINGS_GLASS_BUDGET_MS = 500

export function GlassRoot({ children, loading }: { children: ReactNode; loading?: ReactNode }) {
  const mode = useSyncExternalStore(subscribe, snapshot)
  const [registry, setRegistry] = useState<Registry>(null)
  const settingsReady = useSettingsStore((s) => s.loaded)
  const canRender = mode.startsWith('glass/')
  const waitForSettings = loading !== undefined
  const settingsContent = useRef<HTMLDivElement>(null)
  const [settled, setSettled] = useState(false)
  const [revealed, setRevealed] = useState(false)

  // 启动画面只等一次。之后每次切换都重新选择渲染器，包括可见的主面板。
  useEffect(() => {
    if (!settingsReady) return
    let cancelled = false
    const timeout =
      waitForSettings && canRender
        ? window.setTimeout(() => {
            setSettled(true)
          }, SETTINGS_GLASS_BUDGET_MS)
        : undefined
    const next = canRender ? loadRegistry() : Promise.resolve(null)
    void next.then((api) => {
      if (cancelled) return
      window.clearTimeout(timeout)
      setRegistry(api)
      if (waitForSettings) setSettled(true)
    })
    return () => {
      cancelled = true
      window.clearTimeout(timeout)
    }
  }, [canRender, settingsReady, waitForSettings])

  useLayoutEffect(() => {
    if (!settled || revealed) return
    const content = settingsContent.current
    let first = 0
    let second = 0
    let timer: number | undefined
    let observer: MutationObserver | undefined
    const showAfterPaint = () => {
      observer?.disconnect()
      window.clearTimeout(timer)
      first = requestAnimationFrame(() => {
        second = requestAnimationFrame(() => {
          setRevealed(true)
        })
      })
    }
    if (!registry || !content) {
      showAfterPaint()
    } else {
      // 模块加载结束不等于 GPU 已经画出首帧，等待设置外壳与侧栏。
      const showWhenDrawn = () => {
        const surfaces = content.querySelectorAll(
          '.settings-window[data-glass-host], .settings-sidebar[data-glass-host]',
        )
        if ([...surfaces].every((surface) => surface.hasAttribute('data-glass-ready')))
          showAfterPaint()
      }
      observer = new MutationObserver(showWhenDrawn)
      observer.observe(content, {
        subtree: true,
        attributes: true,
        attributeFilter: ['data-glass-ready'],
      })
      timer = window.setTimeout(() => {
        // 不在可见状态重挂组件。GPU 没画完时，先切回稳定样式再揭开 loading。
        setRegistry(null)
      }, SETTINGS_GLASS_BUDGET_MS)
      showWhenDrawn()
    }
    return () => {
      observer?.disconnect()
      window.clearTimeout(timer)
      cancelAnimationFrame(first)
      cancelAnimationFrame(second)
    }
  }, [registry, revealed, settled])

  const appearance = useMemo(() => readAppearance(mode, registry), [mode, registry])
  return (
    <GlassContext.Provider value={appearance}>
      {waitForSettings ? (
        <>
          <div ref={settingsContent} className="settings-boot-content" inert={!revealed}>
            {children}
          </div>
          {revealed ? null : loading}
        </>
      ) : (
        children
      )}
    </GlassContext.Provider>
  )
}
