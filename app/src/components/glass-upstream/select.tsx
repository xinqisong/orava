import { GlassSelect } from '#orava-glass/glass-select.tsx'

import type { ChoiceProps } from '../glass/props'

export default function EnhancedSelect(props: ChoiceProps) {
  const { value, items, label, onChange, className, disabled } = props
  return (
    <GlassSelect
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
