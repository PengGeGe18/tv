//! 直播频道批量测活（分片级）。移植自 `src/app/api/live/probe/route.ts`。
//!
//! 单级「manifest 可访问」不足以判断可播：大量 IPTV 源 manifest 正常但分片请求被拒。
//! 因此探测追到真实分片：
//!
//!   m3u8 → [master playlist → 第一个 variant] → media playlist → 初始化段/最新分片
//!   分片以 `Range: bytes=0-1` 请求，收到响应头即断开 body，不下载媒体数据；
//!   manifest 请求**不带 Range**（部分源会严格按 Range 截断，只回 2 字节）。
//!
//! 结果 `level` 标识探测深度：segment=分片级（最可信）/ manifest=仅列表可达 / head=单级直探。

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::Json;
use dashmap::DashMap;
use futures::StreamExt;
use regex::Regex;
use serde::Deserialize;
use tokio::sync::Semaphore;

use crate::http_client::{header_map, FetchOptions};
use crate::state::AppState;
use crate::types::{LiveProbeBody, LiveProbeResponse, LiveProbeResult};
use crate::upstream_limits::read_text_prefix;

const MAX_URLS: usize = 50;
const CONCURRENCY: usize = 16;
/// 单个频道三级探测的总预算（含各级请求）
const URL_BUDGET_MS: u64 = 10_000;
/// 单级请求上限（入口/variant），避免某一级吃光总预算
const LEVEL_TIMEOUT_MS: u64 = 5_000;
/// 分片级最长等待
const SEGMENT_TIMEOUT_MS: u64 = 4_000;
/// 分片吞吐采样目标字节数
const THROUGHPUT_BYTES: usize = 128 * 1024;
const THROUGHPUT_BUDGET_MS: u64 = 2_500;
const THROUGHPUT_MIN_REMAINING_MS: i64 = 1_500;
const CACHE_TTL_OK_MS: u64 = 30 * 60 * 1000;
const CACHE_TTL_FAIL_MS: u64 = 2 * 60 * 1000;
const CACHE_MAX_ENTRIES: usize = 20_000;
/// 单 host 在途请求上限：同一运营商的频道常共用 host，不限流会打挂弱源
const HOST_CONCURRENCY: usize = 3;
/// m3u8 只读头部
const M3U8_MAX_BYTES: usize = 512 * 1024;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Deserialize)]
pub struct StreamQuery {
    pub stream: Option<String>,
}

struct FetchHead {
    ok: bool,
    status: u16,
    text: Option<String>,
    final_url: String,
    content_type: String,
    is_m3u8: bool,
}

fn error_placeholder_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(^|/)(error|errors|status|denied|forbidden|expired|invalid|pirated|unauthorized)([_\-./]|$)",
        )
        .unwrap()
    })
}

fn codecs_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?i)CODECS="([^"]+)""#).unwrap())
}

/// 明显的网页/接口响应（200 的 HTML/JSON 错误页不能当成流）
fn is_web_page_type(content_type: &str) -> bool {
    let ct = content_type.to_lowercase();
    ct.contains("text/html")
        || ct.contains("application/xhtml")
        || ct.contains("application/json")
        || ct.contains("text/xml")
        || ct.contains("application/xml")
}

/// 源站 Referer：部分 IPTV 源校验 Referer 才放行
fn referer_of(url: &str) -> Option<String> {
    url::Url::parse(url)
        .ok()
        .map(|u| format!("{}/", u.origin().ascii_serialization()))
}

fn uri_attr_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"URI="([^"]+)""#).unwrap())
}

/// 请求一个资源，拿到响应头即断开 body（m3u8 额外读取文本以供解析）。
async fn fetch_headers_only(
    state: &AppState,
    url: &str,
    timeout_ms: u64,
    referer: Option<&str>,
    range: bool,
) -> Result<FetchHead, String> {
    let ua = state.config.user_agent.clone();
    let mut pairs: Vec<(&str, &str)> = vec![("User-Agent", ua.as_str()), ("Accept", "*/*")];
    if range {
        pairs.push(("Range", "bytes=0-1"));
    }
    if let Some(r) = referer {
        pairs.push(("Referer", r));
    }
    let opts = FetchOptions {
        method: reqwest::Method::GET,
        headers: header_map(&pairs),
        timeout_ms: Some(timeout_ms),
        allow_private: true,
        ..Default::default()
    };
    let fetched = state
        .http
        .fetch_with_safe_redirects(url, opts)
        .await
        .map_err(|e| e.to_string())?;

    let status = fetched.response.status().as_u16();
    let ok = fetched.response.status().is_success();
    let content_type = fetched
        .response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let lowered = url.to_lowercase();
    let path_only = lowered.split(['?', '#']).next().unwrap_or("");
    let is_m3u8 = content_type.contains("mpegurl") || path_only.ends_with(".m3u8");

    let text = if is_m3u8 {
        Some(read_text_prefix(fetched.response, M3U8_MAX_BYTES).await)
    } else {
        None
    };

    Ok(FetchHead { ok, status, text, final_url: fetched.final_url, content_type, is_m3u8 })
}

fn header_ok(text: &str) -> bool {
    text.trim_start_matches('\u{feff}').trim_start().starts_with("#EXTM3U")
}

/// 从 media playlist 选一个分片：优先初始化段（EXT-X-MAP），否则取窗口内最后一个（最新）分片。
fn last_segment_url(content: &str, base_url: &str) -> Option<String> {
    let base = url::Url::parse(base_url).ok()?;
    let mut last: Option<String> = None;
    for raw_line in content.split('\n') {
        let line = raw_line.trim().trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if line.starts_with("#EXT-X-MAP") {
            if let Some(caps) = uri_attr_re().captures(line) {
                if let Ok(u) = base.join(&caps[1]) {
                    return Some(u.to_string());
                }
            }
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        if let Ok(u) = base.join(line) {
            last = Some(u.to_string());
        }
    }
    last
}

/// 从 master playlist 取第一个 variant；无 STREAM-INF 视为 media playlist 返回 None。
/// 外层 `Some(Err)` 表示是 master playlist 但没找到地址。
fn first_variant_url(content: &str, base_url: &str) -> Result<Option<String>, ()> {
    if !content.contains("#EXT-X-STREAM-INF") {
        return Ok(None);
    }
    let base = match url::Url::parse(base_url) {
        Ok(b) => b,
        Err(_) => return Err(()),
    };
    let lines: Vec<&str> = content.split('\n').map(|l| l.trim().trim_end_matches('\r')).collect();
    for (i, line) in lines.iter().enumerate() {
        if !line.starts_with("#EXT-X-STREAM-INF") {
            continue;
        }
        for next in lines.iter().skip(i + 1) {
            if next.is_empty() || next.starts_with('#') {
                continue;
            }
            return match base.join(next) {
                Ok(u) => Ok(Some(u.to_string())),
                Err(_) => Err(()),
            };
        }
    }
    Err(())
}

fn extract_codecs(content: &str) -> Option<String> {
    codecs_re()
        .captures(content)
        .map(|c| c[1].trim().to_string())
        .filter(|s| !s.is_empty())
}

fn elapsed_ms(start: Instant) -> u64 {
    start.elapsed().as_millis() as u64
}

/// 分片吞吐采样：Range 拉 128KB（或 2.5s 截止），按实际收到的字节数估算 kbps。
async fn measure_throughput(state: &AppState, segment_url: &str, referer: Option<&str>) -> Option<u64> {
    let ua = state.config.user_agent.clone();
    let mut pairs: Vec<(&str, &str)> = vec![
        ("User-Agent", ua.as_str()),
        ("Accept", "*/*"),
        ("Range", "bytes=0-131071"),
    ];
    if let Some(r) = referer {
        pairs.push(("Referer", r));
    }
    let opts = FetchOptions {
        method: reqwest::Method::GET,
        headers: header_map(&pairs),
        timeout_ms: Some(3_000),
        allow_private: true,
        ..Default::default()
    };
    let start = Instant::now();
    let fetched = state.http.fetch_with_safe_redirects(segment_url, opts).await.ok()?;
    if !fetched.response.status().is_success() {
        return None;
    }
    let mut stream = fetched.response.bytes_stream();
    let mut bytes: usize = 0;
    loop {
        let left = THROUGHPUT_BUDGET_MS as i64 - elapsed_ms(start) as i64;
        if left <= 0 {
            break;
        }
        match tokio::time::timeout(Duration::from_millis(left as u64), stream.next()).await {
            Ok(Some(Ok(chunk))) => {
                bytes += chunk.len();
                if bytes >= THROUGHPUT_BYTES {
                    break;
                }
            }
            _ => break,
        }
    }
    let secs = start.elapsed().as_secs_f64();
    if bytes == 0 || secs < 0.05 {
        return None;
    }
    Some(((bytes as f64 * 8.0) / secs / 1000.0).round() as u64)
}

/// 三级探测：入口 manifest →（master 时穿透 variant）→ 分片
async fn probe_one(state: &AppState, url: &str) -> LiveProbeResult {
    let start = Instant::now();
    let deadline = start + Duration::from_millis(URL_BUDGET_MS);
    let remaining = || (deadline.saturating_duration_since(Instant::now())).as_millis() as i64;
    let timeout_for_level = || {
        let left = remaining();
        let capped = std::cmp::min(LEVEL_TIMEOUT_MS as i64, left);
        std::cmp::max(500, capped) as u64
    };

    let referer = referer_of(url);
    let referer_ref = referer.as_deref();

    let fail = |status: Option<u16>, ms: u64, level: Option<&str>, error: String| LiveProbeResult {
        url: url.to_string(),
        ok: false,
        status,
        ms: Some(ms),
        level: level.map(|s| s.to_string()),
        error: Some(error),
        codec: None,
        timed_out: None,
        kbps: None,
    };

    // 第一级：入口地址
    let entry = match fetch_headers_only(state, url, timeout_for_level(), referer_ref, false).await {
        Ok(head) => head,
        Err(e) => {
            let timed_out = Instant::now() >= deadline;
            let mut r = fail(
                None,
                elapsed_ms(start),
                None,
                if timed_out {
                    format!("探测超时（{}ms）", URL_BUDGET_MS)
                } else {
                    e
                },
            );
            if timed_out {
                r.timed_out = Some(true);
            }
            return r;
        }
    };
    if !entry.ok {
        return fail(Some(entry.status), elapsed_ms(start), None, format!("入口响应 {}", entry.status));
    }

    // 令牌失效/账号异常时源常重定向到错误提示资源：HTTP 层 200 但本质不可用
    if entry.final_url != url {
        if let Ok(parsed) = url::Url::parse(&entry.final_url) {
            let pathname = parsed.path().to_string();
            let is_m3u8_path = pathname.to_lowercase().ends_with(".m3u") || pathname.to_lowercase().ends_with(".m3u8");
            if !is_m3u8_path && error_placeholder_re().is_match(&pathname) {
                return fail(
                    Some(entry.status),
                    elapsed_ms(start),
                    None,
                    "源返回错误占位内容（令牌失效 / 账号异常）".into(),
                );
            }
        }
    }

    // 非 m3u8（FLV/TS 直链）：拒绝明显网页响应，其余仅标记「可达」
    if !entry.is_m3u8 {
        if is_web_page_type(&entry.content_type) {
            let ct = entry.content_type.split(';').next().unwrap_or("").to_string();
            return fail(Some(entry.status), elapsed_ms(start), None, format!("返回内容不是流媒体（{ct}）"));
        }
        return LiveProbeResult {
            url: url.to_string(),
            ok: true,
            status: Some(entry.status),
            ms: Some(elapsed_ms(start)),
            level: Some("head".into()),
            error: None,
            codec: None,
            timed_out: None,
            kbps: None,
        };
    }

    let entry_text = entry.text.clone().unwrap_or_default();
    if !header_ok(&entry_text) {
        return fail(Some(entry.status), elapsed_ms(start), None, "返回内容不是有效的 m3u8".into());
    }

    // 第二级：media playlist（master 则先穿透 variant）
    let mut media_url = entry.final_url.clone();
    let mut media_text = entry_text.clone();
    let mut codec = extract_codecs(&entry_text);
    match first_variant_url(&entry_text, &entry.final_url) {
        Err(()) => return fail(None, elapsed_ms(start), None, "playlist 中没有可用的流地址".into()),
        Ok(None) => {}
        Ok(Some(variant)) => {
            let variant_res = match fetch_headers_only(state, &variant, timeout_for_level(), referer_ref, false).await {
                Ok(h) => h,
                Err(e) => return fail(None, elapsed_ms(start), None, format!("子播放列表请求失败: {e}")),
            };
            let variant_text = variant_res.text.clone().unwrap_or_default();
            if !variant_res.ok || !header_ok(&variant_text) {
                return fail(
                    Some(variant_res.status),
                    elapsed_ms(start),
                    None,
                    format!("子播放列表响应 {}", variant_res.status),
                );
            }
            media_url = variant_res.final_url.clone();
            media_text = variant_text.clone();
            if codec.is_none() {
                codec = extract_codecs(&variant_text);
            }
        }
    }

    // 第三级：分片
    let Some(segment_url) = last_segment_url(&media_text, &media_url) else {
        // 空 media playlist（直播源刚启动/无分片）视为 manifest 级通过
        return LiveProbeResult {
            url: url.to_string(),
            ok: true,
            status: Some(entry.status),
            ms: Some(elapsed_ms(start)),
            level: Some("manifest".into()),
            error: None,
            codec,
            timed_out: None,
            kbps: None,
        };
    };
    let segment_start = Instant::now();
    let seg_timeout = std::cmp::min(timeout_for_level(), SEGMENT_TIMEOUT_MS);
    let segment = fetch_headers_only(state, &segment_url, seg_timeout, referer_ref, true).await;
    let segment_ms = elapsed_ms(segment_start);
    let segment = match segment {
        Ok(s) => s,
        Err(e) => {
            let mut r = LiveProbeResult {
                url: url.to_string(),
                ok: false,
                status: None,
                ms: Some(segment_ms),
                level: Some("segment".into()),
                error: Some(e),
                codec,
                timed_out: None,
                kbps: None,
            };
            if Instant::now() >= deadline {
                r.timed_out = Some(true);
                r.error = Some(format!("探测超时（{}ms）", URL_BUDGET_MS));
            }
            return r;
        }
    };
    if !segment.ok {
        return LiveProbeResult {
            url: url.to_string(),
            ok: false,
            status: Some(segment.status),
            ms: Some(segment_ms),
            level: Some("segment".into()),
            error: Some(format!("分片响应 {}", segment.status)),
            codec,
            timed_out: None,
            kbps: None,
        };
    }

    let kbps = if remaining() > THROUGHPUT_MIN_REMAINING_MS {
        measure_throughput(state, &segment_url, referer_ref).await
    } else {
        None
    };

    LiveProbeResult {
        url: url.to_string(),
        ok: true,
        status: Some(segment.status),
        ms: Some(segment_ms),
        level: Some("segment".into()),
        error: None,
        codec,
        timed_out: None,
        kbps,
    }
}

// —— 结果短 TTL 缓存 ——

struct CacheEntry {
    result: LiveProbeResult,
    expires_at: u64,
}

fn probe_cache() -> &'static DashMap<String, CacheEntry> {
    static MAP: OnceLock<DashMap<String, CacheEntry>> = OnceLock::new();
    MAP.get_or_init(DashMap::new)
}

fn cache_get(url: &str) -> Option<LiveProbeResult> {
    let map = probe_cache();
    let entry = map.get(url)?;
    if now_ms() > entry.expires_at {
        drop(entry);
        map.remove(url);
        return None;
    }
    Some(entry.result.clone())
}

fn cache_set(url: &str, result: &LiveProbeResult) {
    let map = probe_cache();
    if map.len() >= CACHE_MAX_ENTRIES {
        let now = now_ms();
        map.retain(|_, v| now <= v.expires_at);
        if map.len() >= CACHE_MAX_ENTRIES {
            if let Some(k) = map.iter().next().map(|e| e.key().clone()) {
                map.remove(&k);
            }
        }
    }
    let ttl = if result.ok { CACHE_TTL_OK_MS } else { CACHE_TTL_FAIL_MS };
    map.insert(url.to_string(), CacheEntry { result: result.clone(), expires_at: now_ms() + ttl });
}

// —— 单 host 限并发 ——

fn host_semaphores() -> &'static DashMap<String, Arc<Semaphore>> {
    static MAP: OnceLock<DashMap<String, Arc<Semaphore>>> = OnceLock::new();
    MAP.get_or_init(DashMap::new)
}

async fn with_host_limit<T, F, Fut>(url: &str, f: F) -> T
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = T>,
{
    let host = url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_lowercase()))
        .unwrap_or_default();
    if host.is_empty() {
        return f().await;
    }
    let sem = host_semaphores()
        .entry(host)
        .or_insert_with(|| Arc::new(Semaphore::new(HOST_CONCURRENCY)))
        .clone();
    let _permit = sem.acquire_owned().await;
    f().await
}

/// 把 pending 分成若干组，每组一个 worker 顺序探测（组数即并发度）。
fn split_round_robin(items: Vec<String>, groups: usize) -> Vec<Vec<String>> {
    let groups = groups.max(1);
    let mut out: Vec<Vec<String>> = vec![Vec::new(); groups];
    for (i, item) in items.into_iter().enumerate() {
        out[i % groups].push(item);
    }
    out
}

fn normalize_urls(raw: &[String]) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for u in raw {
        let t = u.trim();
        if !(t.starts_with("http://") || t.starts_with("https://")) {
            continue;
        }
        if seen.insert(t.to_string()) {
            out.push(t.to_string());
        }
        if out.len() >= MAX_URLS {
            break;
        }
    }
    out
}

/// POST /api/live/probe?stream=1  body: { urls: string[] }
pub async fn probe_post(
    State(state): State<AppState>,
    Query(sq): Query<StreamQuery>,
    Json(body): Json<LiveProbeBody>,
) -> Response {
    let urls = normalize_urls(&body.urls);
    let is_stream = sq.stream.as_deref() == Some("1");

    if urls.is_empty() {
        if is_stream {
            let mut resp = Response::new(Body::empty());
            resp.headers_mut().insert(
                "content-type",
                axum::http::HeaderValue::from_static("application/x-ndjson; charset=utf-8"),
            );
            return resp;
        }
        return Json(LiveProbeResponse { results: vec![] }).into_response();
    }

    if is_stream {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<LiveProbeResult>(64);
        let mut cached: Vec<LiveProbeResult> = Vec::new();
        let mut pending: Vec<String> = Vec::new();
        for u in &urls {
            match cache_get(u) {
                Some(hit) => cached.push(hit),
                None => pending.push(u.clone()),
            }
        }
        let state2 = state.clone();
        let total = urls.len();
        tokio::spawn(async move {
            for r in cached {
                if tx.send(r).await.is_err() {
                    return;
                }
            }
            let groups = split_round_robin(pending, CONCURRENCY.min(total));
            let mut handles = Vec::new();
            for group in groups {
                let state = state2.clone();
                let tx = tx.clone();
                handles.push(tokio::spawn(async move {
                    for url in group {
                        let result = with_host_limit(&url, || probe_one(&state, &url)).await;
                        cache_set(&url, &result);
                        if tx.send(result).await.is_err() {
                            return;
                        }
                    }
                }));
            }
            for h in handles {
                let _ = h.await;
            }
        });
        let body = Body::from_stream(futures::stream::poll_fn(move |cx| rx.poll_recv(cx)).map(|r| {
            let line = serde_json::to_string(&r).unwrap_or_default() + "\n";
            Ok::<_, std::io::Error>(bytes::Bytes::from(line))
        }));
        let mut resp = Response::new(body);
        resp.headers_mut().insert(
            "content-type",
            axum::http::HeaderValue::from_static("application/x-ndjson; charset=utf-8"),
        );
        resp.headers_mut()
            .insert("cache-control", axum::http::HeaderValue::from_static("no-store, no-transform"));
        resp.headers_mut()
            .insert("x-accel-buffering", axum::http::HeaderValue::from_static("no"));
        return resp;
    }

    // 非流式：命中缓存的先取，其余并发探测
    let mut results: HashMap<String, LiveProbeResult> = HashMap::new();
    let mut pending: VecDeque<String> = VecDeque::new();
    for u in &urls {
        match cache_get(u) {
            Some(hit) => {
                results.insert(u.clone(), hit);
            }
            None => pending.push_back(u.clone()),
        }
    }
    let pending_vec: Vec<String> = pending.into_iter().collect();
    let groups = split_round_robin(pending_vec, CONCURRENCY);
    let mut handles = Vec::new();
    for group in groups {
        let state = state.clone();
        handles.push(tokio::spawn(async move {
            let mut local: Vec<LiveProbeResult> = Vec::new();
            for url in group {
                let result = with_host_limit(&url, || probe_one(&state, &url)).await;
                cache_set(&url, &result);
                local.push(result);
            }
            local
        }));
    }
    for h in handles {
        if let Ok(local) = h.await {
            for r in local {
                results.insert(r.url.clone(), r);
            }
        }
    }
    let ordered: Vec<LiveProbeResult> = urls.iter().filter_map(|u| results.get(u).cloned()).collect();
    let mut resp = Json(LiveProbeResponse { results: ordered }).into_response();
    resp.headers_mut()
        .insert("cache-control", axum::http::HeaderValue::from_static("no-store"));
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_dedupes_urls() {
        let raw = vec![
            "http://a.com/1".to_string(),
            "http://a.com/1".to_string(),
            " rtp://x".to_string(),
            "https://b.com/2".to_string(),
        ];
        assert_eq!(normalize_urls(&raw), vec!["http://a.com/1", "https://b.com/2"]);
    }

    #[test]
    fn picks_last_segment_and_prefers_init() {
        let media = "#EXTM3U\n#EXTINF:6,\na.ts\n#EXTINF:6,\nb.ts\n";
        assert_eq!(last_segment_url(media, "https://x.com/live/i.m3u8").as_deref(), Some("https://x.com/live/b.ts"));
        let fmp4 = "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:6,\na.m4s\n";
        assert_eq!(last_segment_url(fmp4, "https://x.com/live/i.m3u8").as_deref(), Some("https://x.com/live/init.mp4"));
    }

    #[test]
    fn finds_first_variant() {
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=800000,CODECS=\"hvc1.1.6.L93.B0\"\nv1/index.m3u8\n";
        assert_eq!(
            first_variant_url(master, "https://x.com/master.m3u8").unwrap().as_deref(),
            Some("https://x.com/v1/index.m3u8")
        );
        assert!(first_variant_url("#EXTM3U\n#EXTINF:6,\na.ts\n", "https://x.com/i.m3u8").unwrap().is_none());
    }

    #[test]
    fn extracts_codecs() {
        assert_eq!(
            extract_codecs(r#"#EXT-X-STREAM-INF:BANDWIDTH=1,CODECS="hvc1.1.6.L93.B0,mp4a.40.2""#),
            Some("hvc1.1.6.L93.B0,mp4a.40.2".to_string())
        );
    }

    #[test]
    fn detects_error_placeholder_path() {
        assert!(error_placeholder_re().is_match("/static/status/error_account_pirated.mp4"));
        assert!(!error_placeholder_re().is_match("/live/index.m3u8"));
    }

    #[test]
    fn splits_round_robin_groups() {
        let groups = split_round_robin(vec!["a".into(), "b".into(), "c".into()], 2);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0], vec!["a".to_string(), "c".to_string()]);
        assert_eq!(groups[1], vec!["b".to_string()]);
    }
}
