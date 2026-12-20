/**
 * 在关闭设置窗口前有界排空已入队的 `settings_patch` 保存链，
 * 避免关闭瞬间丢弃刚发出的设置补丁，同时保证异常慢请求不会阻塞窗口关闭。
 */
export const SETTINGS_CLOSE_DRAIN_MS = 1_500

export async function drainPendingSaves(
  pending: Promise<unknown> | (() => Promise<unknown>),
  timeoutMs = SETTINGS_CLOSE_DRAIN_MS,
): Promise<void> {
  let timer: ReturnType<typeof setTimeout> | undefined
  const deadline = new Promise<false>((resolve) => {
    timer = setTimeout(() => {
      resolve(false)
    }, timeoutMs)
  })
  try {
    // 保存链可能在等待期间追加。每轮复用同一个截止时间。
    let tail = typeof pending === 'function' ? pending() : pending
    while (
      await Promise.race([
        deadline,
        tail.then(
          () => true,
          () => true,
        ),
      ])
    ) {
      if (typeof pending !== 'function') return
      const next = pending()
      if (next === tail) return
      tail = next
    }
  } finally {
    if (timer !== undefined) clearTimeout(timer)
  }
}
