import {
  Delete02Icon,
  InformationCircleIcon,
  KeyboardIcon,
  Link01Icon,
  Shield01Icon,
  SlidersHorizontalIcon,
} from '@hugeicons/core-free-icons'
import { listen } from '@tauri-apps/api/event'
import { GeneralSettings } from '@/features/settings/GeneralSettings'
import { HugeiconsIcon, type IconSvgElement } from '@hugeicons/react'
import { useEffect, useLayoutEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import logoDarkUrl from '@/assets/logo-dark.svg'
import logoLightUrl from '@/assets/logo.svg'
import { GlassButton, GlassCard, GlassSwitch, GlassTabs } from '@/components/glass'
import { authorizeGlassTuning, glassTuningAvailable } from '@/components/glass/tuning'
import { GlassLabSettings } from '@/features/settings/GlassLabSettings'
import { AboutSupport } from '@/features/settings/AboutSupport'
import { BackupSettings } from '@/features/settings/BackupSettings'
import { GlassMaterialPicker } from '@/features/settings/GlassMaterialPicker'
import { ScreenshotSettings } from '@/features/settings/ScreenshotSettings'
import { PanelLayoutPicker } from '@/features/settings/PanelLayoutPicker'
import { saveShortcutError, screenshotShortcutError } from '@/features/settings/shortcut'
import { ShortcutRecorder } from '@/features/settings/ShortcutRecorder'
import { SyncSettings } from '@/features/settings/SyncSettings'
import { TrayColorPicker } from '@/features/settings/TrayColorPicker'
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

import { SettingsTitleBar } from './SettingsTitleBar'

import '@/styles/settings.css'

type NavTab = 'general' | 'shortcuts' | 'privacy' | 'sync' | 'about' | 'glassLab'

const NAV_ITEMS: readonly { key: NavTab; icon: IconSvgElement }[] = [
  { key: 'general', icon: SlidersHorizontalIcon },
  { key: 'glassLab', icon: SlidersHorizontalIcon },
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
  const loaded = useSettingsStore((s) => s.loaded)

  const [tab, setTab] = useState<NavTab>('general')
  const [appInfo, setAppInfo] = useState<AppInfo_Serialize | null>(null)
  const [jump, setJump] = useState(location.hash === '#edge-dock')
  useEffect(() => {
    if (!('__TAURI_INTERNALS__' in window)) return
    const off = listen('dock_settings', () => {
      setTab('general')
      setJump(true)
    })
    return () => {
      void off.then((fn) => {
        fn()
      })
    }
  }, [])
  useEffect(() => {
    if (jump && appInfo?.edgeDockSupported && tab === 'general') {
      const frame = requestAnimationFrame(() => {
        document.getElementById('edge-dock')?.scrollIntoView({ block: 'center' })
        setJump(false)
      })
      return () => {
        cancelAnimationFrame(frame)
      }
    }
  }, [jump, appInfo, tab])
  const [stats, setStats] = useState<StorageStatsDto | null>(null)
  const [maxItemsDraft, setMaxItemsDraft] = useState(String(settings.maxItems))
  const [maxAgeDraft, setMaxAgeDraft] = useState(String(settings.maxAgeDays))
  const [ignoredDraft, setIgnoredDraft] = useState(settings.ignoredApps.join('\n'))
  const saves = useRef(Promise.resolve(true))
  const [pendingSaves, setPendingSaves] = useState(0)
  const [savingSensitivePreview, setSavingSensitivePreview] = useState(false)
  const previewControl = useRef<HTMLDivElement>(null)
  const refocusPreview = useRef(false)
  const previewSave = useRef(false)
  useLayoutEffect(() => {
    if (savingSensitivePreview || !refocusPreview.current) return
    refocusPreview.current = false
    if (document.activeElement === document.body) {
      previewControl.current
        ?.querySelector<HTMLElement>('[role="switch"]')
        ?.focus({ preventScroll: true })
    }
  }, [savingSensitivePreview])
  const [appInfoFailed, setAppInfoFailed] = useState(false)
  const [statsFailed, setStatsFailed] = useState(false)
  const [clearing, setClearing] = useState(false)
  const [confirmClear, setConfirmClear] = useState(false)
  const [feedback, setFeedback] = useState<{ kind: 'ok' | 'err'; text: string } | null>(null)

  useEffect(() => {
    void useSettingsStore
      .getState()
      .load()
      .then(() => {
        const s = useSettingsStore.getState().settings
        setMaxItemsDraft(String(s.maxItems))
        setMaxAgeDraft(String(s.maxAgeDays))
        setIgnoredDraft(s.ignoredApps.join('\n'))
      })
    void commands
      .appInfo()
      .then((info) => {
        authorizeGlassTuning(info.isDev)
        setAppInfo(info)
      })
      .catch(() => {
        setAppInfoFailed(true)
      })
    void commands
      .storageStats()
      .then(setStats)
      .catch(() => {
        setStatsFailed(true)
      })

    let disposed = false
    let unlisten: (() => void) | null = null
    void onSettingsChanged((next) => {
      if (disposed) return
      const previous = useSettingsStore.getState().settings
      useSettingsStore.getState().applyExternal(next)
      // 改动外观、暂停记录等无关设置时，不覆盖仍在输入中的策略草稿。
      if (previous.maxItems !== next.maxItems) setMaxItemsDraft(String(next.maxItems))
      if (previous.maxAgeDays !== next.maxAgeDays) setMaxAgeDraft(String(next.maxAgeDays))
      if (previous.ignoredApps.join('\n') !== next.ignoredApps.join('\n')) {
        setIgnoredDraft(next.ignoredApps.join('\n'))
      }
    }).then((fn) => {
      if (disposed) fn()
      else unlisten = fn
    })
    return () => {
      disposed = true
      unlisten?.()
    }
  }, [])

  const applyPartial = (patch: Partial<AppSettings>) => {
    setFeedback(null)
    setPendingSaves((n) => n + 1)
    // 实际写入时取最新设置，连续切换不同控件不能串回旧值。
    saves.current = saves.current.then(async () => {
      try {
        await saveSettings({ ...useSettingsStore.getState().settings, ...patch })
        if (patch.shortcut) setAppInfo((info) => info && { ...info, shortcutError: null })
        if (patch.screenshotShortcut !== undefined) {
          setAppInfo((info) => info && { ...info, screenshotShortcutError: null })
        }
        setFeedback({ kind: 'ok', text: t('toast.saved') })
        return true
      } catch (err) {
        const msg =
          typeof err === 'object' &&
          err !== null &&
          'message' in err &&
          typeof err.message === 'string'
            ? err.message
            : String(err)
        const syncSetting =
          patch.syncPort !== undefined ||
          patch.lanDiscovery !== undefined ||
          patch.syncEnabled !== undefined ||
          patch.universalClipboard !== undefined ||
          patch.universalClipboardWindowSecs !== undefined ||
          patch.autoFetchImageMaxMb !== undefined
        setFeedback({
          kind: 'err',
          text: patch.shortcut
            ? t(saveShortcutError(err))
            : patch.screenshotShortcut !== undefined
              ? t(screenshotShortcutError(err))
              : patch.allowRelay !== undefined
                ? t('settings.sync.relaySaveError')
                : patch.showSensitivePreviews !== undefined
                  ? t('settings.privacy.sensitivePreviewSaveError')
                  : patch.trayColor !== undefined
                    ? t('settings.general.tray.error')
                    : syncSetting
                      ? t('settings.sync.saveError')
                      : msg,
        })
        return false
      } finally {
        setPendingSaves((n) => n - 1)
      }
    })
    return saves.current
  }

  const handleSensitivePreviews = (showSensitivePreviews: boolean) => {
    if (previewSave.current) return
    previewSave.current = true
    refocusPreview.current = previewControl.current?.contains(document.activeElement) ?? false
    setSavingSensitivePreview(true)
    void applyPartial({ showSensitivePreviews }).finally(() => {
      previewSave.current = false
      setSavingSensitivePreview(false)
    })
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
    setClearing(true)
    void commands
      .clipsClearHistory(true)
      .then((count) => {
        setFeedback({ kind: 'ok', text: t('settings.privacy.clearedCount', { count }) })
        return commands.storageStats()
      })
      .then((value) => {
        setStats(value)
        setStatsFailed(false)
      })
      .catch((err: unknown) => {
        setFeedback({ kind: 'err', text: String(err) })
      })
      .finally(() => {
        setClearing(false)
      })
  }

  const mod = modKeyLabel()

  const saving = pendingSaves > 0
  const canTuneGlass = glassTuningAvailable && appInfo?.isDev === true
  const integrated = '__ORAVA_SETTINGS_FRAME__' in window
  return (
    <GlassCard
      className={cn('settings-window', integrated && 'settings-integrated')}
      surface="shell"
    >
      {integrated ? <SettingsTitleBar /> : null}
      <GlassCard className="settings-sidebar" surface="sidebar">
        <div className="settings-sidebar-body">
          {!integrated ? (
            <div className="settings-brand">
              <img src={logoLightUrl} alt="" className="orava-logo-light" />
              <img src={logoDarkUrl} alt="" className="orava-logo-dark" />
              <span>{t('settings.title')}</span>
            </div>
          ) : null}
          <nav aria-label={t('settings.title')}>
            <GlassTabs
              className="settings-nav"
              orientation="vertical"
              label={t('settings.title')}
              items={NAV_ITEMS.map(({ key, icon }) => ({
                value: key,
                label: t(`settings.nav.${key}`),
                icon: <HugeiconsIcon icon={icon} strokeWidth={1.9} aria-hidden="true" />,
              }))}
              value={tab}
              onChange={(next) => {
                const item = NAV_ITEMS.find(({ key }) => key === next)
                if (!item) return
                setTab(item.key)
                setConfirmClear(false)
                setFeedback(null)
              }}
            />
          </nav>
          {appInfo?.version ? (
            <div className="settings-version">
              {t('app.versionLabel', { version: appInfo.version })}
            </div>
          ) : null}
        </div>
      </GlassCard>
      <main className="settings-main" key={tab}>
        <div className="settings-content">
          {tab !== 'sync' ? (
            <div className="settings-heading">
              <h1>{t(`settings.nav.${tab}`)}</h1>
              <span
                data-glass-skip=""
                role="status"
                className={cn('settings-feedback', feedback?.kind === 'err' && 'settings-error')}
              >
                {!loaded ? t('app.loading') : saving ? t('settings.saving') : feedback?.text}
              </span>
            </div>
          ) : null}
          {tab === 'general' ? (
            <>
              <GlassCard surface="group" className="settings-surface">
                <SettingRow
                  title={t('settings.general.theme')}
                  desc={t('settings.general.themeDesc')}
                >
                  <GlassTabs
                    label={t('settings.general.theme')}
                    items={THEME_OPTIONS.map(({ value, labelKey }) => ({
                      value,
                      label: t(labelKey),
                    }))}
                    value={settings.theme}
                    disabled={!loaded}
                    onChange={(value) => {
                      const option = THEME_OPTIONS.find((opt) => opt.value === value)
                      if (option) void applyPartial({ theme: option.value })
                    }}
                  />
                </SettingRow>
                <PanelLayoutPicker
                  value={settings.panelLayout ?? 'bottom_cards'}
                  disabled={!loaded}
                  onChange={(panelLayout) => {
                    void applyPartial({ panelLayout })
                  }}
                />
                <GlassMaterialPicker
                  value={settings.glassMaterial ?? 'frosted'}
                  disabled={!loaded}
                  onChange={(glassMaterial) => {
                    void applyPartial({ glassMaterial })
                  }}
                />
                {appInfo?.trayColorSupported ? (
                  <TrayColorPicker
                    value={settings.trayColor ?? null}
                    contrastSafe={appInfo.trayContrastSupported}
                    disabled={!loaded}
                    saving={saving}
                    onChange={(trayColor) => {
                      void applyPartial({ trayColor })
                    }}
                  />
                ) : null}
                <SettingRow
                  title={t('settings.general.density')}
                  desc={t('settings.general.densityDesc')}
                >
                  <GlassTabs
                    label={t('settings.general.density')}
                    items={DENSITY_OPTIONS.map(({ value, labelKey }) => ({
                      value,
                      label: t(labelKey),
                    }))}
                    value={settings.density}
                    disabled={!loaded}
                    onChange={(value) => {
                      const option = DENSITY_OPTIONS.find((opt) => opt.value === value)
                      if (option) void applyPartial({ density: option.value })
                    }}
                  />
                </SettingRow>
                <SettingRow
                  title={t('settings.general.language')}
                  desc={t('settings.general.languageDesc')}
                >
                  <GlassTabs
                    label={t('settings.general.language')}
                    items={[
                      { value: 'system', label: t('settings.general.langSystem') },
                      { value: 'zh-CN', label: '简体中文' },
                      { value: 'en', label: 'English' },
                    ]}
                    value={settings.language}
                    disabled={!loaded}
                    onChange={(language) => {
                      void applyPartial({ language })
                    }}
                  />
                </SettingRow>
              </GlassCard>
              {appInfo?.edgeDockSupported && (
                <GeneralSettings
                  settings={settings}
                  disabled={!loaded || saving}
                  save={applyPartial}
                />
              )}
            </>
          ) : null}

          {tab === 'glassLab' ? (
            <GlassLabSettings
              enabled={settings.liquidGlassEffect ?? false}
              disabled={!loaded || saving}
              canTuneGlass={canTuneGlass}
              onChange={(liquidGlassEffect) => {
                void applyPartial({ liquidGlassEffect })
              }}
              theme={settings.theme}
              material={settings.glassMaterial ?? 'frosted'}
            />
          ) : null}

          {tab === 'shortcuts' ? (
            <>
              <GlassCard surface="group" className="settings-surface">
                <ShortcutRecorder
                  key={settings.shortcut}
                  current={settings.shortcut}
                  unavailable={Boolean(appInfo?.shortcutError)}
                  disabled={!loaded || saving}
                  onEdit={() => {
                    setFeedback(null)
                  }}
                  onApply={(shortcut) => {
                    if (shortcut !== null) void applyPartial({ shortcut })
                  }}
                />
              </GlassCard>
              {appInfo?.screenshotSupported ? (
                <ScreenshotSettings
                  shortcut={settings.screenshotShortcut ?? null}
                  shortcutUnavailable={Boolean(appInfo.screenshotShortcutError)}
                  disabled={!loaded || saving || settings.screenshotShortcut === undefined}
                  onEdit={() => {
                    setFeedback(null)
                  }}
                  onApply={(screenshotShortcut) => {
                    void applyPartial({ screenshotShortcut })
                  }}
                />
              ) : null}
              <GlassCard surface="group" className="settings-surface settings-block">
                <h2>{t('settings.shortcuts.panelKeysTitle')}</h2>
                <dl className="settings-key-list">
                  {[
                    [
                      t('settings.shortcuts.keyNavigate'),
                      settings.panelLayout === 'centered_list'
                        ? '↑ / ↓ / Home / End'
                        : '← / → / Home / End',
                    ],
                    [t('settings.shortcuts.keyPaste'), 'Enter / Shift+Enter'],
                    [t('settings.shortcuts.keyQuick'), `${mod}1 – ${mod}9`],
                    [t('settings.shortcuts.keyCopy'), `${mod}C`],
                    [t('settings.shortcuts.keyPin'), `${mod}P`],
                    [t('settings.shortcuts.keyDelete'), `Delete / ${mod}Backspace`],
                    [t('sensitive.keyboard'), 'F6'],
                  ].map(([label, keys]) => (
                    <div key={label}>
                      <dt>{label}</dt>
                      <dd>
                        <kbd>{keys}</kbd>
                      </dd>
                    </div>
                  ))}
                </dl>
              </GlassCard>
            </>
          ) : null}

          {tab === 'privacy' ? (
            <>
              <GlassCard surface="group" className="settings-surface">
                <SettingRow
                  title={t('settings.privacy.paused')}
                  desc={t('settings.privacy.pausedDesc')}
                >
                  <GlassSwitch
                    label={t('settings.privacy.paused')}
                    checked={settings.paused}
                    disabled={!loaded}
                    onChange={(paused) => {
                      void applyPartial({ paused })
                    }}
                  />
                </SettingRow>
                <SettingRow
                  title={t('settings.privacy.sensitivePreview')}
                  desc={t('settings.privacy.sensitivePreviewDesc')}
                >
                  <div ref={previewControl} data-sensitive-preview-setting="">
                    <GlassSwitch
                      key={savingSensitivePreview ? 'saving' : 'saved'}
                      label={t('settings.privacy.sensitivePreview')}
                      checked={settings.showSensitivePreviews === true}
                      disabled={
                        !loaded ||
                        savingSensitivePreview ||
                        settings.showSensitivePreviews === undefined
                      }
                      onChange={handleSensitivePreviews}
                    />
                  </div>
                </SettingRow>
                <SettingRow
                  title={t('settings.privacy.maxItems')}
                  desc={t('settings.privacy.maxItemsDesc')}
                >
                  <input
                    type="number"
                    min={0}
                    max={100000}
                    className="settings-field settings-number"
                    disabled={!loaded}
                    aria-label={t('settings.privacy.maxItems')}
                    value={maxItemsDraft}
                    onChange={(e) => {
                      setMaxItemsDraft(e.target.value)
                    }}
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
                    className="settings-field settings-number"
                    disabled={!loaded}
                    aria-label={t('settings.privacy.maxAgeDays')}
                    value={maxAgeDraft}
                    onChange={(e) => {
                      setMaxAgeDraft(e.target.value)
                    }}
                  />
                </SettingRow>
                <div className="settings-block">
                  <div className="settings-label">
                    <label htmlFor="ignored-apps">{t('settings.privacy.ignoredApps')}</label>
                    <p className="settings-note">{t('settings.privacy.ignoredAppsDesc')}</p>
                  </div>
                  <textarea
                    id="ignored-apps"
                    data-glass-skip=""
                    rows={3}
                    value={ignoredDraft}
                    className="settings-field"
                    disabled={!loaded}
                    onChange={(e) => {
                      setIgnoredDraft(e.target.value)
                    }}
                  />
                  <div className="settings-actions">
                    <GlassButton size="sm" onClick={handleSavePrivacy} disabled={!loaded || saving}>
                      {t('settings.privacy.save')}
                    </GlassButton>
                  </div>
                </div>
              </GlassCard>

              <GlassCard surface="group" className="settings-surface settings-block">
                <h2>{t('settings.privacy.storageTitle')}</h2>
                {stats ? (
                  <dl className="settings-details">
                    <div>
                      <dt>{t('settings.privacy.recordCount')}</dt>
                      <dd>{stats.count}</dd>
                    </div>
                    <div>
                      <dt>{t('settings.privacy.diskUsage')}</dt>
                      <dd>{formatBytes(stats.totalBytes)}</dd>
                    </div>
                    <div>
                      <dt>{t('settings.privacy.dataDir')}</dt>
                      <dd data-glass-skip="">{stats.dataDir}</dd>
                    </div>
                  </dl>
                ) : (
                  <p className="settings-note">
                    {statsFailed ? t('settings.privacy.readingError') : t('app.loading')}
                  </p>
                )}

                <div className="settings-actions">
                  {confirmClear ? (
                    <GlassButton
                      size="sm"
                      variant="ghost"
                      onClick={() => {
                        setConfirmClear(false)
                      }}
                    >
                      {t('settings.privacy.cancelClear')}
                    </GlassButton>
                  ) : null}
                  <GlassButton
                    size="sm"
                    variant={confirmClear ? 'destructive' : 'secondary'}
                    disabled={clearing || !loaded}
                    onClick={handleClearHistory}
                  >
                    <HugeiconsIcon icon={Delete02Icon} strokeWidth={1.9} aria-hidden="true" />
                    {clearing
                      ? t('settings.privacy.clearing')
                      : confirmClear
                        ? t('settings.privacy.clearConfirm')
                        : t('settings.privacy.clearHistory')}
                  </GlassButton>
                </div>
              </GlassCard>
              <BackupSettings
                disabled={!loaded}
                onImported={() => {
                  void commands
                    .storageStats()
                    .then((value) => {
                      setStats(value)
                      setStatsFailed(false)
                    })
                    .catch(() => {
                      setStatsFailed(true)
                    })
                }}
              />
            </>
          ) : null}
          {tab === 'sync' ? (
            <SyncSettings
              saving={saving}
              feedback={feedback}
              onApplySettings={applyPartial}
              onFeedback={setFeedback}
            />
          ) : null}
          {tab === 'about' ? (
            <GlassCard surface="group" className="settings-surface settings-block settings-about">
              <img src={logoLightUrl} alt="" className="orava-logo-light" />
              <img src={logoDarkUrl} alt="" className="orava-logo-dark" />
              <h2>
                {appInfo?.name ?? t('app.name')}
                {appInfo?.isDev ? (
                  <span className="settings-badge">{t('app.devBadge')}</span>
                ) : null}
              </h2>
              <p className="settings-note">
                {appInfo
                  ? t('app.versionLabel', { version: appInfo.version })
                  : appInfoFailed
                    ? null
                    : t('app.loading')}
              </p>
              <p>{t('settings.about.tagline')}</p>
              <dl className="settings-details">
                <div>
                  <dt>{t('settings.about.license')}</dt>
                  <dd>{t('settings.about.licenseValue')}</dd>
                </div>
                <div>
                  <dt>{t('settings.about.repository')}</dt>
                  <dd>github.com/xinqisong/orava</dd>
                </div>
              </dl>
              {appInfo?.aboutSupportAvailable ? <AboutSupport /> : null}
            </GlassCard>
          ) : null}
        </div>
      </main>
    </GlassCard>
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
    <div className="settings-row">
      <div className="settings-label">
        <p>{title}</p>
        <p className="settings-note">{desc}</p>
      </div>
      {children}
    </div>
  )
}
