//! 服务端画质探测：解析播放列表得到「源 + 影片」的档位高度。
//! 移植自 `src/lib/quality-probe.ts` 与 `/api/quality`。
//!
//! 画质不在 CMS 搜索接口里，只写在 m3u8 内部（`#EXT-X-STREAM-INF` 的 `RESOLUTION`），
//! 所以「搜索阶段就知道哪个源是 1080P」只能靠真实拉取一次播放列表。
//!
//! 已知限制（前端按「未知」展示，而非「标清」）：
//! - 单码率源需要下沉到分片解析 H.264 SPS / MP4 moov，本实现未移植；
//! - HEVC/H.265 的 TS 分片与 AES-128 加密分片同样不支持；
//! - 有防盗链或特殊鉴权的源请求会被拒。

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures::StreamExt;
use regex::Regex;
use serde::Deserialize;

use crate::api_error::json_error;
use crate::cache;
use crate::cms::{cms_request_headers, parse_detail};
use crate::http_client::{header_map, FetchOptions};
use crate::ssrf::check_upstream_allowed;
use crate::state::AppState;
use crate::types::{QualityProbeBody, QualityProbeItem, QualityProbeResponse, QualityProbeResult};
use crate::upstream_limits::read_text_prefix;

/// 单次请求最多探测的条目数
const MAX_ITEMS: usize = 50;
/// 并发上限：一次打满十几个源容易触发源站限流
const CONCURRENCY: usize = 3;
/// 探测成功缓存 30 分钟
const OK_CACHE_TTL_MS: u64 = 30 * 60 * 1000;
/// 失败结果短缓存
const FAIL_CACHE_TTL_MS: u64 = 2 * 60 * 1000;
/// 单条探测总死线
const PROBE_TIMEOUT_MS: u64 = 12_000;
/// m3u8 只读够解析的头部
const M3U8_MAX_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Deserialize)]
pub struct StreamQuery {
    pub stream: Option<String>,
}

fn bitrate_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"BANDWIDTH=(\d+)").unwrap())
}

fn resolution_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"RESOLUTION=(\d+)x(\d+)").unwrap())
}

fn id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[\w-]+$").unwrap())
}

fn m3u8_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\.m3u8([?#]|$)").unwrap())
}

/// 码率 → 推断高度：部分源站 master playlist 只给 BANDWIDTH 不给 RESOLUTION
pub fn infer_height_from_bitrate(bandwidth: u64) -> u32 {
    const TIERS: &[(u64, u32)] = &[
        (20_000_000, 4320),
        (10_000_000, 2160),
        (5_000_000, 1080),
        (3_000_000, 720),
        (1_500_000, 540),
        (800_000, 480),
        (400_000, 360),
    ];
    for (bps, height) in TIERS {
        if bandwidth >= *bps {
            return *height;
        }
    }
    240
}

/// 从 m3u8 文本解析最高档的短边高度；非 master playlist 返回 None。
pub fn parse_best_height(text: &str) -> Option<u32> {
    if !text.contains("#EXT-X-STREAM-INF") {
        return None;
    }
    let mut best: Option<u32> = None;
    let mut pending: Option<(u64, Option<u32>)> = None;
    for raw in text.split('\n') {
        let line = raw.trim().trim_end_matches('\r');
        if line.starts_with("#EXT-X-STREAM-INF") {
            let bandwidth = bitrate_re()
                .captures(line)
                .and_then(|c| c[1].parse::<u64>().ok())
                .unwrap_or(0);
            // 取短边而非第二个数字：采集站常把宽高写反
            let height = resolution_re().captures(line).and_then(|c| {
                let w = c[1].parse::<u32>().ok()?;
                let h = c[2].parse::<u32>().ok()?;
                Some(w.min(h))
            });
            pending = Some((bandwidth, height));
            continue;
        }
        if line.is_empty() || line.starts_with('#') || pending.is_none() {
            continue;
        }
        let (bandwidth, height) = pending.take().unwrap();
        let height = height.or_else(|| if bandwidth > 0 { Some(infer_height_from_bitrate(bandwidth)) } else { None });
        if let Some(h) = height {
            if best.map(|b| h > b).unwrap_or(true) {
                best = Some(h);
            }
        }
    }
    best
}

/// 探测顺序：中间集优先，探不出再退到最后一集（第一集常是预告/广告）
pub fn probe_episode_order(episodes: &[String]) -> Vec<String> {
    if episodes.len() < 2 {
        return episodes.iter().take(1).cloned().collect();
    }
    let mid = episodes[episodes.len() / 2].clone();
    let last = episodes[episodes.len() - 1].clone();
    if mid == last {
        vec![mid]
    } else {
        vec![mid, last]
    }
}

fn origin_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_default()
}

/// 取影片的播放地址列表（列表接口）
async fn fetch_episodes(state: &AppState, source: &crate::types::SourceConfig, id: &str) -> Vec<String> {
    let base = source.url.trim_end_matches('/').to_string();
    let api = format!("{}?ac=videolist&ids={}", base, urlencoding::encode(id));
    let opts = FetchOptions {
        method: reqwest::Method::GET,
        headers: header_map(&cms_request_headers()),
        timeout_ms: Some(6_000),
        ..Default::default()
    };
    let Ok(fetched) = state.http.fetch_with_safe_redirects(&api, opts).await else {
        return vec![];
    };
    if !fetched.response.status().is_success() {
        return vec![];
    }
    match fetched.response.json::<serde_json::Value>().await {
        Ok(data) => parse_detail(&data, source).map(|d| d.episodes).unwrap_or_default(),
        Err(_) => vec![],
    }
}

/// 探测单集地址：m3u8 读 master playlist 的档位信息
async fn probe_episode(state: &AppState, target: &str, source: &crate::types::SourceConfig) -> Option<u32> {
    if !m3u8_re().is_match(target) {
        // mp4 直链需要解析 moov，本实现未移植 → 视为「测不出」
        return None;
    }
    let ua = state.config.user_agent.clone();
    let referer = format!("{}/", origin_of(&source.url));
    let opts = FetchOptions {
        method: reqwest::Method::GET,
        headers: header_map(&[
            ("User-Agent", ua.as_str()),
            ("Referer", referer.as_str()),
            ("Accept", "*/*"),
        ]),
        timeout_ms: Some(6_000),
        ..Default::default()
    };
    let Ok(fetched) = state.http.fetch_with_safe_redirects(target, opts).await else {
        return None;
    };
    if !fetched.response.status().is_success() {
        return None;
    }
    let text = read_text_prefix(fetched.response, M3U8_MAX_BYTES).await;
    parse_best_height(&text)
}

async fn probe_quality_item(state: &AppState, item: &QualityProbeItem) -> QualityProbeResult {
    let base = QualityProbeResult {
        source_key: item.source.key.clone(),
        vod_id: item.id.clone(),
        height: None,
        error: None,
    };
    let lowered = item.source.url.to_lowercase();
    if !(lowered.starts_with("http://") || lowered.starts_with("https://")) || !id_re().is_match(&item.id) {
        return QualityProbeResult { error: Some("无效的源或影片 ID".into()), ..base };
    }
    let verdict = check_upstream_allowed(&item.source.url).await;
    if !verdict.is_ok() {
        return QualityProbeResult { error: Some(verdict.reason().to_string()), ..base };
    }

    let episodes = fetch_episodes(state, &item.source, &item.id).await;
    if episodes.is_empty() {
        return QualityProbeResult { error: Some("未找到播放资源".into()), ..base };
    }
    for target in probe_episode_order(&episodes) {
        if let Some(height) = probe_episode(state, &target, &item.source).await {
            return QualityProbeResult { height: Some(height), ..base };
        }
    }
    base
}

fn quality_cache_key(item: &QualityProbeItem) -> String {
    format!(
        "quality:{}|{}|{}",
        item.source.url.trim_end_matches('/'),
        item.source.detail.clone().unwrap_or_default(),
        item.id
    )
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct CachedProbe {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

async fn resolve_item(state: &AppState, item: &QualityProbeItem) -> QualityProbeResult {
    let key = quality_cache_key(item);
    if let Some(cached) = cache::get::<CachedProbe>(&key) {
        return QualityProbeResult {
            source_key: item.source.key.clone(),
            vod_id: item.id.clone(),
            height: cached.height,
            error: cached.error,
        };
    }
    let result = match tokio::time::timeout(
        Duration::from_millis(PROBE_TIMEOUT_MS),
        probe_quality_item(state, item),
    )
    .await
    {
        Ok(r) => r,
        Err(_) => QualityProbeResult {
            source_key: item.source.key.clone(),
            vod_id: item.id.clone(),
            height: None,
            error: Some(format!("探测超时（{}ms）", PROBE_TIMEOUT_MS)),
        },
    };
    // 「测不出」同样是有效结论，也要缓存（短 TTL 只针对失败）
    let ttl = if result.error.is_some() { FAIL_CACHE_TTL_MS } else { OK_CACHE_TTL_MS };
    cache::set(&key, &CachedProbe { height: result.height, error: result.error.clone() }, ttl);
    result
}

fn is_probe_item(item: &QualityProbeItem) -> bool {
    !item.id.is_empty() && item.id.len() <= 64 && !item.source.url.is_empty()
}

fn split_round_robin<T: Clone>(items: &[T], groups: usize) -> Vec<Vec<T>> {
    let groups = groups.max(1);
    let mut out: Vec<Vec<T>> = vec![Vec::new(); groups];
    for (i, item) in items.iter().enumerate() {
        out[i % groups].push(item.clone());
    }
    out
}

/// POST /api/quality?stream=1  body: { items: [{ source, id }] }
pub async fn quality_post(
    State(state): State<AppState>,
    Query(sq): Query<StreamQuery>,
    Json(body): Json<QualityProbeBody>,
) -> Response {
    if body.items.is_empty() {
        return json_error("请提供待探测的条目", 400);
    }
    let items: Vec<QualityProbeItem> = body.items.into_iter().filter(is_probe_item).take(MAX_ITEMS).collect();
    if items.is_empty() {
        return json_error("条目格式无效", 400);
    }
    let is_stream = sq.stream.as_deref() == Some("1");

    if !is_stream {
        let groups = split_round_robin(&items, CONCURRENCY);
        let mut handles = Vec::new();
        for group in groups {
            let state = state.clone();
            handles.push(tokio::spawn(async move {
                let mut local = Vec::new();
                for item in group {
                    local.push(resolve_item(&state, &item).await);
                }
                local
            }));
        }
        let mut results: HashMap<String, QualityProbeResult> = HashMap::new();
        for h in handles {
            if let Ok(local) = h.await {
                for r in local {
                    results.insert(format!("{}|{}", r.source_key, r.vod_id), r);
                }
            }
        }
        let ordered: Vec<QualityProbeResult> = items
            .iter()
            .filter_map(|i| results.get(&format!("{}|{}", i.source.key, i.id)).cloned())
            .collect();
        return Json(QualityProbeResponse { results: ordered }).into_response();
    }

    let (tx, mut rx) = tokio::sync::mpsc::channel::<Option<QualityProbeResult>>(32);
    // 首字节心跳：客户端据此区分「请求被网关拦下」与「探测本身失败」
    let _ = tx.send(None).await;
    let groups = split_round_robin(&items, CONCURRENCY);
    for group in groups {
        let state = state.clone();
        let tx = tx.clone();
        tokio::spawn(async move {
            for item in group {
                let result = resolve_item(&state, &item).await;
                if tx.send(Some(result)).await.is_err() {
                    return;
                }
            }
        });
    }
    drop(tx);

    let body = Body::from_stream(futures::stream::poll_fn(move |cx| rx.poll_recv(cx)).map(|maybe| {
        let line = match maybe {
            None => "{\"ping\":true}\n".to_string(),
            Some(r) => serde_json::to_string(&r).unwrap_or_default() + "\n",
        };
        Ok::<_, std::io::Error>(bytes::Bytes::from(line))
    }));
    let mut resp = Response::new(body);
    resp.headers_mut().insert(
        "content-type",
        axum::http::HeaderValue::from_static("application/x-ndjson; charset=utf-8"),
    );
    resp.headers_mut()
        .insert("cache-control", axum::http::HeaderValue::from_static("no-store"));
    resp.headers_mut()
        .insert("x-accel-buffering", axum::http::HeaderValue::from_static("no"));
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_best_height_from_resolution() {
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=1280x720\nv1.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1920x1080\nv2.m3u8\n";
        assert_eq!(parse_best_height(master), Some(1080));
    }

    #[test]
    fn uses_short_side_for_swapped_resolution() {
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=720x1280\nv1.m3u8\n";
        assert_eq!(parse_best_height(master), Some(720));
    }

    #[test]
    fn infers_height_from_bandwidth_when_resolution_missing() {
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=4000000\nv1.m3u8\n";
        assert_eq!(parse_best_height(master), Some(720));
    }

    #[test]
    fn returns_none_for_media_playlist() {
        assert_eq!(parse_best_height("#EXTM3U\n#EXTINF:6,\na.ts\n"), None);
    }

    #[test]
    fn bitrate_tiers() {
        assert_eq!(infer_height_from_bitrate(25_000_000), 4320);
        assert_eq!(infer_height_from_bitrate(1_000_000), 480);
        assert_eq!(infer_height_from_bitrate(100_000), 240);
    }

    #[test]
    fn episode_order_prefers_middle_then_last() {
        let eps: Vec<String> = (0..5).map(|i| format!("e{}.m3u8", i)).collect();
        assert_eq!(probe_episode_order(&eps), vec!["e2.m3u8", "e4.m3u8"]);
        let single = vec!["only.m3u8".to_string()];
        assert_eq!(probe_episode_order(&single), single);
        let two = vec!["a.m3u8".to_string(), "b.m3u8".to_string()];
        assert_eq!(probe_episode_order(&two), vec!["b.m3u8"]);
    }
}
