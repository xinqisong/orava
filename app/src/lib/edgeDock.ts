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
