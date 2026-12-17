//! 界面偏好持久化（目前只存「最近搜索词」），与源列表分开存放。
//!
//! 文件位置：`<应用数据目录>/ui.json`（目录规则与 `source_store` 一致）。

use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;

use crate::api_error::json_error;
use crate::source_store::data_dir;

const MAX_RECENT: usize = 10;
const MAX_TERM_LEN: usize = 100;
const FILE_NAME: &str = "ui.json";

#[derive(Debug, Default, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveUiState {
    #[serde(default)]
    pub recent_searches: Vec<String>,
    /// 最近一次搜索关键词：刷新/重启后回到搜索页仍可恢复
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_keyword: Option<String>,
}

fn ui_path() -> std::path::PathBuf {
    data_dir().join(FILE_NAME)
}

fn normalize_terms(terms: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in terms {
        let term = raw.trim().chars().take(MAX_TERM_LEN).collect::<String>();
        if term.is_empty() || out.contains(&term) {
            continue;
        }
        out.push(term);
        if out.len() >= MAX_RECENT {
            break;
        }
    }
    out
}

/// GET /api/ui-state → `{ recentSearches, path }`
pub async fn get_ui_state() -> Response {
    let path = ui_path();
    let saved = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<SaveUiState>(&text).ok())
        .unwrap_or_default();
    let recent = normalize_terms(saved.recent_searches);
    let last = saved
        .last_keyword
        .map(|k| k.trim().chars().take(MAX_TERM_LEN).collect::<String>())
        .filter(|k| !k.is_empty());
    Json(serde_json::json!({
        "recentSearches": recent,
        "lastKeyword": last,
        "path": path.to_string_lossy(),
    }))
    .into_response()
}

/// PUT /api/ui-state body `{ recentSearches: string[] }`
pub async fn put_ui_state(Json(body): Json<SaveUiState>) -> Response {
    let terms = normalize_terms(body.recent_searches);
    let last = body
        .last_keyword
        .map(|k| k.trim().chars().take(MAX_TERM_LEN).collect::<String>())
        .filter(|k| !k.is_empty());
    let payload = serde_json::json!({ "recentSearches": terms, "lastKeyword": last });
    let text = match serde_json::to_string_pretty(&payload) {
        Ok(t) => t,
        Err(e) => return json_error(&format!("序列化失败: {e}"), 500),
    };
    let path = ui_path();
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            return json_error(&format!("创建数据目录失败: {e}"), 500);
        }
    }
    let tmp = path.with_extension("json.tmp");
    if let Err(e) = std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &path)) {
        return json_error(&format!("写入界面配置失败: {e}"), 500);
    }
    Json(serde_json::json!({ "ok": true, "recentSearches": terms.len(), "path": path.to_string_lossy() }))
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_terms() {
        let terms = normalize_terms(vec![
            "  星际穿越 ".into(),
            "星际穿越".into(),
            "".into(),
            "x".repeat(300),
        ]);
        assert_eq!(terms.len(), 2);
        assert_eq!(terms[0], "星际穿越");
        assert_eq!(terms[1].chars().count(), MAX_TERM_LEN);
    }

    #[test]
    fn caps_at_ten() {
        let terms: Vec<String> = (0..15).map(|i| format!("词{i}")).collect();
        assert_eq!(normalize_terms(terms).len(), MAX_RECENT);
    }
}
