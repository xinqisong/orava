import { createRoot } from 'react-dom/client'

import { Screenshot } from '@/features/screenshot/Screenshot'
import '@/styles/globals.css'
import '@/styles/screenshot.css'

const root = document.getElementById('root')
if (root) createRoot(root).render(<Screenshot />)
