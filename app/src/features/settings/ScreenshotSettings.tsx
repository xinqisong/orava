import { CropIcon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { useLayoutEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton, GlassCard } from '@/components/glass'
import { ShortcutRecorder } from '@/features/settings/ShortcutRecorder'
import { useScreenshotLauncher } from '@/features/screenshot/useScreenshotLauncher'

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
  const startButton = useRef<HTMLButtonElement>(null)
  const refocus = useRef(false)
  const [error, setError] = useState<string | null>(null)

  const { launching, start } = useScreenshotLauncher({
    disabled,
    beforeStart: () => {
      refocus.current = document.activeElement === startButton.current
      setError(null)
      onEdit()
    },
    onError: setError,
  })

  useLayoutEffect(() => {
    if (launching || !refocus.current) return
    refocus.current = false
    if (error && document.hasFocus() && document.activeElement === document.body) {
      startButton.current?.focus({ preventScroll: true })
    }
  }, [error, launching])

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
