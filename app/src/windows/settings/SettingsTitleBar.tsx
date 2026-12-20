import { Cancel01Icon, Copy01Icon, MinusSignIcon, SquareIcon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { listen } from '@tauri-apps/api/event'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import appIconUrl from '@/assets/app-icon-128.png'

// 此栏仅由无系统装饰的 Windows 设置宿主启用。所有操作只针对当前窗口。
export function SettingsTitleBar({ onBeforeClose }: { onBeforeClose?: () => Promise<void> }) {
  const { t } = useTranslation()
  const [maximized, setMaximized] = useState(false)
  const [failed, setFailed] = useState(false)
  const closingRef = useRef(false)
  const reopen = useRef(0)

  useEffect(() => {
    const win = getCurrentWindow()
    const reopened = listen('settings_reopened', () => {
      reopen.current++
      closingRef.current = false
    }).catch(() => {
      setFailed(true)
    })
    let frame = 0
    let ticket = 0
    const update = () => {
      const current = ++ticket
      cancelAnimationFrame(frame)
      frame = requestAnimationFrame(() => {
        void win.isMaximized().then(
          (state) => {
            if (ticket === current) setMaximized(state)
          },
          () => {
            if (ticket === current) setFailed(true)
          },
        )
      })
    }
    update()
    window.addEventListener('resize', update)
    return () => {
      void reopened.then((stop) => stop?.())
      ticket++
      cancelAnimationFrame(frame)
      window.removeEventListener('resize', update)
    }
  }, [])

  async function act(action: 'minimize' | 'toggleMaximize' | 'close') {
    if (action === 'close') {
      if (closingRef.current) return
      closingRef.current = true
    }
    const win = getCurrentWindow()
    const generation = reopen.current
    setFailed(false)
    try {
      if (action === 'close' && onBeforeClose) {
        await onBeforeClose()
        if (generation !== reopen.current) return
      }
      await win[action]()
      if (action === 'toggleMaximize') setMaximized(await win.isMaximized())
    } catch {
      setFailed(true)
    } finally {
      if (action === 'close' && generation === reopen.current) closingRef.current = false
    }
  }

  const buttons = [
    { action: 'minimize', title: t('settings.frame.minimize'), icon: MinusSignIcon },
    {
      action: 'toggleMaximize',
      title: maximized ? t('settings.frame.restore') : t('settings.frame.maximize'),
      icon: maximized ? Copy01Icon : SquareIcon,
    },
    { action: 'close', title: t('app.close'), icon: Cancel01Icon },
  ] as const

  return (
    <header className="settings-titlebar" data-maximized={maximized} data-tauri-drag-region="deep">
      <div className="settings-title">
        <img src={appIconUrl} alt="" draggable={false} />
        <span>{t('settings.title')}</span>
      </div>
      {failed ? <span role="alert">{t('settings.frame.windowError')}</span> : null}
      <div className="settings-caption" data-tauri-drag-region="false">
        {buttons.map(({ action, title, icon }) => (
          <button
            type="button"
            key={action}
            data-action={action}
            aria-label={title}
            title={title}
            onClick={() => {
              void act(action)
            }}
          >
            <HugeiconsIcon icon={icon} strokeWidth={1.9} aria-hidden="true" />
          </button>
        ))}
      </div>
    </header>
  )
}
