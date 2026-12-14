import {
  Copy01Icon,
  Delete02Icon,
  File01Icon,
  Image01Icon,
  Link01Icon,
  ColorPickerIcon,
  Tick02Icon,
  PinIcon,
  SourceCodeIcon,
  TextFontIcon,
  TextIcon,
} from '@hugeicons/core-free-icons'
import { HugeiconsIcon, type IconSvgElement } from '@hugeicons/react'
import { useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton, GlassCard } from '@/components/glass'
import { commands, type ClipKindDto, type ClipSummaryDto_Serialize } from '@/lib/ipc'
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
  color: { icon: ColorPickerIcon, colorClass: 'text-accent' },
}

interface ClipCardProps {
  list: boolean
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
  list,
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
  const [hovered, setHovered] = useState(false)
  const meta = KIND_META[clip.kind]
  const appLabel =
    formatAppLabel(clip.sourceApp?.split(/[\\/]/).pop() ?? null) ?? t('card.unknownApp')
  const relTime = formatRelativeTime(clip.sortAtMs, i18n.language)
  const kind = t(`kind.${clip.kind}`)
  const shortcut = index < 9 ? `${modKeyLabel()}${String(index + 1)}` : null

  return (
    <GlassCard surface="clip" className="clip-glass" selected={selected}>
      <div
        className="clip-front"
        data-glass-skip=""
        onPointerEnter={() => {
          setHovered(true)
        }}
        onPointerLeave={() => {
          setHovered(false)
        }}
      >
        <div
          role="option"
          id={`clip-option-${String(index)}`}
          aria-selected={selected}
          aria-label={[kind, appLabel, relTime, clip.previewText.slice(0, 100)]
            .filter(Boolean)
            .join(', ')}
          onClick={(event) => {
            event.currentTarget
              .closest<HTMLElement>('[role="listbox"]')
              ?.focus({ preventScroll: true })
            onSelect()
          }}
          onDoubleClick={() => {
            onPaste(false)
          }}
          className="clip-card"
        >
          {list ? (
            <>
              <span className="clip-row-icon">
                <HugeiconsIcon
                  icon={meta.icon}
                  size={18}
                  strokeWidth={1.9}
                  className={meta.colorClass}
                />
              </span>
              <div className="clip-row-copy">
                <p className="clip-row-text" data-code={clip.kind === 'code'}>
                  {clip.previewText.trim() || kind}
                </p>
                <p className="clip-row-caption">
                  {[kind, appLabel, relTime].filter(Boolean).join(' · ')}
                </p>
              </div>
              <div className="clip-row-end">
                {clip.pinned ? <HugeiconsIcon icon={PinIcon} size={14} strokeWidth={1.9} /> : null}
                {shortcut ? <kbd className="panel-key">{shortcut}</kbd> : null}
              </div>
            </>
          ) : (
            <>
              <div className="clip-head">
                <HugeiconsIcon
                  icon={meta.icon}
                  size={14}
                  strokeWidth={1.9}
                  className={meta.colorClass}
                />
                {clip.sourceApp ? <SourceBadge name={appLabel} /> : null}
                <span className="clip-app">{appLabel}</span>
                <span className="clip-badges">
                  {clip.pinned ? (
                    <HugeiconsIcon icon={PinIcon} size={14} strokeWidth={1.9} />
                  ) : null}
                  {selected ? (
                    <span className="clip-check">
                      <HugeiconsIcon icon={Tick02Icon} size={12} strokeWidth={1.9} />
                    </span>
                  ) : null}
                </span>
              </div>
              <div className="clip-body">
                <CardBody clip={clip} />
              </div>
              <div className="clip-foot">
                <span className="truncate">
                  {kind}
                  {relTime ? ` · ${relTime}` : ''}
                </span>
                {shortcut ? <kbd className="panel-key">{shortcut}</kbd> : null}
              </div>
            </>
          )}
        </div>
        {/* 动作与 option 同级，不参与整卡粘贴；只为选中或悬停的卡实例化按钮。 */}
        {hovered || selected ? (
          <div className="clip-actions" role="group" aria-label={kind}>
            {[
              {
                icon: PinIcon,
                label: clip.pinned ? t('card.unpin') : t('card.pin'),
                action: onTogglePin,
              },
              { icon: Copy01Icon, label: t('card.copy'), action: onCopy },
              { icon: Delete02Icon, label: t('card.delete'), action: onDelete },
            ].map(({ icon, label, action }) => (
              <GlassButton
                key={label}
                type="button"
                size="icon"
                variant="ghost"
                title={label}
                aria-label={label}
                tabIndex={selected ? 0 : -1}
                onClick={action}
              >
                <HugeiconsIcon icon={icon} size={14} strokeWidth={1.9} />
              </GlassButton>
            ))}
          </div>
        ) : null}
      </div>
    </GlassCard>
  )
}

function SourceBadge({ name }: { name: string }) {
  const app = name.toLowerCase()
  const tone = /edge|chrome|firefox|safari|browser/.test(app)
    ? 'browser'
    : /note|记事|备忘/.test(app)
      ? 'note'
      : /screenshot|snip|截图/.test(app)
        ? 'image'
        : /figma|sketch/.test(app)
          ? 'design'
          : /word|office|writer/.test(app)
            ? 'doc'
            : 'other'
  const initial = app === 'winword' ? 'W' : (Array.from(name)[0] ?? '').toUpperCase()
  return (
    <span className="clip-source" data-tone={tone} aria-hidden="true">
      {initial}
    </span>
  )
}

function CardBody({ clip }: { clip: ClipSummaryDto_Serialize }) {
  const { t } = useTranslation()
  if (clip.kind === 'image') {
    return <ImagePreview clip={clip} />
  }

  if (clip.kind === 'color') {
    const color = clip.previewText.trim()
    return (
      <div className="clip-media">
        <div className="clip-swatch" style={{ backgroundColor: color }} />
        <strong className="clip-value truncate">{color}</strong>
      </div>
    )
  }

  if (clip.kind === 'link') {
    const { domain, path } = parseLinkParts(clip.previewText)
    return (
      <div className="clip-link">
        <strong className="clip-title truncate">{domain}</strong>
        {path ? <span className="line-clamp-3 break-all">{path}</span> : null}
      </div>
    )
  }

  if (clip.kind === 'files') {
    const names = clip.previewText
      .split(/\r?\n/)
      .filter(Boolean)
      .map((line) => line.split(/[\\/]/).pop())
    return (
      <>
        <strong className="clip-title truncate">
          {t('card.filesCount', { count: names.length })}
        </strong>
        {names.slice(0, 3).map((name, index) => (
          <div className="clip-file" key={index}>
            <HugeiconsIcon
              icon={File01Icon}
              size={14}
              strokeWidth={1.9}
              className="text-kind-file"
            />
            <span className="truncate">{name}</span>
          </div>
        ))}
      </>
    )
  }

  if (clip.kind === 'code') {
    return <pre className="clip-code orava-card-fade">{clip.previewText}</pre>
  }

  const [first, ...rest] = clip.previewText.split(/\r?\n/)
  if (first && rest.length > 0 && first.length <= 36) {
    return (
      <>
        <strong className="clip-title truncate">{first}</strong>
        {rest.slice(0, 4).map((line, index) => {
          const task = /^\s*(?:[-*]\s+)?\[([ xX])\]\s+(.+)$/.exec(line)
          return task ? (
            <div key={index} className="clip-task">
              <span className="clip-checkbox">
                {task[1] !== ' ' ? (
                  <HugeiconsIcon icon={Tick02Icon} size={10} strokeWidth={1.9} />
                ) : null}
              </span>
              <span className="truncate">{task[2]}</span>
            </div>
          ) : (
            <p key={index} className="whitespace-pre-wrap">
              {line}
            </p>
          )
        })}
      </>
    )
  }
  return <p className="orava-card-fade h-full whitespace-pre-wrap">{clip.previewText}</p>
}

function ImagePreview({ clip }: { clip: ClipSummaryDto_Serialize }) {
  const { t } = useTranslation()
  const holder = useRef<HTMLDivElement>(null)
  const [image, setImage] = useState<{ src: string; format: string } | null>(null)
  const [size, setSize] = useState('')

  // 只为滚入视口的图片请求详情。只接受本机协议的哈希路径，不加载剪贴板中的任意 URL。
  useEffect(() => {
    const element = holder.current
    if (!element) return
    let active = true
    const observer = new IntersectionObserver((entries) => {
      if (!entries.some((entry) => entry.isIntersecting)) return
      observer.disconnect()
      void commands
        .clipsGet(clip.id)
        .then(({ imageBlobHash: hash, imageMime }) => {
          if (!active || !hash || !/^[\da-f]{64}$/i.test(hash)) return
          const base = /Windows/i.test(navigator.userAgent)
            ? 'http://orava.localhost/blob/'
            : 'orava://blob/'
          setImage({ src: base + hash, format: imageMime?.split('/')[1]?.toUpperCase() ?? '' })
        })
        .catch(() => {
          // 已删除或尚未同步的 Blob 仍显示类型和大小。
        })
    })
    observer.observe(element)
    return () => {
      active = false
      observer.disconnect()
    }
  }, [clip.id])

  return (
    <div ref={holder} className="clip-media">
      {image ? (
        <img
          src={image.src}
          draggable={false}
          alt={t('card.imagePlaceholder')}
          decoding="async"
          onLoad={({ currentTarget }) => {
            setSize(
              `${String(currentTarget.naturalWidth)} × ${String(currentTarget.naturalHeight)}`,
            )
          }}
          onError={() => {
            setImage(null)
          }}
        />
      ) : (
        <div className="clip-image-placeholder">
          <HugeiconsIcon
            icon={Image01Icon}
            size={24}
            strokeWidth={1.9}
            className="text-kind-image"
          />
          {t('card.imagePlaceholder')}
        </div>
      )}
      <span className="truncate">
        {image && size
          ? [size, image.format].filter(Boolean).join(' · ')
          : formatBytes(clip.totalSize)}
      </span>
    </div>
  )
}
