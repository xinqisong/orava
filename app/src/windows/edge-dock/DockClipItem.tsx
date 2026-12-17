import { Copy01Icon, PinIcon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { useTranslation } from 'react-i18next'

import { NativeButton } from '@/components/glass/Native'
import { clipThumbnailUrl } from '@/features/clips/clipImageUrl'
import { CLIP_KIND_META, resolveClipAppLabel } from '@/features/clips/clipMeta'
import type { ClipSummaryDto_Serialize as Clip } from '@/lib/ipc'
import { formatBytes, formatRelativeTime, parseLinkParts } from '@/lib/time'

interface DockClipItemProps {
  item: Clip
  masked: boolean
  busy: boolean
  onPaste: (id: string, shiftKey: boolean, copyOnly?: boolean) => void
  onTogglePin: (id: string, nextPinned: boolean) => void
}

export function DockClipItem({ item, masked, busy, onPaste, onTogglePin }: DockClipItemProps) {
  const { t, i18n } = useTranslation()
  const meta = CLIP_KIND_META[item.kind]
  const appLabel = resolveClipAppLabel(item.sourceApp, t('card.unknownApp'))
  const relTime =
    typeof item.sortAtMs === 'number' && Number.isFinite(item.sortAtMs)
      ? formatRelativeTime(item.sortAtMs, i18n.language)
      : ''

  return (
    <article
      className="dock-clip lg-card lg-dom lg-clip"
      data-pinned={item.pinned ? 'true' : undefined}
    >
      <button
        type="button"
        className="paste"
        disabled={busy}
        onClick={(event) => {
          onPaste(item.id, event.shiftKey)
        }}
      >
        <div className="dock-clip-head">
          <HugeiconsIcon
            aria-hidden="true"
            icon={meta.icon}
            size={13}
            strokeWidth={1.9}
            className={meta.colorClass}
          />
          <span className="dock-clip-app">{masked ? t('sensitive.masked') : appLabel}</span>
          <span className="dock-clip-meta">
            {item.pinned ? (
              <HugeiconsIcon
                icon={PinIcon}
                size={12}
                strokeWidth={1.9}
                className="dock-clip-pin-icon"
              />
            ) : null}
            {relTime ? <span className="dock-clip-time">{relTime}</span> : null}
          </span>
        </div>
        <div className="dock-clip-body">
          <DockClipBody item={item} masked={masked} />
        </div>
      </button>
      <div className="dock-clip-actions">
        <NativeButton
          type="button"
          size="icon"
          variant="ghost"
          className="dock-chip-btn"
          title={t('dock.copy')}
          aria-label={t('dock.copy')}
          disabled={busy}
          onClick={() => {
            onPaste(item.id, false, true)
          }}
        >
          <HugeiconsIcon icon={Copy01Icon} size={14} strokeWidth={1.9} />
        </NativeButton>
        <NativeButton
          type="button"
          size="icon"
          variant="ghost"
          className="dock-chip-btn"
          title={t('dock.' + (item.pinned ? 'unpin' : 'pin'))}
          aria-label={t('dock.' + (item.pinned ? 'unpin' : 'pin'))}
          aria-pressed={item.pinned}
          disabled={busy}
          onClick={() => {
            onTogglePin(item.id, !item.pinned)
          }}
        >
          <HugeiconsIcon icon={PinIcon} size={14} strokeWidth={1.9} />
        </NativeButton>
      </div>
    </article>
  )
}

function DockClipBody({ item, masked }: { item: Clip; masked: boolean }) {
  const { t } = useTranslation()
  if (masked) {
    return <span className="dock-clip-masked">{t('dock.masked')}</span>
  }
  if (item.kind === 'color') {
    const color = item.previewText.trim()
    return (
      <div className="dock-clip-color">
        <span className="dock-clip-swatch" style={{ backgroundColor: color }} />
        <span className="dock-clip-code-val">{color}</span>
      </div>
    )
  }
  if (item.kind === 'image') {
    return (
      <div className="dock-clip-image">
        <img
          loading="lazy"
          src={clipThumbnailUrl(item.id)}
          alt=""
          onError={(event) => {
            event.currentTarget.hidden = true
          }}
        />
        <span className="dock-clip-image-info">
          {item.previewText ||
            (typeof item.totalSize === 'number' && item.totalSize > 0
              ? `${t('dock.image')} · ${formatBytes(item.totalSize)}`
              : t('dock.image'))}
        </span>
      </div>
    )
  }
  if (item.kind === 'code') {
    return <pre className="dock-clip-code">{item.previewText || t('dock.blank')}</pre>
  }
  if (item.kind === 'link') {
    const { domain, path } = parseLinkParts(item.previewText)
    return (
      <div className="dock-clip-link">
        <span className="dock-clip-link-domain">
          {domain || item.previewText || t('dock.blank')}
        </span>
        {path ? <span className="dock-clip-link-path">{path}</span> : null}
      </div>
    )
  }
  return <span className="dock-clip-text">{item.previewText || t('dock.blank')}</span>
}
