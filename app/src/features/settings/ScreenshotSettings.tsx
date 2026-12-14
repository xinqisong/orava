import { CropIcon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { useLayoutEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton, GlassCard } from '@/components/glass'
import { ShortcutRecorder } from '@/features/settings/ShortcutRecorder'
import { commands } from '@/lib/ipc'

const START_ERRORS = new Map([
  ['screenshot_busy', 'busy'],
  ['screenshot_unsupported', 'unsupported'],
  ['screenshot_capture_failed', 'captureFailed'],
  ['screenshot_window_failed', 'windowFailed'],
])

export function ScreenshotSettings({
  shortcut,
  shortcutUnavailable,
  disabled,
  onApply,
  onEdit,
}: {
  shortcut: string | null
  shortcutUnavailable: boolean
  disabled: boolean
  onApply: (shortcut: string | null) => void
  onEdit: () => void
}) {
  const { t } = useTranslation()
  const launchLock = useRef(false)
  const startButton = useRef<HTMLButtonElement>(null)
  const refocus = useRef(false)
  const [launching, setLaunching] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useLayoutEffect(() => {
    if (launching || !refocus.current) return
    refocus.current = false
    if (error && document.hasFocus() && document.activeElement === document.body) {
      startButton.current?.focus({ preventScroll: true })
    }
  }, [error, launching])

  const start = async () => {
    if (disabled || launchLock.current) return
    launchLock.current = true
    refocus.current = document.activeElement === startButton.current
    setLaunching(true)
    setError(null)
    onEdit()
    try {
      await commands.screenshotStart()
    } catch (error) {
      const code =
        typeof error === 'object' &&
        error !== null &&
        'message' in error &&
        typeof error.message === 'string'
          ? error.message
          : ''
      setError(START_ERRORS.get(code) ?? 'startFailed')
    } finally {
      launchLock.current = false
      setLaunching(false)
    }
  }

  return (
    <GlassCard surface="group" className="settings-surface">
      <div className="settings-row">
        <div className="settings-label">
          <h2>{t('settings.screenshot.title')}</h2>
          <p className="settings-note">{t('settings.screenshot.desc')}</p>
        </div>
        <GlassButton
          size="sm"
          ref={startButton}
          disabled={disabled || launching}
          aria-busy={launching}
          aria-label={t('settings.screenshot.start')}
          onClick={() => {
            void start()
          }}
        >
          <HugeiconsIcon icon={CropIcon} size={17} strokeWidth={1.9} aria-hidden="true" />
          {t(launching ? 'settings.screenshot.starting' : 'settings.screenshot.start')}
        </GlassButton>
      </div>
      {error ? (
        <p role="alert" className="settings-note settings-error settings-block">
          {t('settings.screenshot.' + error)}
        </p>
      ) : null}
      <ShortcutRecorder
        key={shortcut ?? 'not-bound'}
        target="screenshot"
        current={shortcut}
        unavailable={shortcutUnavailable}
        disabled={disabled || launching}
        onApply={onApply}
        onEdit={onEdit}
      />
    </GlassCard>
  )
}
