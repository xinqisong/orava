import { motion, useReducedMotion } from 'motion/react'

type SelectionGroup = 'filter' | 'theme' | 'language' | 'density' | 'material'

// 只在同一组选项间移动底片，按钮、文字、命中区域始终保持原位。
export function SelectionLens({ group }: { group: SelectionGroup }) {
  const reduced = useReducedMotion()
  if (reduced) return <span className="selection-lens" aria-hidden="true" />

  const duration = getComputedStyle(document.documentElement)
    .getPropertyValue('--duration-base')
    .trim()
  const seconds = Number.parseFloat(duration) / (duration.endsWith('ms') ? 1000 : 1)
  return (
    <motion.span
      className="selection-lens"
      aria-hidden="true"
      initial={false}
      layoutId={group}
      transition={{ type: 'tween', ease: 'easeInOut', duration: seconds }}
    />
  )
}
