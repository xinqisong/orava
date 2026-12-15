import {
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type ReactNode,
} from 'react'

import { flushSync } from 'react-dom'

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

  useEffect(() => {
    if (!settingsReady || !waitForSettings || settled) return
    let finished = false
    const complete = (next: Registry) => {
      if (finished) return
      finished = true
      setRegistry(next)
      setSettled(true)
    }
    if (!canRender) {
      complete(null)
      return
    }
    // 如果 GPU 启动慢，永久用本窗的可用样式，不在显示后换皮肤。
    const timeout = window.setTimeout(() => {
      complete(null)
    }, SETTINGS_GLASS_BUDGET_MS)
    void loadRegistry().then(complete)
    return () => {
      finished = true
      window.clearTimeout(timeout)
    }
  }, [canRender, settingsReady, settled, waitForSettings])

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

  useEffect(() => {
    if (!settingsReady || !canRender || registry || waitForSettings) return
    let stopped = false
    let pending: Registry = null
    let frame = 0
    let observer: PerformanceObserver | undefined
    // 呼出优先。采用增强控件会重挂子树，只有窗口隐藏时才允许提交。
    const applyWhileHidden = () => {
      if (stopped || !pending || !document.hidden) return
      const next = pending
      pending = null
      flushSync(() => {
        setRegistry(next)
      })
    }
    document.addEventListener('visibilitychange', applyWhileHidden)
    const enhance = () => {
      observer?.disconnect()
      void loadRegistry().then((next) => {
        pending = next
        applyWhileHidden()
      })
    }
    if (
      typeof PerformanceObserver !== 'undefined' &&
      Array.isArray(PerformanceObserver.supportedEntryTypes) &&
      PerformanceObserver.supportedEntryTypes.includes('paint')
    ) {
      observer = new PerformanceObserver((entries) => {
        if (entries.getEntriesByName('first-contentful-paint').length) enhance()
      })
      observer.observe({ type: 'paint', buffered: true })
    } else {
      frame = requestAnimationFrame(() => {
        frame = requestAnimationFrame(enhance)
      })
    }
    return () => {
      stopped = true
      document.removeEventListener('visibilitychange', applyWhileHidden)
      observer?.disconnect()
      cancelAnimationFrame(frame)
    }
  }, [canRender, registry, settingsReady, waitForSettings])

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
