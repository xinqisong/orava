import {
  InformationCircleIcon,
  KeyboardIcon,
  Link01Icon,
  Shield01Icon,
  SlidersHorizontalIcon,
} from '@hugeicons/core-free-icons'
import { HugeiconsIcon, type IconSvgElement } from '@hugeicons/react'
import { lazy, Suspense, useCallback, useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import appIconUrl from '@/assets/app-icon-128.png'
import { GlassButton, GlassCard, GlassSwitch, GlassTabs } from '@/components/glass'
import { authorizeGlassTuning, glassTuningAvailable } from '@/components/glass/tuning'
import { Skeleton } from '@/components/ui/Skeleton'
import { EdgeDockSettings } from '@/features/settings/EdgeDockSettings'
import { GlassMaterialPicker } from '@/features/settings/GlassMaterialPicker'
import { PanelLayoutPicker } from '@/features/settings/PanelLayoutPicker'
import { ScreenshotSettings } from '@/features/settings/ScreenshotSettings'
import { saveShortcutError, screenshotShortcutError } from '@/features/settings/shortcut'
import { ShortcutRecorder } from '@/features/settings/ShortcutRecorder'
import { useUpdates } from '@/features/settings/useUpdates'
import { cn } from '@/lib/cn'
import { onSettingsChanged } from '@/lib/events'
import {
  type AppInfo_Serialize,
  type AutostartStatusDto,
  type SettingsPatch_Deserialize,
  commands,
  type DensityMode,
  type ThemeMode,
} from '@/lib/ipc'
import { modKeyLabel } from '@/lib/time'
import { useSettingsStore } from '@/stores/settings'

import { drainPendingSaves } from './closeDrain'
import { SettingsTitleBar } from './SettingsTitleBar'

import '@/styles/settings.css'

const SyncSettings = lazy(() =>
  import('@/features/settings/SyncSettings').then((m) => ({ default: m.SyncSettings })),
)
const PrivacySettings = lazy(() =>
  import('@/features/settings/PrivacySettings').then((m) => ({ default: m.PrivacySettings })),
)
const GlassLabSettings = lazy(() =>
  import('@/features/settings/GlassLabSettings').then((m) => ({ default: m.GlassLabSettings })),
)
const AboutSettings = lazy(() =>
  import('@/features/settings/AboutSettings').then((m) => ({ default: m.AboutSettings })),
)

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

function SettingsTabFallback({ label }: { label: string }) {
  return (
    <div
      role="status"
      aria-live="polite"
      aria-label={label}
      className="settings-loading-section"
      data-settings-tab-fallback=""
    >
      <div className="settings-loading-row">
        <Skeleton className="h-4 w-36" />
        <Skeleton className="h-7 w-28" />
      </div>
      <div className="settings-loading-row">
        <Skeleton className="h-4 w-44" />
        <Skeleton className="h-7 w-20" />
      </div>
      <div className="settings-loading-row">
        <Skeleton className="h-4 w-32" />
        <Skeleton className="h-7 w-24" />
      </div>
    </div>
  )
}

export function Settings() {
  const { t } = useTranslation()
  const settings = useSettingsStore((s) => s.settings)
  const saveSettings = useSettingsStore((s) => s.save)
  const loaded = useSettingsStore((s) => s.loaded)

  const [tab, setTab] = useState<NavTab>('general')
  const updates = useUpdates(setTab)
  const [appInfo, setAppInfo] = useState<AppInfo_Serialize | null>(null)
  const saves = useRef(Promise.resolve(true))
  const [pendingSaves, setPendingSaves] = useState(0)
  const [appInfoFailed, setAppInfoFailed] = useState(false)
  const [feedback, setFeedback] = useState<{ kind: 'ok' | 'err'; text: string } | null>(null)

  useEffect(() => {
    void useSettingsStore.getState().load()
    void commands
      .appInfo()
      .then((info) => {
        authorizeGlassTuning(info.isDev)
        setAppInfo(info)
      })
      .catch(() => {
        setAppInfoFailed(true)
      })

    let disposed = false
    let unlisten: (() => void) | null = null
    void onSettingsChanged((next) => {
      if (disposed) return
      useSettingsStore.getState().applyExternal(next)
    }).then((fn) => {
      if (disposed) fn()
      else unlisten = fn
    })
    return () => {
      disposed = true
      unlisten?.()
    }
  }, [])

  const applyPartial = useCallback(
    (patch: SettingsPatch_Deserialize) => {
      setFeedback(null)
      setPendingSaves((n) => n + 1)
      // 同窗口按输入顺序提交，宿主在写锁内合并。
      saves.current = saves.current.then(async () => {
        try {
          await saveSettings(patch)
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
    },
    [saveSettings, t],
  )

  const handleBeforeClose = useCallback(() => drainPendingSaves(() => saves.current), [])

  const mod = modKeyLabel()

  const saving = pendingSaves > 0
  const canTuneGlass = glassTuningAvailable && appInfo?.isDev === true
  const integrated = '__ORAVA_SETTINGS_FRAME__' in window
  const fallback = <SettingsTabFallback label={t('app.loading')} />

  return (
    <GlassCard
      className={cn('settings-window', integrated && 'settings-integrated')}
      surface="shell"
    >
      {integrated ? <SettingsTitleBar onBeforeClose={handleBeforeClose} /> : null}
      <GlassCard className="settings-sidebar" surface="sidebar">
        <div className="settings-sidebar-body">
          {!integrated ? (
            <div className="settings-brand">
              <img src={appIconUrl} alt="" draggable={false} />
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
                <AutostartSetting />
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
                <EdgeDockSettings settings={settings} disabled={!loaded} save={applyPartial} />
              )}
            </>
          ) : null}

          {tab === 'glassLab' ? (
            <Suspense fallback={fallback}>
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
            </Suspense>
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
            <Suspense fallback={fallback}>
              <PrivacySettings
                settings={settings}
                loaded={loaded}
                saving={saving}
                onApplyPartial={applyPartial}
                onFeedback={setFeedback}
              />
            </Suspense>
          ) : null}

          {tab === 'sync' ? (
            <Suspense fallback={fallback}>
              <SyncSettings
                saving={saving}
                feedback={feedback}
                onApplySettings={applyPartial}
                onFeedback={setFeedback}
              />
            </Suspense>
          ) : null}

          {tab === 'about' ? (
            <Suspense fallback={fallback}>
              <AboutSettings
                updates={updates}
                appInfo={appInfo}
                appInfoFailed={appInfoFailed}
                autoCheckUpdates={settings.autoCheckUpdates === true}
                disabled={!loaded || saving}
                onAutoCheckUpdates={(autoCheckUpdates) => {
                  void applyPartial({ autoCheckUpdates })
                }}
              />
            </Suspense>
          ) : null}
        </div>
      </main>
    </GlassCard>
  )
}

function AutostartSetting() {
  const { t } = useTranslation()
  const [status, setStatus] = useState<AutostartStatusDto | null>(null)
  const [saving, setSaving] = useState(false)
  const [failed, setFailed] = useState(false)
  const mounted = useRef(true)
  const revision = useRef(0)
  const writing = useRef(false)
  const pendingRefresh = useRef(false)

  const isCurrent = (request: number) => mounted.current && revision.current === request
  const takePendingRefresh = () => {
    const had = pendingRefresh.current
    pendingRefresh.current = false
    return had
  }

  const refresh = useCallback(async () => {
    // 写命令会回读系统状态；写入期间收到聚焦事件时标记延后刷新，避免丢失外部变更。
    if (writing.current) {
      pendingRefresh.current = true
      return
    }
    const request = ++revision.current
    try {
      const next = await commands.autostartStatus()
      if (!isCurrent(request)) return
      setStatus(next)
      setFailed(false)
    } catch {
      if (isCurrent(request)) setFailed(true)
    }
  }, [])

  useEffect(() => {
    mounted.current = true
    const onFocus = () => void refresh()
    onFocus()
    window.addEventListener('focus', onFocus)
    return () => {
      mounted.current = false
      window.removeEventListener('focus', onFocus)
    }
  }, [refresh])

  const canToggle = Boolean(status?.supported && !status.devBuild)

  async function toggle(enabled: boolean) {
    if (writing.current || !canToggle) return
    writing.current = true
    pendingRefresh.current = false
    const request = ++revision.current
    setSaving(true)
    setFailed(false)
    try {
      const next = await commands.autostartSetEnabled(enabled)
      if (!isCurrent(request)) return
      setStatus(next)
    } catch {
      if (!isCurrent(request)) return
      setFailed(true)
      // 写入部分生效后异常时尽量回读系统真实状态，同时保留错误提示。
      try {
        const current = await commands.autostartStatus()
        if (isCurrent(request)) setStatus(current)
      } catch {
        // 保持上次状态与错误提示，等待用户重试或聚焦刷新。
      }
    } finally {
      writing.current = false
      if (mounted.current) {
        setSaving(false)
        if (takePendingRefresh()) void refresh()
      }
    }
  }

  const title = t('settings.general.autostart')
  let desc = t('settings.general.autostartDesc')
  if (!status) desc = failed ? '' : t('app.loading')
  else if (status.devBuild) desc = t('settings.general.autostartDev')
  else if (!status.supported) desc = t('settings.general.autostartUnsupported')
  else if (status.blockedBySystem) desc = t('settings.general.autostartBlocked')

  return (
    <SettingRow
      title={title}
      desc={desc}
      error={failed ? t('settings.general.autostartError') : undefined}
    >
      <div className="settings-actions">
        {!status && failed ? (
          <GlassButton size="sm" onClick={() => void refresh()}>
            {t('app.retry')}
          </GlassButton>
        ) : null}
        <GlassSwitch
          label={title}
          checked={Boolean(status?.enabled && !status.blockedBySystem)}
          disabled={saving || !canToggle}
          onChange={(enabled) => void toggle(enabled)}
        />
      </div>
    </SettingRow>
  )
}

function SettingRow({
  title,
  desc,
  error,
  children,
}: {
  title: string
  desc: string
  error?: string
  children: React.ReactNode
}) {
  return (
    <div className="settings-row">
      <div className="settings-label">
        <p>{title}</p>
        {desc && <p className="settings-note">{desc}</p>}
        {error && (
          <p role="alert" className="settings-note settings-error">
            {error}
          </p>
        )}
      </div>
      {children}
    </div>
  )
}
