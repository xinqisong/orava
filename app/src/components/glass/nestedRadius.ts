/**
 * §5.2.1：dx/dy 是两侧外缘的总距离（已经包含内描边）。
 * 仅相邻等距角做光学校正；独立形状也不能超过半短边。
 */
export function nestedRadius(
  R: number,
  B: number,
  dx: number,
  dy: number,
  shortSide: number,
  pill = false,
): number {
  const half = R / 2
  let r = B
  if (!pill && R > 0 && dx >= 0 && dx === dy) {
    if (dx <= half) r = R - dx
    else if (dx <= R * 1.25) r = half
    else if (dx < R * 2) r = half + (B - half) * ((dx - R * 1.25) / (R * 0.75))
  }
  return Math.max(0, Math.min(r, shortSide / 2))
}
