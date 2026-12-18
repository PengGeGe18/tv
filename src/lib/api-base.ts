let base = '';

/**
 * 拼接接口地址。
 * 桌面端窗口直接加载内嵌服务（同源），相对路径即可；
 * 移动端 WebView 加载的是内置静态资源，必须显式指向 127.0.0.1 上的内嵌服务。
 */
export function apiUrl(path: string): string {
  return base ? `${base}${path}` : path;
}

/**
 * 移动端启动时先向 Rust 侧要内嵌服务端口（`get_api_base`），
 * 否则 `/api/*` 会落到 Tauri 的静态资源处理器上直接 404。
 */
export async function initApiBase(): Promise<void> {
  if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) return;
  try {
    const { invoke } = await import('@tauri-apps/api/core');
    const value = await invoke<string>('get_api_base');
    if (value) base = value.replace(/\/+$/, '');
  } catch {
    // 取不到就继续走相对路径（桌面端窗口本来就加载自该服务）
  }
}
