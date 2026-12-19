export const DOCK_SIZE_MIN = 40
export const DOCK_SIZE_MAX = 96
export const DOCK_SIZE_STEP = 2
export const DOCK_SIZE_DEFAULT = 60

export function normalizeDockSize(size: number) {
  if (!Number.isFinite(size)) return DOCK_SIZE_DEFAULT
  return Math.max(DOCK_SIZE_MIN, Math.min(Math.round(size), DOCK_SIZE_MAX))
}

// 与 orava_platform::dock::collapsed_logical_size 同步，DPI 由宿主处理。
export function collapsedLogicalSize(minimal: boolean, floating: boolean, size: number) {
  const body = normalizeDockSize(size)
  const ratio = body / DOCK_SIZE_DEFAULT
  const scaled = (base: number, min: number) => Math.max(Math.round(base * ratio), min)
  if (floating) {
    const side = minimal ? scaled(50, 40) : body + 16
    return { width: side, height: side }
  }
  return minimal
    ? { width: scaled(32, 26), height: scaled(80, 56) }
    : { width: scaled(56, 42), height: scaled(80, 64) }
}

export function dockSizeVariables(size = DOCK_SIZE_DEFAULT) {
  const body = normalizeDockSize(size)
  const floating = collapsedLogicalSize(false, true, body)
  const minimal = collapsedLogicalSize(true, true, body)
  const docked = collapsedLogicalSize(false, false, body)
  const line = collapsedLogicalSize(true, false, body)
  const ratio = body / DOCK_SIZE_DEFAULT
  const px = (n: number) => String(n) + 'px'
  const scale = (n: number) => px(Math.round(n * ratio))
  return {
    '--dock-float-size': px(floating.width),
    '--dock-float-body': px(body),
    '--dock-float-icon': scale(54),
    '--dock-float-tab-icon': scale(44),
    '--dock-collapsed-w': px(docked.width),
    '--dock-collapsed-h': px(docked.height),
    '--dock-tab': scale(32),
    '--dock-tab-h': scale(68),
    '--dock-ear': scale(56),
    '--dock-min-w': px(line.width),
    '--dock-min-h': px(line.height),
    '--dock-line': scale(12),
    '--dock-line-h': px(line.height),
    '--dock-float-min': px(minimal.width),
    '--dock-float-minimal-body': scale(36),
    '--dock-float-dot': scale(16),
  }
}

export function isDockFloating(
  floatX: number | null | undefined,
  floatY: number | null | undefined,
): boolean {
  return (
    typeof floatX === 'number' &&
    typeof floatY === 'number' &&
    floatX >= 0 &&
    floatX <= 1000 &&
    floatY >= 0 &&
    floatY <= 1000
  )
}
