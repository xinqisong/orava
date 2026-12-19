import { useLayoutEffect, useRef } from 'react'

import { useLightweight } from './runtime'

function place(track: HTMLDivElement, item: HTMLButtonElement) {
  if (!item.offsetWidth || !item.offsetHeight) return
  // 先挂上 data-light-lens 让容器成为 position: relative 的 offsetParent，再读 offsetLeft/Top。
  track.dataset.lightLens = ''
  const style = track.style
  style.setProperty('--lens-x', String(item.offsetLeft) + 'px')
  style.setProperty('--lens-y', String(item.offsetTop) + 'px')
  style.setProperty('--lens-w', String(item.offsetWidth) + 'px')
  style.setProperty('--lens-h', String(item.offsetHeight) + 'px')
}

// 只移动选中底片。滚动容器、真实按钮和键盘焦点不随镜片移动。
export function useLightLens(value?: string | null, orientation?: 'horizontal' | 'vertical') {
  const lightweight = useLightweight()
  const track = useRef<HTMLDivElement>(null)

  // 仅在卸载或退出 lightweight 模式时移除 data-light-lens，切标签时保持滑块持续挂载不闪灭。
  useLayoutEffect(() => {
    const node = track.current
    if (!lightweight) {
      node?.removeAttribute('data-light-lens')
      return
    }
    return () => {
      node?.removeAttribute('data-light-lens')
    }
  }, [lightweight])

  useLayoutEffect(() => {
    if (!lightweight) return
    const node = track.current
    const item = node?.querySelector<HTMLButtonElement>('button[aria-checked="true"]')
    if (!node || !item) {
      node?.removeAttribute('data-light-lens')
      return
    }
    const position = () => {
      place(node, item)
    }
    position()
    const size = new ResizeObserver(position)
    size.observe(node)
    for (const button of node.querySelectorAll('button')) size.observe(button)
    return () => {
      size.disconnect()
    }
  }, [value, orientation, lightweight])

  function preview(x: number, y: number) {
    if (!lightweight || !track.current) return
    const node = track.current
    const item = document.elementFromPoint(x, y)?.closest<HTMLButtonElement>('button:enabled')
    if (item && node.contains(item)) place(node, item)
  }

  function restore() {
    if (!lightweight || !track.current) return
    const item = track.current.querySelector<HTMLButtonElement>('button[aria-checked="true"]')
    if (item) place(track.current, item)
    else track.current.removeAttribute('data-light-lens')
  }

  return { track, preview, restore }
}
