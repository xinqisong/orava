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
  ShieldOffIcon,
  ViewIcon,
  ViewOffSlashIcon,
} from '@hugeicons/core-free-icons'
import { HugeiconsIcon, type IconSvgElement } from '@hugeicons/react'
import { useEffect, useReducer, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton, GlassCard } from '@/components/glass'
import type { ClipKindDto, ClipSummaryDto_Serialize } from '@/lib/ipc'
import { clipImageUrl, clipThumbnailUrl } from '@/features/clips/clipImageUrl'
import { INITIAL_IMAGE_LOAD_STATE, imageLoadReducer } from '@/features/clips/imageReload'
import { useClipsStore } from '@/stores/clips'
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
  showSensitivePreviews: boolean
  clip: ClipSummaryDto_Serialize
  index: number
  selected: boolean
  onSelect: () => void
  onPaste: (plainTextOnly: boolean) => void
  onCopy: () => void
  onTogglePin: () => void
  onDelete: () => void
  onMask: () => void
  onReveal: () => void
  onUnmark: () => void
}

export function ClipCard({
  list,
  showSensitivePreviews,
  clip,
  index,
  selected,
  onSelect,
  onPaste,
  onCopy,
  onTogglePin,
  onDelete,
  onMask,
  onReveal,
  onUnmark,
}: ClipCardProps) {
  const { t, i18n } = useTranslation()
  const [hovered, setHovered] = useState(false)
  const meta = KIND_META[clip.kind]
  const appLabel =
    formatAppLabel(clip.sourceApp?.split(/[\\/]/).pop() ?? null) ?? t('card.unknownApp')
  const relTime = formatRelativeTime(clip.sortAtMs, i18n.language)
  const kind = t(`kind.${clip.kind}`)
  const picture = clip.kind === 'image'
  const concealed = clip.sensitive && (!showSensitivePreviews || (!picture && !clip.previewText))
  const maskedLabel = t(picture ? 'sensitive.imageMasked' : 'sensitive.masked')
  const shown = clip.sensitive && !concealed
  const viewLabel = t(
    picture
      ? 'sensitive.viewImage'
      : showSensitivePreviews
        ? 'sensitive.viewFull'
        : 'sensitive.view',
  )
  const canMask =
    clip.sensitive ||
    clip.kind === 'text' ||
    clip.kind === 'link' ||
    clip.kind === 'code' ||
    picture
  const shortcut = index < 9 ? `${modKeyLabel()}${String(index + 1)}` : null

  return (
    <GlassCard surface="clip" className="clip-glass" selected={selected}>
      <div
        className="clip-front"
        data-glass-skip=""
        data-can-mask={canMask}
        data-sensitive={clip.sensitive}
        data-sensitive-preview={shown}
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
          aria-label={
            concealed || (picture && clip.sensitive)
              ? maskedLabel
              : [kind, appLabel, relTime, clip.previewText.slice(0, 100)].filter(Boolean).join(', ')
          }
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
                {picture && !clip.sensitive ? (
                  <ImagePreview id={clip.id} compact />
                ) : (
                  <HugeiconsIcon
                    icon={meta.icon}
                    size={18}
                    strokeWidth={1.9}
                    className={meta.colorClass}
                  />
                )}
              </span>
              <div className="clip-row-copy">
                <p className="clip-row-text" data-code={clip.kind === 'code'}>
                  {concealed
                    ? maskedLabel
                    : picture
                      ? clip.sensitive
                        ? maskedLabel
                        : kind
                      : clip.previewText.trim() || kind}
                </p>
                <p className="clip-row-caption">
                  {(clip.sensitive ? [kind, relTime] : [kind, appLabel, relTime])
                    .filter(Boolean)
                    .join(' · ')}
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
                {!clip.sensitive && clip.sourceApp ? <SourceBadge name={appLabel} /> : null}
                <span className="clip-app">{clip.sensitive ? maskedLabel : appLabel}</span>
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
                {!concealed ? (
                  picture ? (
                    <ImagePreview
                      key={String(clip.sensitive)}
                      id={clip.id}
                      ordinarySize={clip.sensitive ? undefined : (clip.totalSize ?? undefined)}
                    />
                  ) : (
                    <CardBody clip={clip} />
                  )
                ) : null}
              </div>
              <div className="clip-foot">
                <span className="truncate">
                  {kind}
                  {relTime ? ` · ${relTime}` : ''}
                </span>
                {shortcut && !shown ? <kbd className="panel-key">{shortcut}</kbd> : null}
              </div>
            </>
          )}
        </div>
        {clip.sensitive ? (
          <GlassButton
            type="button"
            className="clip-sensitive-view"
            size={list ? 'icon' : 'sm'}
            variant="secondary"
            aria-label={viewLabel}
            title={viewLabel}
            tabIndex={selected ? 0 : -1}
            data-sensitive-action=""
            onClick={(event) => {
              if (event.detail <= 1) onReveal()
            }}
          >
            {list && shown && picture ? (
              <ImagePreview id={clip.id} compact />
            ) : (
              <HugeiconsIcon
                icon={showSensitivePreviews ? ViewIcon : ViewOffSlashIcon}
                size={16}
                strokeWidth={1.9}
                aria-hidden="true"
              />
            )}
            {!list ? <span>{viewLabel}</span> : null}
          </GlassButton>
        ) : null}
        {/* 动作与 option 同级，不参与整卡粘贴；只为选中或悬停的卡实例化按钮。 */}
        {hovered || selected ? (
          <div className="clip-actions" role="group" aria-label={kind}>
            {[
              ...(canMask
                ? [
                    {
                      icon: clip.sensitive ? ShieldOffIcon : ViewOffSlashIcon,
                      label: t(clip.sensitive ? 'sensitive.unmark' : 'sensitive.mark'),
                      action: clip.sensitive ? onUnmark : onMask,
                      sensitive: !clip.sensitive,
                    },
                  ]
                : []),
              {
                icon: PinIcon,
                label: clip.pinned ? t('card.unpin') : t('card.pin'),
                action: onTogglePin,
              },
              { icon: Copy01Icon, label: t('card.copy'), action: onCopy },
              { icon: Delete02Icon, label: t('card.delete'), action: onDelete },
            ].map(({ icon, label, action, ...metadata }) => (
              <GlassButton
                key={label}
                type="button"
                size="icon"
                variant="ghost"
                title={label}
                aria-label={label}
                tabIndex={selected ? 0 : -1}
                data-sensitive-action={
                  'sensitive' in metadata && metadata.sensitive ? '' : undefined
                }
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

function ImagePreview({
  id,
  compact = false,
  ordinarySize,
}: {
  id: string
  compact?: boolean
  ordinarySize?: number
}) {
  const { t } = useTranslation()
  const holder = useRef<HTMLSpanElement>(null)
  const [loadState, dispatch] = useReducer(imageLoadReducer, INITIAL_IMAGE_LOAD_STATE)
  const [dimensions, setDimensions] = useState('')
  const imageRevision = useClipsStore((s) => s.imageRevisionById[id] ?? 0)
  const prevRef = useRef({ id, revision: imageRevision })
  const hasThumbnailRequest =
    compact && '__ORAVA_COMPACT_PREVIEWS__' in window && !loadState.fallbackToFull

  // 远端图片附件落盘后仅定向重置当前卡片的失败状态并递增 key 重试加载，不重刷整表
  useEffect(() => {
    if (prevRef.current.id !== id) {
      prevRef.current = { id, revision: imageRevision }
      return
    }
    if (prevRef.current.revision === imageRevision) return
    prevRef.current.revision = imageRevision
    dispatch({ type: 'blob_arrived' })
  }, [id, imageRevision])

  // Mount only when the card may display pixels. No detail, hash or file path crosses IPC.
  useEffect(() => {
    const element = holder.current
    if (!element) return
    let active = true
    dispatch({ type: 'reset' })
    const observer = new IntersectionObserver((entries) => {
      if (!active || document.hidden || !entries.some((entry) => entry.isIntersecting)) return
      observer.disconnect()
      dispatch({ type: 'intersect' })
    })
    // 保留列表元数据与选择位置，不让隐藏的 WebView 解码新图片或持有原图节点。
    const onVisibilityChange = () => {
      if (document.hidden) {
        observer.disconnect()
        dispatch({ type: 'hide' })
      } else {
        dispatch({ type: 'show' })
        observer.observe(element)
      }
    }
    onVisibilityChange()
    document.addEventListener('visibilitychange', onVisibilityChange)
    return () => {
      active = false
      document.removeEventListener('visibilitychange', onVisibilityChange)
      observer.disconnect()
    }
  }, [id])

  return (
    <span ref={holder} className="clip-media" data-image-thumbnail={compact} data-glass-skip="">
      <span className="clip-image-visual">
        {!loadState.ready ? (
          <span className="clip-image-placeholder">
            <HugeiconsIcon
              icon={Image01Icon}
              size={compact ? 16 : 22}
              strokeWidth={1.9}
              aria-hidden="true"
            />
            {!compact ? t('card.imagePlaceholder') : null}
          </span>
        ) : null}
        {loadState.requested && !loadState.failed ? (
          <img
            key={`${id}-${String(loadState.attempt)}-${String(loadState.fallbackToFull)}`}
            src={hasThumbnailRequest ? clipThumbnailUrl(id) : clipImageUrl(id)}
            draggable={false}
            alt={t('card.imagePlaceholder')}
            referrerPolicy="no-referrer"
            decoding="async"
            data-ready={loadState.ready}
            onLoad={({ currentTarget: img }) => {
              void img
                .decode()
                .then(() => {
                  if (!img.isConnected || document.hidden) return
                  dispatch({ type: 'load_ok' })
                  if (ordinarySize !== undefined)
                    setDimensions(String(img.naturalWidth) + ' × ' + String(img.naturalHeight))
                })
                .catch(() => {
                  if (img.isConnected && !document.hidden)
                    dispatch({ type: 'load_error', canFallback: false })
                })
            }}
            onError={() => {
              // An older Dev host has no /thumb route; retry the same permissioned image URL.
              if (hasThumbnailRequest && !document.hidden) {
                dispatch({ type: 'load_error', canFallback: true })
                return
              }
              dispatch({ type: 'load_error', canFallback: false })
              setDimensions('')
            }}
          />
        ) : null}
      </span>
      {!compact && ordinarySize !== undefined ? (
        <span className="truncate">{dimensions || formatBytes(ordinarySize)}</span>
      ) : null}
    </span>
  )
}
