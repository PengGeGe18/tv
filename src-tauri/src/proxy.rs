//! 代理请求处理：通用流式代理（点播/图片）+ 直播流长连接代理。
//! 移植自 `src/lib/proxy-handlers.ts`。

use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::StreamExt;
use url::Url;

use crate::api_error::json_error;
use crate::http_client::{FetchOptions, HttpError};
use crate::m3u8::{is_m3u8_target_url, rewrite_m3u8, LIVE_STREAM_BASE, PROXY_BASE};
use crate::ssrf::{check_live_url_allowed, is_valid_proxy_url};
use crate::state::AppState;

const HEADER_TIMEOUT_MS: u64 = 15_000;

fn is_douban_host(host: &str) -> bool {
    let h = host.to_lowercase();
    h == "douban.com"
        || h.ends_with(".douban.com")
        || h == "doubanio.com"
        || h.ends_with(".doubanio.com")
}

/// 目标为常见图片扩展名时，要求上游返回的确实是图片，
/// 避免把图床反爬返回的 HTML 页面当图片转发给前端。
fn is_image_target(url: &str) -> bool {
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    let path = parsed.path().to_lowercase();
    const IMAGE_EXTS: [&str; 8] = [
        ".jpg", ".jpeg", ".png", ".webp", ".gif", ".avif", ".bmp", ".ico",
    ];
    IMAGE_EXTS.iter().any(|ext| path.ends_with(ext))
}

fn stream_body(response: reqwest::Response) -> Body {
    let stream = response.bytes_stream().map(|res| match res {
        Ok(bytes) => Ok::<Bytes, std::io::Error>(bytes),
        Err(e) => Err(std::io::Error::new(std::io::ErrorKind::Other, e.to_string())),
    });
    Body::from_stream(stream)
}

fn insert_header(headers: &mut HeaderMap, name: &str, value: &str) {
    if let (Ok(n), Ok(v)) = (name.parse::<HeaderName>(), HeaderValue::from_str(value)) {
        headers.insert(n, v);
    }
}

/// 通用流式代理（点播 / 图片）。
pub async fn handle_proxy(state: &AppState, req_headers: &HeaderMap, target_url: &str) -> Response {
    if !is_valid_proxy_url(target_url) {
        return json_error("无效的 URL", 400);
    }

    let mut headers = HeaderMap::new();
    insert_header(&mut headers, "User-Agent", &state.config.user_agent);
    insert_header(&mut headers, "Accept", "*/*");
    if let Ok(host) = Url::parse(target_url).map(|u| u.host_str().unwrap_or("").to_string()) {
        if is_douban_host(&host) {
            insert_header(&mut headers, "Referer", "https://movie.douban.com/");
        }
    }
    if let Some(range) = req_headers.get("range").and_then(|v| v.to_str().ok()) {
        insert_header(&mut headers, "Range", range);
    }

    let max_retries = state.config.max_retries;
    let timeout = state.config.request_timeout_ms;

    let mut response: Option<reqwest::Response> = None;
    let mut final_url = target_url.to_string();
    let mut last_error: Option<HttpError> = None;

    for _attempt in 0..=max_retries {
        let opts = FetchOptions {
            method: reqwest::Method::GET,
            headers: headers.clone(),
            timeout_ms: Some(timeout),
            ..Default::default()
        };
        match state.http.fetch_with_safe_redirects(target_url, opts).await {
            Ok(result) => {
                response = Some(result.response);
                final_url = result.final_url;
                last_error = None;
                break;
            }
            Err(e) => {
                if e.is_ssrf_rejection() {
                    return json_error(&format!("不允许访问私有/保留网络地址：{}", e), 403);
                }
                last_error = Some(e);
            }
        }
    }

    let Some(response) = response else {
        let msg = last_error.map(|e| e.to_string()).unwrap_or_else(|| "未知错误".into());
        return (
            StatusCode::BAD_GATEWAY,
            format!("代理请求失败: {}", msg),
        )
            .into_response();
    };

    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let is_m3u8 = content_type.contains("mpegurl")
        || content_type.contains("x-mpegurl")
        || is_m3u8_target_url(target_url);

    if !is_m3u8
        && is_image_target(target_url)
        && response.status().is_success()
        && !content_type.starts_with("image/")
    {
        return json_error("上游返回的不是图片（可能被图床反爬拦截）", 502);
    }

    if is_m3u8 {
        let upstream_status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        let rewritten = rewrite_m3u8(&text, &final_url, 0, PROXY_BASE);
        let mut resp = (
            StatusCode::from_u16(upstream_status).unwrap_or(StatusCode::OK),
            rewritten,
        )
            .into_response();
        let h = resp.headers_mut();
        insert_header(h, "Content-Type", "application/vnd.apple.mpegurl");
        insert_header(h, "Cache-Control", "no-store");
        insert_header(h, "Access-Control-Allow-Origin", "*");
        return resp;
    }

    // 其余（图片 / JSON / 分片 / key）流式透传
    let upstream_status = response.status().as_u16();
    let mut out_headers = HeaderMap::new();
    for name in ["content-type", "accept-ranges", "content-range", "etag", "last-modified"] {
        if let Some(v) = response.headers().get(name).cloned() {
            out_headers.insert(name, v);
        }
    }
    insert_header(
        &mut out_headers,
        "Cache-Control",
        if content_type.starts_with("image/") {
            "public, max-age=2592000"
        } else {
            "public, max-age=3600"
        },
    );
    insert_header(&mut out_headers, "Access-Control-Allow-Origin", "*");
    let mut resp = Response::new(stream_body(response));
    *resp.status_mut() = StatusCode::from_u16(upstream_status).unwrap_or(StatusCode::OK);
    *resp.headers_mut() = out_headers;
    resp
}

// —— 直播流专用长连接代理 ——

/// 直播流代理：仅对响应头等待设超时，body 无限时长流式透传。
pub async fn handle_live_stream(state: &AppState, target_url: &str) -> Response {
    let verdict = check_live_url_allowed(target_url, &state.config).await;
    if !verdict.is_ok() {
        return json_error(verdict.reason(), 403);
    }

    let mut headers = HeaderMap::new();
    insert_header(&mut headers, "User-Agent", &state.config.user_agent);
    insert_header(&mut headers, "Accept", "*/*");

    let opts = FetchOptions {
        method: reqwest::Method::GET,
        headers,
        header_timeout_ms: Some(HEADER_TIMEOUT_MS),
        allow_private: true, // 直播口径；连接层是否放行由 LIVE_ALLOW_PRIVATE 决定
        ..Default::default()
    };

    let (response, final_url) = match state.http.fetch_with_safe_redirects(target_url, opts).await {
        Ok(r) => (r.response, r.final_url),
        Err(e) => return json_error(&format!("直播流连接失败: {}", e), 502),
    };

    if !response.status().is_success() {
        // 透传原始状态码，便于前端定位（token 过期 403 等）
        let status = response.status().as_u16();
        let _ = response; // drop body
        let mut resp = json_error(&format!("直播流上游返回 {}", status), status);
        insert_header(resp.headers_mut(), "Cache-Control", "no-store");
        insert_header(
            resp.headers_mut(),
            "X-Live-Upstream-Status",
            &status.to_string(),
        );
        return resp;
    }

    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let is_m3u8 = content_type.contains("mpegurl")
        || content_type.contains("x-mpegurl")
        || is_m3u8_target_url(target_url);

    if is_m3u8 {
        let text = response.text().await.unwrap_or_default();
        let rewritten = rewrite_m3u8(&text, &final_url, 0, LIVE_STREAM_BASE);
        let mut resp = (StatusCode::OK, rewritten).into_response();
        let h = resp.headers_mut();
        insert_header(h, "Content-Type", "application/vnd.apple.mpegurl");
        insert_header(h, "Cache-Control", "no-store");
        return resp;
    }

    /// 透传响应头：上游给什么就原样带出去，缺省按 TS 打包流处理。
    fn passthrough_headers(resp: &mut Response, content_type: &str) {
        let out = resp.headers_mut();
        if content_type.is_empty() {
            insert_header(out, "Content-Type", "video/mp2t");
        } else if let Ok(v) = HeaderValue::from_str(content_type) {
            out.insert("content-type", v);
        }
        insert_header(out, "Cache-Control", "no-store, no-transform");
        insert_header(out, "X-Accel-Buffering", "no");
    }

    // 部分源把 HLS 清单标成 text/plain、地址又是 .php 之类，靠 content-type 和后缀都判不出来，
    // 这里嗅探首块：以 #EXTM3U 开头就按清单改写，否则把首块接回流里原样透传。
    let mut response = response;
    match response.chunk().await {
        Ok(Some(first)) if first.starts_with(b"#EXTM3U") => {
            // 清单本身很小，最多收集 2MB，防止误判后把长流读进内存
            const MAX_PLAYLIST: usize = 2 * 1024 * 1024;
            let mut buf = first.to_vec();
            while buf.len() < MAX_PLAYLIST {
                match response.chunk().await {
                    Ok(Some(chunk)) => buf.extend_from_slice(&chunk),
                    _ => break,
                }
            }
            let text = String::from_utf8_lossy(&buf).into_owned();
            let rewritten = rewrite_m3u8(&text, &final_url, 0, LIVE_STREAM_BASE);
            let mut resp = (StatusCode::OK, rewritten).into_response();
            let h = resp.headers_mut();
            insert_header(h, "Content-Type", "application/vnd.apple.mpegurl");
            insert_header(h, "Cache-Control", "no-store");
            return resp;
        }
        Ok(Some(first)) => {
            // FLV / TS 等流媒体：首块 + 剩余流拼回去透传
            let rest = response.bytes_stream().map(|res| match res {
                Ok(bytes) => Ok::<Bytes, std::io::Error>(bytes),
                Err(e) => Err(std::io::Error::new(std::io::ErrorKind::Other, e.to_string())),
            });
            let body = Body::from_stream(
                futures::stream::once(async move { Ok::<Bytes, std::io::Error>(first) }).chain(rest),
            );
            let mut resp = Response::new(body);
            passthrough_headers(&mut resp, &content_type);
            return resp;
        }
        Ok(None) => {
            let mut resp = Response::new(Body::empty());
            passthrough_headers(&mut resp, &content_type);
            return resp;
        }
        Err(e) => return json_error(&format!("直播流读取失败: {}", e), 502),
    }
}
