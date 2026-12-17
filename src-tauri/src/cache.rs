//! 内存 TTL 缓存，移植自 `src/lib/fetch-utils.ts`（豆瓣/搜索等热点数据）。

use dashmap::DashMap;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

struct Entry {
    value: serde_json::Value,
    expires_at: u64,
}

fn store() -> &'static DashMap<String, Entry> {
    static MAP: OnceLock<DashMap<String, Entry>> = OnceLock::new();
    MAP.get_or_init(DashMap::new)
}

pub fn get<T: serde::de::DeserializeOwned>(key: &str) -> Option<T> {
    let map = store();
    let entry = map.get(key)?;
    if now_ms() > entry.expires_at {
        drop(entry);
        map.remove(key);
        return None;
    }
    serde_json::from_value(entry.value.clone()).ok()
}

pub fn set(key: impl Into<String>, value: impl serde::Serialize, ttl_ms: u64) {
    let map = store();
    if map.len() > 500 {
        let now = now_ms();
        map.retain(|_, v| now <= v.expires_at);
        if map.len() > 500 {
            map.clear();
        }
    }
    if let Ok(v) = serde_json::to_value(value) {
        map.insert(key.into(), Entry { value: v, expires_at: now_ms() + ttl_ms });
    }
}
