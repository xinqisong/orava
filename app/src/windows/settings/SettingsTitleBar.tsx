import { Cancel01Icon, Copy01Icon, MinusSignIcon, SquareIcon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'

import logoDarkUrl from '@/assets/logo-small-dark.svg'
import logoLightUrl from '@/assets/logo-small.svg'

// 此栏仅由无系统装饰的 Windows 设置宿主启用。所有操作只针对当前窗口。
export function SettingsTitleBar() {
  const { t } = useTranslation()
  const [maximized, setMaximized] = useState(false)
  const [failed, setFailed] = useState(false)

  useEffect(() => {
    const win = getCurrentWindow()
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
      ticket++
      cancelAnimationFrame(frame)
      window.removeEventListener('resize', update)
    }
  }, [])

  async function act(action: 'minimize' | 'toggleMaximize' | 'close') {
    const win = getCurrentWindow()
    setFailed(false)
    try {
      await win[action]()
      if (action === 'toggleMaximize') setMaximized(await win.isMaximized())
    } catch {
      setFailed(true)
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
        <img src={logoLightUrl} alt="" draggable={false} className="orava-logo-light" />
        <img src={logoDarkUrl} alt="" draggable={false} className="orava-logo-dark" />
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
