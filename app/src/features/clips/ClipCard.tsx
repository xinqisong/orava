import {
  Copy01Icon,
  Delete02Icon,
  File01Icon,
  Image01Icon,
  Link01Icon,
  PaintBoardIcon,
  PinIcon,
  SourceCodeIcon,
  TextFontIcon,
  TextIcon,
} from '@hugeicons/core-free-icons'
import { HugeiconsIcon, type IconSvgElement } from '@hugeicons/react'
import type { TFunction } from 'i18next'
import { useTranslation } from 'react-i18next'

import { cn } from '@/lib/cn'
import type { ClipKindDto, ClipSummaryDto_Serialize } from '@/lib/ipc'
import {
  formatAppLabel,
  formatBytes,
  formatRelativeTime,
  modKeyLabel,
  parseLinkParts,
} from '@/lib/time'

const KIND_META: Record<ClipKindDto, { icon: IconSvgElement; colorClass: string }> = {
  text: { icon: TextIcon, colorClass: 'text-kind-text' },
  rich_text: { icon: TextFontIcon, colorClass: 'text-kind-rich' },
  link: { icon: Link01Icon, colorClass: 'text-kind-link' },
  code: { icon: SourceCodeIcon, colorClass: 'text-kind-code' },
  image: { icon: Image01Icon, colorClass: 'text-kind-image' },
  files: { icon: File01Icon, colorClass: 'text-kind-file' },
  color: { icon: PaintBoardIcon, colorClass: 'text-accent' },
}

interface ClipCardProps {
  clip: ClipSummaryDto_Serialize
  index: number
  selected: boolean
  onSelect: () => void
  onPaste: (plainTextOnly: boolean) => void
  onCopy: () => void
  onTogglePin: () => void
  onDelete: () => void
}

export function ClipCard({
  clip,
  index,
  selected,
  onSelect,
  onPaste,
  onCopy,
  onTogglePin,
  onDelete,
}: ClipCardProps) {
  const { t, i18n } = useTranslation()
  const meta = KIND_META[clip.kind]
  const appLabel = formatAppLabel(clip.sourceApp) ?? t('card.unknownApp')
  const relTime = formatRelativeTime(clip.sortAtMs, i18n.language)
  const shortcutNum = index < 9 ? `${modKeyLabel()}${String(index + 1)}` : null

  return (
    <div
      role="option"
      aria-selected={selected}
      tabIndex={selected ? 0 : -1}
      onClick={onSelect}
      onDoubleClick={() => {
        onPaste(false)
      }}
      className={cn(
        'group relative flex h-[var(--card-h)] w-[var(--card-w)] shrink-0 cursor-pointer flex-col overflow-hidden rounded-[var(--radius-card)] border bg-surface-card p-[var(--space-3)] transition-[transform,box-shadow,background-color,border-color] duration-[var(--duration-instant)] ease-[var(--ease-standard)] select-none',
        selected
          ? '-translate-y-1 border-accent shadow-elevation-card-selected ring-2 ring-accent/80'
          : 'border-border-subtle shadow-elevation-card hover:-translate-y-0.5 hover:border-border-strong hover:bg-surface-card-hover hover:shadow-elevation-card-hover',
      )}
    >
      {/* 卡片头部 28px：类型图标 + 来源应用 + 悬浮快捷操作 */}
      <div className="mb-[var(--space-2)] flex h-6 shrink-0 items-center justify-between gap-[var(--space-1)]">
        <div className="flex min-w-0 items-center gap-1.5">
          <HugeiconsIcon
            icon={meta.icon}
            size={14}
            strokeWidth={1.9}
            className={cn('shrink-0', meta.colorClass)}
          />
          <span className="truncate text-[length:var(--text-sm)] leading-[var(--leading-sm)] font-medium text-text-secondary">
            {appLabel}
          </span>
        </div>

        <div className="flex shrink-0 items-center gap-0.5">
          <button
            type="button"
            title={clip.pinned ? t('card.unpin') : t('card.pin')}
            aria-label={clip.pinned ? t('card.unpin') : t('card.pin')}
            onClick={(e) => {
              e.stopPropagation()
              onTogglePin()
            }}
            className={cn(
              'flex size-6 cursor-pointer items-center justify-center rounded-[6px] transition-opacity duration-[var(--duration-instant)] hover:bg-surface-control',
              clip.pinned
                ? 'text-accent opacity-100'
                : 'text-text-tertiary opacity-0 group-hover:opacity-100 focus-visible:opacity-100',
            )}
          >
            <HugeiconsIcon icon={PinIcon} size={13} strokeWidth={1.9} />
          </button>

          <button
            type="button"
            title={t('card.copy')}
            aria-label={t('card.copy')}
            onClick={(e) => {
              e.stopPropagation()
              onCopy()
            }}
            className="flex size-6 cursor-pointer items-center justify-center rounded-[6px] text-text-tertiary opacity-0 transition-opacity duration-[var(--duration-instant)] group-hover:opacity-100 hover:bg-surface-control hover:text-text-primary focus-visible:opacity-100"
          >
            <HugeiconsIcon icon={Copy01Icon} size={13} strokeWidth={1.9} />
          </button>

          <button
            type="button"
            title={t('card.delete')}
            aria-label={t('card.delete')}
            onClick={(e) => {
              e.stopPropagation()
              onDelete()
            }}
            className="flex size-6 cursor-pointer items-center justify-center rounded-[6px] text-text-tertiary opacity-0 transition-opacity duration-[var(--duration-instant)] group-hover:opacity-100 hover:bg-surface-control hover:text-danger focus-visible:opacity-100"
          >
            <HugeiconsIcon icon={Delete02Icon} size={13} strokeWidth={1.9} />
          </button>
        </div>
      </div>

      {/* 内容预览区：按类型渲染 */}
      <div className="min-h-0 flex-1 overflow-hidden">
        <CardBody clip={clip} />
      </div>

      {/* 卡片底部 22px：元信息 + 相对时间 + 快捷序号 */}
      <div className="mt-[var(--space-2)] flex h-5 shrink-0 items-center justify-between gap-[var(--space-2)] border-t border-border-subtle pt-1 text-[length:var(--text-xs)] leading-[var(--leading-xs)] text-text-tertiary">
        <div className="flex min-w-0 items-center gap-1.5 truncate">
          <span>{formatCardMeta(clip, t)}</span>
          {relTime ? (
            <>
              <span aria-hidden="true">·</span>
              <span className="truncate">{relTime}</span>
            </>
          ) : null}
        </div>
        {shortcutNum ? (
          <kbd
            className={cn(
              'shrink-0 rounded-[4px] px-1 py-0.5 font-mono text-[length:var(--text-xs)] leading-none',
              selected ? 'bg-accent-soft text-accent' : 'bg-surface-control text-text-tertiary',
            )}
          >
            {shortcutNum}
          </kbd>
        ) : null}
      </div>
    </div>
  )
}

function CardBody({ clip }: { clip: ClipSummaryDto_Serialize }) {
  const { t } = useTranslation()

  if (clip.kind === 'color') {
    const colorValue = clip.previewText.trim()
    return (
      <div className="flex h-full flex-col gap-[var(--space-2)]">
        <div
          className="h-24 w-full rounded-[var(--radius-control)] border border-border-subtle"
          style={{ backgroundColor: colorValue }}
        />
        <span className="truncate font-mono text-[length:var(--text-md)] leading-[var(--leading-md)] font-semibold text-text-primary">
          {colorValue}
        </span>
      </div>
    )
  }

  if (clip.kind === 'link') {
    const { domain, path } = parseLinkParts(clip.previewText)
    return (
      <div className="flex h-full flex-col justify-center gap-[var(--space-1)]">
        <span className="truncate text-[length:var(--text-md)] leading-[var(--leading-md)] font-medium text-text-primary">
          {domain}
        </span>
        {path ? (
          <span className="line-clamp-3 text-[length:var(--text-sm)] leading-[var(--leading-sm)] break-all text-text-secondary">
            {path}
          </span>
        ) : null}
      </div>
    )
  }

  if (clip.kind === 'image') {
    return (
      <div className="flex h-full flex-col items-center justify-center gap-[var(--space-2)] rounded-[var(--radius-control)] bg-surface-control text-text-secondary">
        <HugeiconsIcon icon={Image01Icon} size={28} strokeWidth={1.9} className="text-kind-image" />
        <span className="text-[length:var(--text-sm)] font-medium text-text-primary">
          {t('card.imagePlaceholder')}
        </span>
        <span className="font-mono text-[length:var(--text-xs)] text-text-tertiary">
          {formatBytes(clip.totalSize)}
        </span>
      </div>
    )
  }

  if (clip.kind === 'files') {
    const lines = clip.previewText
      .split('\n')
      .map((l) => l.trim())
      .filter(Boolean)
    return (
      <div className="flex h-full flex-col justify-center gap-1.5">
        <div className="flex items-center gap-1.5 text-kind-file">
          <HugeiconsIcon icon={File01Icon} size={18} strokeWidth={1.9} />
          <span className="text-[length:var(--text-sm)] font-medium text-text-primary">
            {t('card.filesCount', { count: lines.length })}
          </span>
        </div>
        <div className="flex flex-col gap-0.5 text-[length:var(--text-xs)] leading-[var(--leading-xs)] text-text-secondary">
          {lines.slice(0, 4).map((line) => {
            const name = line.split(/[\\/]/).pop() ?? line
            return (
              <span key={line} className="truncate">
                {name}
              </span>
            )
          })}
        </div>
      </div>
    )
  }

  return (
    <p className="orava-card-fade h-full overflow-hidden text-[length:var(--text-base)] leading-[var(--leading-base)] break-words whitespace-pre-wrap text-text-primary">
      {clip.previewText}
    </p>
  )
}

function formatCardMeta(clip: ClipSummaryDto_Serialize, t: TFunction): string {
  if (clip.kind === 'image') {
    return formatBytes(clip.totalSize)
  }
  if (clip.kind === 'files') {
    const count = clip.previewText.split('\n').filter(Boolean).length
    return t('card.filesCount', { count })
  }
  return t('card.chars', { count: clip.previewText.length })
}
