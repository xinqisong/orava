import { emit, listen } from '@tauri-apps/api/event'
import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton } from '@/components/glass'
import { isModifier, shortcutFromEvent } from '@/features/settings/shortcut'
import { formatShortcutDisplay, isImeComposing, isMacPlatform } from '@/lib/time'

interface ShortcutRecorderProps {
  current: string
  unavailable: boolean
  disabled: boolean
  onApply: (value: string) => void
  onEdit: () => void
}

export function ShortcutRecorder({
  current,
  unavailable,
  disabled,
  onApply,
  onEdit,
}: ShortcutRecorderProps) {
  const { t } = useTranslation()
  const [recording, setRecording] = useState(false)
  const [draft, setDraft] = useState<string | null>(null)
  const [held, setHeld] = useState('')
  const [warning, setWarning] = useState('')
  const defaultKey = isMacPlatform() ? 'CommandOrControl+Shift+V' : 'Alt+V'
  const native = '__TAURI_INTERNALS__' in window
  // 旧版 Dev 宿主还会先注销所有热键，不能在纯前端热更新后使用旧的保存路径。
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
      void listen('shortcut_current', () => {
        if (!active) return
        setDraft(current)
        cancel()
      })
        .then((stop) => {
          if (active) unlisten = stop
          else stop()
        })
        .catch(failed)
      void emit('shortcut_recording', true).catch(failed)
    }
    return () => {
      active = false
      window.clearTimeout(timeout)
      window.removeEventListener('blur', cancel)
      unlisten?.()
      if (native) {
        void emit('shortcut_recording', false).catch(() => {
          // 原生端另有录制时限，避免 WebView 关闭时静音状态常驻。
          console.warn('Could not end shortcut recording')
        })
      }
    }
  }, [current, native, recording])

  const changed = draft !== null && draft !== current
  const display = recording
    ? held || t('settings.shortcuts.waiting')
    : formatShortcutDisplay(draft ?? current)
  const error = unsupported
    ? 'settings.shortcuts.restart'
    : warning || (!recording && unavailable ? 'settings.shortcuts.unavailable' : '')
  const hint = recording
    ? t('settings.shortcuts.listening')
    : changed
      ? t('settings.shortcuts.pending', { shortcut: formatShortcutDisplay(current) })
      : t('settings.shortcuts.togglePanelDesc', { modifiers })

  return (
    <div className="settings-block settings-recorder" data-glass-skip="">
      <div className="settings-label">
        <h2>{t('settings.shortcuts.togglePanel')}</h2>
        <p className="settings-note" id="shortcut-hint">
          {hint}
        </p>
      </div>
      <div className="settings-actions settings-leading">
        <GlassButton
          size="sm"
          variant="secondary"
          aria-pressed={recording}
          aria-describedby="shortcut-hint"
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
              setWarning(`settings.shortcuts.${capture.kind}`)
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
          disabled={locked || recording || (!changed && !unavailable)}
          onClick={() => {
            onApply(draft ?? current)
          }}
        >
          {unavailable && !changed ? t('settings.shortcuts.retry') : t('settings.shortcuts.save')}
        </GlassButton>
        <GlassButton
          size="sm"
          variant="ghost"
          disabled={locked || recording || (current === defaultKey && !changed && !unavailable)}
          onClick={() => {
            setWarning('')
            setDraft(null)
            onEdit()
            if (current !== defaultKey || unavailable) onApply(defaultKey)
          }}
        >
          {t('settings.shortcuts.reset')}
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
