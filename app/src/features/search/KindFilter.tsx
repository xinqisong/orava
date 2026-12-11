import { useTranslation } from 'react-i18next'

import { cn } from '@/lib/cn'
import { FILTER_ORDER, type FilterKey, useQueryStore } from '@/stores/query'

export function KindFilter() {
  const { t } = useTranslation()
  const activeFilter = useQueryStore((s) => s.filter)
  const setFilter = useQueryStore((s) => s.setFilter)

  return (
    <div
      role="tablist"
      aria-label={t('kind.all')}
      className="orava-no-scrollbar flex min-w-0 flex-1 items-center gap-[var(--space-1)] overflow-x-auto"
    >
      {FILTER_ORDER.map((key: FilterKey) => {
        const selected = activeFilter === key
        return (
          <button
            key={key}
            type="button"
            role="tab"
            aria-selected={selected}
            onClick={() => {
              setFilter(key)
            }}
            className={cn(
              'shrink-0 cursor-pointer rounded-[var(--radius-pill)] px-[var(--space-3)] py-1 text-[length:var(--text-sm)] leading-[var(--leading-sm)] font-medium whitespace-nowrap transition-colors duration-[var(--duration-instant)] ease-[var(--ease-standard)]',
              selected
                ? 'bg-accent-soft text-accent'
                : 'bg-surface-control text-text-secondary hover:text-text-primary',
            )}
          >
            {t(`kind.${key}`)}
          </button>
        )
      })}
    </div>
  )
}
