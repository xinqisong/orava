import { create } from 'zustand'

import { type AppSettings, type SettingsPatch_Deserialize, commands } from '@/lib/ipc'
import { DOCK_SIZE_DEFAULT } from '@/lib/edgeDock'
import { applyAppearance } from '@/lib/theme'

const DEFAULT_SETTINGS: AppSettings = {
  autoCheckUpdates: false,
  edgeDockEnabled: true,
  edgeDockEdge: 'right',
  edgeDockStyle: 'squirrel',
  edgeDockSize: DOCK_SIZE_DEFAULT,
  edgeDockHoverDelayMs: 250,
  edgeDockVerticalPct: 50,
  edgeDockHideFullscreen: true,
  edgeDockFloatX: null,
  edgeDockFloatY: null,
  theme: 'system',
  glassMaterial: 'frosted',
  liquidGlassEffect: false,
  language: 'system',
  density: 'auto',
  panelLayout: 'bottom_cards',
  shortcut: 'Alt+V',
  paused: false,
  showSensitivePreviews: false,
  maxItems: 1_000,
  maxAgeDays: 30,
  ignoredApps: [],
  syncEnabled: true,
  allowRelay: true,
  relayMode: 'default',
  customRelayUrl: null,
  lanDiscovery: true,
  syncPort: 41842,
  universalClipboard: false,
  universalClipboardWindowSecs: 30,
  autoFetchImageMaxMb: 16,
  mailboxEnabled: false,
  mailboxProvider: 'r2',
  mailboxAccountId: null,
  mailboxEndpoint: null,
  mailboxRegion: 'auto',
  mailboxBucket: null,
  mailboxPrefix: 'orava/',
  mailboxPathStyle: true,
  mailboxRetentionDays: 30,
  mailboxPollIntervalSecs: 60,
  mailboxSyncConfig: true,
  mailboxConfigHlc: null,
  mailboxEverSyncedConfig: false,
}

interface SettingsState {
  settings: AppSettings
  loaded: boolean
  load: () => Promise<void>
  save: (patch: SettingsPatch_Deserialize) => Promise<AppSettings>
  applyExternal: (next: AppSettings) => void
}

let revision = 0

export const useSettingsStore = create<SettingsState>((set, get) => ({
  settings: DEFAULT_SETTINGS,
  loaded: false,

  load: async () => {
    const request = ++revision
    try {
      const loaded = await commands.settingsGet()
      if (request !== revision) return
      applyAppearance(loaded)
      set({ settings: loaded, loaded: true })
    } catch {
      if (request !== revision || get().loaded) return
      applyAppearance(DEFAULT_SETTINGS)
      set({ loaded: true })
    }
  },

  save: async (patch) => {
    const before = revision
    const saved = await commands.settingsPatch(patch)
    if (before === revision) {
      revision += 1
      applyAppearance(saved)
      set({ settings: saved, loaded: true })
    } else if (JSON.stringify(saved) !== JSON.stringify(get().settings)) {
      // settings_changed 可能来自先提交的信箱配置，也可能晚于本次写入。
      // 回读宿主已合并的快照，避免展示过期回执。
      await get().load()
    }
    return saved
  },

  applyExternal: (next) => {
    revision += 1
    applyAppearance(next)
    set({ settings: next, loaded: true })
  },
}))
