import { useContext, useLayoutEffect, useRef, type KeyboardEvent } from 'react'

import { isImeComposing } from '@/lib/time'

import { NativeSearch } from './Native'
import type { InputProps } from './props'
import { GlassContext } from './runtime'

// 原件是内控的 Command 输入框，结果由应用现有 Rust 查询 + 卡片条呈现。
// 不把内容再送入 Command 过滤器，不复制输入框，不破坏输入法合成中的选区。
export function GlassSearch(props: InputProps) {
  const api = useContext(GlassContext)?.api
  const { label, className, inputRef, onKeyDown, onChange, value } = props
  const container = useRef<HTMLDivElement>(null)
  useLayoutEffect(() => {
    if (!api) return
    const input = container.current?.querySelector('input')
    if (!input) return
    inputRef.current = input
    // UI SDK 默认声明内联候选列表；本页没有第二个列表。
    const describe = () => {
      input.setAttribute('role', 'searchbox')
      input.removeAttribute('aria-expanded')
      input.removeAttribute('aria-controls')
      input.removeAttribute('aria-autocomplete')
    }
    describe()
    const watch = new MutationObserver(describe)
    watch.observe(input, {
      attributes: true,
      attributeFilter: ['aria-expanded', 'aria-controls', 'aria-autocomplete'],
    })
    return () => {
      watch.disconnect()
      if (inputRef.current === input) inputRef.current = null
    }
  }, [api, inputRef])

  useLayoutEffect(() => {
    const input = inputRef.current
    if (!api || !input || input.value === value) return
    const valueProperty = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')
    valueProperty?.set?.call(input, value)
    input.dispatchEvent(new Event('input', { bubbles: true }))
  }, [api, inputRef, value])

  if (!api) return <NativeSearch {...props} />

  function handleInputKey(event: KeyboardEvent<HTMLDivElement>) {
    const input = event.target
    if (!(input instanceof HTMLInputElement)) return
    if (isImeComposing(event.nativeEvent)) {
      event.stopPropagation()
      return
    }
    if (!onKeyDown) return
    onKeyDown({
      ...event,
      currentTarget: input,
      target: input,
      preventDefault: () => {
        event.preventDefault()
      },
      stopPropagation: () => {
        event.stopPropagation()
      },
      getModifierState: (key) => event.getModifierState(key),
      isDefaultPrevented: () => event.isDefaultPrevented(),
      isPropagationStopped: () => event.isPropagationStopped(),
      persist: () => {
        event.persist()
      },
    })
    if (event.defaultPrevented) event.stopPropagation()
  }
  return (
    <div
      ref={container}
      className={['lg-search', className].join(' ')}
      data-glass-skip=""
      onKeyDownCapture={handleInputKey}
    >
      <api.GlassSearch
        label={label}
        placeholder={label}
        layers={[]}
        limit={0}
        empty={null}
        tempo="quick"
        className="lg-search-control"
        onQueryChange={(next) => {
          if (next !== value) onChange(next)
        }}
      />
    </div>
  )
}
