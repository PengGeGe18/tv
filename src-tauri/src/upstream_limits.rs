//! 上游响应体大小上限。移植自 `src/lib/upstream-limits.ts`。
//!
//! 直播订阅 / XMLTV 由用户提供的 URL 驱动，解析前必须先设边界：
//! Content-Length 只能作为快速拒绝，真正的限制必须按流累计，
//! 防止分块传输把几十 MB 内容一次性读进内存。

use futures::StreamExt;

/// 直播订阅（M3U）体积累计上限
pub const MAX_LIVE_PLAYLIST_BYTES: usize = 20 * 1024 * 1024;
/// XMLTV 节目单（压缩态）上限
pub const MAX_XMLTV_COMPRESSED_BYTES: usize = 48 * 1024 * 1024;
/// 源列表订阅（JSON 配置）上限
pub const MAX_SUBSCRIPTION_BYTES: usize = 8 * 1024 * 1024;

fn too_large(label: &str, max_bytes: usize) -> String {
    format!("{}体积超出上限（{}MB）", label, max_bytes / 1024 / 1024)
}

/// 读取响应体字节，超过上限立即中断并报错。
pub async fn read_bytes_with_limit(
    response: reqwest::Response,
    max_bytes: usize,
    label: &str,
) -> Result<Vec<u8>, String> {
    if let Some(declared) = response.content_length() {
        if declared as usize > max_bytes {
            return Err(too_large(label, max_bytes));
        }
    }
    let mut stream = response.bytes_stream();
    let mut out: Vec<u8> = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        if out.len() + chunk.len() > max_bytes {
            return Err(too_large(label, max_bytes));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// 读取响应体为 UTF-8 文本（M3U / JSON 等）。
pub async fn read_text_with_limit(
    response: reqwest::Response,
    max_bytes: usize,
    label: &str,
) -> Result<String, String> {
    let bytes = read_bytes_with_limit(response, max_bytes, label).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// 只读取响应体前 `max_bytes` 字节（m3u8 / 分片前缀）。
pub async fn read_prefix(response: reqwest::Response, max_bytes: usize) -> Vec<u8> {
    let mut stream = response.bytes_stream();
    let mut out: Vec<u8> = Vec::new();
    while out.len() < max_bytes {
        match stream.next().await {
            Some(Ok(chunk)) => out.extend_from_slice(&chunk),
            _ => break,
        }
    }
    out.truncate(max_bytes);
    out
}

/// 只读取响应体前 `max_bytes` 字符（m3u8 文本）。
pub async fn read_text_prefix(response: reqwest::Response, max_bytes: usize) -> String {
    let bytes = read_prefix(response, max_bytes).await;
    String::from_utf8_lossy(&bytes).into_owned()
}
