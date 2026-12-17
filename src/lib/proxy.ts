// 把上游地址包装成本站代理地址（同源同鉴权）
export function proxyUrl(url: string): string {
  return `/api/proxy?url=${encodeURIComponent(url)}`;
}

// 直播流长连接代理
export function liveStreamUrl(url: string): string {
  return `/api/live/stream?url=${encodeURIComponent(url)}`;
}
