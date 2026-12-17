//! 数据源订阅：LibreTV-SourceList / TVBOX / 接口目录解析、点播源探活、源列表发布。
//! 移植自 `src/lib/{source-list,tvbox-parser,source-list-publish}.ts`
//! 与 `/api/source-list`、`/api/source/test`、`/api/publish`。

use std::collections::{BTreeMap, HashMap, HashSet};

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::Json;
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

use crate::api_error::json_error;
use crate::cms::{cms_request_headers, parse_search_list};
use crate::http_client::{header_map, FetchOptions};
use crate::ssrf::{check_live_url_allowed, check_upstream_allowed, is_valid_proxy_url};
use crate::state::AppState;
use crate::types::{
    PublishBody, PublishResponse, SourceConfig, SourceListPayload, SourceTestBody, SourceTestResponse,
    SubscriptionLiveSource, SubscriptionParseStats, SubscriptionSource,
};
use crate::upstream_limits::{read_text_with_limit, MAX_SUBSCRIPTION_BYTES};

pub const MAX_VOD_SOURCES: usize = 100;
pub const MAX_LIVE_SOURCES: usize = 50;
const MAX_PUBLISH_BYTES: usize = 256 * 1024;
const SKIPPED_SAMPLE_LIMIT: usize = 3;

// —— 基础归一化 ——

/// 规范化为 http(s) 地址；`trim_trailing_slash` 控制是否去掉尾部斜杠（点播去、直播保留）。
pub fn normalize_url(raw: &str, trim_trailing_slash: bool) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lowered = trimmed.to_lowercase();
    if !(lowered.starts_with("http://") || lowered.starts_with("https://")) {
        return None;
    }
    let without_empty_tail = trimmed.trim_end_matches(['?', '#']);
    if url::Url::parse(without_empty_tail).is_err() {
        return None;
    }
    if trim_trailing_slash {
        Some(without_empty_tail.trim_end_matches('/').to_string())
    } else {
        Some(without_empty_tail.to_string())
    }
}

pub fn optional_string(raw: Option<&Value>) -> Option<String> {
    match raw {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
        _ => None,
    }
}

pub fn hostname_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_string()))
        .unwrap_or_else(|| url.to_string())
}

fn to_number(raw: Option<&Value>) -> Option<f64> {
    match raw {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

// —— 跳过原因统计 ——

const SKIP_REASON_ORDER: &[&str] = &["spider", "xml", "unsearchable", "nonM3uLive", "disabled", "invalidUrl"];

fn skip_reason_label(reason: &str) -> &'static str {
    match reason {
        "spider" => "Spider 引擎",
        "xml" => "XML 接口",
        "unsearchable" => "不支持搜索",
        "nonM3uLive" => "非 M3U 直播",
        "disabled" => "已停用",
        _ => "地址不可用",
    }
}

#[derive(Default)]
struct SkipCounter {
    count: u32,
    by_reason: BTreeMap<String, u32>,
    samples: Vec<String>,
}

impl SkipCounter {
    fn mark(&mut self, reason: &str, name: Option<&str>) {
        self.count += 1;
        *self.by_reason.entry(reason.to_string()).or_insert(0) += 1;
        if let Some(n) = name {
            let n = n.trim();
            if !n.is_empty() && self.samples.len() < SKIPPED_SAMPLE_LIMIT && !self.samples.iter().any(|s| s == n) {
                self.samples.push(n.to_string());
            }
        }
    }

    fn to_stats(&self, format: &str, truncated: u32) -> SubscriptionParseStats {
        SubscriptionParseStats {
            format: format.to_string(),
            skipped: self.count,
            skipped_by_reason: self.by_reason.clone(),
            skipped_samples: if self.samples.is_empty() { None } else { Some(self.samples.clone()) },
            truncated,
        }
    }
}

fn describe_reasons(by_reason: &BTreeMap<String, u32>) -> String {
    SKIP_REASON_ORDER
        .iter()
        .filter(|r| by_reason.get(**r).copied().unwrap_or(0) > 0)
        .map(|r| format!("{} {}", skip_reason_label(r), by_reason.get(*r).copied().unwrap_or(0)))
        .collect::<Vec<_>>()
        .join("、")
}

fn empty_stats(format: &str) -> SubscriptionParseStats {
    SubscriptionParseStats { format: format.to_string(), ..Default::default() }
}

/// 追加一处跳过计数（服务端 SSRF 过滤后再丢弃条目时调用）
pub fn with_skipped(mut stats: SubscriptionParseStats, reason: &str, count: u32) -> SubscriptionParseStats {
    if count == 0 {
        return stats;
    }
    stats.skipped += count;
    *stats.skipped_by_reason.entry(reason.to_string()).or_insert(0) += count;
    stats
}

/// 生成导入结果的补充说明（跳过与截断情况），无异常时返回空串。
pub fn describe_parse_stats(stats: &SubscriptionParseStats, include_samples: bool) -> String {
    let mut parts: Vec<String> = Vec::new();
    if stats.skipped > 0 {
        parts.push(format!(
            "跳过 {} 个不可用条目（{}）",
            stats.skipped,
            describe_reasons(&stats.skipped_by_reason)
        ));
    }
    if include_samples {
        if let Some(samples) = &stats.skipped_samples {
            if !samples.is_empty() {
                parts.push(format!("如「{}」", samples.join("」「")));
            }
        }
    }
    if stats.truncated > 0 {
        parts.push(format!("超出上限截断 {} 条", stats.truncated));
    }
    parts.join("，")
}

// —— 宽容 JSON 解析 ——

/// 剥离字符串外部的行注释/块注释（字符串内的 `//` 如 https:// 不受影响）
fn strip_comments(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut in_string = false;
    let mut in_line = false;
    let mut in_block = false;

    while i < chars.len() {
        let ch = chars[i];
        let next = chars.get(i + 1).copied();
        if in_line {
            if ch == '\n' || ch == '\r' {
                in_line = false;
                out.push(ch);
            }
            i += 1;
            continue;
        }
        if in_block {
            if ch == '*' && next == Some('/') {
                in_block = false;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if in_string {
            let code = ch as u32;
            if code < 0x20 {
                match ch {
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    _ => out.push_str(&format!("\\u{:04x}", code)),
                }
                i += 1;
                continue;
            }
            out.push(ch);
            if ch == '\\' {
                if let Some(n) = next {
                    out.push(n);
                }
                i += 2;
                continue;
            }
            if ch == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
            i += 1;
            continue;
        }
        if ch == '/' && next == Some('/') {
            in_line = true;
            i += 2;
            continue;
        }
        if ch == '/' && next == Some('*') {
            in_block = true;
            i += 2;
            continue;
        }
        out.push(ch);
        i += 1;
    }
    out
}

/// 剥离尾随逗号（`{"a":1,}` / `[1,2,]`），此时文本已不含注释
fn strip_trailing_commas(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if in_string {
            out.push(ch);
            if ch == '\\' {
                if let Some(n) = chars.get(i + 1) {
                    out.push(*n);
                }
                i += 2;
                continue;
            }
            if ch == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
            i += 1;
            continue;
        }
        if ch == ',' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if matches!(chars.get(j), Some('}') | Some(']')) {
                i += 1;
                continue;
            }
        }
        out.push(ch);
        i += 1;
    }
    out
}

/// 宽容 JSON 解析：部分共享配置带注释与尾随逗号（TVBOX 用的 fastjson 默认容忍）
pub fn parse_subscription_json(text: &str) -> Result<Value, String> {
    let cleaned = strip_trailing_commas(&strip_comments(text.trim_start_matches('\u{feff}')));
    serde_json::from_str(&cleaned).map_err(|_| "订阅内容不是合法的 JSON".to_string())
}

// —— 格式判别 ——

fn is_tvbox_payload(json: &Value) -> bool {
    match json.as_object() {
        Some(obj) => obj.get("sites").map(|v| v.is_array()).unwrap_or(false)
            || obj.get("lives").map(|v| v.is_array()).unwrap_or(false),
        None => false,
    }
}

fn is_catalog_entry(entry: &Value) -> bool {
    entry.as_object().map(|o| o.contains_key("baseUrl")).unwrap_or(false)
}

fn is_source_catalog_payload(json: &Value) -> bool {
    match json.as_array() {
        Some(arr) => !arr.is_empty() && arr.iter().all(is_catalog_entry),
        None => false,
    }
}

fn is_mixed_catalog_payload(json: &Value) -> bool {
    match json.as_array() {
        Some(arr) => arr.iter().any(is_catalog_entry) && !arr.iter().all(is_catalog_entry),
        None => false,
    }
}

/// 解析订阅 JSON：自动识别格式（TVBOX → 接口目录 → LibreTV-SourceList）
pub fn parse_subscription_payload(json: &Value) -> Result<SourceListPayload, String> {
    if is_tvbox_payload(json) {
        return parse_tvbox_payload(json);
    }
    if is_source_catalog_payload(json) {
        return parse_source_catalog_payload(json);
    }
    if is_mixed_catalog_payload(json) {
        return Err(
            "订阅内容混用了 baseUrl 与 url 两种条目，请统一为一种格式（接口目录用 baseUrl，LibreTV 源列表用 url）"
                .into(),
        );
    }
    Ok(parse_source_list_payload(json))
}

/// 解析 LibreTV-SourceList JSON（完整格式 / 裸数组 / 仅直播源）
pub fn parse_source_list_payload(json: &Value) -> SourceListPayload {
    let (raw_vod, raw_live, name) = match json {
        Value::Array(arr) => (arr.as_slice(), &[][..], None),
        Value::Object(obj) => {
            let vod = obj.get("sources").and_then(|v| v.as_array()).map(|a| a.as_slice()).unwrap_or(&[]);
            let live = obj.get("liveSources").and_then(|v| v.as_array()).map(|a| a.as_slice()).unwrap_or(&[]);
            (vod, live, optional_string(obj.get("name")))
        }
        _ => (&[][..], &[][..], None),
    };

    let mut seen_vod: HashSet<String> = HashSet::new();
    let mut sources: Vec<SubscriptionSource> = Vec::new();
    for item in raw_vod {
        if sources.len() >= MAX_VOD_SOURCES {
            break;
        }
        let Some(url) = item.get("url").and_then(|v| v.as_str()).and_then(|u| normalize_url(u, true)) else {
            continue;
        };
        if !seen_vod.insert(url.clone()) {
            continue;
        }
        sources.push(SubscriptionSource {
            name: optional_string(item.get("name")).unwrap_or_else(|| hostname_of(&url)),
            url,
            detail: item.get("detail").and_then(|v| v.as_str()).and_then(|d| normalize_url(d, true)),
            is_adult: item.get("isAdult").and_then(|v| v.as_bool()),
        });
    }

    let mut seen_live: HashSet<String> = HashSet::new();
    let mut live_sources: Vec<SubscriptionLiveSource> = Vec::new();
    for item in raw_live {
        if live_sources.len() >= MAX_LIVE_SOURCES {
            break;
        }
        let Some(url) = item.get("url").and_then(|v| v.as_str()).and_then(|u| normalize_url(u, false)) else {
            continue;
        };
        if !seen_live.insert(url.clone()) {
            continue;
        }
        live_sources.push(SubscriptionLiveSource {
            name: optional_string(item.get("name")).unwrap_or_else(|| hostname_of(&url)),
            url,
            epg: item.get("epg").and_then(|v| v.as_str()).and_then(|e| normalize_url(e, false)),
        });
    }

    SourceListPayload { name, sources, live_sources, stats: Some(empty_stats("libretv")) }
}

/// 解析接口目录（source-catalog）：裸数组 `[{ name?, baseUrl, enabled? }]`，仅点播源
pub fn parse_source_catalog_payload(json: &Value) -> Result<SourceListPayload, String> {
    let entries = json.as_array().cloned().unwrap_or_default();
    let mut skipped = SkipCounter::default();
    let mut seen: HashSet<String> = HashSet::new();
    let mut sources: Vec<SubscriptionSource> = Vec::new();
    let mut truncated = 0u32;

    for raw in &entries {
        let Some(entry) = raw.as_object() else {
            skipped.mark("invalidUrl", None);
            continue;
        };
        let name = optional_string(entry.get("name"));
        if entry.get("enabled").and_then(|v| v.as_bool()) == Some(false) {
            skipped.mark("disabled", name.as_deref());
            continue;
        }
        let Some(url) = entry.get("baseUrl").and_then(|v| v.as_str()).and_then(|u| normalize_url(u, true)) else {
            skipped.mark("invalidUrl", name.as_deref());
            continue;
        };
        if !seen.insert(url.clone()) {
            continue;
        }
        if sources.len() >= MAX_VOD_SOURCES {
            truncated += 1;
            continue;
        }
        sources.push(SubscriptionSource {
            name: name.unwrap_or_else(|| hostname_of(&url)),
            url,
            detail: None,
            is_adult: None,
        });
    }

    if sources.is_empty() {
        return Err(if skipped.count > 0 {
            format!(
                "配置中没有可导入的接口源：已跳过 {} 个条目（{}）",
                skipped.count,
                describe_reasons(&skipped.by_reason)
            )
        } else {
            "配置中没有可用的接口源".into()
        });
    }

    Ok(SourceListPayload {
        name: None,
        sources,
        live_sources: vec![],
        stats: Some(skipped.to_stats("source-catalog", truncated)),
    })
}

fn spider_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^csp_|\.(?:jar|js|py)(?:[?#].*)?$").unwrap())
}

fn local_asset_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\.{0,2}/").unwrap())
}

fn is_cms_api_url(url: &str) -> bool {
    let lowered = url.to_lowercase();
    let marker = "/api.php/provide/vod";
    let Some(idx) = lowered.find(marker) else { return false };
    let rest = &lowered[idx + marker.len()..];
    let tail_ok = rest.is_empty()
        || rest.starts_with('/')
        || rest.starts_with('?')
        || rest.starts_with('#');
    if !tail_ok {
        return false;
    }
    let path_part = lowered[idx..].split(['?', '#']).next().unwrap_or("");
    !path_part.contains("/at/xml")
}

fn is_m3u_url(url: &str) -> bool {
    let lowered = url.to_lowercase();
    let path = lowered.split(['?', '#']).next().unwrap_or("");
    path.ends_with(".m3u") || path.ends_with(".m3u8")
}

fn is_txt_url(url: &str) -> bool {
    let lowered = url.to_lowercase();
    lowered.split(['?', '#']).next().unwrap_or("").ends_with(".txt")
}

/// 解析 TVBOX 配置：sites / lives → 点播源与直播源
pub fn parse_tvbox_payload(json: &Value) -> Result<SourceListPayload, String> {
    let obj = json.as_object().cloned().unwrap_or_default();
    let raw_sites = obj.get("sites").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let raw_lives = obj.get("lives").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let name = optional_string(obj.get("name"));
    let mut skipped = SkipCounter::default();

    // —— 点播：只接受 Apple CMS 直连接口 ——
    let mut seen_vod: HashSet<String> = HashSet::new();
    let mut sources: Vec<SubscriptionSource> = Vec::new();
    let mut truncated = 0u32;
    for raw in &raw_sites {
        let Some(site) = raw.as_object() else { continue };
        let site_name = optional_string(site.get("name"));
        let Some(api) = optional_string(site.get("api")) else {
            skipped.mark("invalidUrl", site_name.as_deref());
            continue;
        };
        let site_type = to_number(site.get("type"));
        if site_type == Some(3.0) || spider_re().is_match(&api) {
            skipped.mark("spider", site_name.as_deref());
            continue;
        }
        let lowered = api.to_lowercase();
        if !(lowered.starts_with("http://") || lowered.starts_with("https://")) {
            skipped.mark(if local_asset_re().is_match(&api) { "spider" } else { "invalidUrl" }, site_name.as_deref());
            continue;
        }
        // 站点自身声明不可搜索：本站只有搜索入口
        let unsearchable = matches!(site.get("searchable"), Some(Value::Number(n)) if n.as_f64() == Some(0.0))
            || matches!(site.get("searchable"), Some(Value::String(s)) if s == "0");
        if unsearchable {
            skipped.mark("unsearchable", site_name.as_deref());
            continue;
        }
        let importable = site_type == Some(1.0)
            || (matches!(site_type, None | Some(0.0) | Some(4.0)) && is_cms_api_url(&api));
        if !importable {
            skipped.mark(if site_type == Some(4.0) { "spider" } else { "xml" }, site_name.as_deref());
            continue;
        }
        let Some(url) = normalize_url(&api, true) else {
            skipped.mark("invalidUrl", site_name.as_deref());
            continue;
        };
        if !seen_vod.insert(url.clone()) {
            continue;
        }
        if sources.len() >= MAX_VOD_SOURCES {
            truncated += 1;
            continue;
        }
        sources.push(SubscriptionSource {
            name: site_name.unwrap_or_else(|| hostname_of(&url)),
            url,
            detail: None,
            is_adult: None,
        });
    }

    // —— 直播：只接受 M3U 播放列表 ——
    let mut seen_live: HashSet<String> = HashSet::new();
    let mut live_sources: Vec<SubscriptionLiveSource> = Vec::new();
    for raw in &raw_lives {
        let Some(live) = raw.as_object() else { continue };
        let live_name = optional_string(live.get("name"));
        let Some(url) = live.get("url").and_then(|v| v.as_str()).and_then(|u| normalize_url(u, false)) else {
            skipped.mark("invalidUrl", live_name.as_deref());
            continue;
        };
        let live_type = to_number(live.get("type"));
        if live_type.map(|t| t != 0.0).unwrap_or(false) || (!is_m3u_url(&url) && is_txt_url(&url)) {
            skipped.mark("nonM3uLive", live_name.as_deref());
            continue;
        }
        if !seen_live.insert(url.clone()) {
            continue;
        }
        if live_sources.len() >= MAX_LIVE_SOURCES {
            truncated += 1;
            continue;
        }
        live_sources.push(SubscriptionLiveSource {
            name: live_name.unwrap_or_else(|| hostname_of(&url)),
            url,
            epg: live.get("epg").and_then(|v| v.as_str()).and_then(|e| normalize_url(e, false)),
        });
    }

    if sources.is_empty() && live_sources.is_empty() {
        return Err(if skipped.count > 0 {
            format!(
                "配置中没有可直接导入的源：已跳过 {} 个条目（{}）",
                skipped.count,
                describe_reasons(&skipped.by_reason)
            )
        } else {
            "配置中没有可用的站点（sites / lives 均为空）".into()
        });
    }

    Ok(SourceListPayload {
        name,
        sources,
        live_sources,
        stats: Some(skipped.to_stats("tvbox", truncated)),
    })
}

// —— 路由：/api/source-list ——

/// GET /api/source-list?url=
pub async fn source_list_get(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let target = q.get("url").map(|s| s.trim().to_string()).unwrap_or_default();
    let lowered = target.to_lowercase();
    if !(lowered.starts_with("http://") || lowered.starts_with("https://")) {
        return json_error("无效的订阅地址", 400);
    }
    let verdict = check_upstream_allowed(&target).await;
    if !verdict.is_ok() {
        return json_error(verdict.reason(), 403);
    }

    let opts = FetchOptions {
        method: reqwest::Method::GET,
        headers: header_map(&[("Accept", "application/json")]),
        timeout_ms: Some(8_000),
        ..Default::default()
    };
    let fetched = match state.http.fetch_with_safe_redirects(&target, opts).await {
        Ok(r) => r,
        Err(e) => return json_error(&format!("订阅拉取失败: {e}"), 502),
    };
    if !fetched.response.status().is_success() {
        return json_error(
            &format!("订阅地址返回 HTTP {}", fetched.response.status().as_u16()),
            502,
        );
    }
    let text = match read_text_with_limit(fetched.response, MAX_SUBSCRIPTION_BYTES, "订阅").await {
        Ok(t) => t,
        Err(e) => return json_error(&format!("订阅拉取失败: {e}"), 502),
    };

    let json = match parse_subscription_json(&text) {
        Ok(v) => v,
        Err(e) => return json_error(&e, 400),
    };
    let mut parsed = match parse_subscription_payload(&json) {
        Ok(p) => p,
        Err(e) => return json_error(&e, 400),
    };

    // 点播源：拒绝非公网地址
    let before_vod = parsed.sources.len();
    parsed.sources.retain(|s| is_valid_proxy_url(&s.url));
    let dropped_vod = before_vod - parsed.sources.len();

    // 直播源：按直播策略校验，EPG 地址非法时只丢弃该字段
    let mut live_sources: Vec<SubscriptionLiveSource> = Vec::new();
    let live_total = parsed.live_sources.len();
    for mut s in parsed.live_sources {
        if !check_live_url_allowed(&s.url, &state.config).await.is_ok() {
            continue;
        }
        if let Some(epg) = s.epg.clone() {
            if !check_live_url_allowed(&epg, &state.config).await.is_ok() {
                s.epg = None;
            }
        }
        live_sources.push(s);
    }
    let dropped_live = live_total - live_sources.len();
    parsed.live_sources = live_sources;

    let dropped = (dropped_vod + dropped_live) as u32;
    let stats = with_skipped(parsed.stats.unwrap_or_else(|| empty_stats("libretv")), "invalidUrl", dropped);
    parsed.stats = Some(stats.clone());

    if parsed.sources.is_empty() && parsed.live_sources.is_empty() {
        let detail = describe_parse_stats(&stats, true);
        return json_error(
            &if detail.is_empty() {
                "订阅内容为空".to_string()
            } else {
                format!("订阅未导入任何可用源：{}", detail)
            },
            400,
        );
    }

    Json(parsed).into_response()
}

// —— 路由：/api/source/test ——

/// POST /api/source/test body `{ url }`
pub async fn source_test_post(
    State(state): State<AppState>,
    Json(body): Json<SourceTestBody>,
) -> Response {
    let url = body.url.trim().trim_end_matches('/').to_string();
    let lowered = url.to_lowercase();
    if !(lowered.starts_with("http://") || lowered.starts_with("https://")) {
        return json_error("无效的源地址", 400);
    }
    let verdict = check_upstream_allowed(&url).await;
    if !verdict.is_ok() {
        return Json(SourceTestResponse {
            ok: false,
            ms: 0,
            count: None,
            error: Some(verdict.reason().to_string()),
        })
        .into_response();
    }

    let start = std::time::Instant::now();
    let api = format!("{}?ac=videolist&wd=test", url);
    let opts = FetchOptions {
        method: reqwest::Method::GET,
        headers: header_map(&cms_request_headers()),
        timeout_ms: Some(6_000),
        ..Default::default()
    };
    let ms = || start.elapsed().as_millis() as u64;
    let fetched = match state.http.fetch_with_safe_redirects(&api, opts).await {
        Ok(r) => r,
        Err(e) => {
            return Json(SourceTestResponse {
                ok: false,
                ms: ms(),
                count: None,
                error: Some(if e.is_timeout() { "超时".to_string() } else { e.to_string() }),
            })
            .into_response()
        }
    };
    let status = fetched.response.status();
    if !status.is_success() {
        return Json(SourceTestResponse {
            ok: false,
            ms: ms(),
            count: None,
            error: Some(format!("HTTP {}", status.as_u16())),
        })
        .into_response();
    }
    let data: Value = match fetched.response.json().await {
        Ok(v) => v,
        Err(e) => {
            return Json(SourceTestResponse {
                ok: false,
                ms: ms(),
                count: None,
                error: Some(format!("响应解析失败: {e}")),
            })
            .into_response()
        }
    };
    let source = SourceConfig {
        key: "test".into(),
        name: "test".into(),
        url,
        detail: None,
        is_adult: None,
    };
    let count = parse_search_list(&data, &source).map(|l| l.len()).unwrap_or(0);
    Json(SourceTestResponse { ok: true, ms: ms(), count: Some(count), error: None }).into_response()
}

// —— 路由：/api/publish ——

#[derive(Debug, Clone)]
struct Publisher {
    name: &'static str,
}

/// 只抽取已知字段并重新序列化（本接口不是通用上传通道）
fn normalize_publish_payload(body: &PublishBody) -> SourceListPayload {
    let mut seen: HashSet<String> = HashSet::new();
    let sources: Vec<SubscriptionSource> = body
        .sources
        .iter()
        .take(MAX_VOD_SOURCES)
        .filter_map(|s| {
            let url = normalize_url(&s.url, true)?;
            if !seen.insert(url.clone()) {
                return None;
            }
            Some(SubscriptionSource {
                name: s.name.trim().chars().take(128).collect(),
                url,
                detail: None,
                is_adult: None,
            })
        })
        .collect();

    let mut seen_live: HashSet<String> = HashSet::new();
    let live_sources: Vec<SubscriptionLiveSource> = body
        .live_sources
        .iter()
        .take(MAX_LIVE_SOURCES)
        .filter_map(|s| {
            let url = normalize_url(&s.url, false)?;
            if !seen_live.insert(url.clone()) {
                return None;
            }
            Some(SubscriptionLiveSource {
                name: s.name.trim().chars().take(128).collect(),
                url,
                epg: s.epg.as_deref().and_then(|e| normalize_url(e, false)),
            })
        })
        .collect();

    SourceListPayload {
        name: body.name.as_deref().map(|n| n.trim().chars().take(64).collect()).filter(|n: &String| !n.is_empty()),
        sources,
        live_sources,
        stats: None,
    }
}

async fn publish_to_paste_rs(state: &AppState, text: &str) -> Result<String, String> {
    let ua = concat!("tv/", env!("CARGO_PKG_VERSION"), " (+https://github.com/LibreSpark/LibreTV)");
    let opts = FetchOptions {
        method: reqwest::Method::POST,
        headers: header_map(&[("Content-Type", "text/plain; charset=utf-8"), ("User-Agent", ua)]),
        body: Some(text.as_bytes().to_vec()),
        timeout_ms: Some(15_000),
        ..Default::default()
    };
    let fetched = state
        .http
        .fetch_with_safe_redirects("https://paste.rs/", opts)
        .await
        .map_err(|e| e.to_string())?;
    // 201 = 完整写入；206 表示被截断，必须当失败处理
    if fetched.response.status().as_u16() != 201 {
        return Err(format!("HTTP {}", fetched.response.status().as_u16()));
    }
    let body = crate::upstream_limits::read_text_with_limit(fetched.response, 4096, "响应")
        .await
        .map_err(|e| e.to_string())?;
    let url = body.trim().to_string();
    let re = Regex::new(r"^https://paste\.rs/[\w-]+$").unwrap();
    if !re.is_match(&url) {
        return Err("返回内容不是有效链接".into());
    }
    Ok(url)
}

async fn publish_to_0x0(state: &AppState, text: &str) -> Result<String, String> {
    const BOUNDARY: &str = "----tvBoundary7MA4YWxkTrZu0gW";
    let ua = concat!("tv/", env!("CARGO_PKG_VERSION"), " (+https://github.com/LibreSpark/LibreTV)");
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(format!("--{}\r\n", BOUNDARY).as_bytes());
    body.extend_from_slice(
        b"Content-Disposition: form-data; name=\"file\"; filename=\"libretv-source-list.json\"\r\n",
    );
    body.extend_from_slice(b"Content-Type: application/json\r\n\r\n");
    body.extend_from_slice(text.as_bytes());
    body.extend_from_slice(format!("\r\n--{}--\r\n", BOUNDARY).as_bytes());

    let content_type = format!("multipart/form-data; boundary={}", BOUNDARY);
    let opts = FetchOptions {
        method: reqwest::Method::POST,
        headers: header_map(&[("Content-Type", content_type.as_str()), ("User-Agent", ua)]),
        body: Some(body),
        timeout_ms: Some(15_000),
        ..Default::default()
    };
    let fetched = state
        .http
        .fetch_with_safe_redirects("https://0x0.st", opts)
        .await
        .map_err(|e| e.to_string())?;
    if !fetched.response.status().is_success() {
        return Err(format!("HTTP {}", fetched.response.status().as_u16()));
    }
    let body_text = crate::upstream_limits::read_text_with_limit(fetched.response, 4096, "响应")
        .await
        .map_err(|e| e.to_string())?;
    let url = body_text.trim().to_string();
    let re = Regex::new(r"^https://0x0\.st/[\w.-]+$").unwrap();
    if !re.is_match(&url) {
        return Err("返回内容不是有效链接".into());
    }
    Ok(url)
}

/// 依次尝试各粘贴板；全部失败时返回带明细的错误
async fn publish_source_list(state: &AppState, text: &str) -> Result<(String, String), String> {
    let publishers = [
        Publisher { name: "paste.rs" },
        Publisher { name: "0x0.st" },
    ];
    let mut errors: Vec<String> = Vec::new();
    for p in publishers {
        let attempt = match p.name {
            "paste.rs" => publish_to_paste_rs(state, text).await,
            _ => publish_to_0x0(state, text).await,
        };
        match attempt {
            Ok(url) => return Ok((url, p.name.to_string())),
            Err(e) => errors.push(format!("{}（{}）", p.name, e)),
        }
    }
    Err(format!("发布失败：{}", errors.join("、")))
}

/// POST /api/publish
pub async fn publish_post(
    State(state): State<AppState>,
    Json(body): Json<PublishBody>,
) -> Response {
    let normalized = normalize_publish_payload(&body);
    if normalized.sources.is_empty() && normalized.live_sources.is_empty() {
        return json_error("没有可发布的源（当前没有已勾选启用的点播源或直播源）", 400);
    }

    let payload = serde_json::json!({
        "name": normalized.name.clone().unwrap_or_else(|| "LibreTV-SourceList".to_string()),
        "version": 2,
        "exportedAt": chrono::Utc::now().timestamp_millis(),
        "sources": normalized.sources,
        "liveSources": normalized.live_sources,
    });
    let text = match serde_json::to_string_pretty(&payload) {
        Ok(t) => t,
        Err(e) => return json_error(&format!("序列化失败: {e}"), 500),
    };
    if text.len() > MAX_PUBLISH_BYTES {
        return json_error("源列表体积超出公开粘贴板的限制，无法发布", 413);
    }

    match publish_source_list(&state, &text).await {
        Ok((url, provider)) => Json(PublishResponse {
            url,
            provider,
            sources: normalized.sources.len(),
            live_sources: normalized.live_sources.len(),
        })
        .into_response(),
        Err(e) => json_error(&e, 502),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_libretv_payload_and_dedupes() {
        let v = json!({
            "name": "我的源",
            "sources": [
                { "name": "A", "url": "https://a.com/api.php/provide/vod/" },
                { "name": "A2", "url": "https://a.com/api.php/provide/vod" },
                { "url": "https://b.com/api.php/provide/vod?" }
            ],
            "liveSources": [
                { "url": "https://l.com/list.m3u", "epg": "https://l.com/epg.xml" }
            ]
        });
        let p = parse_subscription_payload(&v).unwrap();
        assert_eq!(p.name.as_deref(), Some("我的源"));
        assert_eq!(p.sources.len(), 2);
        assert_eq!(p.sources[0].url, "https://a.com/api.php/provide/vod");
        assert_eq!(p.live_sources.len(), 1);
        assert_eq!(p.live_sources[0].epg.as_deref(), Some("https://l.com/epg.xml"));
        assert_eq!(p.stats.unwrap().format, "libretv");
    }

    #[test]
    fn parses_bare_array_as_libretv() {
        let v = json!([{ "url": "https://a.com/api.php/provide/vod" }]);
        let p = parse_subscription_payload(&v).unwrap();
        assert_eq!(p.sources.len(), 1);
    }

    #[test]
    fn parses_catalog_payload_and_skips_disabled() {
        let v = json!([
            { "name": "可用", "baseUrl": "https://a.com/api.php/provide/vod" },
            { "name": "停用", "baseUrl": "https://b.com/api.php/provide/vod", "enabled": false },
            { "name": "重复", "baseUrl": "https://a.com/api.php/provide/vod" }
        ]);
        let p = parse_subscription_payload(&v).unwrap();
        assert_eq!(p.sources.len(), 1);
        let stats = p.stats.unwrap();
        assert_eq!(stats.format, "source-catalog");
        assert_eq!(stats.skipped, 1);
        assert_eq!(stats.skipped_by_reason.get("disabled"), Some(&1));
    }

    #[test]
    fn mixed_catalog_payload_is_an_error() {
        let v = json!([{ "baseUrl": "https://a.com/x" }, { "url": "https://b.com/x" }]);
        assert!(parse_subscription_payload(&v).is_err());
    }

    #[test]
    fn parses_tvbox_payload() {
        let v = json!({
            "name": "TVBOX",
            "sites": [
                { "name": "CMS", "type": 1, "api": "https://a.com/api.php/provide/vod" },
                { "name": "Spider", "type": 3, "api": "csp_AppYs" },
                { "name": "XML", "type": 0, "api": "https://b.com/api.php/provide/vod/at/xml" },
                { "name": "不可搜", "type": 1, "api": "https://c.com/api.php/provide/vod", "searchable": 0 },
                { "name": "无类型CMS", "api": "https://d.com/api.php/provide/vod" }
            ],
            "lives": [
                { "name": "IPTV", "url": "https://e.com/list.m3u" },
                { "name": "TXT", "url": "https://e.com/list.txt" },
                { "name": "单仓", "type": 1, "url": "https://e.com/a.json" }
            ]
        });
        let p = parse_subscription_payload(&v).unwrap();
        assert_eq!(p.sources.len(), 2);
        assert_eq!(p.live_sources.len(), 1);
        let stats = p.stats.unwrap();
        assert_eq!(stats.format, "tvbox");
        assert_eq!(stats.skipped, 5);
        assert_eq!(stats.skipped_by_reason.get("spider"), Some(&1));
        assert_eq!(stats.skipped_by_reason.get("xml"), Some(&1));
        assert_eq!(stats.skipped_by_reason.get("unsearchable"), Some(&1));
        assert_eq!(stats.skipped_by_reason.get("nonM3uLive"), Some(&2));
    }

    #[test]
    fn strips_comments_and_trailing_commas() {
        let text = r#"{
            // 行注释
            "sites": [
                { "name": "A", "api": "https://a.com/api.php/provide/vod" }, /* 块注释 */
            ],
        }"#;
        let v = parse_subscription_json(text).unwrap();
        assert!(v.get("sites").unwrap().is_array());
    }

    #[test]
    fn keeps_urls_inside_strings_intact() {
        let text = r#"{ "url": "https://a.com/x" }"#;
        let v = parse_subscription_json(text).unwrap();
        assert_eq!(v.get("url").unwrap().as_str(), Some("https://a.com/x"));
    }

    #[test]
    fn describes_stats() {
        let stats = SubscriptionParseStats {
            format: "tvbox".into(),
            skipped: 3,
            skipped_by_reason: BTreeMap::from([("spider".to_string(), 2), ("xml".to_string(), 1)]),
            skipped_samples: Some(vec!["A".into(), "B".into()]),
            truncated: 1,
        };
        let text = describe_parse_stats(&stats, true);
        assert!(text.contains("跳过 3 个不可用条目（Spider 引擎 2、XML 接口 1）"));
        assert!(text.contains("如「A」「B」"));
        assert!(text.contains("超出上限截断 1 条"));
    }

    #[test]
    fn normalize_publish_payload_filters_invalid() {
        let body = PublishBody {
            name: Some("  我的  ".into()),
            sources: vec![
                SubscriptionSource { name: "A".into(), url: "https://a.com/api.php/provide/vod/".into(), detail: None, is_adult: None },
                SubscriptionSource { name: "bad".into(), url: "ftp://a.com".into(), detail: None, is_adult: None },
            ],
            live_sources: vec![SubscriptionLiveSource {
                name: "L".into(),
                url: "https://l.com/list.m3u".into(),
                epg: Some("javascript:alert(1)".into()),
            }],
        };
        let p = normalize_publish_payload(&body);
        assert_eq!(p.name.as_deref(), Some("我的"));
        assert_eq!(p.sources.len(), 1);
        assert_eq!(p.sources[0].url, "https://a.com/api.php/provide/vod");
        assert_eq!(p.live_sources.len(), 1);
        assert!(p.live_sources[0].epg.is_none());
    }
}
