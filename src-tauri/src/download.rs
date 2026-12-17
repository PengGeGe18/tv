//! 整集离线下载。移植自原版 `src/lib/m3u8-downloader.ts` 的下载链路。
//!
//! 与原版的差异（桌面端取舍）：
//! - 下载在**后端**执行并落盘到 `~/Downloads/tv/`。桌面版是 WKWebView，
//!   浏览器式的 Blob + `<a download>` 不会触发保存，必须由原生侧写文件；
//! - 分片并发下载到临时目录后按序拼接，避免整集常驻内存；
//! - 支持 AES-128 解密；SAMPLE-AES / BYTERANGE 等明确拒绝而不是产出坏文件；
//! - 进度通过 `/api/download` 轮询（不依赖 Tauri IPC，浏览器部署同样可用）。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::api_error::json_error;
use crate::http_client::{header_map, FetchOptions};
use crate::m3u8::{is_m3u8_target_url, make_absolute};
use crate::state::AppState;
use crate::upstream_limits::read_text_with_limit;

/// 播放列表上限
const MAX_PLAYLIST_BYTES: usize = 4 * 1024 * 1024;
/// 单分片上限（避免异常响应把内存吃满）
const MAX_SEGMENT_BYTES: usize = 128 * 1024 * 1024;
const CONCURRENCY: usize = 4;
const SEGMENT_RETRIES: usize = 2;
const MAX_TASKS: usize = 30;
const SEGMENT_TIMEOUT_MS: u64 = 30_000;
const PLAYLIST_TIMEOUT_MS: u64 = 20_000;

// —— 任务模型 ——

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadTask {
    pub id: String,
    pub title: String,
    pub url: String,
    /// queued | downloading | processing | done | error | canceled
    pub status: String,
    pub current: u32,
    pub total: u32,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    pub created_at: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DownloadBody {
    pub url: String,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CancelBody {
    pub id: String,
}

fn tasks() -> &'static DashMap<String, DownloadTask> {
    static MAP: OnceLock<DashMap<String, DownloadTask>> = OnceLock::new();
    MAP.get_or_init(DashMap::new)
}

fn cancels() -> &'static DashMap<String, Arc<AtomicBool>> {
    static MAP: OnceLock<DashMap<String, Arc<AtomicBool>>> = OnceLock::new();
    MAP.get_or_init(DashMap::new)
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn new_task_id() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    format!("dl_{}_{}", now_ms(), SEQ.fetch_add(1, Ordering::Relaxed))
}

fn update_task<F: FnOnce(&mut DownloadTask)>(id: &str, f: F) {
    if let Some(mut entry) = tasks().get_mut(id) {
        f(&mut entry);
    }
}

fn is_canceled(flag: &AtomicBool) -> bool {
    flag.load(Ordering::Relaxed)
}

// —— 文件名 ——

fn sanitize_filename(raw: &str) -> String {
    let replaced: String = raw
        .trim()
        .chars()
        .map(|c| if "/\\:*?\"<>|".contains(c) { '_' } else { c })
        .collect();
    let compact = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let limited: String = compact.chars().take(80).collect();
    if limited.is_empty() {
        "video".to_string()
    } else {
        limited
    }
}

fn downloads_dir() -> PathBuf {
    // 可用 DOWNLOAD_DIR 覆盖（测试、便携盘等场景）
    if let Ok(dir) = std::env::var("DOWNLOAD_DIR") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    Path::new(&home).join("Downloads").join("tv")
}

// —— 播放列表解析 ——

#[derive(Debug, Clone, PartialEq)]
pub struct KeyInfo {
    pub uri: String,
    pub iv: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct MediaPlaylist {
    pub segments: Vec<String>,
    pub key: Option<KeyInfo>,
    pub media_sequence: u64,
    /// 初始化段（fMP4）
    pub init: Option<String>,
    /// 不支持的加密方式（SAMPLE-AES 等）
    pub unsupported_key: Option<String>,
    /// 使用了 BYTERANGE 分片
    pub byterange: bool,
}

fn attr(line: &str, name: &str) -> Option<String> {
    let needle = format!("{}=", name);
    let idx = line.find(&needle)? + needle.len();
    let rest = &line[idx..];
    if let Some(stripped) = rest.strip_prefix('"') {
        stripped.find('"').map(|end| stripped[..end].to_string())
    } else {
        let end = rest.find(',').unwrap_or(rest.len());
        Some(rest[..end].trim().to_string())
    }
}

/// 解析 media playlist；分片/密钥地址按播放列表最终地址锚成绝对地址。
pub fn parse_media_playlist(text: &str, base_url: &str) -> MediaPlaylist {
    let mut pl = MediaPlaylist::default();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-KEY:") {
            let method = attr(rest, "METHOD").unwrap_or_default();
            if method.eq_ignore_ascii_case("AES-128") {
                if let Some(uri) = attr(rest, "URI") {
                    pl.key = Some(KeyInfo {
                        uri: make_absolute(&uri, base_url),
                        iv: attr(rest, "IV").map(|v| {
                            v.trim_start_matches("0x").trim_start_matches("0X").to_lowercase()
                        }),
                    });
                }
            } else if !method.is_empty() && !method.eq_ignore_ascii_case("NONE") {
                pl.unsupported_key = Some(method);
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            if let Some(uri) = attr(rest, "URI") {
                pl.init = Some(make_absolute(&uri, base_url));
            }
            continue;
        }
        if line.starts_with("#EXT-X-BYTERANGE") {
            pl.byterange = true;
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            pl.media_sequence = rest.trim().parse().unwrap_or(0);
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        pl.segments.push(make_absolute(line, base_url));
    }
    pl
}

/// master playlist 选最高档（短边优先，其次码率）；非 master 返回 None。
pub fn pick_best_variant(text: &str, base_url: &str) -> Option<String> {
    if !text.contains("#EXT-X-STREAM-INF") {
        return None;
    }
    let mut best: Option<(u64, String)> = None;
    let mut pending: Option<u64> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with("#EXT-X-STREAM-INF") {
            let bandwidth = attr(line, "BANDWIDTH").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
            let height = attr(line, "RESOLUTION")
                .and_then(|v| v.split('x').nth(1).map(|h| h.to_string()))
                .and_then(|h| h.parse::<u64>().ok())
                .unwrap_or(0);
            pending = Some(height.saturating_mul(1_000_000).saturating_add(bandwidth));
            continue;
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(score) = pending.take() {
            let url = make_absolute(line, base_url);
            if best.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
                best = Some((score, url));
            }
        }
    }
    best.map(|(_, url)| url)
}

/// AES-128-CBC 的 IV：显式 IV 优先，否则用媒体序列号（16 字节大端）。
pub fn segment_iv(explicit: Option<&str>, media_sequence: u64, index: u64) -> [u8; 16] {
    let mut iv = [0u8; 16];
    if let Some(hex) = explicit {
        let cleaned: String = hex.chars().filter(|c| c.is_ascii_hexdigit()).collect();
        // 显式 IV 按 16 字节右对齐：过长的取低 128 位，奇数长度左侧补 0
        let mut hex = cleaned;
        if hex.len() % 2 == 1 {
            hex.insert(0, '0');
        }
        if hex.len() > 32 {
            hex = hex[hex.len() - 32..].to_string();
        }
        let padded = format!("{:0>32}", hex);
        for i in 0..16 {
            iv[i] = u8::from_str_radix(&padded[i * 2..i * 2 + 2], 16).unwrap_or(0);
        }
        return iv;
    }
    let seq = media_sequence.wrapping_add(index) as u128;
    iv.copy_from_slice(&seq.to_be_bytes());
    iv
}

fn decrypt_segment(data: &[u8], key: &[u8], iv: &[u8; 16]) -> Result<Vec<u8>, String> {
    use cbc::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
    type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;
    let mut buf = data.to_vec();
    let out = Aes128CbcDec::new_from_slices(key, iv)
        .map_err(|_| "AES-128 密钥长度不正确".to_string())?
        .decrypt_padded_mut::<Pkcs7>(&mut buf)
        .map_err(|_| "分片解密失败（密钥/IV 不匹配）".to_string())?;
    Ok(out.to_vec())
}

// —— 网络 ——

fn get_opts(timeout_ms: u64) -> FetchOptions {
    FetchOptions {
        method: reqwest::Method::GET,
        headers: header_map(&[("Accept", "*/*")]),
        timeout_ms: Some(timeout_ms),
        allow_private: true,
        ..Default::default()
    }
}

struct PlaylistFetch {
    text: String,
    final_url: String,
}

async fn open_stream(state: &AppState, url: &str) -> Result<crate::http_client::FetchResult, String> {
    let fetched = state
        .http
        .fetch_with_safe_redirects(url, get_opts(PLAYLIST_TIMEOUT_MS))
        .await
        .map_err(|e| format!("请求失败: {e}"))?;
    let status = fetched.response.status();
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }
    Ok(fetched)
}

fn content_type_of(resp: &reqwest::Response) -> String {
    resp.headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string()
}

async fn fetch_playlist(state: &AppState, url: &str) -> Result<PlaylistFetch, String> {
    let fetched = open_stream(state, url).await?;
    let final_url = fetched.final_url.clone();
    let text = read_text_with_limit(fetched.response, MAX_PLAYLIST_BYTES, "播放列表").await?;
    Ok(PlaylistFetch { text, final_url })
}

async fn fetch_bytes(state: &AppState, url: &str, label: &str) -> Result<Vec<u8>, String> {
    let fetched = state
        .http
        .fetch_with_safe_redirects(url, get_opts(SEGMENT_TIMEOUT_MS))
        .await
        .map_err(|e| format!("{}请求失败: {e}", label))?;
    let status = fetched.response.status();
    if !status.is_success() {
        return Err(format!("{}响应 HTTP {}", label, status.as_u16()));
    }
    let bytes = fetched.response.bytes().await.map_err(|e| format!("{}读取失败: {e}", label))?;
    if bytes.len() > MAX_SEGMENT_BYTES {
        return Err(format!("{}体积超出上限", label));
    }
    Ok(bytes.to_vec())
}

/// 把一段数据以同源请求形式拿回来（分片重试 2 次）
async fn fetch_segment_with_retry(state: &AppState, url: &str, index: usize) -> Result<Vec<u8>, String> {
    let mut last = String::new();
    for attempt in 0..=SEGMENT_RETRIES {
        match fetch_bytes(state, url, "分片").await {
            Ok(b) => return Ok(b),
            Err(e) => {
                last = e;
                if attempt < SEGMENT_RETRIES {
                    tokio::time::sleep(std::time::Duration::from_millis(600 * (attempt as u64 + 1))).await;
                }
            }
        }
    }
    Err(format!("分片 {} 下载失败: {}", index + 1, last))
}

// —— 下载执行 ——

enum JobError {
    Canceled,
    Fail(String),
}

impl From<String> for JobError {
    fn from(value: String) -> Self {
        JobError::Fail(value)
    }
}

fn extension_for(pl: &MediaPlaylist, url: &str) -> &'static str {
    if pl.init.is_some() {
        return ".mp4";
    }
    let lowered = url.to_lowercase();
    let path = lowered.split(['?', '#']).next().unwrap_or("");
    if path.ends_with(".mp4") {
        ".mp4"
    } else if path.ends_with(".flv") {
        ".flv"
    } else if path.ends_with(".m4s") {
        ".mp4"
    } else {
        ".ts"
    }
}

async fn run_hls(
    state: &AppState,
    task_id: &str,
    cancel: Arc<AtomicBool>,
    playlist: PlaylistFetch,
) -> Result<(PathBuf, u64), JobError> {
    let mut text = playlist.text;
    let mut base = playlist.final_url;
    if let Some(variant) = pick_best_variant(&text, &base) {
        let sub = fetch_playlist(state, &variant).await?;
        text = sub.text;
        base = sub.final_url;
    }
    let pl = parse_media_playlist(&text, &base);
    if let Some(method) = pl.unsupported_key {
        return Err(JobError::Fail(format!("不支持的加密方式 {method}（仅支持 AES-128）")));
    }
    if pl.byterange {
        return Err(JobError::Fail("该集使用 BYTERANGE 分片，暂不支持下载".into()));
    }
    let total = pl.segments.len();
    if total == 0 {
        return Err(JobError::Fail("播放列表中没有可下载的分片".into()));
    }

    let task = tasks().get(task_id).map(|t| t.clone()).ok_or(JobError::Canceled)?;
    let ext = extension_for(&pl, &task.url);
    std::fs::create_dir_all(downloads_dir()).map_err(|e| JobError::Fail(format!("创建目录失败: {e}")))?;
    let file_path = downloads_dir().join(format!(
        "{}_{}{}",
        sanitize_filename(&task.title),
        &task_id[task_id.len().saturating_sub(6)..],
        ext
    ));
    let temp_dir = std::env::temp_dir().join(format!("tv-dl-{task_id}"));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir)
        .await
        .map_err(|e| JobError::Fail(format!("创建临时目录失败: {e}")))?;

    update_task(task_id, |t| {
        t.status = "downloading".into();
        t.total = total as u32;
    });

    // 初始化段（fMP4）：先取回，拼接时写在最前
    let init_data = match &pl.init {
        Some(uri) => Some(fetch_bytes(state, uri, "初始化段").await?),
        None => None,
    };

    // —— 并发下载分片到临时目录 ——
    let queue = Arc::new(Mutex::new(VecDeque::from_iter(0..total)));
    let progress_bytes = Arc::new(AtomicU64::new(init_data.as_ref().map(|d| d.len() as u64).unwrap_or(0)));
    let failed = Arc::new(Mutex::new(None::<String>));
    let mut handles = Vec::new();
    for _ in 0..CONCURRENCY.min(total) {
        let state = state.clone();
        let queue = queue.clone();
        let segs = pl.segments.clone();
        let temp_dir = temp_dir.clone();
        let failed = failed.clone();
        let progress_bytes = progress_bytes.clone();
        let task_id = task_id.to_string();
        let cancel = cancel.clone();
        handles.push(tokio::spawn(async move {
            loop {
                if is_canceled(cancel.as_ref()) {
                    return;
                }
                let next = { queue.lock().await.pop_front() };
                let Some(index) = next else { return };
                if let Some(err) = failed.lock().await.clone() {
                    let _ = err;
                    return;
                }
                match fetch_segment_with_retry(&state, &segs[index], index).await {
                    Ok(bytes) => {
                        let part = temp_dir.join(format!("{:06}.part", index));
                        if let Err(e) = tokio::fs::write(&part, &bytes).await {
                            *failed.lock().await = Some(format!("写入临时分片失败: {e}"));
                            return;
                        }
                        progress_bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                        let done = total - queue.lock().await.len();
                        let bytes_now = progress_bytes.load(Ordering::Relaxed);
                        update_task(&task_id, |t| {
                            t.current = done as u32;
                            t.bytes = bytes_now;
                        });
                    }
                    Err(e) => {
                        *failed.lock().await = Some(e);
                        return;
                    }
                }
            }
        }));
    }
    for h in handles {
        let _ = h.await;
    }
    if is_canceled(cancel.as_ref()) {
        let _ = tokio::fs::remove_dir_all(&temp_dir).await;
        return Err(JobError::Canceled);
    }
    if let Some(err) = failed.lock().await.clone() {
        let _ = tokio::fs::remove_dir_all(&temp_dir).await;
        return Err(JobError::Fail(err));
    }

    // —— 解密 + 顺序拼接 ——
    update_task(task_id, |t| t.status = "processing".into());
    let aes_key = match &pl.key {
        Some(k) => Some(fetch_bytes(state, &k.uri, "解密密钥").await?),
        None => None,
    };

    let mut file = tokio::fs::File::create(&file_path)
        .await
        .map_err(|e| JobError::Fail(format!("创建文件失败: {e}")))?;
    use tokio::io::AsyncWriteExt;
    let mut written: u64 = 0;
    if let Some(init) = &init_data {
        file.write_all(init)
            .await
            .map_err(|e| JobError::Fail(format!("写入失败: {e}")))?;
        written += init.len() as u64;
    }
    for index in 0..total {
        if is_canceled(cancel.as_ref()) {
            drop(file);
            let _ = tokio::fs::remove_file(&file_path).await;
            let _ = tokio::fs::remove_dir_all(&temp_dir).await;
            return Err(JobError::Canceled);
        }
        let part = temp_dir.join(format!("{:06}.part", index));
        let raw = tokio::fs::read(&part)
            .await
            .map_err(|e| JobError::Fail(format!("读取临时分片失败: {e}")))?;
        let data = match (&aes_key, &pl.key) {
            (Some(key), Some(info)) => {
                let iv = segment_iv(info.iv.as_deref(), pl.media_sequence, index as u64);
                decrypt_segment(&raw, key, &iv)?
            }
            _ => raw,
        };
        file.write_all(&data)
            .await
            .map_err(|e| JobError::Fail(format!("写入失败: {e}")))?;
        written += data.len() as u64;
        update_task(task_id, |t| {
            t.current = (index + 1) as u32;
            t.bytes = written;
        });
    }
    file.flush().await.map_err(|e| JobError::Fail(format!("写入失败: {e}")))?;
    drop(file);
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    Ok((file_path, written))
}

/// 直链（mp4/flv/ts）：流式落盘（复用已建立的响应，避免二次请求）
async fn run_direct(
    _state: &AppState,
    task_id: &str,
    cancel: &AtomicBool,
    url: &str,
    fetched: crate::http_client::FetchResult,
) -> Result<(PathBuf, u64), JobError> {
    let total_bytes = fetched.response.content_length().unwrap_or(0);
    let task = tasks().get(task_id).map(|t| t.clone()).ok_or(JobError::Canceled)?;
    std::fs::create_dir_all(downloads_dir()).map_err(|e| JobError::Fail(format!("创建目录失败: {e}")))?;
    let lowered = url.to_lowercase();
    let path = lowered.split(['?', '#']).next().unwrap_or("");
    let ext = if path.ends_with(".mp4") {
        ".mp4"
    } else if path.ends_with(".flv") {
        ".flv"
    } else {
        ".ts"
    };
    let file_path = downloads_dir().join(format!(
        "{}_{}{}",
        sanitize_filename(&task.title),
        &task_id[task_id.len().saturating_sub(6)..],
        ext
    ));
    let mut file = tokio::fs::File::create(&file_path)
        .await
        .map_err(|e| JobError::Fail(format!("创建文件失败: {e}")))?;
    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;
    let mut stream = fetched.response.bytes_stream();
    let mut written: u64 = 0;
    update_task(task_id, |t| {
        t.status = "downloading".into();
        t.total = total_bytes.min(u32::MAX as u64) as u32;
    });
    while let Some(chunk) = stream.next().await {
        if is_canceled(cancel) {
            drop(file);
            let _ = tokio::fs::remove_file(&file_path).await;
            return Err(JobError::Canceled);
        }
        let chunk = chunk.map_err(|e| JobError::Fail(format!("读取失败: {e}")))?;
        file.write_all(&chunk)
            .await
            .map_err(|e| JobError::Fail(format!("写入失败: {e}")))?;
        written += chunk.len() as u64;
        update_task(task_id, |t| {
            t.current = written as u32;
            t.bytes = written;
        });
    }
    file.flush().await.map_err(|e| JobError::Fail(format!("写入失败: {e}")))?;
    Ok((file_path, written))
}

async fn run_task(state: AppState, task: DownloadTask, cancel: Arc<AtomicBool>) {
    let id = task.id.clone();
    let result = async {
        let fetched = open_stream(&state, &task.url).await?;
        let content_type = content_type_of(&fetched.response);
        let is_playlist = is_m3u8_target_url(&task.url) || content_type.to_lowercase().contains("mpegurl");
        if is_playlist {
            let final_url = fetched.final_url.clone();
            let text = read_text_with_limit(fetched.response, MAX_PLAYLIST_BYTES, "播放列表").await?;
            run_hls(&state, &id, cancel.clone(), PlaylistFetch { text, final_url }).await
        } else {
            run_direct(&state, &id, &cancel, &task.url, fetched).await
        }
    }
    .await;

    match result {
        Ok((path, bytes)) => {
            let path_str = path.to_string_lossy().to_string();
            update_task(&id, |t| {
                t.status = "done".into();
                t.bytes = bytes;
                t.file_path = Some(path_str);
                t.error = None;
            });
        }
        Err(JobError::Canceled) => {
            update_task(&id, |t| {
                t.status = "canceled".into();
                t.error = Some("已取消".into());
            });
        }
        Err(JobError::Fail(msg)) => {
            update_task(&id, |t| {
                t.status = "error".into();
                t.error = Some(msg);
            });
        }
    }
    cancels().remove(&id);
}

// —— 路由处理 ——

/// GET /api/download → 任务列表（新→旧）
pub async fn download_list() -> Response {
    let mut list: Vec<DownloadTask> = tasks().iter().map(|e| e.value().clone()).collect();
    list.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Json(list).into_response()
}

/// POST /api/download body `{ url, title }`
pub async fn download_start(State(state): State<AppState>, Json(body): Json<DownloadBody>) -> Response {
    let url = body.url.trim().to_string();
    let lowered = url.to_lowercase();
    if !(lowered.starts_with("http://") || lowered.starts_with("https://")) {
        return json_error("无效的下载地址", 400);
    }
    // 同一条目重复点击：复用未结束任务
    if let Some(existing) = tasks()
        .iter()
        .find(|e| e.url == url && matches!(e.status.as_str(), "queued" | "downloading" | "processing"))
    {
        return Json(existing.value().clone()).into_response();
    }
    if tasks().len() >= MAX_TASKS {
        let mut finished: Vec<(u64, String)> = tasks()
            .iter()
            .filter(|e| matches!(e.status.as_str(), "done" | "error" | "canceled"))
            .map(|e| (e.created_at, e.key().clone()))
            .collect();
        finished.sort();
        for (_, key) in finished {
            tasks().remove(&key);
            if tasks().len() < MAX_TASKS {
                break;
            }
        }
    }

    let title = body
        .title
        .map(|t| sanitize_filename(&t))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "video".to_string());
    let task = DownloadTask {
        id: new_task_id(),
        title,
        url,
        status: "queued".into(),
        current: 0,
        total: 0,
        bytes: 0,
        error: None,
        file_path: None,
        created_at: now_ms(),
    };
    tasks().insert(task.id.clone(), task.clone());
    let cancel = Arc::new(AtomicBool::new(false));
    cancels().insert(task.id.clone(), cancel.clone());
    let state2 = state.clone();
    let task2 = task.clone();
    tokio::spawn(async move { run_task(state2, task2, cancel).await });
    Json(task).into_response()
}

/// POST /api/download/cancel body `{ id }`
pub async fn download_cancel(Json(body): Json<CancelBody>) -> Response {
    if let Some(flag) = cancels().get(&body.id) {
        flag.store(true, Ordering::Relaxed);
    }
    if let Some(task) = tasks().get(&body.id) {
        if matches!(task.status.as_str(), "done" | "error" | "canceled") {
            return Json(serde_json::json!({ "success": true })).into_response();
        }
    }
    update_task(&body.id, |t| t.error = Some("正在取消…".into()));
    Json(serde_json::json!({ "success": true })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_highest_variant() {
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=1280x720\n7/index.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=3000000,RESOLUTION=1920x1080\n10/index.m3u8\n";
        assert_eq!(
            pick_best_variant(master, "https://x.com/master.m3u8").as_deref(),
            Some("https://x.com/10/index.m3u8")
        );
        assert!(pick_best_variant("#EXTM3U\n#EXTINF:6,\na.ts\n", "https://x.com/i.m3u8").is_none());
    }

    #[test]
    fn parses_segments_and_key() {
        let media = "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:7\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x0123\n#EXTINF:6,\nseg1.ts\n#EXTINF:6,\nhttps://b.com/seg2.ts\n";
        let pl = parse_media_playlist(media, "https://x.com/path/index.m3u8");
        assert_eq!(pl.segments, vec![
            "https://x.com/path/seg1.ts".to_string(),
            "https://b.com/seg2.ts".to_string()
        ]);
        assert_eq!(pl.media_sequence, 7);
        let key = pl.key.unwrap();
        assert_eq!(key.uri, "https://x.com/path/key.bin");
        assert_eq!(key.iv.as_deref(), Some("0123"));
    }

    #[test]
    fn rejects_sample_aes_and_marks_byterange() {
        let pl = parse_media_playlist(
            "#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"k\"\n#EXT-X-BYTERANGE:1000@0\n#EXTINF:6,\na.ts\n",
            "https://x.com/i.m3u8",
        );
        assert_eq!(pl.unsupported_key.as_deref(), Some("SAMPLE-AES"));
        assert!(pl.byterange);
    }

    #[test]
    fn parses_init_segment() {
        let pl = parse_media_playlist(
            "#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:6,\na.m4s\n",
            "https://x.com/v/i.m3u8",
        );
        assert_eq!(pl.init.as_deref(), Some("https://x.com/v/init.mp4"));
        assert_eq!(pl.segments.len(), 1);
    }

    #[test]
    fn iv_defaults_to_media_sequence() {
        let iv = segment_iv(None, 5, 2);
        assert_eq!(iv[15], 7);
        assert_eq!(&iv[..15], &[0u8; 15]);
        let iv = segment_iv(Some("0x000000000000000000000000000000ff"), 0, 0);
        assert_eq!(iv[15], 0xff);
    }

    #[test]
    fn sanitizes_filenames() {
        assert_eq!(sanitize_filename(" 影片: 第1集/终 "), "影片_ 第1集_终");
        assert_eq!(sanitize_filename("   "), "video");
        assert_eq!(sanitize_filename(&"a".repeat(100)).len(), 80);
    }

    #[test]
    fn extension_follows_playlist_kind() {
        let mut pl = MediaPlaylist::default();
        assert_eq!(extension_for(&pl, "https://x.com/a.m3u8"), ".ts");
        assert_eq!(extension_for(&pl, "https://x.com/a.mp4"), ".mp4");
        pl.init = Some("https://x.com/init.mp4".into());
        assert_eq!(extension_for(&pl, "https://x.com/a.m3u8"), ".mp4");
    }
}
