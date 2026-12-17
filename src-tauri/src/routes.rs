//! axum 路由处理器：/api/status、/api/auth、/api/proxy、/api/live/stream、/api/search。

use std::collections::HashMap;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures::StreamExt;
use serde::Deserialize;

use crate::api_error::json_error;
use crate::proxy;
use crate::search;
use crate::state::AppState;
use crate::types::{AuthStatusResponse, SearchBody, SourceConfig};

fn query_url(q: &HashMap<String, String>) -> Option<String> {
    q.get("url").cloned()
}

pub async fn status(State(state): State<AppState>) -> Response {
    let resp = AuthStatusResponse {
        version: state.config.app_version.clone(),
        default_sources: state
            .config
            .default_sources
            .iter()
            .filter_map(|s| serde_json::to_value(s).ok())
            .collect(),
        default_live_sources: state
            .config
            .default_live_sources
            .iter()
            .filter_map(|s| serde_json::to_value(s).ok())
            .collect(),
        default_subscriptions: state
            .config
            .default_subscriptions
            .iter()
            .filter_map(|s| serde_json::to_value(s).ok())
            .collect(),
        default_recommend_source: state.config.default_recommend_source.clone(),
        default_image_mode: state.config.default_image_mode.clone(),
    };
    Json(resp).into_response()
}

// —— 代理 ——

pub async fn proxy_get(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let Some(target) = query_url(&q) else {
        return json_error("缺少 url 参数", 400);
    };
    proxy::handle_proxy(&state, &headers, &target).await
}

pub async fn proxy_path_get(
    State(state): State<AppState>,
    Path(enc): Path<String>,
    headers: HeaderMap,
) -> Response {
    let target = percent_encoding::percent_decode_str(&enc)
        .decode_utf8_lossy()
        .to_string();
    proxy::handle_proxy(&state, &headers, &target).await
}

pub async fn live_stream_get(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let Some(target) = query_url(&q) else {
        return json_error("缺少 url 参数", 400);
    };
    proxy::handle_live_stream(&state, &target).await
}

// —— 详情 ——

pub async fn detail_get(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let id = q.get("id").cloned().unwrap_or_default().trim().to_string();
    let id_re = regex::Regex::new(r"^[\w-]+$").unwrap();
    if id.is_empty() || !id_re.is_match(&id) {
        return json_error("无效的视频ID", 400);
    }
    let source: SourceConfig = match q.get("source").and_then(|s| serde_json::from_str(s).ok()) {
        Some(s) => s,
        None => return json_error("无效的点播源配置", 400),
    };
    if !(source.url.starts_with("http://") || source.url.starts_with("https://")) {
        return json_error("无效的点播源配置", 400);
    }

    let cache_key = format!("detail:{}|{}", source.url.trim_end_matches('/'), id);
    if let Some(cached) = crate::cache::get::<crate::types::VideoDetail>(&cache_key) {
        return Json(cached).into_response();
    }

    let verdict = crate::ssrf::check_upstream_allowed(&source.url).await;
    if !verdict.is_ok() {
        return json_error(verdict.reason(), 403);
    }

    let api = format!(
        "{}?ac=videolist&ids={}",
        source.url.trim_end_matches('/'),
        urlencoding::encode(&id)
    );
    let opts = crate::http_client::FetchOptions {
        method: reqwest::Method::GET,
        timeout_ms: Some(10_000),
        headers: crate::http_client::header_map(&crate::cms::cms_request_headers()),
        ..Default::default()
    };
    let result = match state.http.fetch_upstream(&api, opts).await {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({ "error": format!("获取详情失败: {}", e) })),
            )
                .into_response();
        }
    };
    let data: serde_json::Value = match result.response.json().await {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({ "error": format!("详情响应解析失败: {}", e) })),
            )
                .into_response();
        }
    };
    match crate::cms::parse_detail(&data, &source) {
        Ok(detail) if !detail.episodes.is_empty() => {
            crate::cache::set(cache_key, &detail, 60_000);
            Json(detail).into_response()
        }
        _ => json_error("未找到播放资源", 404),
    }
}

// —— 搜索 ——

#[derive(Deserialize)]
pub struct StreamQuery {
    stream: Option<String>,
}

pub async fn search_post(
    State(state): State<AppState>,
    Query(sq): Query<StreamQuery>,
    Json(body): Json<SearchBody>,
) -> Response {
    let wd = body.wd.trim().to_string();
    if wd.is_empty() || wd.len() > 100 {
        return json_error("搜索关键词无效", 400);
    }
    if body.sources.is_empty() {
        return json_error("请至少选择一个点播源", 400);
    }
    let sources: Vec<_> = body.sources.into_iter().take(50).collect();
    let filter_adult = body.filter_adult.unwrap_or(true);

    let cache_key = search::make_cache_key(&wd, &sources, filter_adult);
    if let Some(cached) = search::cached(&cache_key) {
        if sq.stream.as_deref() == Some("1") {
            let event = crate::types::SearchStreamEvent::Done {
                list: cached.list,
                failures: cached.failures,
            };
            return ndjson_response(std::iter::once(event));
        }
        return Json(cached).into_response();
    }

    if sq.stream.as_deref() != Some("1") {
        let payload = search::run_search(&state, &wd, &sources, filter_adult).await;
        search::store_cache(&cache_key, &payload);
        return Json(payload).into_response();
    }

    let stream = search::search_events(state, wd, sources, filter_adult);
    let body = Body::from_stream(stream.map(|event| {
        let line = serde_json::to_string(&event).unwrap_or_default() + "\n";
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

fn ndjson_response<I>(events: I) -> Response
where
    I: IntoIterator<Item = crate::types::SearchStreamEvent>,
{
    let mut data = String::new();
    for e in events {
        if let Ok(s) = serde_json::to_string(&e) {
            data.push_str(&s);
            data.push('\n');
        }
    }
    let mut resp = (StatusCode::OK, data).into_response();
    resp.headers_mut().insert(
        "content-type",
        axum::http::HeaderValue::from_static("application/x-ndjson; charset=utf-8"),
    );
    resp
}
