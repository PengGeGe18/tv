//! 运行时配置：从环境变量读取，与原项目 `.env.example` 语义对齐。
//!
//! 桌面版默认从进程环境读取；后续可扩展为从用户配置文件加载（覆盖环境变量）。

use serde::Deserialize;

/// 预置采集站（DEFAULT_SOURCES）
#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvSource {
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_adult: Option<bool>,
}

/// 预置直播源（DEFAULT_LIVE_SOURCES）
#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvLiveSource {
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epg: Option<String>,
}

/// 预置订阅（DEFAULT_SUBSCRIPTIONS）：可传字符串或对象
#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(untagged)]
pub enum EnvSubscription {
    Url(String),
    Obj {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refresh_days: Option<u32>,
    },
}

#[derive(Debug, Clone)]
pub struct Config {
    pub request_timeout_ms: u64,
    pub max_retries: u32,
    pub search_max_pages: u32,
    pub search_source_timeout_ms: u64,
    pub user_agent: String,
    pub live_allow_private: bool,
    pub upstream_proxy: Option<String>,
    pub no_proxy: Vec<String>,
    pub default_sources: Vec<EnvSource>,
    pub default_live_sources: Vec<EnvLiveSource>,
    pub default_subscriptions: Vec<EnvSubscription>,
    pub default_recommend_source: Option<String>,
    pub default_image_mode: Option<String>,
    pub app_version: String,
}

/// 等价于原项目 `parseProxyEnvInt`：纯整数且在范围内，否则回退默认值。
fn parse_env_int(raw: Option<String>, fallback: u64, min: u64, max: u64) -> u64 {
    let Some(text) = raw else { return fallback };
    let text = text.trim();
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return fallback;
    }
    let value: u64 = text.parse().unwrap_or(fallback);
    if value >= min && value <= max {
        value
    } else {
        fallback
    }
}

fn parse_env_json<T: for<'de> Deserialize<'de>>(raw: Option<String>) -> Vec<T> {
    let Some(text) = raw else { return Vec::new() };
    let text = text.trim();
    if text.is_empty() {
        return Vec::new();
    }
    serde_json::from_str(text).unwrap_or_default()
}

fn env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|s| !s.is_empty())
}

impl Config {
    pub fn load() -> Self {
        let upstream_proxy = env("HTTPS_PROXY")
            .or_else(|| env("https_proxy"))
            .or_else(|| env("HTTP_PROXY"))
            .or_else(|| env("http_proxy"));

        Self {
            request_timeout_ms: parse_env_int(env("REQUEST_TIMEOUT"), 8000, 1, 120_000),
            max_retries: parse_env_int(env("MAX_RETRIES"), 1, 0, 10) as u32,
            search_max_pages: parse_env_int(env("SEARCH_MAX_PAGES"), 5, 1, 50) as u32,
            search_source_timeout_ms: parse_env_int(
                env("SEARCH_SOURCE_TIMEOUT_MS"),
                10_000,
                3_000,
                60_000,
            ),
            user_agent: env("USER_AGENT").unwrap_or_else(|| {
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/122.0.0.0 Safari/537.36".into()
            }),
            live_allow_private: env("LIVE_ALLOW_PRIVATE").as_deref() == Some("1"),
            upstream_proxy,
            no_proxy: env("NO_PROXY")
                .or_else(|| env("no_proxy"))
                .map(|s| {
                    s.split(|c: char| c == ',' || c.is_whitespace())
                        .map(|s| s.trim().to_lowercase())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default(),
            default_sources: parse_env_json(env("DEFAULT_SOURCES")),
            default_live_sources: parse_env_json(env("DEFAULT_LIVE_SOURCES")),
            default_subscriptions: parse_env_json(env("DEFAULT_SUBSCRIPTIONS")),
            default_recommend_source: env("DEFAULT_RECOMMEND_SOURCE"),
            default_image_mode: env("DEFAULT_IMAGE_MODE"),
            app_version: env("APP_VERSION").unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_int_in_range() {
        assert_eq!(parse_env_int(Some("5000".into()), 8000, 1, 120_000), 5000);
    }

    #[test]
    fn falls_back_on_out_of_range() {
        assert_eq!(parse_env_int(Some("0".into()), 8000, 1, 120_000), 8000);
        assert_eq!(parse_env_int(Some("999999".into()), 8000, 1, 120_000), 8000);
    }

    #[test]
    fn falls_back_on_non_numeric() {
        assert_eq!(parse_env_int(Some("abc".into()), 8000, 1, 120_000), 8000);
        assert_eq!(parse_env_int(Some("".into()), 8000, 1, 120_000), 8000);
        assert_eq!(parse_env_int(None, 8000, 1, 120_000), 8000);
    }
}
