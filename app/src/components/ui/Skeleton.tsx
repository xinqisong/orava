import { cn } from '@/lib/cn'

export function Skeleton({ className, pulse = true }: { className: string; pulse?: boolean }) {
  return (
    <span
      aria-hidden="true"
      data-skeleton=""
      className={cn(
        'block rounded bg-surface-control',
        pulse && 'motion-safe:animate-pulse',
        className,
      )}
    />
  )
}
