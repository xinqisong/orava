export function isMacPlatform(): boolean {
  if (typeof navigator === 'undefined') {
    return false
  }
  return /mac/i.test(navigator.userAgent)
}

/** 识别输入法组合状态（同时检查 isComposing 与 keyCode === 229 以兼容三平台 WebView，见 AGENTS.md 第七节）。 */
export function isImeComposing(event: KeyboardEvent): boolean {
  // eslint-disable-next-line @typescript-eslint/no-deprecated -- 兼容 WKWebView / WebKitGTK 输入法组合回车
  return event.isComposing || event.keyCode === 229
}

export function modKeyLabel(): string {
  return isMacPlatform() ? '⌘' : 'Ctrl+'
}

export function formatShortcutDisplay(shortcut: string): string {
  if (!isMacPlatform()) {
    return shortcut.replace(/CommandOrControl/gi, 'Ctrl')
  }
  return shortcut
    .replace(/CommandOrControl\+/gi, '⌘')
    .replace(/Shift\+/gi, '⇧')
    .replace(/Alt\+/gi, '⌥')
    .replace(/Control\+/gi, '⌃')
}

export function formatRelativeTime(timestampMs: number | null, locale: string): string {
  if (!timestampMs || !Number.isFinite(timestampMs)) {
    return ''
  }
  const diffSec = Math.round((timestampMs - Date.now()) / 1_000)
  const absSec = Math.abs(diffSec)

  const rtf = new Intl.RelativeTimeFormat(locale, { numeric: 'auto', style: 'short' })
  if (absSec < 45) {
    return locale.startsWith('zh') ? '刚刚' : 'just now'
  }
  if (absSec < 3_600) {
    return rtf.format(Math.round(diffSec / 60), 'minute')
  }
  if (absSec < 86_400) {
    return rtf.format(Math.round(diffSec / 3_600), 'hour')
  }
  if (absSec < 86_400 * 7) {
    return rtf.format(Math.round(diffSec / 86_400), 'day')
  }
  return new Intl.DateTimeFormat(locale, {
    month: 'short',
    day: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
  }).format(new Date(timestampMs))
}

export function formatBytes(bytes: number | null): string {
  if (!bytes || bytes <= 0) {
    return '0 B'
  }
  if (bytes < 1_024) {
    return `${String(Math.round(bytes))} B`
  }
  if (bytes < 1_024 * 1_024) {
    return `${(bytes / 1_024).toFixed(1)} KB`
  }
  return `${(bytes / (1_024 * 1_024)).toFixed(2)} MB`
}

export function parseLinkParts(rawUrl: string): { domain: string; path: string } {
  try {
    const parsed = new URL(rawUrl.trim())
    const domain = parsed.hostname.replace(/^www\./i, '')
    const path = `${parsed.pathname}${parsed.search}${parsed.hash}`.replace(/^\/$/, '')
    return { domain: domain || rawUrl, path }
  } catch {
    return { domain: rawUrl, path: '' }
  }
}

export function formatAppLabel(sourceApp: string | null): string | null {
  if (!sourceApp) {
    return null
  }
  return sourceApp.replace(/\.exe$/i, '')
}
