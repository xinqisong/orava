import { create } from 'zustand'

import { type AppSettings, commands } from '@/lib/ipc'
import { applyAppearance } from '@/lib/theme'

const DEFAULT_SETTINGS: AppSettings = {
  theme: 'system',
  glassMaterial: 'frosted',
  language: 'system',
  density: 'auto',
  panelLayout: 'bottom_cards',
  shortcut: 'Alt+V',
  paused: false,
  maxItems: 1_000,
  maxAgeDays: 30,
  ignoredApps: [],
  syncEnabled: true,
  allowRelay: true,
  universalClipboard: false,
  manualSensitiveEnabled: false,
}

interface SettingsState {
  settings: AppSettings
  loaded: boolean
  load: () => Promise<void>
  save: (next: AppSettings) => Promise<AppSettings>
  applyExternal: (next: AppSettings) => void
}

export const useSettingsStore = create<SettingsState>((set) => ({
  settings: DEFAULT_SETTINGS,
  loaded: false,

  load: async () => {
    try {
      const loaded = await commands.settingsGet()
      applyAppearance(loaded)
      set({ settings: loaded, loaded: true })
    } catch {
      applyAppearance(DEFAULT_SETTINGS)
      set({ loaded: true })
    }
  },

  save: async (next) => {
    const saved = await commands.settingsSet(next)
    applyAppearance(saved)
    set({ settings: saved, loaded: true })
    return saved
  },

  applyExternal: (next) => {
    applyAppearance(next)
    set({ settings: next, loaded: true })
  },
}))
