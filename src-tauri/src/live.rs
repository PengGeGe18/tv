//! 直播 / IPTV：M3U 订阅解析、XMLTV 节目单解析、直播专用缓存与两个路由处理器。
//!
//! 移植自 `src/lib/m3u-parser.ts`、`src/lib/xmltv.ts`、`src/lib/live-cache.ts`、
//! `src/app/api/live/{playlist,epg}/route.ts`。

use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::Json;
use dashmap::DashMap;
use flate2::read::GzDecoder;
use regex::Regex;
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::io::Read;
use url::Url;

use crate::api_error::json_error;
use crate::http_client::{header_map, FetchOptions};
use crate::ssrf::check_live_url_allowed;
use crate::state::AppState;
use crate::types::{EpgProgram, LiveChannel, LiveEpgResponse, LivePlaylistResponse};
use crate::upstream_limits::{
    read_bytes_with_limit, read_text_with_limit, MAX_LIVE_PLAYLIST_BYTES, MAX_XMLTV_COMPRESSED_BYTES,
};

const PLAYLIST_CACHE_TTL_MS: u64 = 10 * 60 * 1000;
const EPG_CACHE_TTL_MS: u64 = 6 * 60 * 60 * 1000;
const EPG_FETCH_TIMEOUT_MS: u64 = 30_000;
const EPG_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
/// 解压后硬上限：防止压缩炸弹把进程内存吃满
const MAX_XMLTV_DECOMPRESSED_BYTES: usize = 256 * 1024 * 1024;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// —— 直播专用缓存 ——
//
// 刻意不复用通用 `cache`：其条目数超限时会整体 clear()，
// 一个几十 MB 的 EPG 条目即可连带清掉搜索/详情等热点数据。

struct LiveEntry {
    value: serde_json::Value,
    expires_at: u64,
    bytes: usize,
}

const LIVE_CACHE_MAX_ENTRIES: usize = 10;
const LIVE_CACHE_MAX_TOTAL_BYTES: usize = 256 * 1024 * 1024;

fn live_store() -> &'static DashMap<String, LiveEntry> {
    static MAP: OnceLock<DashMap<String, LiveEntry>> = OnceLock::new();
    MAP.get_or_init(DashMap::new)
}

fn live_cache_get<T: DeserializeOwned>(key: &str) -> Option<T> {
    let map = live_store();
    let entry = map.get(key)?;
    if now_ms() > entry.expires_at {
        drop(entry);
        map.remove(key);
        return None;
    }
    serde_json::from_value(entry.value.clone()).ok()
}

fn live_cache_set(key: impl Into<String>, value: impl Serialize, ttl_ms: u64, size_hint: usize) {
    let map = live_store();
    let now = now_ms();
    // 先清理过期条目
    map.retain(|_, v| now <= v.expires_at);
    let bytes = size_hint.max(64 * 1024);
    // 条目数上限：逐出最旧写入的条目（DashMap 无序，按过期时间近似）
    while map.len() >= LIVE_CACHE_MAX_ENTRIES {
        if let Some(k) = map.iter().next().map(|e| e.key().clone()) {
            map.remove(&k);
        } else {
            break;
        }
    }
    // 字节上限
    let mut total: usize = map.iter().map(|e| e.bytes).sum();
    while total + bytes > LIVE_CACHE_MAX_TOTAL_BYTES && !map.is_empty() {
        let victim = {
            let mut oldest: Option<(String, usize)> = None;
            for e in map.iter() {
                let b = e.bytes;
                if oldest.as_ref().map(|(_, ob)| b > *ob).unwrap_or(true) {
                    oldest = Some((e.key().clone(), b));
                }
            }
            oldest
        };
        match victim {
            Some((k, b)) => {
                total = total.saturating_sub(b);
                map.remove(&k);
            }
            None => break,
        }
    }
    if let Ok(v) = serde_json::to_value(value) {
        map.insert(key.into(), LiveEntry { value: v, expires_at: now + ttl_ms, bytes });
    }
}

// —— M3U 解析 ——

fn attr_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"([a-zA-Z0-9_-]+)="([^"]*)""#).unwrap())
}

fn attr_strip_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"[a-zA-Z0-9_-]+="[^"]*""#).unwrap())
}

fn extinf_prefix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^#EXTINF\s*:\s*").unwrap())
}

fn quote_trim_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"^"+|"+$"#).unwrap())
}

fn ext_suffix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\.(m3u8?|flv|ts|mp4)$").unwrap())
}

/// 由任意字符串生成稳定的短 id（djb2 变体，base36）
fn stable_id(input: &str) -> String {
    let mut h: u32 = 5381;
    for b in input.bytes() {
        h = (h << 5).wrapping_add(h).wrapping_add(b as u32);
    }
    to_base36(h)
}

fn to_base36(mut n: u32) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".to_string();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// 相对地址按订阅 URL 解析为绝对地址；仅放行 http(s)。
pub fn normalize_stream_url(raw: &str, base_url: Option<&str>) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = match base_url.and_then(|b| Url::parse(b).ok()) {
        Some(base) => Url::options().base_url(Some(&base)).parse(trimmed).ok()?,
        None => Url::parse(trimmed).ok()?,
    };
    match parsed.scheme() {
        "http" | "https" => Some(parsed.to_string()),
        _ => None,
    }
}

/// URL 无名时的兜底名称：取路径末段，仍空则用主机名
fn name_from_url(url: &str) -> String {
    match Url::parse(url) {
        Ok(u) => {
            let last = u.path_segments().and_then(|s| s.filter(|p| !p.is_empty()).last());
            if let Some(last) = last {
                let decoded = urlencoding::decode(last)
                    .map(|s| s.into_owned())
                    .unwrap_or_else(|_| last.to_string());
                let stem = ext_suffix_re().replace(&decoded, "").to_string();
                if !stem.is_empty() {
                    return stem;
                }
            }
            u.host_str().unwrap_or("未命名频道").to_string()
        }
        Err(_) => "未命名频道".to_string(),
    }
}

struct ExtinfCtx {
    attrs: HashMap<String, String>,
    title: String,
    ext_group: String,
}

/// 解析 M3U / M3U8 播放列表；频道按 URL 去重，仅保留 http(s) 流地址。
pub fn parse_m3u(content: &str, base_url: Option<&str>) -> Vec<LiveChannel> {
    let mut channels: Vec<LiveChannel> = Vec::new();
    if content.is_empty() {
        return channels;
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut ctx: Option<ExtinfCtx> = None;

    for raw_line in content.split('\n') {
        let line = raw_line.trim().trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if line.to_uppercase().starts_with("#EXTINF") {
            let mut attrs: HashMap<String, String> = HashMap::new();
            for caps in attr_re().captures_iter(line) {
                attrs.insert(caps[1].to_lowercase(), caps[2].trim().to_string());
            }
            let stripped = attr_strip_re().replace_all(line, "").to_string();
            let stripped = extinf_prefix_re().replace(&stripped, "").to_string();
            let title = match stripped.find(',') {
                Some(idx) => stripped[idx + 1..].trim(),
                None => stripped.trim(),
            };
            let title = quote_trim_re().replace_all(title.trim(), "").to_string();
            ctx = Some(ExtinfCtx { attrs, title, ext_group: String::new() });
            continue;
        }
        if line.to_uppercase().starts_with("#EXTGRP:") {
            let g = line[("#EXTGRP:".len())..].trim().to_string();
            if let Some(c) = ctx.as_mut() {
                if !g.is_empty() && !c.attrs.contains_key("group-title") {
                    c.ext_group = g;
                }
            }
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        let url = normalize_stream_url(line, base_url);
        let cur = ctx.take();
        let Some(url) = url else { continue };
        if !seen.insert(url.clone()) {
            continue;
        }
        let empty: HashMap<String, String> = HashMap::new();
        let attrs = cur.as_ref().map(|c| &c.attrs).unwrap_or(&empty);
        let tvg_id = attrs.get("tvg-id").filter(|s| !s.is_empty()).cloned();
        let logo = attrs
            .get("tvg-logo")
            .filter(|s| !s.is_empty())
            .and_then(|v| normalize_stream_url(v, base_url));
        let name = match cur.as_ref().map(|c| c.title.clone()).filter(|t| !t.is_empty()) {
            Some(t) => t,
            None => name_from_url(&url),
        };
        let group = attrs
            .get("group-title")
            .filter(|s| !s.is_empty())
            .cloned()
            .or_else(|| cur.as_ref().map(|c| c.ext_group.clone()).filter(|g| !g.is_empty()));
        let raw_name = attrs.get("tvg-name").filter(|s| !s.is_empty()).cloned();
        channels.push(LiveChannel {
            id: tvg_id.clone().unwrap_or_else(|| stable_id(&url)),
            name,
            url,
            logo,
            group,
            tvg_id,
            raw_name,
        });
    }
    channels
}

fn extract_playlist_name(content: &str) -> Option<String> {
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("#PLAYLIST:") {
            let name = rest.trim();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }
    None
}

/// 反序列化为 M3U 文本（订阅导出用）
fn to_m3u_text(playlist: &LivePlaylistResponse) -> String {
    fn esc(s: &str) -> String {
        s.replace('"', "'")
    }
    let mut lines: Vec<String> = vec!["#EXTM3U".to_string()];
    if let Some(name) = &playlist.name {
        lines.push(format!("#PLAYLIST:{}", name));
    }
    for c in &playlist.channels {
        let mut attrs = vec![format!("tvg-id=\"{}\"", esc(c.tvg_id.as_deref().unwrap_or(&c.id)))];
        if let Some(raw) = &c.raw_name {
            attrs.push(format!("tvg-name=\"{}\"", esc(raw)));
        }
        if let Some(logo) = &c.logo {
            attrs.push(format!("tvg-logo=\"{}\"", esc(logo)));
        }
        attrs.push(format!("group-title=\"{}\"", esc(c.group.as_deref().unwrap_or(""))));
        lines.push(format!("#EXTINF:-1 {},{}", attrs.join(" "), c.name));
        lines.push(c.url.clone());
    }
    lines.join("\n")
}

fn build_playlist(content: &str, url: &str) -> LivePlaylistResponse {
    let channels = parse_m3u(content, Some(url));
    let mut groups: Vec<String> = channels
        .iter()
        .filter_map(|c| c.group.clone())
        .collect::<HashSet<String>>()
        .into_iter()
        .collect();
    groups.sort_by(|a, b| a.cmp(b));
    LivePlaylistResponse { name: extract_playlist_name(content), channels, groups }
}

// —— XMLTV 解析 ——

fn programme_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?s)<programme\s+([^>]*?)/>|<programme\s+([^>]*?)>([\s\S]*?)</programme>").unwrap()
    })
}

fn title_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<title(?:\s[^>]*)?>([\s\S]*?)</title>").unwrap())
}

fn desc_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<desc(?:\s[^>]*)?>([\s\S]*?)</desc>").unwrap())
}

fn time_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(\d{4})(\d{2})(\d{2})(\d{2})?(\d{2})?(\d{2})?(?:\.(\d{1,3}))?(?:\s*([+-])(\d{2})(\d{2})|\s*Z)?$",
        )
        .unwrap()
    })
}

fn cdata_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)^<!\[CDATA\[([\s\S]*)\]\]>$").unwrap())
}

fn hex_entity_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"&#x([0-9a-fA-F]+);").unwrap())
}

fn dec_entity_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"&#(\d+);").unwrap())
}

fn decode_xml_text(raw: &str) -> String {
    let text = raw.trim();
    let text = match cdata_re().captures(text) {
        Some(caps) => caps[1].to_string(),
        None => text.to_string(),
    };
    let text = hex_entity_re()
        .replace_all(&text, |caps: &regex::Captures| {
            u32::from_str_radix(&caps[1], 16)
                .ok()
                .and_then(char::from_u32)
                .map(|c| c.to_string())
                .unwrap_or_default()
        })
        .to_string();
    let text = dec_entity_re()
        .replace_all(&text, |caps: &regex::Captures| {
            caps[1]
                .parse::<u32>()
                .ok()
                .and_then(char::from_u32)
                .map(|c| c.to_string())
                .unwrap_or_default()
        })
        .to_string();
    text.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// 解析 `YYYYMMDDHHmmss(.fff)?( +hhmm | Z)?` 为 epoch ms；无法解析返回 None。
pub fn parse_xmltv_time(raw: &str) -> Option<i64> {
    let caps = time_re().captures(raw.trim())?;
    let num = |i: usize| caps.get(i).and_then(|m| m.as_str().parse::<i64>().ok());
    let (y, mo, d) = (num(1)?, num(2)?, num(3)?);
    let (h, mi, s) = (num(4).unwrap_or(0), num(5).unwrap_or(0), num(6).unwrap_or(0));
    let millis = caps
        .get(7)
        .map(|m| {
            let frac = m.as_str();
            let padded = format!("{:0<3}", frac);
            padded.parse::<i64>().unwrap_or(0)
        })
        .unwrap_or(0);
    let date = chrono::NaiveDate::from_ymd_opt(y as i32, mo as u32, d as u32)?;
    let naive = date.and_hms_milli_opt(h as u32, mi as u32, s as u32, millis as u32)?;
    let utc_ms = naive.and_utc().timestamp_millis();
    match caps.get(8) {
        Some(sign) => {
            let tzh = num(9).unwrap_or(0);
            let tzm = num(10).unwrap_or(0);
            let offset_min = tzh * 60 + tzm;
            let offset_ms = offset_min * 60 * 1000 * if sign.as_str() == "-" { -1 } else { 1 };
            Some(utc_ms - offset_ms)
        }
        // 无时区按 UTC 处理
        None => Some(utc_ms),
    }
}

/// 解析 XMLTV 内容；gzip（1f 8b 魔数）自动解压。
pub fn parse_xmltv(content: &[u8], window_ms: i64, now: i64) -> Result<HashMap<String, Vec<EpgProgram>>, String> {
    let text: String = if content.len() >= 2 && content[0] == 0x1f && content[1] == 0x8b {
        let mut decoder = GzDecoder::new(content);
        let mut out: Vec<u8> = Vec::new();
        let mut limited = (&mut decoder).take(MAX_XMLTV_DECOMPRESSED_BYTES as u64 + 1);
        limited
            .read_to_end(&mut out)
            .map_err(|e| format!("节目单解压失败: {e}"))?;
        if out.len() > MAX_XMLTV_DECOMPRESSED_BYTES {
            return Err(format!(
                "节目单解压后超过上限（{}MB）",
                MAX_XMLTV_DECOMPRESSED_BYTES / 1024 / 1024
            ));
        }
        String::from_utf8_lossy(&out).into_owned()
    } else {
        String::from_utf8_lossy(content).into_owned()
    };

    let mut result: HashMap<String, Vec<EpgProgram>> = HashMap::new();
    let window_end = now + window_ms;

    for caps in programme_re().captures_iter(&text) {
        let attr_text = caps
            .get(1)
            .or_else(|| caps.get(2))
            .map(|m| m.as_str())
            .unwrap_or("");
        let inner = caps.get(3).map(|m| m.as_str()).unwrap_or("");
        let mut attrs: HashMap<String, String> = HashMap::new();
        for a in attr_re().captures_iter(attr_text) {
            attrs.insert(a[1].to_lowercase(), a[2].to_string());
        }
        let Some(channel_id) = attrs.get("channel").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(start) = attrs.get("start").and_then(|s| parse_xmltv_time(s)) else {
            continue;
        };
        let Some(stop) = attrs.get("stop").and_then(|s| parse_xmltv_time(s)) else {
            continue;
        };
        // 窗口裁剪：已播完或完全在窗口之外则丢弃
        if stop <= now || start >= window_end {
            continue;
        }
        let title = match title_re().captures(inner) {
            Some(c) => decode_xml_text(&c[1]),
            None => String::new(),
        };
        if title.is_empty() {
            continue;
        }
        let desc = desc_re().captures(inner).map(|c| decode_xml_text(&c[1]));
        result
            .entry(channel_id.clone())
            .or_default()
            .push(EpgProgram { channel_id, start, stop, title, desc });
    }

    for list in result.values_mut() {
        list.sort_by_key(|p| p.start);
    }
    Ok(result)
}

/// 取某频道当前节目与下一个节目
pub fn current_and_next(programs: &[EpgProgram], at: i64) -> (Option<EpgProgram>, Option<EpgProgram>) {
    let mut current: Option<EpgProgram> = None;
    let mut next: Option<EpgProgram> = None;
    for p in programs {
        if p.start <= at && p.stop > at {
            // 同一时刻可能有重叠节目，取最后一个命中者
            current = Some(p.clone());
            continue;
        }
        if p.start > at {
            next = Some(p.clone());
            break;
        }
    }
    (current, next)
}

// —— 路由处理器 ——

/// GET /api/live/playlist?url=<m3u>&force=1&format=json|m3u
pub async fn playlist_get(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let Some(url) = q.get("url").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return json_error("缺少 url 参数", 400);
    };
    let format = q.get("format").cloned().unwrap_or_else(|| "json".into());
    let force = q.get("force").map(|v| v == "1").unwrap_or(false);

    let verdict = check_live_url_allowed(&url, &state.config).await;
    if !verdict.is_ok() {
        return json_error(verdict.reason(), 403);
    }

    let cache_key = format!("live:playlist:{}", url);
    let mut playlist: Option<LivePlaylistResponse> = if force { None } else { live_cache_get(&cache_key) };
    if playlist.is_none() {
        let opts = FetchOptions {
            method: reqwest::Method::GET,
            headers: header_map(&[("Accept", "*/*")]),
            timeout_ms: Some(15_000),
            allow_private: true,
            ..Default::default()
        };
        let fetched = match state.http.fetch_with_safe_redirects(&url, opts).await {
            Ok(r) => r,
            Err(e) => return json_error(&format!("订阅地址请求失败: {e}"), 502),
        };
        if !fetched.response.status().is_success() {
            return json_error(
                &format!("订阅地址请求失败: {}", fetched.response.status().as_u16()),
                502,
            );
        }
        let text = match read_text_with_limit(fetched.response, MAX_LIVE_PLAYLIST_BYTES, "直播订阅").await {
            Ok(t) => t,
            Err(e) => return json_error(&format!("订阅地址请求失败: {e}"), 502),
        };
        let size = text.len();
        let built = build_playlist(&text, &url);
        live_cache_set(cache_key, &built, PLAYLIST_CACHE_TTL_MS, size);
        playlist = Some(built);
    }
    let playlist = playlist.expect("playlist built");

    if format == "m3u" {
        let body = to_m3u_text(&playlist);
        return (
            [
                ("content-type", "audio/x-mpegurl; charset=utf-8"),
                ("cache-control", "no-store"),
            ],
            body,
        )
            .into_response();
    }
    let mut resp = Json(playlist).into_response();
    resp.headers_mut()
        .insert("cache-control", axum::http::HeaderValue::from_static("no-store"));
    resp
}

/// GET /api/live/epg?url=<xmltv>&channel=<tvgId>&force=1
pub async fn epg_get(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let url = q.get("url").map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let channel = q.get("channel").map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let (Some(url), Some(channel)) = (url, channel) else {
        return json_error("缺少 url 或 channel 参数", 400);
    };
    let force = q.get("force").map(|v| v == "1").unwrap_or(false);

    let verdict = check_live_url_allowed(&url, &state.config).await;
    if !verdict.is_ok() {
        return json_error(verdict.reason(), 403);
    }

    let cache_key = format!("live:epg:{}", url);
    let mut program_map: Option<HashMap<String, Vec<EpgProgram>>> = if force {
        None
    } else {
        live_cache_get(&cache_key)
    };
    if program_map.is_none() {
        let opts = FetchOptions {
            method: reqwest::Method::GET,
            headers: header_map(&[("Accept", "*/*")]),
            timeout_ms: Some(EPG_FETCH_TIMEOUT_MS),
            allow_private: true,
            ..Default::default()
        };
        let fetched = match state.http.fetch_with_safe_redirects(&url, opts).await {
            Ok(r) => r,
            Err(e) => return json_error(&format!("节目单地址请求失败: {e}"), 502),
        };
        if !fetched.response.status().is_success() {
            return json_error(
                &format!("节目单地址请求失败: {}", fetched.response.status().as_u16()),
                502,
            );
        }
        let bytes = match read_bytes_with_limit(fetched.response, MAX_XMLTV_COMPRESSED_BYTES, "节目单").await {
            Ok(b) => b,
            Err(e) => return json_error(&format!("节目单地址请求失败: {e}"), 502),
        };
        let size = bytes.len() * 2;
        let parsed = match parse_xmltv(&bytes, EPG_WINDOW_MS, now_ms() as i64) {
            Ok(m) => m,
            Err(e) => return json_error(&format!("节目单地址请求失败: {e}"), 502),
        };
        live_cache_set(cache_key, &parsed, EPG_CACHE_TTL_MS, size);
        program_map = Some(parsed);
    }
    let program_map = program_map.expect("program map built");
    let programs = program_map.get(&channel).cloned().unwrap_or_default();
    let (current, next) = current_and_next(&programs, now_ms() as i64);

    let mut resp = Json(LiveEpgResponse { channel_id: channel, current, next, programs }).into_response();
    resp.headers_mut()
        .insert("cache-control", axum::http::HeaderValue::from_static("no-store"));
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_extinf() {
        let m3u = "#EXTM3U\n#EXTINF:-1 tvg-id=\"cctv1\" tvg-logo=\"http://x.com/1.png\" group-title=\"央视\",CCTV-1\nhttp://a.com/1.m3u8\n";
        let ch = parse_m3u(m3u, None);
        assert_eq!(ch.len(), 1);
        assert_eq!(ch[0].name, "CCTV-1");
        assert_eq!(ch[0].id, "cctv1");
        assert_eq!(ch[0].group.as_deref(), Some("央视"));
        assert_eq!(ch[0].logo.as_deref(), Some("http://x.com/1.png"));
    }

    #[test]
    fn parses_attrs_after_title() {
        let m3u = "#EXTINF:-1,CCTV-1 tvg-id=\"cctv1\"\nhttp://a.com/1.m3u8\n";
        let ch = parse_m3u(m3u, None);
        assert_eq!(ch[0].name, "CCTV-1");
        assert_eq!(ch[0].tvg_id.as_deref(), Some("cctv1"));
    }

    #[test]
    fn supports_extgrp_and_dedupes_urls() {
        let m3u = "#EXTINF:-1,A\nhttp://a.com/1.m3u8\n#EXTINF:-1,B\n#EXTGRP:地方\nhttp://a.com/2.m3u8\n#EXTINF:-1,C\nhttp://a.com/1.m3u8\n";
        let ch = parse_m3u(m3u, None);
        assert_eq!(ch.len(), 2);
        assert_eq!(ch[0].group.as_deref(), None);
        assert_eq!(ch[1].group.as_deref(), Some("地方"));
    }

    #[test]
    fn drops_non_http_schemes() {
        let m3u = "#EXTINF:-1,RTP\nrtp://239.0.0.1:1234\n#EXTINF:-1,OK\nhttps://a.com/x.m3u8\n";
        let ch = parse_m3u(m3u, None);
        assert_eq!(ch.len(), 1);
        assert_eq!(ch[0].url, "https://a.com/x.m3u8");
    }

    #[test]
    fn resolves_relative_urls_against_subscription() {
        let m3u = "#EXTINF:-1,Rel\n/live/1.m3u8\n";
        let ch = parse_m3u(m3u, Some("https://a.com/list/all.m3u"));
        assert_eq!(ch[0].url, "https://a.com/live/1.m3u8");
    }

    #[test]
    fn uses_stable_id_when_tvg_id_missing() {
        let a = parse_m3u("#EXTINF:-1,X\nhttp://a.com/1.m3u8\n", None);
        let b = parse_m3u("#EXTINF:-1,X\nhttp://a.com/1.m3u8\n", None);
        assert_eq!(a[0].id, b[0].id);
        assert!(!a[0].id.is_empty());
    }

    #[test]
    fn reads_playlist_name_and_groups() {
        let m3u = "#EXTM3U\n#PLAYLIST:我的列表\n#EXTINF:-1 group-title=\"B\",2\nhttp://a.com/2.m3u8\n#EXTINF:-1 group-title=\"A\",1\nhttp://a.com/1.m3u8\n";
        let p = build_playlist(m3u, "https://a.com/x.m3u");
        assert_eq!(p.name.as_deref(), Some("我的列表"));
        assert_eq!(p.groups, vec!["A".to_string(), "B".to_string()]);
        let text = to_m3u_text(&p);
        assert!(text.starts_with("#EXTM3U"));
        assert!(text.contains("#EXTINF:-1 tvg-id="));
        assert!(text.contains("group-title=\"A\""));
    }

    #[test]
    fn parses_xmltv_time_with_timezone() {
        assert_eq!(parse_xmltv_time("20240101120000 +0800"), Some(1704081600000));
        assert_eq!(parse_xmltv_time("20240101120000"), Some(1704110400000));
        assert_eq!(parse_xmltv_time("20240101120000 Z"), Some(1704110400000));
        assert_eq!(parse_xmltv_time("bad"), None);
    }

    #[test]
    fn parses_programmes_in_window() {
        let now = 1704110400000i64; // 2024-01-01T12:00:00Z
        let xml = r#"<?xml version="1.0"?><tv>
<programme channel="cctv1" start="20240101100000 +0000" stop="20240101130000 +0000">
  <title>新闻直播间</title><desc>整点新闻</desc>
</programme>
<programme channel="cctv1" start="20240101130000 +0000" stop="20240101140000 +0000">
  <title><![CDATA[午间新闻]]></title>
</programme>
<programme channel="cctv1" start="20230101000000 +0000" stop="20230101010000 +0000">
  <title>过期节目</title>
</programme>
</tv>"#;
        let map = parse_xmltv(xml.as_bytes(), EPG_WINDOW_MS, now).unwrap();
        let list = map.get("cctv1").unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].title, "新闻直播间");
        assert_eq!(list[0].desc.as_deref(), Some("整点新闻"));
        assert_eq!(list[1].title, "午间新闻");
        let (cur, next) = current_and_next(list, now);
        assert_eq!(cur.unwrap().title, "新闻直播间");
        assert_eq!(next.unwrap().title, "午间新闻");
    }

    #[test]
    fn parses_self_closing_programme_without_titles() {
        let now = 1704110400000i64;
        let xml = r#"<tv><programme channel="x" start="20240101120000 +0000" stop="20240101130000 +0000"/></tv>"#;
        let map = parse_xmltv(xml.as_bytes(), EPG_WINDOW_MS, now).unwrap();
        assert!(map.is_empty());
    }

    #[test]
    fn decodes_entities() {
        assert_eq!(decode_xml_text("A &amp; B &lt;x&gt;"), "A & B <x>");
        assert_eq!(decode_xml_text("<![CDATA[新鲜 & 热]]>"), "新鲜 & 热");
    }
}
