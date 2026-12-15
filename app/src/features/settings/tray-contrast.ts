import { contrastRatio } from '@/components/glass/tuning'

/** 镜像原生托盘的亮度预览，阈值和参考背景由设计变量提供。 */
export function readableTrayHex(hex: string, background: string, dark: boolean, min: number) {
  if (contrastRatio(hex, background) >= min) return hex
  const rgb = [1, 3, 5].map((start) => Number.parseInt(hex.slice(start, start + 2), 16))
  const target = dark ? 255 : 0
  const shade = (step: number) =>
    '#' +
    rgb
      .map((v) =>
        Math.round((v * (255 - step) + target * step) / 255)
          .toString(16)
          .padStart(2, '0'),
      )
      .join('')
  // 原色与黑/白之间的对比度先降低后提高，寻找跨过相反一侧阈值的最小步长。
  let lo = 1
  let hi = 255
  while (lo < hi) {
    const mid = Math.floor((lo + hi) / 2)
    const candidate = shade(mid)
    if (contrastRatio(candidate, background) >= min) hi = mid
    else lo = mid + 1
  }
  return shade(lo)
}
