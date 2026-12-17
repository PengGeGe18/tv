//! Apple CMS 资源站响应解析 + 搜索结果过滤。
//! 移植自 `src/lib/cms-parser.ts` 的搜索链路所需部分。

use regex::Regex;
use serde_json::Value;

use crate::types::{SearchResultItem, SourceConfig};

const UA_HEADERS: &[(&str, &str)] = &[
    ("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/122.0.0.0 Safari/537.36"),
    ("Accept", "application/json"),
];

pub fn cms_request_headers() -> Vec<(&'static str, &'static str)> {
    UA_HEADERS.to_vec()
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    match v.get(key) {
        Some(Value::String(s)) => Some(s.clone()),
        _ => None,
    }
}

/// 从 JSON 值取字符串：兼容字符串与数字（部分源站 vod_id 是数字而非字符串，
/// 原项目用 String(...) 隐式转换；Rust 的 as_str() 会返回 None 导致丢 id）。
fn value_to_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// 搜索响应 → 统一结果列表
pub fn parse_search_list(
    data: &Value,
    source: &SourceConfig,
) -> Result<Vec<SearchResultItem>, String> {
    let obj = data.as_object().ok_or("API返回的数据格式无效")?;
    let list = obj.get("list");
    // 部分源站无结果返回 list: null（而非 []），视为空结果
    match list {
        None | Some(Value::Null) => return Ok(vec![]),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let vod = item.as_object().ok_or("API返回的数据格式无效")?;
                out.push(SearchResultItem {
                    source_key: source.key.clone(),
                    source_name: source.name.clone(),
                    vod_id: vod
                        .get("vod_id")
                        .and_then(value_to_string)
                        .unwrap_or_default(),
                    name: vod
                        .get("vod_name")
                        .and_then(value_to_string)
                        .unwrap_or_default(),
                    pic: str_field(item, "vod_pic"),
                    type_name: str_field(item, "type_name"),
                    year: str_field(item, "vod_year"),
                    area: str_field(item, "vod_area"),
                    remarks: str_field(item, "vod_remarks"),
                    source_url: source.url.clone(),
                    is_adult: source.is_adult,
                });
            }
            Ok(out)
        }
        _ => Err("API返回的数据格式无效".into()),
    }
}

// —— 过滤逻辑 ——

const ADULT_KEYWORDS: &[&str] = &[
    "伦理片", "福利", "倫理片", "福利片", "日本伦理", "日本福利", "日本福利片", "日本伦理片",
    "擦边短剧", "擦边", "韩国伦理", "里番动漫", "门事件", "萝莉少女", "制服诱惑", "国产传媒",
    "cosplay", "黑丝诱惑", "无码", "日本无码", "有码", "日本有码", "SWAG", "网红主播",
    "色情片", "同性片", "福利视频", "无码高清", "有码高清", "91视频", "自拍偷拍", "mini传媒",
];

pub fn is_adult_content(type_name: Option<&str>) -> bool {
    match type_name {
        Some(t) => ADULT_KEYWORDS.iter().any(|k| t.contains(k)),
        None => false,
    }
}

pub fn filter_adult_results<T: Clone>(items: &[T], enabled: bool, type_name: impl Fn(&T) -> Option<String>) -> Vec<T> {
    if !enabled {
        return items.to_vec();
    }
    items
        .iter()
        .filter(|item| !is_adult_content(type_name(item).as_deref()))
        .cloned()
        .collect()
}

/// 归一化标题/关键词：去空白、标点与符号，转小写。
pub fn normalize_title(s: &str) -> String {
    let re = Regex::new(r"[\s\p{P}\p{S}]+").unwrap();
    re.replace_all(s, "").to_lowercase()
}

struct SeasonSuffix {
    base: String,
    season: u32,
    explicit: bool,
}

/// 仅将独立数字或明确的「第 N 季」后缀作为季数别名（移植 parseSeasonSuffix）。
fn parse_season_suffix(
    title: &str,
    allow_annotations: bool,
    bare_needs_space: bool,
) -> Option<SeasonSuffix> {
    let explicit_re = if allow_annotations {
        Regex::new(r"^(.*?)\s*第\s*([1-9]\d?|[一二两三四五六七八九十]{1,3})\s*季.*$").unwrap()
    } else {
        Regex::new(r"^(.*?)\s*第\s*([1-9]\d?|[一二两三四五六七八九十]{1,3})\s*季$").unwrap()
    };
    let bare_re = if bare_needs_space {
        Regex::new(r"^(.*?)\s+([1-9]\d?)$").unwrap()
    } else {
        Regex::new(r"^(.*?)\s*([1-9]\d?)$").unwrap()
    };

    let trimmed = title.trim();
    let explicit = explicit_re.captures(trimmed);
    let bare = bare_re.captures(trimmed);
    let caps = explicit.as_ref().or(bare.as_ref())?;
    let base = caps.get(1)?.as_str().to_string();
    if normalize_title(&base).is_empty() {
        return None;
    }
    let value = caps.get(2)?.as_str();
    let mut season: Option<u32> = value.parse().ok();
    if season.is_none() {
        let chinese = value.replace('两', "二");
        let digits = "零一二三四五六七八九";
        // 按字符位置取值：CJK 为多字节，str::find 返回的是字节下标（会是 3 倍），
        // 必须用 chars().position() 得到字符下标（对齐原项目 indexOf）。
        let digit_value = |s: &str| -> Option<u32> {
            s.chars()
                .next()
                .and_then(|ch| digits.chars().position(|c| c == ch))
                .map(|i| i as u32)
        };
        let single = Regex::new(r"^[一二三四五六七八九]$").unwrap();
        let compound = Regex::new(r"^[一二三四五六七八九]?十[一二三四五六七八九]?$").unwrap();
        if single.is_match(&chinese) {
            season = digit_value(&chinese);
        } else if compound.is_match(&chinese) {
            let parts: Vec<&str> = chinese.split('十').collect();
            let tens = if parts[0].is_empty() {
                1
            } else {
                digit_value(parts[0]).unwrap_or(0)
            };
            let units = if parts.len() > 1 && !parts[1].is_empty() {
                digit_value(parts[1]).unwrap_or(0)
            } else {
                0
            };
            season = Some(tens * 10 + units);
        }
    }
    let season = season?;
    Some(SeasonSuffix {
        base,
        season,
        explicit: explicit.is_some(),
    })
}

fn includes_keyword(title: &str, keyword: &str) -> bool {
    if title.is_empty() || keyword.is_empty() {
        return false;
    }
    let mut index = title.find(keyword);
    let is_digit = |c: char| c.is_ascii_digit();
    while let Some(i) = index {
        let before = title[..i].chars().last().unwrap_or('\0');
        let after = title[i + keyword.len()..].chars().next().unwrap_or('\0');
        let kw_start_digit = keyword.chars().next().map(is_digit).unwrap_or(false);
        let kw_end_digit = keyword.chars().last().map(is_digit).unwrap_or(false);
        if (!kw_start_digit || !is_digit(before)) && (!kw_end_digit || !is_digit(after)) {
            return true;
        }
        index = title[i + 1..].find(keyword).map(|j| i + 1 + j);
    }
    false
}

struct PreparedQuery {
    normalized: String,
    season: Option<SeasonSuffix>,
    tokens: Vec<String>,
}

fn prepare_query(wd: &str) -> Option<PreparedQuery> {
    let normalized = normalize_title(wd);
    if normalized.is_empty() {
        return None;
    }
    Some(PreparedQuery {
        normalized: normalized.clone(),
        season: parse_season_suffix(wd, false, false),
        tokens: wd
            .trim()
            .split_whitespace()
            .map(normalize_title)
            .filter(|s| !s.is_empty())
            .collect(),
    })
}

fn matches_prepared(n_name: &str, query: &PreparedQuery) -> bool {
    if includes_keyword(n_name, &query.normalized) {
        return true;
    }
    query.tokens.len() > 1 && query.tokens.iter().all(|t| includes_keyword(n_name, t))
}

fn is_relevant_prepared(name: &str, query: &PreparedQuery) -> bool {
    let n_name = normalize_title(name);
    if n_name.is_empty() {
        return false;
    }
    let title_season = parse_season_suffix(name, true, true);
    if let (Some(qs), Some(ts)) = (&query.season, &title_season) {
        if qs.season != ts.season {
            return false;
        }
        if qs.explicit || ts.explicit {
            if let Some(base_query) = prepare_query(&qs.base) {
                return matches_prepared(&normalize_title(&ts.base), &base_query);
            }
        }
    }
    matches_prepared(&n_name, query)
}

#[allow(dead_code)]
pub fn is_relevant(name: &str, wd: &str) -> bool {
    match prepare_query(wd) {
        Some(q) => is_relevant_prepared(name, &q),
        None => true,
    }
}

pub fn filter_relevant_results<T: Clone>(items: &[T], wd: &str, name: impl Fn(&T) -> String) -> Vec<T> {
    match prepare_query(wd) {
        Some(query) => items
            .iter()
            .filter(|item| is_relevant_prepared(&name(item), &query))
            .cloned()
            .collect(),
        None => items.to_vec(),
    }
}

// —— 详情解析 ——

/// 从 vod_play_url 提取分集地址：源1$$$源2，集1$URL1#集2$URL2。
/// 优先取包含 m3u8 直链的线路（部分源首条是网页中转页不可播），否则取第一条。
pub fn extract_episodes_from_play_url(play_url: &str) -> Vec<String> {
    if play_url.is_empty() {
        return Vec::new();
    }
    let groups: Vec<Vec<String>> = play_url
        .split("$$$")
        .map(|group| {
            group
                .split('#')
                .filter_map(|ep| {
                    let parts: Vec<&str> = ep.splitn(2, '$').collect();
                    if parts.len() > 1 {
                        let url = parts[1].trim();
                        if url.starts_with("http://") || url.starts_with("https://") {
                            Some(url.to_string())
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                })
                .collect()
        })
        .filter(|eps: &Vec<String>| !eps.is_empty())
        .collect();
    if groups.is_empty() {
        return Vec::new();
    }
    groups
        .iter()
        .find(|eps| eps.iter().any(|u| u.contains(".m3u8")))
        .cloned()
        .unwrap_or_else(|| groups[0].clone())
}

fn vod_str(v: &serde_json::Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 详情 JSON → VideoDetail（仅支持标准列表接口 ?ac=videolist&ids= 路径）
pub fn parse_detail(data: &Value, source: &SourceConfig) -> Result<crate::types::VideoDetail, String> {
    let list = data
        .get("list")
        .and_then(|v| v.as_array())
        .ok_or("获取到的详情内容无效")?;
    if list.is_empty() {
        return Err("获取到的详情内容无效".into());
    }
    let vod = &list[0];
    let mut episodes = extract_episodes_from_play_url(vod.get("vod_play_url").and_then(|v| v.as_str()).unwrap_or(""));
    if episodes.is_empty() {
        episodes = extract_m3u8_from_text(vod.get("vod_content").and_then(|v| v.as_str()).unwrap_or(""));
    }
    Ok(crate::types::VideoDetail {
        episodes,
        video_info: crate::types::VideoInfo {
            title: vod_str(vod, "vod_name"),
            cover: vod_str(vod, "vod_pic"),
            desc: vod_str(vod, "vod_content"),
            type_name: vod_str(vod, "type_name"),
            year: vod_str(vod, "vod_year"),
            area: vod_str(vod, "vod_area"),
            director: vod_str(vod, "vod_director"),
            actor: vod_str(vod, "vod_actor"),
            remarks: vod_str(vod, "vod_remarks"),
            source_key: source.key.clone(),
            source_name: source.name.clone(),
            source_url: Some(source.url.clone()),
        },
    })
}

/// 从简介文本兜底提取 m3u8 链接（简化版：Rust regex 不支持负向先行，遇到 $ 截断）。
pub fn extract_m3u8_from_text(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let re = Regex::new(r#"https?://[^"'\s<>,。]+?\.m3u8(?:[?#][^"'\s<>,。$]+)?"#).unwrap();
    re.find_iter(text)
        .map(|m| m.as_str().trim_end_matches(|c| c == '?' || c == '#').to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_strips_punctuation_and_case() {
        assert_eq!(normalize_title("摔跤吧！爸爸"), "摔跤吧爸爸");
        assert_eq!(normalize_title("Hello, World!"), "helloworld");
        assert_eq!(normalize_title("  庆余年 2  "), "庆余年2");
    }

    #[test]
    fn adult_filter() {
        assert!(is_adult_content(Some("伦理片")));
        assert!(is_adult_content(Some("韩国伦理")));
        assert!(!is_adult_content(Some("动作片")));
        assert!(!is_adult_content(None));
    }

    #[test]
    fn relevance_basic() {
        assert!(is_relevant("摔跤吧爸爸", "摔跤吧！爸爸"));
        assert!(is_relevant("庆余年 第二季", "庆余年2"));
        assert!(!is_relevant("爸爸去哪儿", "摔跤吧爸爸"));
    }

    #[test]
    fn parse_search_list_basic() {
        let source = SourceConfig { key: "k".into(), name: "源".into(), url: "https://x/api".into(), detail: None, is_adult: None };
        let data: Value = serde_json::json!({
            "list": [
                {"vod_id":"1","vod_name":"电影A","vod_pic":"https://x/a.jpg","type_name":"动作"},
                {"vod_id":"2","vod_name":"电影B"}
            ]
        });
        let list = parse_search_list(&data, &source).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].vod_id, "1");
        assert_eq!(list[0].name, "电影A");
        assert_eq!(list[0].pic.as_deref(), Some("https://x/a.jpg"));
    }

    #[test]
    fn parse_search_list_numeric_vod_id() {
        // 部分源站（如 360zyzz）返回的 vod_id 是数字而非字符串，必须正确转成字符串，
        // 否则详情页拿不到 id，播放链路断裂。
        let source = SourceConfig { key: "k".into(), name: "源".into(), url: "https://x/api".into(), detail: None, is_adult: None };
        let data: Value = serde_json::json!({
            "list": [
                {"vod_id":57767,"vod_name":"庆余年第二季"}
            ]
        });
        let list = parse_search_list(&data, &source).unwrap();
        assert_eq!(list[0].vod_id, "57767");
        assert_eq!(list[0].name, "庆余年第二季");
    }

    #[test]
    fn parse_search_list_null_is_empty() {
        let source = SourceConfig { key: "k".into(), name: "源".into(), url: "https://x".into(), detail: None, is_adult: None };
        let data: Value = serde_json::json!({"list": null});
        assert_eq!(parse_search_list(&data, &source).unwrap().len(), 0);
    }

    #[test]
    fn parse_search_list_rejects_invalid() {
        let source = SourceConfig { key: "k".into(), name: "源".into(), url: "https://x".into(), detail: None, is_adult: None };
        let data: Value = serde_json::json!({"list": "notarray"});
        assert!(parse_search_list(&data, &source).is_err());
    }
}
