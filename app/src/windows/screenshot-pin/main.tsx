import { createRoot } from 'react-dom/client'

import { ScreenshotPin } from '@/features/screenshot/ScreenshotPin'
import '@/styles/globals.css'
import '@/styles/screenshotPin.css'

const root = document.getElementById('root')
if (root) createRoot(root).render(<ScreenshotPin />)
