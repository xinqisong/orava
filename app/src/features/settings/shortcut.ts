import { isMacPlatform } from '@/lib/time'

const punctuation: Record<string, string> = {
  Backquote: '`',
  Backslash: '\\',
  BracketLeft: '[',
  BracketRight: ']',
  Comma: ',',
  Equal: '=',
  Minus: '-',
  Period: '.',
  Quote: "'",
  Semicolon: ';',
  Slash: '/',
}

export function isModifier(event: KeyboardEvent): boolean {
  return ['Control', 'Alt', 'Meta', 'Shift', 'AltGraph'].includes(event.key)
}

export function shortcutFromEvent(event: KeyboardEvent) {
  const { code, ctrlKey: ctrl, altKey: alt, shiftKey: shift, metaKey: meta } = event
  const mac = isMacPlatform()
  const primary = ctrl || meta
  const parts: string[] = []
  if (ctrl) parts.push(mac ? 'Control' : 'Ctrl')
  if (alt) parts.push('Alt')
  if (shift) parts.push('Shift')
  if (meta && mac) parts.push('CommandOrControl')
  if ((meta && !mac) || event.getModifierState('AltGraph')) return { kind: 'reserved' } as const
  if (isModifier(event)) return { kind: 'modifier', value: parts.join('+') } as const
  if (!primary && !alt) return { kind: 'invalid' } as const

  // 使用物理键位，避免 Shift+数字变成符号；保存名称与 Tauri 的 Shortcut 解析器一致。
  let key = ''
  if (/^Key[A-Z]$/.test(code)) key = code.slice(3)
  else if (/^Digit\d$/.test(code)) key = code.slice(5)
  else if (/^F(?:[1-9]|10|11)$/.test(code)) key = code
  else if (Object.hasOwn(punctuation, code)) key = punctuation[code]

  if (
    !key ||
    (alt && key === 'F4') ||
    (primary &&
      !alt &&
      (/^[CFPWQ1-9]$/.test(key) || key === 'F4' || (!shift && /^[AVXYZS]$/.test(key)))) ||
    (mac && meta && /^[QHMW]$/.test(key)) ||
    (/Linux/i.test(navigator.userAgent) && primary && alt && /^F\d+$/.test(key))
  )
    return { kind: 'reserved' } as const
  return { kind: 'ready', value: [...parts, key].join('+') } as const
}

export function screenshotShortcutError(error: unknown) {
  const fallback = saveShortcutError(error)
  if (fallback === 'settings.shortcuts.reserved') return fallback
  return fallback === 'settings.shortcuts.conflict'
    ? 'settings.screenshot.conflict'
    : 'settings.screenshot.saveFailed'
}

export function saveShortcutError(error: unknown) {
  const kind = typeof error === 'object' && error && 'kind' in error ? error.kind : null
  if (kind === 'invalidArgument') return 'settings.shortcuts.reserved'
  if (kind === 'platform') return 'settings.shortcuts.conflict'
  return 'settings.shortcuts.saveFailed'
}
