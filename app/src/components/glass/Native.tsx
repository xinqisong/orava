import { Search01Icon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { useRef } from 'react'

import type { CardProps, ButtonProps, ChoiceProps, InputProps, SwitchProps } from './props'
import { useLightLens } from './useLightLens'

export function NativeTabs({
  className,
  items,
  label,
  value,
  disabled,
  onChange,
  orientation,
}: ChoiceProps) {
  const enabled = items.filter((item) => !item.disabled)
  const current = enabled.find((item) => item.value === value) ?? enabled.at(0)
  const pressed = useRef<number | null>(null)
  const { track, preview, restore } = useLightLens(current?.value, orientation)
  return (
    <div
      className={['lg-tabs lg-dom', className].join(' ')}
      ref={track}
      role="radiogroup"
      aria-label={label}
      aria-orientation={orientation ?? 'horizontal'}
      onPointerDown={(e) => {
        if (
          disabled ||
          e.button !== 0 ||
          !e.isPrimary ||
          !(e.target instanceof Element) ||
          !e.target.closest('button:enabled')
        )
          return
        pressed.current = e.pointerId
        e.currentTarget.setPointerCapture(e.pointerId)
      }}
      onPointerMove={(e) => {
        if (pressed.current === e.pointerId) preview(e.clientX, e.clientY)
      }}
      onLostPointerCapture={() => {
        restore()
        pressed.current = null
      }}
      onPointerCancel={() => {
        restore()
        pressed.current = null
      }}
      onPointerUp={(e) => {
        if (pressed.current !== e.pointerId) return
        pressed.current = null
        restore()
        const option = document
          .elementFromPoint(e.clientX, e.clientY)
          ?.closest<HTMLButtonElement>('button:enabled')
        if (!option || !e.currentTarget.contains(option)) return
        option.focus({ preventScroll: true })
        if (option.value !== value) onChange(option.value)
      }}
      onKeyDown={(e) => {
        if (disabled || !enabled.length || !(e.target instanceof HTMLButtonElement)) return
        const target = e.target
        const i = enabled.findIndex((item) => item.value === target.value)
        let next: number
        switch (e.key) {
          case 'ArrowLeft':
          case 'ArrowUp':
            next = (i + enabled.length - 1) % enabled.length
            break
          case 'ArrowRight':
          case 'ArrowDown':
            next = (i + 1) % enabled.length
            break
          case 'Home':
            next = 0
            break
          case 'End':
            next = enabled.length - 1
            break
          default:
            return
        }
        e.preventDefault()
        const item = enabled[next]
        e.currentTarget
          .querySelectorAll<HTMLButtonElement>('button:enabled')
          .item(next)
          .focus({ preventScroll: orientation !== 'vertical' })
        if (item.value !== value) onChange(item.value)
      }}
    >
      {items.map((item) => (
        <button
          key={item.value}
          type="button"
          role="radio"
          disabled={disabled || item.disabled}
          aria-checked={item.value === value}
          value={item.value}
          tabIndex={item === current ? 0 : -1}
          onClick={(e) => {
            if (e.detail === 0 && item.value !== value) onChange(item.value)
          }}
        >
          {item.icon}
          {item.label}
        </button>
      ))}
    </div>
  )
}

export function NativeSelect({ className, items, label, value, disabled, onChange }: ChoiceProps) {
  return (
    <div className={['lg-select lg-dom', className].join(' ')}>
      <select
        aria-label={label}
        value={value ?? ''}
        disabled={disabled}
        onChange={(e) => {
          onChange(e.target.value)
        }}
      >
        <option value="" disabled hidden>
          {label}
        </option>
        {items.map((item) => (
          <option key={item.value} value={item.value} disabled={item.disabled}>
            {item.label}
          </option>
        ))}
      </select>
    </div>
  )
}

export function NativeSearch({
  className,
  label,
  value,
  inputRef,
  onChange,
  onKeyDown,
}: InputProps) {
  return (
    <div data-glass-skip="" className={['lg-search lg-dom', className].join(' ')}>
      <HugeiconsIcon icon={Search01Icon} size={16} strokeWidth={1.9} aria-hidden="true" />
      <input
        aria-label={label}
        placeholder={label}
        ref={inputRef}
        value={value}
        onChange={(e) => {
          onChange(e.currentTarget.value)
        }}
        onKeyDown={onKeyDown}
        autoComplete="off"
        spellCheck={false}
      />
    </div>
  )
}

export function NativeButton({
  className,
  variant = 'default',
  size = 'default',
  type = 'button',
  ...props
}: ButtonProps) {
  return (
    <button
      className={['lg-button lg-dom', className].join(' ')}
      data-size={size}
      data-variant={variant}
      type={type}
      {...props}
    />
  )
}

export function NativeCard({ className, children, selected, surface }: CardProps) {
  return (
    <div
      className={['lg-card lg-dom', 'lg-' + surface, className].join(' ')}
      data-selected={selected}
      data-glass-skip={surface === 'clip' ? '' : undefined}
    >
      {children}
    </div>
  )
}

export function NativeSwitch({ className, checked, disabled, label, onChange }: SwitchProps) {
  return (
    <button
      type="button"
      className={['lg-switch lg-dom', className].join(' ')}
      aria-label={label}
      role="switch"
      aria-checked={checked}
      disabled={disabled}
      onClick={() => {
        onChange(!checked)
      }}
    />
  )
}
