import {
  ArrowUpRight03Icon,
  Cancel01Icon,
  Copy01Icon,
  CropIcon,
  Cursor01Icon,
  DashedLine01Icon,
  EyeOffIcon,
  Grid3x3Icon,
  InformationCircleIcon,
  LaptopPhoneSyncIcon,
  MinusSignIcon,
  PencilIcon,
  PinIcon,
  RectangleHorizontalIcon,
  Redo02Icon,
  Undo02Icon,
} from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { type CSSProperties, useLayoutEffect, useRef } from 'react'
import {
  type AnnotationTool,
  type PixelRect,
  colorKeys,
  strokeWidth,
  mosaicSize,
  toolKeys,
  toolOrder,
} from './captureModel'
import { placeDock } from './captureGeometry'
import type { CaptureAction } from './screenshotIpc'

type Color = (typeof colorKeys)[number]
type Copy = ReturnType<typeof import('./screenshotCopy').screenshotCopy>['copy']
type Tool = AnnotationTool | 'move'
const icons = {
  move: Cursor01Icon,
  rect: RectangleHorizontalIcon,
  pen: PencilIcon,
  line: MinusSignIcon,
  dash: DashedLine01Icon,
  arrow: ArrowUpRight03Icon,
  mosaic: Grid3x3Icon,
  cover: EyeOffIcon,
  close: Cancel01Icon,
  undo: Undo02Icon,
  redo: Redo02Icon,
  copy: Copy01Icon,
  pin: PinIcon,
  history: LaptopPhoneSyncIcon,
  crop: CropIcon,
}
type Icon = keyof typeof icons

export function CaptureIcon({ name }: { name: Icon }) {
  return <HugeiconsIcon icon={icons[name]} size={18} strokeWidth={1.9} aria-hidden="true" />
}

type Props = {
  rect: PixelRect
  copy: Copy
  busy: boolean
  canUndo: boolean
  canRedo: boolean
  tool: Tool
  color: Color
  line: number
  mosaic: number
  onMosaic: (width: number) => void
  onTool: (tool: Tool) => void
  onLine: (width: number) => void
  onColor: (color: Color) => void
  onUndo: () => void
  onRedo: () => void
  onCancel: () => void
  onOutput: (action: CaptureAction) => void
}

export function CaptureChrome({
  rect,
  copy,
  busy,
  canUndo,
  canRedo,
  tool,
  color,
  line,
  mosaic,
  onMosaic,
  onTool,
  onLine,
  onColor,
  onUndo,
  onRedo,
  onCancel,
  onOutput,
}: Props) {
  const main = useRef<HTMLDivElement>(null)
  const options = useRef<HTMLDivElement>(null)
  const shell = useRef<HTMLElement>(null)
  const active = tool !== 'move' && tool !== 'cover'
  const isMosaic = tool === 'mosaic'
  const ranges = isMosaic ? mosaicSize : strokeWidth
  const value = isMosaic ? mosaic : line
  const changeValue = isMosaic ? onMosaic : onLine

  useLayoutEffect(() => {
    const bar = main.current,
      wrap = shell.current,
      menu = options.current
    if (!bar || !wrap) return
    const place = () => {
      const styles = getComputedStyle(wrap)
      const gap = parseFloat(styles.getPropertyValue('--capture-panel-gap'))
      const safe = parseFloat(styles.getPropertyValue('--capture-safe'))
      const size = { width: bar.offsetWidth, height: bar.offsetHeight }
      const sub = {
        width: menu?.offsetWidth ?? 0,
        height: Math.max(
          menu?.offsetHeight ?? 0,
          bar.offsetHeight - parseFloat(styles.getPropertyValue('--capture-inset')),
        ),
      }
      const dock = placeDock(rect, { width: innerWidth, height: innerHeight }, size, sub, gap, safe)

      const badge = wrap.parentElement?.querySelector('.capture-size')
      if (badge instanceof HTMLElement && badge.classList.contains('capture-size')) {
        const left = Math.max(safe, Math.min(rect.x, innerWidth - safe - badge.offsetWidth))
        const below = rect.y + rect.height + gap
        const above = rect.y - gap - badge.offsetHeight
        const clashing =
          dock.side === 'top' &&
          left + badge.offsetWidth + safe > dock.left &&
          left < dock.left + bar.offsetWidth + safe
        let x = left
        let y = above >= safe ? above : rect.y + gap
        if (clashing || (above < safe && rect.height < badge.offsetHeight + gap * 2)) {
          if (dock.side !== 'bottom' && below + badge.offsetHeight + safe <= innerHeight) y = below
          else if (rect.x > badge.offsetWidth + safe + gap) {
            x = rect.x - gap - badge.offsetWidth
            y = rect.y + gap
          } else if (rect.x + rect.width + gap + badge.offsetWidth + safe < innerWidth) {
            x = rect.x + rect.width + gap
            y = rect.y + gap
          } else {
            x = Math.max(safe, Math.min(left + gap, innerWidth - badge.offsetWidth - safe))
            y = rect.y + gap
          }
        }
        badge.style.setProperty('--badge-x', String(x) + 'px')
        badge.style.setProperty('--badge-y', String(y) + 'px')
      }
      wrap.dataset.dock = dock.side
      wrap.dataset.reverse = String(dock.reverse)
      wrap.style.left = String(dock.left) + 'px'
      wrap.style.top = String(dock.top) + 'px'
      if (menu) {
        const chosen = bar.querySelector<HTMLButtonElement>('button[aria-pressed=true]')
        const origin = chosen ? chosen.offsetLeft + chosen.offsetWidth / 2 : size.width / 2
        const x = Math.max(0, Math.min(size.width - sub.width, origin - sub.width / 2))
        menu.style.left = String(Math.round(x)) + 'px'
        menu.style.setProperty('--capture-caret', String(origin - x) + 'px')
      }
    }
    place()
    const observer = new ResizeObserver(place)
    observer.observe(bar)
    if (menu) observer.observe(menu)
    return () => {
      observer.disconnect()
      const badge = wrap.parentElement?.querySelector('.capture-size')
      if (badge instanceof HTMLElement && badge.classList.contains('capture-size')) {
        badge.style.removeProperty('--badge-x')
        badge.style.removeProperty('--badge-y')
      }
    }
  }, [rect, tool])

  function button(
    icon: Icon,
    label: string,
    key: string,
    action: () => void,
    extra: {
      disabled?: boolean
      pressed?: boolean
      keyName?: string
      title?: string
      output?: CaptureAction
    } = {},
  ) {
    const tip = extra.title ?? label
    return (
      <button
        type="button"
        key={icon}
        className="capture-button"
        disabled={busy || extra.disabled}
        aria-label={label}
        aria-keyshortcuts={extra.keyName ?? key}
        aria-pressed={extra.pressed}
        data-tool={extra.pressed !== undefined ? icon : undefined}
        data-command={icon}
        data-capture-action={extra.output}
        onClick={action}
      >
        <CaptureIcon name={icon} />
        {extra.output ? <span className="capture-label">{copy.short[extra.output]}</span> : null}
        <span aria-hidden="true" className="capture-tip">
          {tip}
          <kbd>{key.replace('Control', 'Ctrl')}</kbd>
        </span>
      </button>
    )
  }
  return (
    <section
      ref={shell}
      className="capture-chrome"
      aria-label={copy.edit}
      onPointerDown={(e) => {
        e.stopPropagation()
      }}
      onMouseDown={(e) => {
        e.preventDefault()
      }}
      onDoubleClick={(e) => {
        e.stopPropagation()
      }}
    >
      <div ref={main} className="capture-strip" role="group" aria-label={copy.edit}>
        {button(
          'move',
          copy.move,
          'V',
          () => {
            onTool('move')
          },
          { pressed: tool === 'move' },
        )}
        {toolOrder.map((value, index) =>
          button(
            value,
            copy.tools[value],
            toolKeys[index],
            () => {
              onTool(tool === value ? 'move' : value)
            },
            {
              pressed: tool === value,
              title: value === 'cover' ? copy.tools.cover + ' · ' + copy.coverHint : undefined,
            },
          ),
        )}
        <i className="capture-divider" aria-hidden="true" />
        {button('undo', copy.undo, 'Control+Z', onUndo, { disabled: !canUndo })}
        {button('redo', copy.redo, 'Control+Y', onRedo, { disabled: !canRedo })}
        <i className="capture-divider" aria-hidden="true" />
        {button(
          'pin',
          copy.actions.pin,
          'Control+T',
          () => {
            onOutput('pin')
          },
          { output: 'pin' },
        )}
        {button(
          'history',
          copy.actions.history,
          'Control+Enter',
          () => {
            onOutput('history')
          },
          { output: 'history', title: copy.historyHint },
        )}
        <i className="capture-divider" aria-hidden="true" />
        {button('close', copy.cancel, 'Escape', onCancel)}
        {button(
          'copy',
          copy.actions.clipboard,
          'Enter',
          () => {
            onOutput('clipboard')
          },
          { output: 'clipboard', keyName: 'Enter Control+C', title: copy.localHint },
        )}
      </div>
      {active ? (
        <div
          ref={options}
          className="capture-options capture-strip"
          role="group"
          aria-label={tool === 'mosaic' ? copy.pixels : copy.stroke}
        >
          <label className="capture-slider" data-slider={isMosaic ? 'mosaic' : 'stroke'}>
            {isMosaic ? (
              <span className="capture-slider-label">{copy.pixels}</span>
            ) : (
              <span
                className="capture-slider-mark"
                aria-hidden="true"
                style={{ '--capture-dot-size': String(value) + 'px' } as CSSProperties}
              />
            )}
            <input
              aria-label={isMosaic ? copy.pixels : copy.stroke}
              aria-valuetext={String(value) + ' px'}
              type="range"
              min={ranges.min}
              max={ranges.max}
              step={ranges.step}
              value={value}
              disabled={busy}
              style={
                {
                  '--capture-progress':
                    String((100 * (value - ranges.min)) / (ranges.max - ranges.min)) + '%',
                } as CSSProperties
              }
              onChange={(e) => {
                changeValue(e.currentTarget.valueAsNumber)
              }}
              onMouseDown={(e) => {
                e.stopPropagation()
              }}
            />
            <output>
              {value}
              <small>px</small>
            </output>
          </label>
          <i className="capture-divider" aria-hidden="true" />
          {tool === 'mosaic' ? (
            <span className="capture-info" tabIndex={0} aria-label={copy.mosaicHint}>
              <HugeiconsIcon
                icon={InformationCircleIcon}
                size={16}
                strokeWidth={1.9}
                aria-hidden="true"
              />
              <span aria-hidden="true" className="capture-tip">
                {copy.mosaicHint}
              </span>
            </span>
          ) : (
            colorKeys.map((value, index) => (
              <button
                type="button"
                className="capture-button capture-swatch"
                key={value}
                data-color={value}
                title={copy.colors[index]}
                aria-label={copy.colors[index]}
                disabled={busy}
                aria-pressed={color === value}
                style={{ '--swatch': 'var(--capture-' + value + ')' } as CSSProperties}
                onClick={() => {
                  onColor(value)
                }}
              >
                <span />
              </button>
            ))
          )}
        </div>
      ) : null}
    </section>
  )
}
