import {
  ColorPickerIcon,
  File01Icon,
  Image01Icon,
  Link01Icon,
  SourceCodeIcon,
  TextFontIcon,
  TextIcon,
} from '@hugeicons/core-free-icons'
import type { IconSvgElement } from '@hugeicons/react'

import type { ClipKindDto } from '@/lib/ipc'
import { formatAppLabel } from '@/lib/time'

export const CLIP_KIND_META: Record<ClipKindDto, { icon: IconSvgElement; colorClass: string }> = {
  text: { icon: TextIcon, colorClass: 'text-kind-text' },
  rich_text: { icon: TextFontIcon, colorClass: 'text-kind-rich' },
  link: { icon: Link01Icon, colorClass: 'text-kind-link' },
  code: { icon: SourceCodeIcon, colorClass: 'text-kind-code' },
  image: { icon: Image01Icon, colorClass: 'text-kind-image' },
  files: { icon: File01Icon, colorClass: 'text-kind-file' },
  color: { icon: ColorPickerIcon, colorClass: 'text-accent' },
}

export function resolveClipAppLabel(sourceApp: string | null, fallback: string): string {
  return formatAppLabel(sourceApp?.split(/[\\/]/).pop() ?? null) ?? fallback
}
