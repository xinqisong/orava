import { emit, listen } from '@tauri-apps/api/event'
import { useEffect, useId, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton } from '@/components/glass'
import { isModifier, shortcutFromEvent } from '@/features/settings/shortcut'
import { formatShortcutDisplay, isImeComposing, isMacPlatform } from '@/lib/time'

interface ShortcutRecorderProps {
  target?: 'panel' | 'screenshot'
  current: string | null
  unavailable: boolean
  disabled: boolean
  onApply: (value: string | null) => void
  onEdit: () => void
}

export function ShortcutRecorder({
  target = 'panel',
  current,
  unavailable,
  disabled,
  onApply,
  onEdit,
}: ShortcutRecorderProps) {
  const { t } = useTranslation()
  const labelId = useId()
  const hintId = useId()
  const [recording, setRecording] = useState(false)
  const [draft, setDraft] = useState<string | null>(null)
  const [held, setHeld] = useState('')
  const [warning, setWarning] = useState('')
  const screenshot = target === 'screenshot'
  const defaultKey = screenshot ? null : isMacPlatform() ? 'CommandOrControl+Shift+V' : 'Alt+V'
  const native = '__TAURI_INTERNALS__' in window
  // Old Dev hosts may still unregister other bindings before validating a new one.
  const unsupported = native && !('__ORAVA_SHORTCUT_RECORDER__' in window)
  const modifiers = t(
    isMacPlatform() ? 'settings.shortcuts.macModifiers' : 'settings.shortcuts.modifiers',
  )
  const locked = disabled || unsupported

  useEffect(() => {
    if (!recording) return
    let active = true
    let unlisten: (() => void) | undefined
    const cancel = () => {
      setRecording(false)
      setWarning('')
    }
    const timeout = window.setTimeout(cancel, 30_000)
    window.addEventListener('blur', cancel)
    if (native) {
      const failed = () => {
        if (!active) return
        setRecording(false)
        setWarning('settings.shortcuts.captureFailed')
      }
      // Install the reply listener before telling native to suppress shortcut actions.
      void listen<'panel' | 'screenshot' | null>('shortcut_current', ({ payload }) => {
        if (!active) return
        const pressed = payload ?? 'panel'
        if (pressed === target) {
          setDraft(current)
          cancel()
        } else {
          setHeld('')
          setWarning('settings.shortcuts.oravaConflict')
        }
      })
        .then((stop) => {
          if (!active) {
            stop()
            return
          }
          unlisten = stop
          return emit('shortcut_recording', true)
        })
        .catch(failed)
    }
    return () => {
      active = false
      window.clearTimeout(timeout)
      window.removeEventListener('blur', cancel)
      unlisten?.()
      if (native) {
        void emit('shortcut_recording', false).catch(() => {
          // The native recording guard also has its own deadline.
          console.warn('Could not end shortcut recording')
        })
      }
    }
  }, [current, native, recording, target])

  const changed = draft !== null && draft !== current
  const waiting = t('settings.shortcuts.waiting')
  const unbound = t('settings.screenshot.unbound')
  const value = draft ?? current
  const display = recording ? held || waiting : value ? formatShortcutDisplay(value) : unbound
  const availableKey = current ? formatShortcutDisplay(current) : unbound
  const error = unsupported
    ? 'settings.shortcuts.restart'
    : warning ||
      (!recording && unavailable
        ? screenshot
          ? 'settings.screenshot.unavailable'
          : 'settings.shortcuts.unavailable'
        : '')
  const hint = recording
    ? t('settings.shortcuts.listening')
    : changed
      ? screenshot && !current
        ? t('settings.screenshot.pending')
        : t('settings.shortcuts.pending', { shortcut: availableKey })
      : t(screenshot ? 'settings.screenshot.shortcutDesc' : 'settings.shortcuts.togglePanelDesc', {
          modifiers,
        })

  return (
    <div
      className="settings-block settings-recorder"
      data-glass-skip=""
      data-shortcut-recorder={target}
      role="group"
      aria-labelledby={labelId}
    >
      <div className="settings-label">
        <h2 id={labelId}>
          {t(screenshot ? 'settings.screenshot.shortcut' : 'settings.shortcuts.togglePanel')}
        </h2>
        <p className="settings-note" id={hintId}>
          {hint}
        </p>
      </div>
      <div className="settings-actions settings-leading">
        <GlassButton
          size="sm"
          variant="secondary"
          aria-pressed={recording}
          aria-describedby={hintId}
          className="settings-shortcut"
          disabled={locked}
          onClick={(event) => {
            event.currentTarget.focus()
            onEdit()
            setHeld('')
            setWarning('')
            setRecording(!recording)
          }}
          onBlur={() => {
            if (recording) {
              setRecording(false)
              setWarning('')
            }
          }}
          onKeyDownCapture={(event) => {
            if (!recording) return
            if (event.key === 'Tab' && !event.altKey && !event.metaKey && !event.ctrlKey) {
              setRecording(false)
              setWarning('')
              return
            }
            event.preventDefault()
            event.stopPropagation()
            if (event.repeat || isImeComposing(event.nativeEvent)) return
            if (event.key === 'Escape') {
              setRecording(false)
              setWarning('')
              return
            }
            const capture = shortcutFromEvent(event.nativeEvent)
            if (capture.kind === 'modifier') {
              setHeld(formatShortcutDisplay(capture.value))
              setWarning('')
            } else if (capture.kind === 'ready') {
              setDraft(capture.value)
              setWarning('')
              setRecording(false)
            } else {
              setHeld('')
              setWarning('settings.shortcuts.' + capture.kind)
            }
          }}
          onKeyUpCapture={(event) => {
            if (recording && held && isModifier(event.nativeEvent)) {
              setHeld('')
              setWarning('settings.shortcuts.incomplete')
            }
          }}
        >
          <kbd aria-live="polite">{display}</kbd>
          {recording ? t('settings.shortcuts.cancel') : t('settings.shortcuts.record')}
        </GlassButton>
        <GlassButton
          size="sm"
          disabled={locked || recording || !value || (!changed && !unavailable)}
          aria-label={t(
            unavailable && !changed ? 'settings.shortcuts.retry' : 'settings.shortcuts.save',
          )}
          onClick={() => {
            if (value) onApply(value)
          }}
        >
          {unavailable && !changed ? t('settings.shortcuts.retry') : t('settings.shortcuts.save')}
        </GlassButton>
        <GlassButton
          size="sm"
          variant="ghost"
          disabled={locked || recording || (current === defaultKey && !changed && !unavailable)}
          aria-label={t(screenshot ? 'settings.screenshot.remove' : 'settings.shortcuts.reset')}
          onClick={() => {
            setWarning('')
            setDraft(null)
            onEdit()
            if (current !== defaultKey || unavailable) onApply(defaultKey)
          }}
        >
          {t(screenshot ? 'settings.screenshot.remove' : 'settings.shortcuts.reset')}
        </GlassButton>
      </div>
      {error ? (
        <p role="alert" className="settings-note settings-error">
          {t(error, { modifiers })}
        </p>
      ) : null}
    </div>
  )
}
