/**
 * 在关闭设置窗口前有界排空已入队的 `settings_patch` 保存链，
 * 避免关闭瞬间丢弃刚发出的设置补丁，同时保证异常慢请求不会阻塞窗口关闭。
 */
export const SETTINGS_CLOSE_DRAIN_MS = 1_500

export async function drainPendingSaves(
  pending: Promise<unknown>,
  timeoutMs = SETTINGS_CLOSE_DRAIN_MS,
): Promise<void> {
  let timer: ReturnType<typeof setTimeout> | undefined
  try {
    await Promise.race([
      pending.then(
        () => undefined,
        () => undefined,
      ),
      new Promise<void>((resolve) => {
        timer = setTimeout(resolve, timeoutMs)
      }),
    ])
  } finally {
    if (timer !== undefined) clearTimeout(timer)
  }
}
