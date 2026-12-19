import { listen } from '@tauri-apps/api/event'
import { useCallback, useEffect, useRef, useState } from 'react'

import { isTauriEnvironment } from '@/lib/events'
import {
  commands,
  type UpdateCheckDto_Serialize,
  type UpdateError,
  type UpdateProgress as Progress,
} from '@/lib/ipc'

const KNOWN_UPDATE_ERRORS: ReadonlySet<string> = new Set<UpdateError>([
  'update_not_found_or_private',
  'update_rate_limited',
  'update_network_error',
  'update_timeout',
  'update_invalid_metadata',
  'update_asset_missing',
  'update_checksum_mismatch',
  'update_busy',
  'update_install_failed',
])

function isUpdateError(code: unknown): code is UpdateError {
  return typeof code === 'string' && KNOWN_UPDATE_ERRORS.has(code)
}

export function useUpdates(select: (tab: 'about') => void) {
  const [release, setRelease] = useState<UpdateCheckDto_Serialize | null>(null)
  const [checking, setChecking] = useState(false)
  const [progress, setProgress] = useState<Progress | null>(null)
  const [error, setError] = useState<UpdateError | 'browserError' | null>(null)
  const busy = useRef(false)
  // 仅当存在进行中的安装或恢复的下载快照时接收进度事件，避免失败后的晚到事件锁死界面。
  const progressActive = useRef(false)

  const check = useCallback(async () => {
    if (busy.current) return
    busy.current = true
    setChecking(true)
    setRelease(null)
    setError(null)
    try {
      const result = await commands.updateCheck()
      setRelease(result)
      if (result.status === 'error') {
        setError(isUpdateError(result.errorCode) ? result.errorCode : 'update_invalid_metadata')
      }
    } catch {
      setError('update_network_error')
    } finally {
      busy.current = false
      setChecking(false)
    }
  }, [])

  useEffect(() => {
    if (!isTauriEnvironment()) return
    const controller = new AbortController()
    const disposed = () => controller.signal.aborted
    async function refresh() {
      if (disposed()) return
      const snapshot = await commands.updateSnapshot()
      if (disposed()) return
      if (snapshot.requested) select('about')
      if (busy.current) return
      if (snapshot.requested && !snapshot.progress) {
        void check()
      } else if (snapshot.available || snapshot.progress || snapshot.error) {
        if (snapshot.available) setRelease(snapshot.available)
        progressActive.current = snapshot.progress !== null
        setProgress(snapshot.progress)
        setError(
          snapshot.error == null
            ? null
            : isUpdateError(snapshot.error)
              ? snapshot.error
              : 'update_install_failed',
        )
      } else {
        progressActive.current = false
        setProgress(null)
        setError((prev) => (prev === 'update_busy' ? null : prev))
      }
    }
    function failed() {
      if (!disposed()) setError('update_install_failed')
    }
    const listeners = [
      listen('update_changed', () => void refresh().catch(failed)),
      listen<Progress>('update_progress', ({ payload }) => {
        if (!disposed() && progressActive.current) setProgress(payload)
      }),
    ]
    void Promise.all(listeners).then(refresh).catch(failed)
    return () => {
      controller.abort()
      for (const listener of listeners)
        void listener
          .then((stop) => {
            stop()
          })
          .catch(() => undefined)
    }
  }, [check, select])

  async function install() {
    if (busy.current || !release?.canAutoInstall || !release.latestVersion) return
    busy.current = true
    progressActive.current = true
    setError(null)
    setProgress({
      phase: 'downloading',
      downloadedBytes: 0,
      totalBytes: release.assetSizeBytes ?? 0,
    })
    try {
      await commands.updateDownloadAndInstall(release.latestVersion)
    } catch (code) {
      progressActive.current = false
      setError(isUpdateError(code) ? code : 'update_install_failed')
      setProgress(null)
      busy.current = false
    }
  }

  async function open() {
    if (!release?.releaseUrl) return
    setError(null)
    try {
      await commands.updateOpenReleasePage(release.releaseUrl)
    } catch {
      setError('browserError')
    }
  }

  return { release, checking, progress, error, check, install, open }
}
