//! axum 服务：API 路由 + 前端静态托管。
//!
//! - 生产：前端由 rust-embed 嵌入二进制，axum 直接托管（同源，cookie 天然可用）；
//! - 开发（debug 构建）：非 /api 请求反向代理到 Vite dev server（127.0.0.1:1420），
//!   保留 HMR；/api 由 axum 处理，同源同鉴权。

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::StreamExt;
use rust_embed::RustEmbed;
use tower_http::cors::CorsLayer;

use crate::routes;
use crate::state::AppState;

#[derive(RustEmbed)]
#[folder = "../dist"]
struct Assets;

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/api/status", get(routes::status))
        .route("/api/proxy", get(routes::proxy_get))
        .route("/api/proxy/{url}", get(routes::proxy_path_get))
        .route("/api/live/stream", get(routes::live_stream_get))
        .route("/api/live/playlist", get(crate::live::playlist_get))
        .route("/api/live/epg", get(crate::live::epg_get))
        .route("/api/live/probe", post(crate::probe::probe_post))
        .route("/api/search", post(routes::search_post))
        .route("/api/detail", get(routes::detail_get))
        .route("/api/douban", get(crate::recommend::douban_get))
        .route("/api/bangumi/calendar", get(crate::recommend::bangumi_calendar_get))
        .route("/api/hot-list", get(crate::recommend::hot_list_get))
        .route("/api/source/test", post(crate::subscription::source_test_post))
        .route("/api/source-list", get(crate::subscription::source_list_get))
        .route("/api/publish", post(crate::subscription::publish_post))
        .route("/api/quality", post(crate::quality::quality_post))
        .route(
            "/api/download",
            get(crate::download::download_list).post(crate::download::download_start),
        )
        .route("/api/download/cancel", post(crate::download::download_cancel))
        .route(
            "/api/sources/file",
            get(crate::source_store::get_sources_file).put(crate::source_store::put_sources_file),
        )
        .route(
            "/api/ui-state",
            get(crate::ui_state::get_ui_state).put(crate::ui_state::put_ui_state),
        )
        .route(
            "/api/history",
            get(crate::history::get_history).put(crate::history::put_history),
        )
        .with_state(state)
        .fallback(frontend_fallback)
        // 移动端 WebView 源为 tauri.localhost，访问 127.0.0.1 上的本服务属于跨域
        .layer(CorsLayer::permissive())
}

async fn frontend_fallback(req: Request) -> Response {
    if cfg!(debug_assertions) {
        dev_proxy_to_vite(req).await
    } else {
        serve_embedded(req).await
    }
}

fn index_html_embedded() -> Option<rust_embed::EmbeddedFile> {
    Assets::get("index.html")
}

async fn serve_embedded(req: Request) -> Response {
    let path = req.uri().path().trim_start_matches('/').to_string();
    let target = if path.is_empty() {
        "index.html".to_string()
    } else {
        path.clone()
    };
    if let Some(content) = Assets::get(&target) {
        let ct = mime_guess::from_path(&target).first_or_octet_stream();
        return (
            [(axum::http::header::CONTENT_TYPE, ct.as_ref().to_string())],
            content.data.to_vec(),
        )
            .into_response();
    }
    // SPA fallback：任意未知路径回退 index.html
    if let Some(index) = index_html_embedded() {
        return (
            [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8".to_string())],
            index.data.to_vec(),
        )
            .into_response();
    }
    (StatusCode::NOT_FOUND, "前端资源未找到，请先构建（npm run build）").into_response()
}

/// 开发模式：把非 /api 请求反向代理到 Vite dev server。
async fn dev_proxy_to_vite(req: Request) -> Response {
    let vite = "http://127.0.0.1:1420";
    let uri = req.uri().to_string();
    let target = format!("{}{}", vite, uri);

    let client = match reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(c) => c,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };

    let method = reqwest::Method::from_bytes(req.method().as_str().as_bytes()).unwrap_or(reqwest::Method::GET);
    let mut builder = client.request(method, &target);
    // 透传大部分请求头（剔除 host/connection 等）
    let mut fwd = HeaderMap::new();
    for (name, value) in req.headers().iter() {
        let n = name.as_str();
        if n == "host" || n == "connection" || n == "content-length" {
            continue;
        }
        fwd.insert(name.clone(), value.clone());
    }
    builder = builder.headers(fwd);

    let body_bytes = axum::body::to_bytes(req.into_body(), usize::MAX)
        .await
        .unwrap_or_default();
    if !body_bytes.is_empty() {
        builder = builder.body(body_bytes.to_vec());
    }

    match builder.send().await {
        Ok(res) => {
            let status = StatusCode::from_u16(res.status().as_u16()).unwrap_or(StatusCode::OK);
            let upstream_headers = res.headers().clone();
            let mut resp = Response::new(Body::from_stream(res.bytes_stream().map(|r| {
                r.map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))
            })));
            *resp.status_mut() = status;
            for (name, value) in upstream_headers.iter() {
                let n = name.as_str();
                if n == "connection" || n == "transfer-encoding" || n == "content-length" {
                    continue;
                }
                resp.headers_mut().insert(name.clone(), value.clone());
            }
            resp
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            format!("Vite dev server 未就绪（{}），请确认已执行 npm run dev", e),
        )
            .into_response(),
    }
}

/// 启动 API 服务，返回监听端口（绑定 127.0.0.1 随机端口）。
pub async fn start(state: AppState) -> anyhow::Result<u16> {
    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr: SocketAddr = listener.local_addr()?;
    let port = addr.port();
    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            eprintln!("API server error: {}", e);
        }
    });
    Ok(port)
}

// 保持 Json 引用避免未用警告（部分路由未直接用）
#[allow(dead_code)]
fn _json_marker(_: Json<()>) {}
