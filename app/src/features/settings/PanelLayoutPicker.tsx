import { useTranslation } from 'react-i18next'

import { GlassTabs } from '@/components/glass'
import type { PanelLayout } from '@/lib/ipc'

function Preview({ list }: { list: boolean }) {
  return (
    <svg aria-hidden="true" viewBox="0 0 40 28" fill="none" stroke="currentColor" strokeWidth="1.5">
      <rect x="1" y="1" width="38" height="26" rx="5" opacity=".55" />
      {list ? (
        <>
          <rect x="9" y="5" width="22" height="18" rx="3" />
          <path d="M13 10h10M13 14h14M13 18h10" strokeLinecap="round" />
        </>
      ) : (
        [6, 16, 26].map((x) => <rect key={x} x={x} y="13" width="8" height="10" rx="2" />)
      )}
    </svg>
  )
}

export function PanelLayoutPicker({
  value,
  disabled,
  onChange,
}: {
  value: PanelLayout
  disabled: boolean
  onChange: (layout: PanelLayout) => void
}) {
  const { t } = useTranslation()
  const title = t('settings.general.panelLayout')
  const list = value === 'centered_list'
  return (
    <div className="settings-row settings-layout">
      <div className="settings-label">
        <p>{title}</p>
        <p className="settings-note">
          {list ? t('settings.general.layoutListHint') : t('settings.general.layoutCardsHint')}
        </p>
      </div>
      <GlassTabs
        label={title}
        items={[
          {
            value: 'bottom_cards',
            label: t('settings.general.layoutCards'),
            icon: <Preview list={false} />,
          },
          {
            value: 'centered_list',
            label: t('settings.general.layoutList'),
            icon: <Preview list />,
          },
        ]}
        value={list ? 'centered_list' : 'bottom_cards'}
        disabled={disabled}
        onChange={(next) => {
          if (next === 'bottom_cards' || next === 'centered_list') onChange(next)
        }}
      />
    </div>
  )
}
