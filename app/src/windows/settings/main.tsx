import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'

import { GlassRoot } from '@/components/glass'
import '@/i18n'
import '@/styles/globals.css'
import { Settings } from '@/windows/settings/Settings'

const rootEl = document.getElementById('root')
if (rootEl) {
  createRoot(rootEl).render(
    <StrictMode>
      <GlassRoot>
        <Settings />
      </GlassRoot>
    </StrictMode>,
  )
}
