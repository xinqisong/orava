import { useTranslation } from 'react-i18next'

import { GlassSelect, GlassTabs } from '@/components/glass'
import {
  FILTER_ORDER,
  MORE_FILTERS,
  PRIMARY_FILTERS,
  type FilterKey,
  useQueryStore,
} from '@/stores/query'

export function KindFilter({ slim }: { slim: boolean }) {
  const { t } = useTranslation()
  const active = useQueryStore((s) => s.filter)
  const setFilter = useQueryStore((s) => s.setFilter)
  const item = (value: FilterKey) => ({ value, label: t(`kind.${value}`) })
  const choose = (value: string) => {
    const key = FILTER_ORDER.find((name) => name === value)
    if (key) setFilter(key)
  }

  return (
    <div role="group" aria-label={t('search.filter')} className="panel-filters">
      {!slim && (
        <GlassTabs
          className="panel-tabs"
          label={t('search.filter')}
          items={PRIMARY_FILTERS.map(item)}
          value={PRIMARY_FILTERS.includes(active) ? active : null}
          onChange={choose}
        />
      )}
      <GlassSelect
        className="panel-more"
        label={slim ? t('search.filter') : t('search.more')}
        items={(slim ? FILTER_ORDER : MORE_FILTERS).map(item)}
        value={slim || MORE_FILTERS.includes(active) ? active : null}
        onChange={choose}
      />
    </div>
  )
}
