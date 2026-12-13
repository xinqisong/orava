import { useContext } from 'react'

import { NativeButton, NativeCard, NativeSelect, NativeSwitch, NativeTabs } from './Native'
import type { ButtonProps, CardProps, ChoiceProps, SwitchProps } from './props'
import { GlassContext } from './runtime'

export function GlassTabs(props: ChoiceProps) {
  const api = useContext(GlassContext)?.api
  const { value, items, onChange, className, label } = props
  if (!api || props.disabled || items.some((item) => item.disabled))
    return <NativeTabs {...props} />
  return (
    <api.GlassTabs
      aria-label={label}
      className={['lg-tabs', className].join(' ')}
      options={items}
      orientation={props.orientation}
      value={value}
      onValueChange={onChange}
      size="md"
    />
  )
}

export function GlassSelect(props: ChoiceProps) {
  const api = useContext(GlassContext)?.api
  const { value, items, label, onChange, className, disabled } = props
  if (!api) return <NativeSelect {...props} />
  return (
    <api.GlassSelect
      label={<span className="sr-only">{label}</span>}
      options={[...items]}
      placeholder={label}
      className={['lg-select', className].join(' ')}
      value={value}
      disabled={disabled}
      onValueChange={(next) => {
        if (next !== null) onChange(next)
      }}
    />
  )
}

export function GlassButton(props: ButtonProps) {
  const api = useContext(GlassContext)?.api
  if (!api) return <NativeButton {...props} />
  const {
    size = 'default',
    variant = 'default',
    type = 'button',
    className,
    children,
    ...button
  } = props
  // 通过 asChild 保留原生按钮的 ref、事件、禁用与可访问属性，而不嵌套 button。
  return (
    <api.GlassButton
      asChild
      size={size === 'sm' ? 'sm' : size === 'lg' ? 'lg' : 'md'}
      className={['lg-button', className].join(' ')}
    >
      <button type={type} data-size={size} data-variant={variant} {...button}>
        {children}
      </button>
    </api.GlassButton>
  )
}

export function GlassCard(props: CardProps) {
  const ctx = useContext(GlassContext)
  if (!ctx?.api) return <NativeCard {...props} />
  const { api } = ctx
  const { children, className, selected, surface } = props
  const shell = surface === 'shell'
  const card = (
    <api.GlassCard
      className={['lg-card', 'lg-' + surface, className].join(' ')}
      data-selected={selected}
      optics={surface === 'group' || surface === 'sidebar' ? ctx.sectionOptics : undefined}
      data-glass-skip={surface === 'clip' || surface === 'group' ? '' : undefined}
      {...(shell || surface === 'sidebar' ? ctx.shell : ctx.content)}
    >
      {children}
    </api.GlassCard>
  )
  return shell ? <api.UpstreamRoot>{card}</api.UpstreamRoot> : card
}

export function GlassSwitch(props: SwitchProps) {
  const ctx = useContext(GlassContext)
  if (!ctx?.api) return <NativeSwitch {...props} />
  const { api } = ctx
  const { className, ...rest } = props
  return (
    <div className={['lg-switch', className].join(' ')}>
      <api.GlassSwitch
        {...rest}
        theme={ctx.dark ? 'dark' : 'light'}
        size="sm"
        color={ctx.switchColor}
      />
    </div>
  )
}
