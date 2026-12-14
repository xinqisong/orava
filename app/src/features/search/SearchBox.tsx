import { Cancel01Icon } from '@hugeicons/core-free-icons'
import { HugeiconsIcon } from '@hugeicons/react'
import { type RefObject, useLayoutEffect } from 'react'
import { useTranslation } from 'react-i18next'

import { GlassButton, GlassSearch } from '@/components/glass'
import { isImeComposing, modKeyLabel } from '@/lib/time'
import { useQueryStore } from '@/stores/query'

interface SearchBoxProps {
  list: boolean
  inputRef: RefObject<HTMLInputElement | null>
  onMoveToStrip: () => void
  onEdgeArrow: (direction: -1 | 1) => void
}

export function SearchBox({ list, inputRef, onMoveToStrip, onEdgeArrow }: SearchBoxProps) {
  const { t } = useTranslation()
  const searchText = useQueryStore((s) => s.searchText)
  const setSearchText = useQueryStore((s) => s.setSearchText)

  // 呼出、切换布局及玻璃渲染器就绪都可能重新挂载输入框；只在挂载时聚焦，不打断选类。
  useLayoutEffect(() => {
    if (list) inputRef.current?.focus({ preventScroll: true })
  }, [inputRef, list])

  const handleKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    if (isImeComposing(event.nativeEvent)) {
      return
    }
    if (list) {
      // 列表模式在搜索框内直接上下选行；左右仍交给光标，回车粘贴当前行。
      if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
        event.preventDefault()
        onEdgeArrow(event.key === 'ArrowDown' ? 1 : -1)
      }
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
    <div
      className="panel-search"
      data-glass-skip=""
      data-filled={searchText.length > 0}
      title={`${t('search.placeholder')} · ${modKeyLabel()}F`}
    >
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
      ) : null}
    </div>
  )
}
