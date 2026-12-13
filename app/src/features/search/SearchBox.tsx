import { Cancel01Icon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import type { RefObject } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton, GlassSearch } from '@/components/glass'
import { isImeComposing, modKeyLabel } from '@/lib/time'
import { useQueryStore } from '@/stores/query'

interface SearchBoxProps {
  inputRef: RefObject<HTMLInputElement | null>
  onMoveToStrip: () => void
  onEdgeArrow: (direction: -1 | 1) => void
}

export function SearchBox({ inputRef, onMoveToStrip, onEdgeArrow }: SearchBoxProps) {
  const { t } = useTranslation()
  const searchText = useQueryStore((s) => s.searchText)
  const setSearchText = useQueryStore((s) => s.setSearchText)

  const handleKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    if (isImeComposing(event.nativeEvent)) {
      return
    }
    const el = event.currentTarget
    if (event.key === 'ArrowDown') {
      event.preventDefault()
      onMoveToStrip()
      return
    }
    if (event.key === 'ArrowLeft' && el.selectionStart === 0 && el.selectionEnd === 0) {
      event.preventDefault()
      onEdgeArrow(-1)
      return
    }
    if (
      event.key === 'ArrowRight' &&
      el.selectionStart === el.value.length &&
      el.selectionEnd === el.value.length
    ) {
      event.preventDefault()
      onEdgeArrow(1)
    }
  }

  return (
    <div className="panel-search" data-glass-skip="">
      <GlassSearch
        inputRef={inputRef}
        label={t('search.placeholder')}
        value={searchText}
        onChange={setSearchText}
        onKeyDown={handleKeyDown}
        className="panel-input"
      />
      {searchText.length > 0 ? (
        <GlassButton
          size="icon"
          variant="ghost"
          type="button"
          onClick={() => {
            setSearchText('')
            inputRef.current?.focus()
          }}
          aria-label={t('search.clear')}
          className="panel-clear"
        >
          <HugeiconsIcon icon={Cancel01Icon} size={13} strokeWidth={1.9} />
        </GlassButton>
      ) : (
        <kbd className="panel-key">{modKeyLabel()}F</kbd>
      )}
    </div>
  )
}
