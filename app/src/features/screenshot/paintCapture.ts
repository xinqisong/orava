import { type Annotation, type PixelRect, mosaicSize, pixelRect } from './captureModel'

type RenderColors = { cover: string; outline?: string }

function drawMark(context: CanvasRenderingContext2D, mark: Annotation) {
  const first = mark.points.at(0)
  const last = mark.points.at(-1)
  if (!first || !last) return
  const { tool, color, lineWidth } = mark
  context.strokeStyle = color
  context.fillStyle = color
  context.lineWidth = lineWidth
  context.lineCap = 'round'
  context.lineJoin = 'round'
  context.setLineDash(tool === 'dash' ? [lineWidth * 3, lineWidth * 2] : [])
  context.beginPath()
  context.moveTo(first.x, first.y)
  if (tool === 'rect') {
    context.strokeRect(first.x, first.y, last.x - first.x, last.y - first.y)
    return
  }
  if (tool === 'pen') {
    if (mark.points.length === 1) {
      context.arc(first.x, first.y, lineWidth / 2, 0, Math.PI * 2)
      context.fill()
      return
    }
    for (const point of mark.points.slice(1)) context.lineTo(point.x, point.y)
  } else {
    context.lineTo(last.x, last.y)
  }
  context.stroke()
  if (tool === 'arrow') {
    const a = Math.atan2(last.y - first.y, last.x - first.x)
    const length = Math.min(Math.hypot(last.y - first.y, last.x - first.x) * 0.6, lineWidth * 4 + 6)
    for (const angle of [a - Math.PI / 6, a + Math.PI / 6]) {
      context.beginPath()
      context.moveTo(last.x, last.y)
      context.lineTo(last.x - Math.cos(angle) * length, last.y - Math.sin(angle) * length)
      context.stroke()
    }
  }
}

function markRect(mark: Annotation, bounds: PixelRect): PixelRect | null {
  const first = mark.points.at(0)
  const last = mark.points.at(-1)
  if (!first || !last || first === last) return null
  const rect = pixelRect(first, last, bounds)
  return rect.width && rect.height ? rect : null
}

function sampleGrid(
  ctx: CanvasRenderingContext2D,
  source: HTMLImageElement,
  left: number,
  top: number,
  columns: number,
  rows: number,
  block: number,
) {
  // The edge tile may be narrower or shorter than a full block. Sample that tile
  // separately so the miniature never blends in pixels outside the source.
  const tailX = Math.min(block, source.naturalWidth - left - (columns - 1) * block)
  const tailY = Math.min(block, source.naturalHeight - top - (rows - 1) * block)
  const frontX = tailX === block ? columns : columns - 1
  const frontY = tailY === block ? rows : rows - 1
  const frontW = frontX * block,
    frontH = frontY * block
  ctx.imageSmoothingEnabled = true
  ctx.imageSmoothingQuality = 'high'
  if (frontX && frontY) ctx.drawImage(source, left, top, frontW, frontH, 0, 0, frontX, frontY)
  if (frontX < columns && frontY)
    ctx.drawImage(source, left + frontW, top, tailX, frontH, frontX, 0, 1, frontY)
  if (frontY < rows && frontX)
    ctx.drawImage(source, left, top + frontH, frontW, tailY, 0, frontY, frontX, 1)
  if (frontX < columns && frontY < rows)
    ctx.drawImage(source, left + frontW, top + frontH, tailX, tailY, frontX, frontY, 1, 1)
}

export function paintCapture(
  canvas: HTMLCanvasElement,
  source: HTMLImageElement,
  crop: PixelRect,
  marks: readonly Annotation[],
  colors: RenderColors,
  draft?: Annotation | null,
  preview = false,
) {
  const context = canvas.getContext('2d', { alpha: preview })
  if (!context) return false
  const sx = canvas.width / crop.width
  const sy = canvas.height / crop.height
  context.resetTransform()
  context.imageSmoothingEnabled = true
  context.clearRect(0, 0, canvas.width, canvas.height)
  if (!preview)
    context.drawImage(
      source,
      crop.x,
      crop.y,
      crop.width,
      crop.height,
      0,
      0,
      canvas.width,
      canvas.height,
    )
  context.setTransform(sx, 0, 0, sy, -crop.x * sx, -crop.y * sy)
  const actions = draft ? [...marks, draft] : marks
  const sourceBounds = { x: 0, y: 0, width: source.naturalWidth, height: source.naturalHeight }
  let sample: HTMLCanvasElement | null = null
  try {
    for (const mark of actions) {
      if (mark.tool === 'cover') continue
      if (mark.tool !== 'mosaic') {
        drawMark(context, mark)
        continue
      }
      const rect = markRect(mark, sourceBounds)
      if (
        !rect ||
        rect.x + rect.width <= crop.x ||
        rect.y + rect.height <= crop.y ||
        rect.x >= crop.x + crop.width ||
        rect.y >= crop.y + crop.height
      )
        continue
      const block = mark.mosaicSize ?? mosaicSize.initial
      // Anchor the grid to the source. Dragging or resizing the box never reflows its tiles.
      const left = Math.floor(rect.x / block) * block
      const top = Math.floor(rect.y / block) * block
      const columns = Math.ceil((rect.x + rect.width - left) / block)
      const rows = Math.ceil((rect.y + rect.height - top) / block)
      sample ??= document.createElement('canvas')
      sample.width = columns
      sample.height = rows
      const miniature = sample.getContext('2d', { alpha: false })
      if (!miniature) throw Error('Cannot apply mosaic')
      sampleGrid(miniature, source, left, top, columns, rows, block)
      // Preserve the exact selected edges, but never shrink the blocks to fit the rectangle.
      context.save()
      context.beginPath()
      context.rect(rect.x, rect.y, rect.width, rect.height)
      context.clip()
      context.imageSmoothingEnabled = false
      context.drawImage(sample, left, top, columns * block, rows * block)
      context.restore()
    }
  } finally {
    if (sample) {
      sample.width = 0
      sample.height = 0
    }
  }
  // Opaque covers are always last. Later mosaic or paint cannot expose covered pixels.
  context.fillStyle = colors.cover
  for (const mark of actions) {
    if (mark.tool !== 'cover') continue
    const rect = markRect(mark, sourceBounds)
    if (rect) context.fillRect(rect.x, rect.y, rect.width, rect.height)
  }
  if (preview && colors.outline && draft?.tool === 'mosaic') {
    const rect = markRect(draft, sourceBounds)
    if (rect) {
      context.strokeStyle = colors.outline
      context.lineWidth = 1 / Math.max(sx, sy)
      context.setLineDash([3, 3])
      context.strokeRect(rect.x, rect.y, rect.width, rect.height)
      context.setLineDash([])
    }
  }
  context.resetTransform()
  return true
}

export async function capturePng(
  source: HTMLImageElement,
  crop: PixelRect,
  annotations: readonly Annotation[],
  colors: RenderColors,
): Promise<ArrayBuffer> {
  const canvas = document.createElement('canvas')
  canvas.width = crop.width
  canvas.height = crop.height
  try {
    if (!paintCapture(canvas, source, crop, annotations, colors)) throw Error('Canvas unavailable')
    const file = await new Promise<Blob>((resolve, reject) => {
      canvas.toBlob((result) => {
        if (result) resolve(result)
        else reject(Error('PNG encoding failed'))
      }, 'image/png')
    })
    return await file.arrayBuffer()
  } finally {
    canvas.width = 0
    canvas.height = 0
  }
}
