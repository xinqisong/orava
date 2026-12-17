import i18n from '@/i18n'
import type { AppSettings } from '@/lib/ipc'

/** 根据应用设置同步根节点 theme、material、density 属性以及界面语言。 */
export function applyAppearance(settings: AppSettings) {
  const root = document.documentElement

  if (settings.theme === 'system') {
    root.removeAttribute('data-theme')
  } else {
    root.setAttribute('data-theme', settings.theme)
  }

  root.dataset.glassRenderer = settings.liquidGlassEffect ? 'glass' : 'lightweight'
  root.dataset.material = settings.glassMaterial ?? 'frosted'

  const useCompact =
    settings.density === 'compact' ||
    (settings.density === 'auto' &&
      typeof window !== 'undefined' &&
      window.screen.availHeight < 800)

  if (useCompact) {
    root.setAttribute('data-density', 'compact')
  } else {
    root.removeAttribute('data-density')
  }

  const targetLang =
    settings.language === 'system'
      ? typeof navigator !== 'undefined' && navigator.language.toLowerCase().startsWith('zh')
        ? 'zh-CN'
        : 'en'
      : settings.language

  if (i18n.language !== targetLang) {
    void i18n.changeLanguage(targetLang)
  }
}
