import type { Select as SelectParts } from '@base-ui/react/select'
import {
  ArrowDown01Icon,
  ColorPickerIcon,
  File01Icon,
  GridViewIcon,
  Image01Icon,
  Link01Icon,
  PinIcon,
  SourceCodeIcon,
  TextFontIcon,
  TextIcon,
  Tick02Icon,
} from '@hugeicons/core-free-icons'
import { HugeiconsIcon, type IconSvgElement } from '@hugeicons/react'
import { useEffect, useRef, useState, type ReactNode } from 'react'

import { GlassSelect } from '@/components/glass'
import { isImeComposing } from '@/lib/time'
import type { FilterKey } from '@/stores/query'

import './kind-select.css'

const icons: Record<FilterKey, IconSvgElement> = {
  all: GridViewIcon,
  text: TextIcon,
  link: Link01Icon,
  image: Image01Icon,
  code: SourceCodeIcon,
  files: File01Icon,
  rich_text: TextFontIcon,
  color: ColorPickerIcon,
  pinned: PinIcon,
}

interface LightKindSelectProps<T extends string = FilterKey> {
  value: T
  items: { value: T; label: string }[]
  label: string
  onChange: (value: string) => void
  onPick?: () => void
  renderIcon?: (value: T) => ReactNode
  disabled?: boolean
}

function KindIcon({ kind }: { kind: FilterKey }) {
  return <HugeiconsIcon icon={icons[kind]} strokeWidth={1.9} aria-hidden="true" />
}

export function LightKindSelect(props: LightKindSelectProps) {
  return <LightSelect {...props} renderIcon={(value) => <KindIcon kind={value} />} />
}

export function LightSelect<T extends string>({
  value,
  items,
  label,
  onChange,
  onPick,
  renderIcon,
  disabled,
}: LightKindSelectProps<T>) {
  const actions = useRef<SelectParts.Root.Actions>(null)
  const [Select, setSelect] = useState<typeof SelectParts | null>()
  const [pendingOpen, setPendingOpen] = useState(false)
  const picked = useRef(false)

  useEffect(() => {
    // 仅在进入列表时按需加载。加载期间保持同一视觉和点击意图，不闪回系统下拉框。
    let alive = true
    void import('@base-ui/react/select').then(
      (parts) => {
        if (alive) setSelect(parts.Select)
      },
      () => {
        if (!alive) return
        console.warn('Unable to load list filter; using system select')
        setSelect(null)
      },
    )
    // 浮层不随常驻 WebView 卸载，切换窗口或收起面板时主动关掉。
    const close = () => {
      setPendingOpen(false)
      actions.current?.close()
    }
    window.addEventListener('blur', close)
    document.addEventListener('visibilitychange', close)
    return () => {
      alive = false
      window.removeEventListener('blur', close)
      document.removeEventListener('visibilitychange', close)
    }
  }, [])

  if (Select === null) return <GlassSelect {...{ label, value, items, onChange, disabled }} />
  const face = (
    <>
      {renderIcon?.(value)}
      <span data-slot="select-value">{items.find((item) => item.value === value)?.label}</span>
      <HugeiconsIcon icon={ArrowDown01Icon} strokeWidth={1.9} aria-hidden="true" />
    </>
  )
  if (!Select) {
    return (
      <div className="lg-select">
        <button
          type="button"
          className="panel-kind-trigger"
          role="combobox"
          aria-label={label}
          aria-expanded={false}
          aria-busy="true"
          disabled={disabled}
          onPointerDown={(e) => {
            if (e.button === 0) setPendingOpen(true)
          }}
          onClick={() => {
            setPendingOpen(true)
          }}
          onKeyDown={(event) => {
            if (!isImeComposing(event.nativeEvent) && ['ArrowUp', 'ArrowDown'].includes(event.key))
              setPendingOpen(true)
          }}
        >
          {face}
        </button>
      </div>
    )
  }
  return (
    <div
      className="lg-select"
      onKeyDownCapture={(event) => {
        if (isImeComposing(event.nativeEvent)) event.stopPropagation()
      }}
    >
      <Select.Root
        actionsRef={actions}
        disabled={disabled}
        defaultOpen={pendingOpen}
        items={items}
        value={value}
        onValueChange={(next) => {
          if (next !== null) onChange(next)
        }}
        onOpenChange={(open, details) => {
          picked.current = !open && details.reason === 'item-press'
        }}
      >
        <Select.Trigger className="panel-kind-trigger" aria-label={label}>
          {face}
        </Select.Trigger>
        <Select.Portal>
          <Select.Positioner
            align="end"
            alignItemWithTrigger={false}
            className="panel-kind-positioner"
          >
            <Select.Popup
              className="panel-kind-menu"
              data-glass-popup=""
              finalFocus={() => {
                if (!document.hasFocus()) return false
                if (!picked.current || !onPick) return true
                onPick()
                return false
              }}
            >
              <Select.List aria-label={label}>
                {items.map((item) => (
                  <Select.Item key={item.value} value={item.value} label={item.label}>
                    {renderIcon?.(item.value)}
                    <Select.ItemText>{item.label}</Select.ItemText>
                    <Select.ItemIndicator className="panel-kind-indicator">
                      <HugeiconsIcon icon={Tick02Icon} strokeWidth={1.9} aria-hidden="true" />
                    </Select.ItemIndicator>
                  </Select.Item>
                ))}
              </Select.List>
            </Select.Popup>
          </Select.Positioner>
        </Select.Portal>
      </Select.Root>
    </div>
  )
}
