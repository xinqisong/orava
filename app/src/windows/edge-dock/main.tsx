import { createRoot } from 'react-dom/client'
import '@/i18n'
import '@/styles/globals.css'
import { Dock } from './Dock'
const root = document.getElementById('root')
if (root) createRoot(root).render(<Dock />)
