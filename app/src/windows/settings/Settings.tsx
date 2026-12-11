import {
  InformationCircleIcon,
  KeyboardIcon,
  Link01Icon,
  Shield01Icon,
  SlidersHorizontalIcon,
} from '@hugeicons/core-free-icons'
import { HugeiconsIcon, type IconSvgElement } from '@hugeicons/react'
import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'

import logoDarkUrl from '@/assets/logo-dark.svg'
import logoLightUrl from '@/assets/logo.svg'
import { Button } from '@/components/ui/button'
import { SyncSettings } from '@/features/settings/SyncSettings'
import { cn } from '@/lib/cn'
import { onSettingsChanged } from '@/lib/events'
import {
  type AppInfo_Serialize,
  type AppSettings,
  commands,
  type DensityMode,
  type StorageStatsDto,
  type ThemeMode,
} from '@/lib/ipc'
import { formatBytes, modKeyLabel } from '@/lib/time'
import { useSettingsStore } from '@/stores/settings'

type NavTab = 'general' | 'shortcuts' | 'privacy' | 'sync' | 'about'

const NAV_ITEMS: readonly { key: NavTab; icon: IconSvgElement }[] = [
  { key: 'general', icon: SlidersHorizontalIcon },
  { key: 'shortcuts', icon: KeyboardIcon },
  { key: 'privacy', icon: Shield01Icon },
  { key: 'sync', icon: Link01Icon },
  { key: 'about', icon: InformationCircleIcon },
]

const THEME_OPTIONS: readonly { value: ThemeMode; labelKey: string }[] = [
  { value: 'system', labelKey: 'settings.general.themeSystem' },
  { value: 'light', labelKey: 'settings.general.themeLight' },
  { value: 'dark', labelKey: 'settings.general.themeDark' },
]

const DENSITY_OPTIONS: readonly { value: DensityMode; labelKey: string }[] = [
  { value: 'auto', labelKey: 'settings.general.densityAuto' },
  { value: 'standard', labelKey: 'settings.general.densityStandard' },
  { value: 'compact', labelKey: 'settings.general.densityCompact' },
]

export function Settings() {
  const { t } = useTranslation()
  const settings = useSettingsStore((s) => s.settings)
  const saveSettings = useSettingsStore((s) => s.save)

  const [tab, setTab] = useState<NavTab>('general')
  const [appInfo, setAppInfo] = useState<AppInfo_Serialize | null>(null)
  const [stats, setStats] = useState<StorageStatsDto | null>(null)
  const [shortcutDraft, setShortcutDraft] = useState(settings.shortcut)
  const [maxItemsDraft, setMaxItemsDraft] = useState(String(settings.maxItems))
  const [maxAgeDraft, setMaxAgeDraft] = useState(String(settings.maxAgeDays))
  const [ignoredDraft, setIgnoredDraft] = useState(settings.ignoredApps.join('\n'))
  const [confirmClear, setConfirmClear] = useState(false)
  const [feedback, setFeedback] = useState<{ kind: 'ok' | 'err'; text: string } | null>(null)

  useEffect(() => {
    void useSettingsStore
      .getState()
      .load()
      .then(() => {
        const s = useSettingsStore.getState().settings
        setShortcutDraft(s.shortcut)
        setMaxItemsDraft(String(s.maxItems))
        setMaxAgeDraft(String(s.maxAgeDays))
        setIgnoredDraft(s.ignoredApps.join('\n'))
      })
    void commands
      .appInfo()
      .then(setAppInfo)
      .catch(() => {})
    void commands
      .storageStats()
      .then(setStats)
      .catch(() => {})

    let unlisten: (() => void) | null = null
    void onSettingsChanged((next) => {
      useSettingsStore.getState().applyExternal(next)
      setShortcutDraft(next.shortcut)
      setMaxItemsDraft(String(next.maxItems))
      setMaxAgeDraft(String(next.maxAgeDays))
      setIgnoredDraft(next.ignoredApps.join('\n'))
    }).then((fn) => {
      unlisten = fn
    })
    return () => {
      unlisten?.()
    }
  }, [])

  const applyPartial = async (patch: Partial<AppSettings>) => {
    setFeedback(null)
    try {
      await saveSettings({ ...settings, ...patch })
      setFeedback({ kind: 'ok', text: t('toast.saved') })
    } catch (err) {
      const msg =
        typeof err === 'object' &&
        err !== null &&
        'message' in err &&
        typeof err.message === 'string'
          ? err.message
          : String(err)
      setFeedback({ kind: 'err', text: msg })
    }
  }

  const handleSavePrivacy = () => {
    const maxItems = Math.max(0, Number.parseInt(maxItemsDraft, 10) || 0)
    const maxAgeDays = Math.max(0, Number.parseInt(maxAgeDraft, 10) || 0)
    const ignoredApps = ignoredDraft
      .split('\n')
      .map((s) => s.trim())
      .filter(Boolean)
    void applyPartial({ maxItems, maxAgeDays, ignoredApps })
  }

  const handleClearHistory = () => {
    if (!confirmClear) {
      setConfirmClear(true)
      return
    }
    setConfirmClear(false)
    void commands
      .clipsClearHistory(true)
      .then((count) => {
        setFeedback({ kind: 'ok', text: t('settings.privacy.clearedCount', { count }) })
        return commands.storageStats()
      })
      .then(setStats)
      .catch((err: unknown) => {
        setFeedback({ kind: 'err', text: String(err) })
      })
  }

  const mod = modKeyLabel()

  return (
    <div className="flex h-screen w-screen bg-bg-app-solid text-text-primary">
      {/* 左侧导航（200 px） */}
      <aside className="flex w-[200px] shrink-0 flex-col gap-[var(--space-1)] border-r border-border-subtle p-[var(--space-3)]">
        <div className="mb-[var(--space-3)] flex items-center gap-2 px-2 py-1">
          <img src={logoLightUrl} alt={t('app.name')} className="orava-logo-light size-6" />
          <img src={logoDarkUrl} alt={t('app.name')} className="orava-logo-dark size-6" />
          <span className="text-[length:var(--text-md)] font-semibold tracking-[-0.01em]">
            {t('settings.title')}
          </span>
        </div>

        {NAV_ITEMS.map(({ key, icon }) => {
          const active = tab === key
          return (
            <button
              key={key}
              type="button"
              onClick={() => {
                setTab(key)
                setFeedback(null)
              }}
              className={cn(
                'flex cursor-pointer items-center gap-2.5 rounded-[var(--radius-control)] px-2.5 py-2 text-left text-[length:var(--text-base)] font-medium transition-colors duration-[var(--duration-instant)]',
                active
                  ? 'bg-accent-soft text-accent'
                  : 'text-text-secondary hover:bg-surface-control hover:text-text-primary',
              )}
            >
              <HugeiconsIcon icon={icon} size={16} strokeWidth={1.9} />
              <span>{t(`settings.nav.${key}`)}</span>
            </button>
          )
        })}
      </aside>

      {/* 右侧分组卡片内容区 */}
      <main className="flex-1 overflow-y-auto p-[var(--space-6)]">
        <div className="mx-auto flex max-w-[600px] flex-col gap-[var(--space-4)]">
          <div className="flex items-center justify-between">
            <h1 className="text-[length:var(--text-lg)] leading-[var(--leading-lg)] font-semibold">
              {t(`settings.nav.${tab}`)}
            </h1>
            {feedback ? (
              <span
                className={cn(
                  'text-[length:var(--text-sm)] font-medium',
                  feedback.kind === 'ok' ? 'text-success' : 'text-danger',
                )}
              >
                {feedback.text}
              </span>
            ) : null}
          </div>

          {tab === 'general' ? (
            <div className="flex flex-col divide-y divide-border-subtle rounded-[var(--radius-card)] border border-border-subtle bg-surface-card">
              <SettingRow
                title={t('settings.general.theme')}
                desc={t('settings.general.themeDesc')}
              >
                <div className="flex items-center gap-1">
                  {THEME_OPTIONS.map((opt) => (
                    <Button
                      key={opt.value}
                      size="sm"
                      variant={settings.theme === opt.value ? 'default' : 'secondary'}
                      onClick={() => {
                        void applyPartial({ theme: opt.value })
                      }}
                    >
                      {t(opt.labelKey)}
                    </Button>
                  ))}
                </div>
              </SettingRow>

              <SettingRow
                title={t('settings.general.language')}
                desc={t('settings.general.languageDesc')}
              >
                <div className="flex items-center gap-1">
                  {[
                    { value: 'system', label: t('settings.general.langSystem') },
                    { value: 'zh-CN', label: '简体中文' },
                    { value: 'en', label: 'English' },
                  ].map((opt) => (
                    <Button
                      key={opt.value}
                      size="sm"
                      variant={settings.language === opt.value ? 'default' : 'secondary'}
                      onClick={() => {
                        void applyPartial({ language: opt.value })
                      }}
                    >
                      {opt.label}
                    </Button>
                  ))}
                </div>
              </SettingRow>

              <SettingRow
                title={t('settings.general.density')}
                desc={t('settings.general.densityDesc')}
              >
                <div className="flex items-center gap-1">
                  {DENSITY_OPTIONS.map((opt) => (
                    <Button
                      key={opt.value}
                      size="sm"
                      variant={settings.density === opt.value ? 'default' : 'secondary'}
                      onClick={() => {
                        void applyPartial({ density: opt.value })
                      }}
                    >
                      {t(opt.labelKey)}
                    </Button>
                  ))}
                </div>
              </SettingRow>
            </div>
          ) : null}

          {tab === 'shortcuts' ? (
            <div className="flex flex-col gap-[var(--space-4)]">
              <div className="rounded-[var(--radius-card)] border border-border-subtle bg-surface-card p-[var(--space-4)]">
                <div className="flex items-center justify-between gap-[var(--space-4)]">
                  <div>
                    <p className="text-[length:var(--text-md)] font-medium">
                      {t('settings.shortcuts.togglePanel')}
                    </p>
                    <p className="text-[length:var(--text-sm)] text-text-secondary">
                      {t('settings.shortcuts.togglePanelDesc')}
                    </p>
                  </div>
                  <div className="flex items-center gap-2">
                    <input
                      type="text"
                      value={shortcutDraft}
                      onChange={(e) => {
                        setShortcutDraft(e.target.value)
                      }}
                      className="h-8 w-36 rounded-[var(--radius-control)] border border-border-strong bg-surface-control px-2.5 font-mono text-[length:var(--text-sm)] text-text-primary focus:border-accent focus:outline-none"
                    />
                    <Button
                      size="sm"
                      onClick={() => {
                        void applyPartial({ shortcut: shortcutDraft.trim() })
                      }}
                    >
                      {t('settings.shortcuts.save')}
                    </Button>
                  </div>
                </div>
              </div>

              <div className="rounded-[var(--radius-card)] border border-border-subtle bg-surface-card p-[var(--space-4)]">
                <p className="mb-3 text-[length:var(--text-md)] font-medium">
                  {t('settings.shortcuts.panelKeysTitle')}
                </p>
                <div className="flex flex-col gap-2 text-[length:var(--text-sm)]">
                  {[
                    [t('settings.shortcuts.keyNavigate'), '← / → / Home / End'],
                    [t('settings.shortcuts.keyPaste'), 'Enter / Shift+Enter'],
                    [t('settings.shortcuts.keyQuick'), `${mod}1 – ${mod}9`],
                    [t('settings.shortcuts.keyCopy'), `${mod}C`],
                    [t('settings.shortcuts.keyPin'), `${mod}P`],
                    [t('settings.shortcuts.keyDelete'), `Delete / ${mod}Backspace`],
                  ].map(([label, keys]) => (
                    <div key={label} className="flex items-center justify-between">
                      <span className="text-text-secondary">{label}</span>
                      <kbd className="rounded bg-surface-control px-2 py-0.5 font-mono text-[length:var(--text-xs)] text-text-primary">
                        {keys}
                      </kbd>
                    </div>
                  ))}
                </div>
              </div>
            </div>
          ) : null}

          {tab === 'privacy' ? (
            <div className="flex flex-col gap-[var(--space-4)]">
              <div className="flex flex-col divide-y divide-border-subtle rounded-[var(--radius-card)] border border-border-subtle bg-surface-card">
                <SettingRow
                  title={t('settings.privacy.paused')}
                  desc={t('settings.privacy.pausedDesc')}
                >
                  <Button
                    size="sm"
                    variant={settings.paused ? 'default' : 'secondary'}
                    onClick={() => {
                      void applyPartial({ paused: !settings.paused })
                    }}
                  >
                    {settings.paused ? t('state.resume') : t('state.pausedBadge')}
                  </Button>
                </SettingRow>

                <SettingRow
                  title={t('settings.privacy.maxItems')}
                  desc={t('settings.privacy.maxItemsDesc')}
                >
                  <input
                    type="number"
                    min={0}
                    max={100000}
                    value={maxItemsDraft}
                    onChange={(e) => {
                      setMaxItemsDraft(e.target.value)
                    }}
                    className="h-8 w-24 rounded-[var(--radius-control)] border border-border-strong bg-surface-control px-2.5 font-mono text-[length:var(--text-sm)] text-text-primary focus:border-accent focus:outline-none"
                  />
                </SettingRow>

                <SettingRow
                  title={t('settings.privacy.maxAgeDays')}
                  desc={t('settings.privacy.maxAgeDaysDesc')}
                >
                  <input
                    type="number"
                    min={0}
                    max={3650}
                    value={maxAgeDraft}
                    onChange={(e) => {
                      setMaxAgeDraft(e.target.value)
                    }}
                    className="h-8 w-24 rounded-[var(--radius-control)] border border-border-strong bg-surface-control px-2.5 font-mono text-[length:var(--text-sm)] text-text-primary focus:border-accent focus:outline-none"
                  />
                </SettingRow>

                <div className="flex flex-col gap-2 p-[var(--space-4)]">
                  <div>
                    <p className="text-[length:var(--text-md)] font-medium">
                      {t('settings.privacy.ignoredApps')}
                    </p>
                    <p className="text-[length:var(--text-sm)] text-text-secondary">
                      {t('settings.privacy.ignoredAppsDesc')}
                    </p>
                  </div>
                  <textarea
                    rows={3}
                    value={ignoredDraft}
                    onChange={(e) => {
                      setIgnoredDraft(e.target.value)
                    }}
                    className="w-full rounded-[var(--radius-control)] border border-border-strong bg-surface-control p-2.5 font-mono text-[length:var(--text-sm)] text-text-primary focus:border-accent focus:outline-none"
                  />
                  <div className="flex justify-end">
                    <Button size="sm" onClick={handleSavePrivacy}>
                      {t('settings.privacy.save')}
                    </Button>
                  </div>
                </div>
              </div>

              <div className="flex flex-col gap-3 rounded-[var(--radius-card)] border border-border-subtle bg-surface-card p-[var(--space-4)]">
                <p className="text-[length:var(--text-md)] font-medium">
                  {t('settings.privacy.storageTitle')}
                </p>
                {stats ? (
                  <div className="flex flex-col gap-1.5 text-[length:var(--text-sm)]">
                    <div className="flex justify-between">
                      <span className="text-text-secondary">
                        {t('settings.privacy.recordCount')}
                      </span>
                      <span className="font-mono">{stats.count}</span>
                    </div>
                    <div className="flex justify-between">
                      <span className="text-text-secondary">{t('settings.privacy.diskUsage')}</span>
                      <span className="font-mono">{formatBytes(stats.totalBytes)}</span>
                    </div>
                    <div className="flex justify-between gap-4">
                      <span className="shrink-0 text-text-secondary">
                        {t('settings.privacy.dataDir')}
                      </span>
                      <span className="truncate font-mono text-[length:var(--text-xs)] text-text-tertiary">
                        {stats.dataDir}
                      </span>
                    </div>
                  </div>
                ) : null}

                <div className="flex justify-end pt-1">
                  <Button
                    size="sm"
                    variant={confirmClear ? 'destructive' : 'secondary'}
                    onClick={handleClearHistory}
                  >
                    {confirmClear
                      ? t('settings.privacy.clearConfirm')
                      : t('settings.privacy.clearHistory')}
                  </Button>
                </div>
              </div>
            </div>
          ) : null}

          {tab === 'sync' ? (
            <SyncSettings onApplySettings={applyPartial} onFeedback={setFeedback} />
          ) : null}

          {tab === 'about' ? (
            <div className="flex flex-col items-center gap-[var(--space-3)] rounded-[var(--radius-card)] border border-border-subtle bg-surface-card p-[var(--space-6)] text-center">
              <img src={logoLightUrl} alt={t('app.name')} className="orava-logo-light size-16" />
              <img src={logoDarkUrl} alt={t('app.name')} className="orava-logo-dark size-16" />
              <div className="flex items-center gap-2">
                <h2 className="text-[length:var(--text-lg)] font-semibold">
                  {appInfo?.name ?? t('app.name')}
                </h2>
                {appInfo?.isDev ? (
                  <span className="rounded-[var(--radius-pill)] bg-accent-soft px-2 py-0.5 text-[length:var(--text-xs)] font-medium text-accent">
                    {t('app.devBadge')}
                  </span>
                ) : null}
              </div>
              <p className="font-mono text-[length:var(--text-sm)] text-text-secondary">
                {t('app.versionLabel', { version: appInfo?.version ?? '0.0.0' })}
              </p>
              <p className="max-w-sm text-[length:var(--text-base)] text-text-secondary">
                {t('settings.about.tagline')}
              </p>
              <div className="mt-2 flex w-full flex-col gap-1.5 border-t border-border-subtle pt-3 text-[length:var(--text-sm)]">
                <div className="flex justify-between">
                  <span className="text-text-secondary">{t('settings.about.license')}</span>
                  <span className="font-mono">{t('settings.about.licenseValue')}</span>
                </div>
                <div className="flex justify-between">
                  <span className="text-text-secondary">{t('settings.about.repository')}</span>
                  <span className="font-mono text-text-tertiary">github.com/xinqisong/orava</span>
                </div>
              </div>
            </div>
          ) : null}
        </div>
      </main>
    </div>
  )
}

function SettingRow({
  title,
  desc,
  children,
}: {
  title: string
  desc: string
  children: React.ReactNode
}) {
  return (
    <div className="flex items-center justify-between gap-[var(--space-4)] p-[var(--space-4)]">
      <div className="min-w-0">
        <p className="text-[length:var(--text-md)] font-medium text-text-primary">{title}</p>
        <p className="text-[length:var(--text-sm)] text-text-secondary">{desc}</p>
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  )
}
