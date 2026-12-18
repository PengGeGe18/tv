//! 观看历史持久化：最多保留 50 条，最近看过的排在最前。
//!
//! 文件位置：`<应用数据目录>/history.json`（目录规则与 `source_store` 一致）。

use std::collections::HashSet;
use std::path::PathBuf;

use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::api_error::json_error;
use crate::source_store::data_dir;

const MAX_ITEMS: usize = 50;
const MAX_NAME_LEN: usize = 200;
const MAX_URL_LEN: usize = 2000;
const FILE_NAME: &str = "history.json";

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryItem {
    /// 点播源里的视频 ID
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pic: Option<String>,
    #[serde(default)]
    pub source_key: String,
    #[serde(default)]
    pub source_name: String,
    #[serde(default)]
    pub source_url: String,
    #[serde(default)]
    pub is_adult: bool,
    /// 看到第几集（0 起）
    #[serde(default)]
    pub index: u32,
    /// 已看秒数
    #[serde(default)]
    pub position: f64,
    /// 总时长（秒，未知为 0）
    #[serde(default)]
    pub duration: f64,
    /// 总集数
    #[serde(default)]
    pub total: u32,
    /// 最近一次观看时间（毫秒时间戳）
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct FilePayload {
    #[serde(default)]
    items: Vec<HistoryItem>,
}

#[derive(Debug, Default, Deserialize)]
pub struct SaveHistory {
    #[serde(default)]
    pub items: Vec<HistoryItem>,
}

fn history_path() -> PathBuf {
    data_dir().join(FILE_NAME)
}

/// 唯一键：同一个源里的同一个视频
fn dedupe_key(item: &HistoryItem) -> String {
    format!("{}|{}", item.source_url.trim_end_matches('/'), item.id)
}

fn trim_to(raw: &str, max: usize) -> String {
    raw.trim().chars().take(max).collect()
}

/// 清洗：截断超长字段、丢弃缺关键信息的条目、按时间倒序去重、截断到 50 条
fn normalize(items: Vec<HistoryItem>) -> Vec<HistoryItem> {
    let mut out: Vec<HistoryItem> = items
        .into_iter()
        .map(|mut it| {
            it.id = trim_to(&it.id, MAX_NAME_LEN);
            it.name = trim_to(&it.name, MAX_NAME_LEN);
            it.source_key = trim_to(&it.source_key, MAX_NAME_LEN);
            it.source_name = trim_to(&it.source_name, MAX_NAME_LEN);
            it.source_url = trim_to(&it.source_url, MAX_URL_LEN);
            it.pic = it
                .pic
                .map(|p| trim_to(&p, MAX_URL_LEN))
                .filter(|p| !p.is_empty());
            it.position = if it.position.is_finite() && it.position > 0.0 {
                it.position
            } else {
                0.0
            };
            it.duration = if it.duration.is_finite() && it.duration > 0.0 {
                it.duration
            } else {
                0.0
            };
            it
        })
        .filter(|it| {
            !it.id.is_empty()
                && !it.name.is_empty()
                && (it.source_url.starts_with("http://") || it.source_url.starts_with("https://"))
        })
        .collect();

    out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    let mut seen = HashSet::new();
    out.retain(|it| seen.insert(dedupe_key(it)));
    out.truncate(MAX_ITEMS);
    out
}

/// GET /api/history → `{ items, path }`
pub async fn get_history() -> Response {
    let path = history_path();
    let saved = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<FilePayload>(&text).ok())
        .unwrap_or_default();
    Json(serde_json::json!({
        "items": normalize(saved.items),
        "path": path.to_string_lossy(),
    }))
    .into_response()
}

/// PUT /api/history body `{ items: HistoryItem[] }`
pub async fn put_history(Json(body): Json<SaveHistory>) -> Response {
    let items = normalize(body.items);
    let payload = FilePayload {
        items: items.clone(),
    };
    let text = match serde_json::to_string_pretty(&payload) {
        Ok(t) => t,
        Err(e) => return json_error(&format!("序列化失败: {e}"), 500),
    };
    let path = history_path();
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            return json_error(&format!("创建数据目录失败: {e}"), 500);
        }
    }
    let tmp = path.with_extension("json.tmp");
    if let Err(e) = std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &path)) {
        return json_error(&format!("写入观看历史失败: {e}"), 500);
    }
    Json(serde_json::json!({
        "ok": true,
        "count": items.len(),
        "path": path.to_string_lossy(),
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, url: &str, at: i64) -> HistoryItem {
        HistoryItem {
            id: id.into(),
            name: format!("片名{id}"),
            source_url: url.into(),
            updated_at: at,
            ..Default::default()
        }
    }

    #[test]
    fn drops_incomplete_items() {
        let mut broken = item("", "https://a.com/api.php/provide/vod", 1);
        broken.name = "   ".into();
        let items = normalize(vec![
            broken,
            item("1", "ftp://x", 2),
            item("2", "https://a.com/api.php/provide/vod", 3),
        ]);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "2");
    }

    #[test]
    fn keeps_latest_per_video() {
        let mut old = item("1", "https://a.com/api.php/provide/vod", 100);
        old.index = 3;
        let mut new = item("1", "https://a.com/api.php/provide/vod/", 200);
        new.index = 7;
        let items = normalize(vec![old, new]);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].index, 7);
    }

    #[test]
    fn caps_at_fifty_and_sorts_desc() {
        let raw: Vec<HistoryItem> = (0..60)
            .map(|i| item(&format!("{i}"), "https://a.com/api.php/provide/vod", i))
            .collect();
        let items = normalize(raw);
        assert_eq!(items.len(), MAX_ITEMS);
        assert_eq!(items[0].updated_at, 59);
        assert!(items.windows(2).all(|w| w[0].updated_at >= w[1].updated_at));
    }

    #[test]
    fn clamps_negative_progress() {
        let mut it = item("1", "https://a.com/api.php/provide/vod", 1);
        it.position = -5.0;
        it.duration = f64::NAN;
        let items = normalize(vec![it]);
        assert_eq!(items[0].position, 0.0);
        assert_eq!(items[0].duration, 0.0);
    }
}
