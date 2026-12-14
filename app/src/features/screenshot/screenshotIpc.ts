import { commands, type ScreenshotSession } from '@/lib/ipc'

export type CaptureSession = ScreenshotSession
export type CaptureAction = 'clipboard' | 'history' | 'pin'

export const screenshot = {
  session: commands.screenshotSession,
  ready: commands.screenshotReady,
  cancel: commands.screenshotCancel,
  pinSession: commands.screenshotPinSession,
  pinReady: commands.screenshotPinReady,
  pinClose: commands.screenshotPinClose,
  finish: (id: string, action: CaptureAction, png: ArrayBuffer) =>
    commands.screenshotFinish(png, {
      headers: { 'X-Orava-Screenshot-Id': id, 'X-Orava-Screenshot-Action': action },
    }),
}
