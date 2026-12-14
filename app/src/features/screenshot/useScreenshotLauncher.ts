import { useRef, useState } from 'react'

import { commands } from '@/lib/ipc'

type StartError =
  'busy' | 'unsupported' | 'panelHideFailed' | 'captureFailed' | 'windowFailed' | 'startFailed'

const START_ERRORS = new Map<string, StartError>([
  ['screenshot_busy', 'busy'],
  ['screenshot_unsupported', 'unsupported'],
  ['screenshot_panel_hide_failed', 'panelHideFailed'],
  ['screenshot_capture_failed', 'captureFailed'],
  ['screenshot_window_failed', 'windowFailed'],
])

export function useScreenshotLauncher({
  disabled,
  beforeStart,
  onError,
}: {
  disabled: boolean
  beforeStart: () => void
  onError: (error: StartError) => void | Promise<void>
}) {
  const locked = useRef(false)
  const [launching, setLaunching] = useState(false)

  const start = async () => {
    if (disabled || locked.current) return
    // Guard synchronously: two events can arrive before React disables the button.
    locked.current = true
    setLaunching(true)
    try {
      beforeStart()
      await commands.screenshotStart()
    } catch (error) {
      const code =
        typeof error === 'object' &&
        error !== null &&
        'message' in error &&
        typeof error.message === 'string'
          ? error.message
          : ''
      await onError(START_ERRORS.get(code) ?? 'startFailed')
    } finally {
      locked.current = false
      setLaunching(false)
    }
  }

  return { launching, start }
}
