import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'

import '@/i18n'
import '@/styles/globals.css'
import { GlassRoot } from '@/components/glass'
import { Dock } from './Dock'

const root = document.getElementById('root')
if (root) {
  createRoot(root).render(
    <StrictMode>
      <GlassRoot>
        <Dock />
      </GlassRoot>
    </StrictMode>,
  )
}
