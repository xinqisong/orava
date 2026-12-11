// 包装 Tauri CLI：运行 `pnpm tauri dev` 时自动合并开发配置文件 `src-tauri/tauri.dev.conf.json`，
// 确保开发版使用独立的产品名（Orava Dev）与标识符，不污染正式版数据目录。

import { spawn } from 'node:child_process'
import path from 'node:path'

const args = process.argv.slice(2)
const isDev = args[0] === 'dev'
const hasCustomConfig = args.includes('--config') || args.includes('-c')

const finalArgs =
  isDev && !hasCustomConfig
    ? ['dev', '--config', 'src-tauri/tauri.dev.conf.json', ...args.slice(1)]
    : args

const tauriBin = path.resolve(
  import.meta.dirname,
  '../node_modules/.bin',
  process.platform === 'win32' ? 'tauri.cmd' : 'tauri',
)

const child = spawn(tauriBin, finalArgs, {
  stdio: 'inherit',
  shell: process.platform === 'win32',
})

child.on('exit', (code, signal) => {
  if (signal) {
    process.kill(process.pid, signal)
    return
  }
  process.exit(code ?? 1)
})
