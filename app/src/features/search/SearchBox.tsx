import { Cancel01Icon, Search01Icon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import type { RefObject } from 'react'
import { useTranslation } from 'react-i18next'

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
    <div className="relative flex w-[260px] shrink-0 items-center">
      <HugeiconsIcon
        icon={Search01Icon}
        size={15}
        strokeWidth={1.9}
        className="pointer-events-none absolute left-[var(--space-2)] text-text-tertiary"
      />
      <input
        ref={inputRef}
        type="text"
        value={searchText}
        onChange={(e) => {
          setSearchText(e.target.value)
        }}
        onKeyDown={handleKeyDown}
        placeholder={t('search.placeholder')}
        aria-label={t('search.placeholder')}
        className="h-8 w-full rounded-[var(--radius-control)] border border-border-subtle bg-surface-control pr-12 pl-8 text-[length:var(--text-base)] text-text-primary transition-[border-color,background-color] duration-[var(--duration-instant)] placeholder:text-text-tertiary hover:border-border-strong focus:border-accent focus:outline-none"
      />
      {searchText.length > 0 ? (
        <button
          type="button"
          onClick={() => {
            setSearchText('')
            inputRef.current?.focus()
          }}
          aria-label={t('search.clear')}
          className="absolute right-[var(--space-2)] flex size-5 cursor-pointer items-center justify-center rounded-[var(--radius-pill)] text-text-tertiary transition-colors duration-[var(--duration-instant)] hover:bg-surface-control hover:text-text-primary"
        >
          <HugeiconsIcon icon={Cancel01Icon} size={13} strokeWidth={1.9} />
        </button>
      ) : (
        <kbd className="pointer-events-none absolute right-[var(--space-2)] rounded-[4px] border border-border-subtle px-1.5 py-0.5 font-mono text-[length:var(--text-xs)] leading-none text-text-tertiary">
          {modKeyLabel()}F
        </kbd>
      )}
    </div>
  )
}
