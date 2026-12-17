//! 统一的 JSON 错误响应。

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

pub fn json_error(msg: &str, status: u16) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, axum::Json(serde_json::json!({ "error": msg }))).into_response()
}
