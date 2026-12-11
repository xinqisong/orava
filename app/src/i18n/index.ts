import i18n from 'i18next'
import { initReactI18next } from 'react-i18next'

import en from '@/i18n/en.json'
import zhCN from '@/i18n/zh-CN.json'

function detectInitialLanguage(): 'zh-CN' | 'en' {
  if (typeof navigator !== 'undefined' && navigator.language.toLowerCase().startsWith('zh')) {
    return 'zh-CN'
  }
  return 'en'
}

// 同步初始化：语言资源已随包打包，无需异步加载
void i18n.use(initReactI18next).init({
  resources: {
    'zh-CN': { translation: zhCN },
    en: { translation: en },
  },
  lng: detectInitialLanguage(),
  fallbackLng: 'en',
  interpolation: {
    escapeValue: false,
  },
})

export default i18n
