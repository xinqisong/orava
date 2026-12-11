import { Button as ButtonPrimitive } from '@base-ui/react/button'
import { cva, type VariantProps } from 'class-variance-authority'

import { cn } from '@/lib/cn'

// 基于 shadcn base-nova 风格与 Base UI ButtonPrimitive；需要自定义根元素时使用 render prop
const buttonVariants = cva(
  'inline-flex shrink-0 cursor-pointer items-center justify-center gap-[var(--space-2)] rounded-[var(--radius-control)] font-medium whitespace-nowrap transition-[transform,opacity,background-color,border-color,color] duration-[var(--duration-instant)] ease-[var(--ease-standard)] outline-none select-none focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--focus-ring)] active:scale-[0.98] disabled:pointer-events-none disabled:opacity-50',
  {
    variants: {
      variant: {
        default: 'bg-accent text-accent-fg hover:bg-accent-hover',
        secondary:
          'border border-border-subtle bg-surface-control text-text-primary hover:border-border-strong',
        ghost: 'text-text-secondary hover:bg-surface-control hover:text-text-primary',
        destructive: 'bg-danger text-accent-fg hover:opacity-90',
      },
      size: {
        default: 'h-8 px-[var(--space-3)] text-[length:var(--text-base)]',
        sm: 'h-7 px-[var(--space-2)] text-[length:var(--text-sm)]',
        lg: 'h-9 px-[var(--space-4)] text-[length:var(--text-md)]',
        icon: 'size-8',
      },
    },
    defaultVariants: {
      variant: 'default',
      size: 'default',
    },
  },
)

export type ButtonProps = ButtonPrimitive.Props & VariantProps<typeof buttonVariants>

export function Button({ className, variant, size, ...props }: ButtonProps) {
  return (
    <ButtonPrimitive
      data-slot="button"
      className={cn(buttonVariants({ variant, size }), className)}
      {...props}
    />
  )
}
