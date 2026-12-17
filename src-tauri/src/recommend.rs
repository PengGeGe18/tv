//! 首页推荐数据：豆瓣推荐、Bangumi 每日放送、影视热榜。
//! 移植自 `src/lib/douban.ts`、`src/lib/bangumi.ts`、`src/lib/douban-weekly.ts`
//! 与对应路由（`/api/douban`、`/api/bangumi/calendar`、`/api/hot-list`）。

use std::collections::HashMap;

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;

use crate::api_error::json_error;
use crate::cache;
use crate::http_client::{header_map, FetchOptions};
use crate::state::AppState;
use crate::types::{BangumiCalendarDay, BangumiCalendarResponse, DoubanItem, DoubanResponse};

const DOUBAN_API: &str = "https://movie.douban.com/j/search_subjects";
const DOUBAN_CACHE_TTL_MS: u64 = 10 * 60 * 1000;
const DOUBAN_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/122.0.0.0 Safari/537.36";

const BANGUMI_API: &str = "https://api.bgm.tv/calendar";
const BANGUMI_CACHE_TTL_MS: u64 = 30 * 60 * 1000;
const BANGUMI_UA: &str = "tv (+https://github.com/LibreSpark/LibreTV)";

const HOT_LIST_CACHE_TTL_MS: u64 = 60 * 60 * 1000;
const HOT_LIST_UA: &str = "tv (+https://github.com/LibreSpark/LibreTV)";
const HOT_LIST_FALLBACK_BASE: &str = "https://60s.viki.moe";
const HOT_LIST_DEFAULT_BASE: &str = "https://60s.crystelf.top";

#[derive(Debug, Deserialize)]
struct DoubanRawSubject {
    #[serde(default)]
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    cover: String,
    #[serde(default)]
    rate: String,
}

#[derive(Debug, Deserialize)]
struct DoubanRawResponse {
    #[serde(default)]
    subjects: Option<Vec<DoubanRawSubject>>,
}

fn fetch_options(ua: &str, referer: Option<&str>, timeout_ms: u64) -> FetchOptions {
    let mut pairs: Vec<(&str, &str)> = vec![("User-Agent", ua), ("Accept", "application/json")];
    if let Some(r) = referer {
        pairs.push(("Referer", r));
    }
    FetchOptions {
        method: reqwest::Method::GET,
        headers: header_map(&pairs),
        timeout_ms: Some(timeout_ms),
        ..Default::default()
    }
}

/// 豆瓣推荐：服务端直连 + 缓存，直连被拒时降级到 FALLBACK_CORS_PROXY。
pub async fn fetch_douban(
    state: &AppState,
    kind: &str,
    tag: &str,
    page_start: u32,
    page_size: u32,
) -> Result<Vec<DoubanItem>, String> {
    let cache_key = format!("douban:{}:{}:{}:{}", kind, tag, page_start, page_size);
    if let Some(cached) = cache::get::<Vec<DoubanItem>>(&cache_key) {
        return Ok(cached);
    }

    let target = format!(
        "{}?type={}&tag={}&sort=recommend&page_limit={}&page_start={}",
        DOUBAN_API,
        kind,
        urlencoding::encode(tag),
        page_size,
        page_start
    );

    let mut subjects: Option<Vec<DoubanRawSubject>> = None;
    if let Ok(fetched) = state
        .http
        .fetch_with_safe_redirects(&target, fetch_options(DOUBAN_UA, Some("https://movie.douban.com/"), 8_000))
        .await
    {
        if fetched.response.status().is_success() {
            if let Ok(data) = fetched.response.json::<DoubanRawResponse>().await {
                subjects = data.subjects;
            }
        }
    }

    // 降级：经公共 CORS 代理
    if subjects.is_none() {
        if let Ok(proxy) = std::env::var("FALLBACK_CORS_PROXY") {
            let proxy = proxy.trim();
            if !proxy.is_empty() {
                let proxied = format!("{}{}", proxy, urlencoding::encode(&target));
                if let Ok(fetched) = state
                    .http
                    .fetch_with_safe_redirects(&proxied, fetch_options(DOUBAN_UA, None, 8_000))
                    .await
                {
                    if fetched.response.status().is_success() {
                        if let Ok(data) = fetched.response.json::<DoubanRawResponse>().await {
                            subjects = data.subjects;
                        }
                    }
                }
            }
        }
    }

    let Some(raw) = subjects else {
        return Err("豆瓣推荐获取失败".into());
    };
    let is_tv = kind == "tv";
    let items: Vec<DoubanItem> = raw
        .into_iter()
        .filter(|s| !s.id.is_empty() && !s.title.is_empty())
        .map(|s| DoubanItem {
            id: s.id,
            title: s.title,
            cover: s.cover,
            rating: if s.rate.is_empty() || s.rate == "0" { None } else { Some(s.rate) },
            is_tv: Some(is_tv),
        })
        .collect();
    cache::set(&cache_key, &items, DOUBAN_CACHE_TTL_MS);
    Ok(items)
}

#[derive(Debug, Deserialize)]
struct BangumiSubject {
    #[serde(default)]
    id: Option<u64>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    name_cn: Option<String>,
    #[serde(default)]
    images: Option<BangumiImages>,
    #[serde(default)]
    rating: Option<BangumiRating>,
}

#[derive(Debug, Deserialize)]
struct BangumiImages {
    #[serde(default)]
    large: Option<String>,
    #[serde(default)]
    common: Option<String>,
    #[serde(default)]
    medium: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BangumiRating {
    #[serde(default)]
    score: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct BangumiCalendarRawDay {
    #[serde(default)]
    weekday: Option<BangumiWeekday>,
    #[serde(default)]
    items: Option<Vec<BangumiSubject>>,
}

#[derive(Debug, Deserialize)]
struct BangumiWeekday {
    #[serde(default)]
    id: Option<i64>,
}

fn subject_to_item(subject: BangumiSubject) -> Option<DoubanItem> {
    let title = subject.name_cn.filter(|s| !s.is_empty()).or(subject.name)?;
    let images = subject.images?;
    let cover = images.large.or(images.common).or(images.medium)?;
    let id = subject.id?;
    if title.is_empty() || cover.is_empty() {
        return None;
    }
    let score = subject.rating.and_then(|r| r.score).unwrap_or(0.0);
    Some(DoubanItem {
        id: id.to_string(),
        title,
        cover,
        rating: if score > 0.0 {
            Some(format!("{:.1}", (score * 10.0).round() / 10.0))
        } else {
            None
        },
        is_tv: Some(true),
    })
}

/// Bangumi 每日放送（免 key）
pub async fn fetch_bangumi_calendar(state: &AppState) -> Result<Vec<BangumiCalendarDay>, String> {
    if let Some(cached) = cache::get::<Vec<BangumiCalendarDay>>(BANGUMI_API) {
        return Ok(cached);
    }
    let fetched = state
        .http
        .fetch_with_safe_redirects(BANGUMI_API, fetch_options(BANGUMI_UA, None, 8_000))
        .await
        .map_err(|e| e.to_string())?;
    if !fetched.response.status().is_success() {
        return Err(format!("Bangumi 接口响应异常 ({})", fetched.response.status().as_u16()));
    }
    let raw: Vec<BangumiCalendarRawDay> = fetched.response.json().await.map_err(|e| e.to_string())?;

    let mut by_weekday: HashMap<u32, Vec<DoubanItem>> = HashMap::new();
    for day in raw {
        let Some(weekday) = day.weekday.and_then(|w| w.id).filter(|id| (1..=7).contains(id)) else {
            continue;
        };
        let items: Vec<DoubanItem> = day
            .items
            .unwrap_or_default()
            .into_iter()
            .filter_map(subject_to_item)
            .collect();
        by_weekday.insert(weekday as u32, items);
    }
    if by_weekday.is_empty() {
        return Err("Bangumi 放送表数据为空".into());
    }
    let mut days: Vec<BangumiCalendarDay> = by_weekday
        .into_iter()
        .map(|(weekday, items)| BangumiCalendarDay { weekday, items })
        .collect();
    days.sort_by_key(|d| d.weekday);
    cache::set(BANGUMI_API, &days, BANGUMI_CACHE_TTL_MS);
    Ok(days)
}

// —— 影视热榜（经 60s API） ——

pub const HOT_LIST_IDS: &[&str] = &[
    "douban_movie_weekly",
    "douban_tv_chinese",
    "douban_tv_global",
    "douban_show_chinese",
    "douban_show_global",
    "baidu_teleplay",
];

fn hot_list_category(id: &str) -> Option<&'static str> {
    match id {
        "douban_movie_weekly" => Some("movie"),
        "douban_tv_chinese" => Some("tv_chinese"),
        "douban_tv_global" => Some("tv_global"),
        "douban_show_chinese" => Some("show_chinese"),
        "douban_show_global" => Some("show_global"),
        _ => None,
    }
}

#[derive(Debug, Deserialize)]
struct SixtyResponse<T> {
    #[serde(default)]
    data: Option<T>,
}

#[derive(Debug, Deserialize)]
struct DoubanWeeklyRaw {
    #[serde(default)]
    id: Option<serde_json::Value>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    rating: Option<f64>,
    #[serde(default)]
    cover_proxy: Option<String>,
    #[serde(default)]
    cover: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BaiduTeleplayRaw {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    cover: Option<String>,
}

fn hot_list_base() -> String {
    std::env::var("60S_API_BASE")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| HOT_LIST_DEFAULT_BASE.to_string())
}

async fn fetch_hot_json(state: &AppState, path: &str) -> Result<serde_json::Value, String> {
    let primary = hot_list_base();
    let bases: Vec<String> = if primary == HOT_LIST_FALLBACK_BASE {
        vec![primary]
    } else {
        vec![primary, HOT_LIST_FALLBACK_BASE.to_string()]
    };
    let mut last_error = String::from("60s API 请求失败");
    for base in bases {
        let url = format!("{}{}", base, path);
        match state
            .http
            .fetch_with_safe_redirects(&url, fetch_options(HOT_LIST_UA, None, 8_000))
            .await
        {
            Ok(fetched) => {
                if !fetched.response.status().is_success() {
                    last_error = format!("60s API 响应异常 ({})", fetched.response.status().as_u16());
                    continue;
                }
                match fetched.response.json::<serde_json::Value>().await {
                    Ok(v) => return Ok(v),
                    Err(e) => last_error = e.to_string(),
                }
            }
            Err(e) => last_error = e.to_string(),
        }
    }
    Err(last_error)
}

fn douban_weekly_to_item(raw: DoubanWeeklyRaw, is_tv: bool) -> Option<DoubanItem> {
    let cover = raw.cover.or(raw.cover_proxy)?;
    let id = match raw.id? {
        serde_json::Value::String(s) => s,
        serde_json::Value::Number(n) => n.to_string(),
        _ => return None,
    };
    let title = raw.title?;
    if id.is_empty() || title.is_empty() || cover.is_empty() {
        return None;
    }
    Some(DoubanItem {
        id,
        title,
        cover,
        rating: raw.rating.filter(|r| *r > 0.0).map(|r| r.to_string()),
        is_tv: Some(is_tv),
    })
}

/// 影视热榜：豆瓣五个周榜 + 百度热播剧
pub async fn fetch_hot_list(state: &AppState, id: &str) -> Result<Vec<DoubanItem>, String> {
    let cache_key = format!("hot-list:{}", id);
    if let Some(cached) = cache::get::<Vec<DoubanItem>>(&cache_key) {
        return Ok(cached);
    }

    let items: Vec<DoubanItem> = if let Some(category) = hot_list_category(id) {
        let value = fetch_hot_json(state, &format!("/v2/douban/weekly/{}", category)).await?;
        let raw: SixtyResponse<Vec<DoubanWeeklyRaw>> =
            serde_json::from_value(value).map_err(|_| "豆瓣周榜数据异常".to_string())?;
        let list = raw.data.ok_or_else(|| "豆瓣周榜数据异常".to_string())?;
        let is_tv = id != "douban_movie_weekly";
        list.into_iter().filter_map(|e| douban_weekly_to_item(e, is_tv)).collect()
    } else {
        let value = fetch_hot_json(state, "/v2/baidu/teleplay").await?;
        let raw: SixtyResponse<Vec<BaiduTeleplayRaw>> =
            serde_json::from_value(value).map_err(|_| "百度热播剧榜数据异常".to_string())?;
        let list = raw.data.ok_or_else(|| "百度热播剧榜数据异常".to_string())?;
        list.into_iter()
            .enumerate()
            .filter_map(|(i, e)| {
                let title = e.title.filter(|t| !t.is_empty())?;
                let cover = e.cover.filter(|c| !c.is_empty())?;
                Some(DoubanItem { id: format!("baidu_{}", i), title, cover, rating: None, is_tv: Some(true) })
            })
            .collect()
    };

    if items.is_empty() {
        return Err("榜单数据为空".into());
    }
    cache::set(&cache_key, &items, HOT_LIST_CACHE_TTL_MS);
    Ok(items)
}

// —— 路由处理器 ——

/// GET /api/douban?type=movie|tv&tag=&pageStart=&pageSize=
pub async fn douban_get(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let kind = if q.get("type").map(|t| t == "tv").unwrap_or(false) { "tv" } else { "movie" };
    let tag: String = q.get("tag").cloned().unwrap_or_else(|| "热门".into()).chars().take(20).collect();
    let page_start: u32 = q.get("pageStart").and_then(|v| v.parse().ok()).unwrap_or(0);
    let page_size: u32 = q
        .get("pageSize")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(25)
        .clamp(1, 50);

    match fetch_douban(&state, kind, tag.trim(), page_start, page_size).await {
        Ok(items) => Json(DoubanResponse { items }).into_response(),
        Err(e) => json_error(&e, 502),
    }
}

/// GET /api/bangumi/calendar
pub async fn bangumi_calendar_get(State(state): State<AppState>) -> Response {
    match fetch_bangumi_calendar(&state).await {
        Ok(days) => Json(BangumiCalendarResponse { days }).into_response(),
        Err(e) => json_error(&e, 502),
    }
}

/// GET /api/hot-list?id=
pub async fn hot_list_get(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let id = q.get("id").cloned().unwrap_or_default();
    if !HOT_LIST_IDS.contains(&id.as_str()) {
        let short: String = id.chars().take(30).collect();
        return json_error(&format!("未知榜单: {}", short), 400);
    }
    match fetch_hot_list(&state, &id).await {
        Ok(items) => Json(DoubanResponse { items }).into_response(),
        Err(e) => json_error(&e, 502),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_hot_list_ids() {
        assert!(HOT_LIST_IDS.contains(&"douban_movie_weekly"));
        assert!(HOT_LIST_IDS.contains(&"baidu_teleplay"));
        assert!(!HOT_LIST_IDS.contains(&"nope"));
        assert_eq!(hot_list_category("douban_tv_chinese"), Some("tv_chinese"));
        assert_eq!(hot_list_category("baidu_teleplay"), None);
    }

    #[test]
    fn bangumi_subject_requires_title_and_cover() {
        let subject = BangumiSubject {
            id: Some(1),
            name: Some("A".into()),
            name_cn: None,
            images: Some(BangumiImages { large: None, common: None, medium: None }),
            rating: None,
        };
        assert!(subject_to_item(subject).is_none());

        let subject = BangumiSubject {
            id: Some(2),
            name: Some("B".into()),
            name_cn: Some("乙".into()),
            images: Some(BangumiImages { large: Some("http://x/1.jpg".into()), common: None, medium: None }),
            rating: Some(BangumiRating { score: Some(8.25) }),
        };
        let item = subject_to_item(subject).unwrap();
        assert_eq!(item.title, "乙");
        assert_eq!(item.rating.as_deref(), Some("8.3"));
    }

    #[test]
    fn douban_weekly_maps_fields() {
        let raw = DoubanWeeklyRaw {
            id: Some(serde_json::json!(123)),
            title: Some("片名".into()),
            rating: Some(8.0),
            cover_proxy: None,
            cover: Some("http://x/1.jpg".into()),
        };
        let item = douban_weekly_to_item(raw, false).unwrap();
        assert_eq!(item.id, "123");
        assert_eq!(item.rating.as_deref(), Some("8"));
    }
}
