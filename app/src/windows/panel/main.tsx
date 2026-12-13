import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'

import '@/i18n'
import '@/styles/globals.css'
import { GlassRoot } from '@/components/glass'
import { Panel } from '@/windows/panel/Panel'

const rootEl = document.getElementById('root')
if (rootEl) {
  createRoot(rootEl).render(
    <StrictMode>
      <GlassRoot>
        <Panel />
      </GlassRoot>
    </StrictMode>,
  )
}
