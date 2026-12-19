// 检查 app/src/styles/tokens.css 亮色与暗色两套主题的 WCAG AA 对比度：
// 正文文本 >= 4.5:1，大字/图标/非文本交互控件 >= 3.0:1（见 docs/ui-design.md §3、§12）。

import fs from 'node:fs'
import path from 'node:path'

import { converter, parse, wcagContrast } from 'culori'

const toRgb = converter('rgb')

const tokensPath = path.resolve(import.meta.dirname, '../src/styles/tokens.css')
const css = fs.readFileSync(tokensPath, 'utf8')

function extractVars(block) {
  const vars = new Map()
  const re = /(--[a-z0-9-]+)\s*:\s*([^;]+);/gi
  for (const match of block.matchAll(re)) {
    vars.set(match[1], match[2].trim())
  }
  return vars
}

function extractBlock(source, selectorRegex) {
  const match = selectorRegex.exec(source)
  if (!match) {
    throw new Error(`未在 tokens.css 中找到匹配区块：${String(selectorRegex)}`)
  }
  let depth = 0
  let start = -1
  for (let i = match.index; i < source.length; i += 1) {
    if (source[i] === '{') {
      if (depth === 0) {
        start = i + 1
      }
      depth += 1
    } else if (source[i] === '}') {
      depth -= 1
      if (depth === 0) {
        return source.slice(start, i)
      }
    }
  }
  throw new Error(`区块大括号未闭合：${String(selectorRegex)}`)
}

function resolveValue(vars, name, seen = new Set()) {
  if (seen.has(name)) {
    throw new Error(`检测到循环 token 引用：${name}`)
  }
  const raw = vars.get(name)
  if (!raw) {
    throw new Error(`未找到 token：${name}`)
  }
  const varMatch = /^var\((--[a-z0-9-]+)\)$/i.exec(raw)
  if (varMatch) {
    seen.add(name)
    return resolveValue(vars, varMatch[1], seen)
  }
  return raw
}

function compositeOver(fgColor, bgColor) {
  const fg = toRgb(fgColor)
  const bg = toRgb(bgColor)
  const alpha = fg.alpha ?? 1
  if (alpha >= 1) {
    return { mode: 'rgb', r: fg.r, g: fg.g, b: fg.b }
  }
  return {
    mode: 'rgb',
    r: fg.r * alpha + bg.r * (1 - alpha),
    g: fg.g * alpha + bg.g * (1 - alpha),
    b: fg.b * alpha + bg.b * (1 - alpha),
  }
}

function parseTokenColor(vars, name, baseBg) {
  const raw = resolveValue(vars, name)
  const parsed = parse(raw)
  if (!parsed) {
    throw new Error(`无法解析颜色 token ${name}: ${raw}`)
  }
  if ((parsed.alpha ?? 1) < 1) {
    if (!baseBg) {
      throw new Error(`半透明颜色 ${name} 需要底色合成`)
    }
    return compositeOver(parsed, baseBg)
  }
  return toRgb(parsed)
}

// Plain :root supplies shared aliases; explicit light/dark theme blocks override it.
const sharedBlock = extractBlock(css, /\n:root\s*\{/)
const lightBlock = extractBlock(css, /:root,\s*:root\[data-theme='light'\]\s*\{/)
const darkBlock = extractBlock(css, /\n:root\[data-theme='dark'\]\s*\{/)

const lightVars = new Map([...extractVars(sharedBlock), ...extractVars(lightBlock)])
// 暗色块仅覆盖变化的变量，其余（如 --focus-ring）继承自 :root
const darkVars = new Map([...lightVars, ...extractVars(darkBlock)])

// 按 ui-design.md §3 & §12 校验的关键前景/背景组合
const CHECKS = [
  { fg: '--accent', bg: '--lg-pressed', min: 4.5 },
  // 玻璃控件仅用不透明色对验证；实际透光内容和 WebGL 叠层仍须另行截图验收。
  ...[
    '--lg-solid-clear',
    '--lg-solid-frost',
    '--lg-paper',
    '--lg-card',
    '--lg-track',
    '--lg-hover',
    '--lg-pressed',
  ].flatMap((bg) => [
    ...['--lg-ink', '--lg-muted', '--lg-on-state', '--lg-selected'].map((fg) => ({
      fg,
      bg,
      min: 4.5,
    })),
    ...['--lg-focus', '--lg-edge'].map((fg) => ({ fg, bg, min: 3 })),
  ]),
  { fg: '--lg-switch-fg', bg: '--lg-switch-bg', min: 3 },
  // 正文与元信息文字（WCAG AA 4.5:1）
  { fg: '--text-primary', bg: '--bg-app-solid', min: 4.5 },
  { fg: '--text-primary', bg: '--surface-card', min: 4.5 },
  { fg: '--text-primary', bg: '--surface-card-hover', min: 4.5 },
  { fg: '--text-secondary', bg: '--bg-app-solid', min: 4.5 },
  { fg: '--text-secondary', bg: '--surface-card', min: 4.5 },
  { fg: '--text-secondary', bg: '--surface-card-hover', min: 4.5 },
  { fg: '--text-tertiary', bg: '--bg-app-solid', min: 4.5 },
  { fg: '--text-tertiary', bg: '--surface-card', min: 4.5 },
  { fg: '--text-tertiary', bg: '--surface-card-hover', min: 4.5 },
  { fg: '--accent-fg', bg: '--accent', min: 4.5 },
  { fg: '--accent-fg', bg: '--accent-hover', min: 4.5 },
  { fg: '--danger', bg: '--bg-app-solid', min: 4.5 },
  { fg: '--danger', bg: '--surface-card', min: 4.5 },
  // 同步页的退避徽章、错误横幅和成功提示均为小号正文。
  { fg: '--warning', bg: '--lg-paper', min: 4.5 },
  { fg: '--danger', bg: '--lg-paper', min: 4.5 },
  { fg: '--success', bg: '--lg-card', min: 4.5 },
  // 强调色、焦点环、语义图标与内容类型图标（WCAG AA 非文本 / 大字 3.0:1）
  { fg: '--brand-ui-dark', bg: '--dock-coffee', min: 3.0 },
  { fg: '--dock-close-fg', bg: '--dock-close-bg', base: '--bg-app-solid', min: 3.0 },
  { fg: '--dock-close-hover-fg', bg: '--dock-close-hover-bg', min: 3.0 },
  { fg: '--accent', bg: '--bg-app-solid', min: 3.0 },
  { fg: '--accent', bg: '--surface-card', min: 3.0 },
  { fg: '--accent', bg: '--accent-soft', base: '--bg-app-solid', min: 3.0 },
  { fg: '--focus-ring', bg: '--bg-app-solid', min: 3.0 },
  { fg: '--focus-ring', bg: '--surface-card', min: 3.0 },
  { fg: '--success', bg: '--surface-card', min: 3.0 },
  { fg: '--warning', bg: '--surface-card', min: 3.0 },
  { fg: '--kind-text', bg: '--surface-card', min: 3.0 },
  { fg: '--kind-rich', bg: '--surface-card', min: 3.0 },
  { fg: '--kind-link', bg: '--surface-card', min: 3.0 },
  { fg: '--kind-code', bg: '--surface-card', min: 3.0 },
  { fg: '--kind-image', bg: '--surface-card', min: 3.0 },
  { fg: '--kind-file', bg: '--surface-card', min: 3.0 },
]

const themes = [
  { name: 'light', vars: lightVars },
  { name: 'dark', vars: darkVars },
]

const failures = []

for (const theme of themes) {
  for (const check of CHECKS) {
    const baseBg = check.base ? parseTokenColor(theme.vars, check.base) : undefined
    const bgColor = parseTokenColor(theme.vars, check.bg, baseBg)
    const fgColor = parseTokenColor(theme.vars, check.fg, bgColor)
    const ratio = wcagContrast(fgColor, bgColor)
    if (ratio < check.min) {
      failures.push(
        `[${theme.name}] ${check.fg} on ${check.bg}: ${ratio.toFixed(2)}:1 < ${check.min.toFixed(1)}:1`,
      )
    }
  }
}

if (failures.length > 0) {
  console.error('tokens.css WCAG AA 对比度检查未通过：')
  for (const line of failures) {
    console.error(`  ✗ ${line}`)
  }
  process.exit(1)
}

console.log(`tokens.css contrast check passed (${CHECKS.length * themes.length} pairs verified).`)
