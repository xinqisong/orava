import type { ComponentPropsWithRef, KeyboardEventHandler, ReactNode, RefObject } from 'react'

export type ChoiceProps = {
  label: string
  items: readonly { value: string; label: string; disabled?: boolean; icon?: ReactNode }[]
  orientation?: 'horizontal' | 'vertical'
  value: string | null
  onChange: (value: string) => void
  className?: string
  disabled?: boolean
}

export type InputProps = {
  label: string
  value: string
  onChange: (value: string) => void
  inputRef: RefObject<HTMLInputElement | null>
  onKeyDown?: KeyboardEventHandler<HTMLInputElement>
  className?: string
}

export type CardProps = {
  children: ReactNode
  className?: string
  surface: 'shell' | 'clip' | 'group' | 'sidebar'
  selected?: boolean
}

export type ButtonProps = ComponentPropsWithRef<'button'> & {
  variant?: 'default' | 'secondary' | 'ghost' | 'destructive'
  size?: 'default' | 'sm' | 'lg' | 'icon'
}

export type SwitchProps = {
  label: string
  checked: boolean
  onChange: (checked: boolean) => void
  disabled?: boolean
  className?: string
}
