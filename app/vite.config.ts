import path from 'node:path'

import tailwindcss from '@tailwindcss/vite'
import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

const rootDir = path.resolve(import.meta.dirname, 'src')

export default defineConfig({
  root: rootDir,
  envDir: import.meta.dirname,
  plugins: [react(), tailwindcss()],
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
        edgeDock: path.resolve(rootDir, 'windows/edge-dock/index.html'),
        panel: path.resolve(rootDir, 'windows/panel/index.html'),
        settings: path.resolve(rootDir, 'windows/settings/index.html'),
        screenshot: path.resolve(rootDir, 'windows/screenshot/index.html'),
        screenshotPin: path.resolve(rootDir, 'windows/screenshot-pin/index.html'),
      },
    },
  },
})
