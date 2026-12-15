import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { useTranslation } from 'react-i18next'

import { GlassRoot } from '@/components/glass'
import { Skeleton } from '@/components/ui/Skeleton'
import '@/i18n'
import '@/styles/globals.css'
import { Settings } from '@/windows/settings/Settings'

export function SettingsLoading() {
  const { t } = useTranslation()
  return (
    <div className="settings-loading" role="status">
      <span className="sr-only">{t('app.loading')}</span>
      <div aria-hidden="true" className="settings-loading-layout motion-safe:animate-pulse">
        <div className="settings-loading-title">
          <Skeleton pulse={false} className="size-[var(--space-5)] rounded-full" />
          <Skeleton pulse={false} className="h-3.5 w-24" />
        </div>
        <div className="settings-loading-sidebar">
          {Array.from({ length: 5 }, (_, index) => (
            <Skeleton key={index} pulse={false} className="h-8 w-full rounded-full" />
          ))}
        </div>
        <div className="settings-loading-main">
          <Skeleton pulse={false} className="h-4 w-28" />
          <div className="settings-loading-section">
            {Array.from({ length: 4 }, (_, index) => (
              <div key={index} className="settings-loading-row">
                <div className="flex min-w-0 flex-1 flex-col gap-[var(--space-2)]">
                  <Skeleton pulse={false} className="h-3.5 w-24" />
                  <Skeleton pulse={false} className="h-3 w-4/5 max-w-xs" />
                </div>
                <Skeleton pulse={false} className="h-8 w-20 shrink-0 rounded-full" />
              </div>
            ))}
          </div>
        </div>
      </div>
    </div>
  )
}

const rootEl = document.getElementById('root')
if (rootEl) {
  createRoot(rootEl).render(
    <StrictMode>
      <GlassRoot loading={<SettingsLoading />}>
        <Settings />
      </GlassRoot>
    </StrictMode>,
  )
}
