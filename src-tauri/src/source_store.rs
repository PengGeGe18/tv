//! 源列表文件持久化。
//!
//! 前端仍以 IndexedDB 作为工作副本；本模块负责把配置落盘为可读的 JSON 文件，
//! 应用启动时由前端读回（不存在则以本地库为准写盘），任何增删改后自动回写。
//!
//! 文件位置：`<应用数据目录>/sources.json`
//! - macOS：`~/Library/Application Support/com.peng.tv/sources.json`
//! - Windows：`%APPDATA%\com.peng.tv\sources.json`
//! - Linux：`${XDG_CONFIG_HOME:-~/.config}/com.peng.tv/sources.json`
//! 可用 `TV_DATA_DIR` 覆盖目录（便携盘/测试）。

use std::path::PathBuf;

use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::api_error::json_error;

const MAX_ENTRIES: usize = 500;
const MAX_NAME_LEN: usize = 100;
const MAX_URL_LEN: usize = 2048;
const FILE_NAME: &str = "sources.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SourceEntry {
    #[serde(default)]
    pub key: Option<String>,
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_adult: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LiveSourceEntry {
    #[serde(default)]
    pub key: Option<String>,
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epg: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourcesFile {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub sources: Vec<SourceEntry>,
    #[serde(default)]
    pub live_sources: Vec<LiveSourceEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveBody {
    #[serde(default)]
    pub sources: Vec<SourceEntry>,
    #[serde(default)]
    pub live_sources: Vec<LiveSourceEntry>,
}

pub(crate) fn data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("TV_DATA_DIR") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
        return PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("com.peng.tv");
    }
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".to_string());
        return PathBuf::from(base).join("com.peng.tv");
    }
    #[cfg(target_os = "android")]
    {
        // Android 上 HOME 不可靠，应用私有可写目录固定在包名对应的 files 下
        for dir in ["/data/user/0/com.peng.tv/files", "/data/data/com.peng.tv/files"] {
            let path = PathBuf::from(dir);
            if path.is_dir() {
                return path;
            }
        }
        return PathBuf::from(".");
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
    {
        let base = std::env::var("XDG_CONFIG_HOME")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| std::env::var("HOME").ok().map(|h| format!("{h}/.config")))
            .unwrap_or_else(|| ".".to_string());
        return PathBuf::from(base).join("com.peng.tv");
    }
    #[allow(unreachable_code)]
    PathBuf::from(".")
}

pub fn sources_path() -> PathBuf {
    data_dir().join(FILE_NAME)
}

fn clean_text(value: &str, max: usize) -> String {
    value.trim().chars().take(max).collect()
}

fn valid_url(url: &str) -> bool {
    let lowered = url.to_lowercase();
    (lowered.starts_with("http://") || lowered.starts_with("https://")) && url.len() <= MAX_URL_LEN
}

fn normalize(sources: Vec<SourceEntry>, live: Vec<LiveSourceEntry>) -> (Vec<SourceEntry>, Vec<LiveSourceEntry>) {
    let mut seen_vod = std::collections::HashSet::new();
    let mut out_vod = Vec::new();
    for item in sources.into_iter().take(MAX_ENTRIES) {
        let name = clean_text(&item.name, MAX_NAME_LEN);
        let url = clean_text(&item.url, MAX_URL_LEN);
        if name.is_empty() || !valid_url(&url) {
            continue;
        }
        let dedupe_key = url.trim_end_matches('/').to_lowercase();
        if !seen_vod.insert(dedupe_key) {
            continue;
        }
        let detail = item
            .detail
            .map(|d| clean_text(&d, MAX_URL_LEN))
            .filter(|d| valid_url(d));
        out_vod.push(SourceEntry {
            key: item.key.map(|k| clean_text(&k, 80)).filter(|k| !k.is_empty()),
            name,
            url,
            detail,
            is_adult: item.is_adult,
        });
    }

    let mut seen_live = std::collections::HashSet::new();
    let mut out_live = Vec::new();
    for item in live.into_iter().take(MAX_ENTRIES) {
        let name = clean_text(&item.name, MAX_NAME_LEN);
        let url = clean_text(&item.url, MAX_URL_LEN);
        if name.is_empty() || !valid_url(&url) {
            continue;
        }
        let dedupe_key = url.trim_end_matches('/').to_lowercase();
        if !seen_live.insert(dedupe_key) {
            continue;
        }
        let epg = item.epg.map(|e| clean_text(&e, MAX_URL_LEN)).filter(|e| valid_url(e));
        out_live.push(LiveSourceEntry {
            key: item.key.map(|k| clean_text(&k, 80)).filter(|k| !k.is_empty()),
            name,
            url,
            epg,
        });
    }
    (out_vod, out_live)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn write_atomic(path: &PathBuf, contents: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, contents)?;
    std::fs::rename(&tmp, path)
}

/// GET /api/sources/file → `{ path, exists, sources, liveSources, updatedAt }`
pub async fn get_sources_file() -> Response {
    let path = sources_path();
    let path_str = path.to_string_lossy().to_string();
    let exists = path.exists();
    let file = if exists {
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<SourcesFile>(&text).ok())
            .unwrap_or_default()
    } else {
        SourcesFile::default()
    };
    Json(serde_json::json!({
        "path": path_str,
        "exists": exists,
        "sources": file.sources,
        "liveSources": file.live_sources,
        "updatedAt": file.updated_at,
    }))
    .into_response()
}

/// PUT /api/sources/file body `{ sources, liveSources }`
pub async fn put_sources_file(Json(body): Json<SaveBody>) -> Response {
    let (sources, live_sources) = normalize(body.sources, body.live_sources);
    let file = SourcesFile {
        version: 1,
        updated_at: now_ms(),
        sources,
        live_sources,
    };
    let text = match serde_json::to_string_pretty(&file) {
        Ok(t) => t,
        Err(e) => return json_error(&format!("序列化失败: {e}"), 500),
    };
    let path = sources_path();
    if let Err(e) = write_atomic(&path, &text) {
        return json_error(&format!("写入源配置文件失败: {e}"), 500);
    }
    Json(serde_json::json!({
        "ok": true,
        "path": path.to_string_lossy(),
        "sources": file.sources.len(),
        "liveSources": file.live_sources.len(),
    }))
    .into_response()
}

impl Default for SourcesFile {
    fn default() -> Self {
        Self {
            version: 1,
            updated_at: 0,
            sources: Vec::new(),
            live_sources: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vod(name: &str, url: &str) -> SourceEntry {
        SourceEntry { key: None, name: name.into(), url: url.into(), detail: None, is_adult: None }
    }

    #[test]
    fn drops_invalid_and_duplicate_entries() {
        let (sources, _) = normalize(
            vec![
                vod("A", "https://a.com/api"),
                vod("A again", "https://a.com/api/"),
                vod("bad", "ftp://x"),
                vod("  ", "https://b.com"),
                vod("B", "https://b.com"),
            ],
            vec![],
        );
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].name, "A");
        assert_eq!(sources[1].name, "B");
    }

    #[test]
    fn trims_and_limits_lengths() {
        let long = "x".repeat(200);
        let (sources, _) = normalize(vec![vod(&long, " https://a.com ")], vec![]);
        assert_eq!(sources[0].name.chars().count(), MAX_NAME_LEN);
        assert_eq!(sources[0].url, "https://a.com");
    }

    #[test]
    fn roundtrip_save_and_load() {
        let dir = std::env::temp_dir().join(format!("tv-src-test-{}", now_ms()));
        std::env::set_var("TV_DATA_DIR", &dir);
        let path = sources_path();
        assert!(path.starts_with(&dir));

        let file = SourcesFile {
            version: 1,
            updated_at: 123,
            sources: vec![vod("源A", "https://a.com/api")],
            live_sources: vec![LiveSourceEntry {
                key: None,
                name: "直播A".into(),
                url: "https://l.com/a.m3u".into(),
                epg: None,
            }],
        };
        write_atomic(&path, &serde_json::to_string_pretty(&file).unwrap()).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        let parsed: SourcesFile = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed.sources.len(), 1);
        assert_eq!(parsed.live_sources[0].name, "直播A");
        assert_eq!(parsed.updated_at, 123);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
