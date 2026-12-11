import { useCallback, useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'

import logoDarkUrl from '@/assets/logo-dark.svg'
import logoLightUrl from '@/assets/logo.svg'
import { Button } from '@/components/ui/button'
import { type AppInfo, commands, type IpcError } from '@/lib/ipc'

type ThemePreference = 'system' | 'light' | 'dark'

type LoadState =
  { status: 'loading' } | { status: 'ready'; info: AppInfo } | { status: 'error'; message: string }

const THEME_CYCLE: readonly ThemePreference[] = ['system', 'light', 'dark']

function isIpcError(err: unknown): err is IpcError {
  return (
    typeof err === 'object' &&
    err !== null &&
    'kind' in err &&
    'message' in err &&
    typeof err.message === 'string'
  )
}

function formatError(err: unknown): string {
  if (isIpcError(err)) {
    return err.message
  }
  return err instanceof Error ? err.message : String(err)
}

export function Panel() {
  const { t } = useTranslation()
  const [state, setState] = useState<LoadState>({ status: 'loading' })
  const [theme, setTheme] = useState<ThemePreference>('system')

  const refreshAppInfo = useCallback(async () => {
    setState({ status: 'loading' })
    try {
      const info = await commands.appInfo()
      setState({ status: 'ready', info })
    } catch (err) {
      setState({ status: 'error', message: formatError(err) })
    }
  }, [])

  useEffect(() => {
    let active = true
    void commands
      .appInfo()
      .then((info) => {
        if (active) {
          setState({ status: 'ready', info })
        }
      })
      .catch((err: unknown) => {
        if (active) {
          setState({ status: 'error', message: formatError(err) })
        }
      })
    return () => {
      active = false
    }
  }, [])

  useEffect(() => {
    const root = document.documentElement
    if (theme === 'system') {
      root.removeAttribute('data-theme')
    } else {
      root.setAttribute('data-theme', theme)
    }
  }, [theme])

  const handleCycleTheme = () => {
    setTheme((prev) => {
      const idx = THEME_CYCLE.indexOf(prev)
      return THEME_CYCLE[(idx + 1) % THEME_CYCLE.length] ?? 'system'
    })
  }

  return (
    <div className="flex h-screen w-screen items-center justify-center p-[var(--space-6)]">
      <main className="flex h-full w-full flex-col justify-between rounded-[var(--radius-panel)] border border-border-subtle bg-bg-app-solid p-[var(--panel-pad)] shadow-elevation-panel">
        <header
          data-tauri-drag-region
          className="flex items-center justify-between gap-[var(--space-4)] border-b border-border-subtle pb-[var(--space-3)]"
        >
          <div data-tauri-drag-region className="flex items-center gap-[var(--space-3)]">
            <img
              src={logoLightUrl}
              alt={t('app.name')}
              className="orava-logo-light size-9 shrink-0"
              draggable={false}
            />
            <img
              src={logoDarkUrl}
              alt={t('app.name')}
              className="orava-logo-dark size-9 shrink-0"
              draggable={false}
            />
            <div data-tauri-drag-region className="flex flex-col">
              <div className="flex items-center gap-[var(--space-2)]">
                <h1 className="text-[length:var(--text-lg)] leading-[var(--leading-lg)] font-semibold tracking-[-0.01em] text-text-primary">
                  {state.status === 'ready' ? state.info.name : t('app.name')}
                </h1>
                {state.status === 'ready' && state.info.isDev ? (
                  <span className="rounded-[var(--radius-pill)] bg-accent-soft px-[var(--space-2)] py-[2px] text-[length:var(--text-xs)] leading-[var(--leading-xs)] font-medium text-accent">
                    {t('app.devBadge')}
                  </span>
                ) : null}
              </div>
              <p className="text-[length:var(--text-sm)] leading-[var(--leading-sm)] text-text-secondary">
                {t('app.tagline')}
              </p>
            </div>
          </div>

          <div className="flex items-center gap-[var(--space-2)]">
            <Button variant="secondary" size="sm" onClick={handleCycleTheme}>
              {t(`theme.${theme}`)}
            </Button>
            <Button
              variant="default"
              size="sm"
              disabled={state.status === 'loading'}
              onClick={() => {
                void refreshAppInfo()
              }}
            >
              {t('app.refresh')}
            </Button>
          </div>
        </header>

        <section className="flex flex-1 items-center justify-between gap-[var(--space-4)] py-[var(--space-4)]">
          <div className="flex flex-col gap-[var(--space-1)]">
            <p className="text-[length:var(--text-md)] leading-[var(--leading-md)] font-medium text-text-primary">
              {t('panel.placeholderTitle')}
            </p>
            <p className="text-[length:var(--text-base)] leading-[var(--leading-base)] text-text-secondary">
              {t('panel.placeholderHint')}
            </p>
          </div>

          <div className="rounded-[var(--radius-card)] border border-border-subtle bg-surface-card px-[var(--space-4)] py-[var(--space-3)] shadow-elevation-card">
            {state.status === 'loading' ? (
              <div aria-busy="true" className="flex flex-col gap-[var(--space-2)]">
                <div className="h-4 w-28 animate-pulse rounded-[var(--radius-control)] bg-surface-control" />
                <span className="text-[length:var(--text-xs)] text-text-tertiary">
                  {t('app.loading')}
                </span>
              </div>
            ) : state.status === 'error' ? (
              <div className="flex items-center gap-[var(--space-3)]">
                <span className="text-[length:var(--text-sm)] font-medium text-danger">
                  {t('app.errorPrefix')}: {state.message}
                </span>
                <Button
                  variant="secondary"
                  size="sm"
                  onClick={() => {
                    void refreshAppInfo()
                  }}
                >
                  {t('app.retry')}
                </Button>
              </div>
            ) : (
              <div className="flex flex-col items-end gap-[var(--space-1)]">
                <span className="font-mono text-[length:var(--text-md)] leading-[var(--leading-md)] font-medium text-text-primary">
                  {t('app.versionLabel', { version: state.info.version })}
                </span>
                <span className="text-[length:var(--text-xs)] leading-[var(--leading-xs)] text-text-tertiary">
                  {state.info.name}
                </span>
              </div>
            )}
          </div>
        </section>
      </main>
    </div>
  )
}
