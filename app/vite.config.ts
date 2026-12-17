import { readFile } from 'node:fs/promises'
import path from 'node:path'

import tailwindcss from '@tailwindcss/vite'
import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

const rootDir = path.resolve(import.meta.dirname, 'src')

export default defineConfig({
  root: rootDir,
  envDir: import.meta.dirname,
  plugins: [
    react(),
    tailwindcss(),
    {
      name: 'edge-dock-entry',
      resolveId(id) {
        if (id === path.resolve(rootDir, 'edge-dock.html').replaceAll('\\', '/')) return id
      },
      load(id) {
        if (id.endsWith('/edge-dock.html'))
          return readFile(path.resolve(rootDir, '../edge-dock.html'), 'utf8')
      },
      configureServer(server) {
        server.middlewares.use((req, res, next) => {
          if (req.url?.split('?')[0] !== '/edge-dock.html') {
            next()
            return
          }
          void readFile(path.resolve(rootDir, '../edge-dock.html'), 'utf8')
            .then((html) => server.transformIndexHtml('/edge-dock.html', html))
            .then((html) => {
              res.setHeader('Content-Type', 'text/html; charset=utf-8')
              res.end(html)
            })
            .catch(next)
        })
      },
    },
  ],
  resolve: {
    alias: {
      '@': rootDir,
    },
  },
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    watch: {
      ignored: ['**/src-tauri/**'],
    },
  },
  build: {
    outDir: path.resolve(import.meta.dirname, 'dist'),
    emptyOutDir: true,
    target: ['es2022', 'chrome105', 'safari15'],
    rolldownOptions: {
      input: {
        edgeDock: path.resolve(rootDir, 'edge-dock.html').replaceAll('\\', '/'),
        panel: path.resolve(rootDir, 'windows/panel/index.html'),
        settings: path.resolve(rootDir, 'windows/settings/index.html'),
        screenshot: path.resolve(rootDir, 'windows/screenshot/index.html'),
        screenshotPin: path.resolve(rootDir, 'windows/screenshot-pin/index.html'),
      },
    },
  },
})
