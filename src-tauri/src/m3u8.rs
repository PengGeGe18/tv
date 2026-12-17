//! m3u8 处理：代理路径重写。移植自 `src/lib/m3u8.ts` 的 `rewriteM3u8` 相关部分。
//!
//! 广告分片过滤（stripAdGroups 等）由前端播放侧（hls-loader）处理，后端只负责
//! 把清单里的分片/key/map/变体地址改写到本站代理，保证同源同鉴权。

use regex::Regex;
use url::Url;

/// 点播代理地址（查询串形式）
pub const PROXY_BASE: &str = "/api/proxy?url=";
/// 直播流代理地址（查询串形式）
pub const LIVE_STREAM_BASE: &str = "/api/live/stream?url=";

/// URI 已是本站代理地址时不再二次改写。
pub fn is_proxied_uri(uri: &str) -> bool {
    uri.starts_with("/api/proxy") || uri.starts_with("/api/live/stream")
}

/// 把相对地址锚成绝对地址；失败时原样返回（对齐原项目 makeAbsolute）。
pub fn make_absolute(url: &str, base: &str) -> String {
    match Url::options().base_url(Some(&Url::parse(base).unwrap_or_else(|_| Url::parse("http://x").unwrap()))).parse(url) {
        Ok(u) => u.to_string(),
        Err(_) => url.to_string(),
    }
}

const URI_ATTR_TAGS: &[&str] = &[
    "#EXT-X-KEY",
    "#EXT-X-MAP",
    "#EXT-X-MEDIA:",
    "#EXT-X-I-FRAME-STREAM-INF",
    "#EXT-X-SESSION-KEY",
];

/// 将 m3u8 中的地址改写为经过本站代理的地址（分片/key/map 同样改写）。
/// `prefix` 指定代理基座（直播流走 LIVE_STREAM_BASE，点播默认 PROXY_BASE）。
pub fn rewrite_m3u8(content: &str, base_url: &str, depth: usize, prefix: &str) -> String {
    if depth > 5 {
        return content.to_string();
    }
    let uri_re = Regex::new(r#"(URI=")([^"]+)(")"#).unwrap();
    let lines = content.split('\n');
    let out: Vec<String> = lines
        .map(|line| {
            if URI_ATTR_TAGS.iter().any(|tag| line.starts_with(tag)) {
                return uri_re
                    .replace_all(line, |caps: &regex::Captures| {
                        let uri = &caps[2];
                        if is_proxied_uri(uri) {
                            caps[0].to_string()
                        } else {
                            format!(
                                "{}{}{}{}",
                                &caps[1],
                                prefix,
                                urlencoding::encode(&make_absolute(uri, base_url)),
                                &caps[3]
                            )
                        }
                    })
                    .to_string();
            }
            if line.starts_with('#') || line.trim().is_empty() {
                return line.to_string();
            }
            if is_proxied_uri(line) {
                return line.to_string();
            }
            format!("{}{}", prefix, urlencoding::encode(&make_absolute(line, base_url)))
        })
        .collect();
    out.join("\n")
}

/// 判定目标 URL 是否为 m3u8（先剥 query/hash，对齐原项目 isM3u8TargetUrl）。
pub fn is_m3u8_target_url(url: &str) -> bool {
    url.to_lowercase()
        .split(|c| c == '?' || c == '#')
        .next()
        .map(|s| s.ends_with(".m3u8"))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_relative_segments() {
        let m3u8 = "#EXTM3U\n#EXTINF:10.0,\nfrag1.ts\n#EXTINF:10.0,\nfrag2.ts\n";
        let out = rewrite_m3u8(m3u8, "https://cdn.example.com/path/index.m3u8", 0, PROXY_BASE);
        assert!(out.contains(&format!("{}https%3A%2F%2Fcdn.example.com%2Fpath%2Ffrag1.ts", PROXY_BASE)));
        assert!(out.contains(&format!("{}https%3A%2F%2Fcdn.example.com%2Fpath%2Ffrag2.ts", PROXY_BASE)));
        // 头部标签保持不变
        assert!(out.contains("#EXTM3U"));
        assert!(out.contains("#EXTINF:10.0,"));
    }

    #[test]
    fn rewrites_absolute_segments() {
        let m3u8 = "#EXTINF:5.0,\nhttps://other.example.com/a.ts\n";
        let out = rewrite_m3u8(m3u8, "https://cdn.example.com/index.m3u8", 0, PROXY_BASE);
        assert!(out.contains(&format!("{}https%3A%2F%2Fother.example.com%2Fa.ts", PROXY_BASE)));
    }

    #[test]
    fn rewrites_key_uri_attribute() {
        let m3u8 = "#EXT-X-KEY:METHOD=AES-128,URI=\"key.php\"\n#EXTINF:1.0,\na.ts\n";
        let out = rewrite_m3u8(m3u8, "https://cdn.example.com/path/index.m3u8", 0, PROXY_BASE);
        assert!(out.contains("URI=\"/api/proxy?url=https%3A%2F%2Fcdn.example.com%2Fpath%2Fkey.php\""));
    }

    #[test]
    fn does_not_double_rewrite_proxied_uris() {
        let already = format!("{}https%3A%2F%2Fx.com%2Fa.ts", PROXY_BASE);
        let m3u8 = format!("#EXTINF:1.0,\n{}\n", already);
        let out = rewrite_m3u8(&m3u8, "https://cdn.example.com/index.m3u8", 0, PROXY_BASE);
        // 不应被再次 encode
        assert!(!out.contains("https%253A"));
        assert!(out.contains(&already));
    }

    #[test]
    fn respects_custom_prefix_for_live() {
        let m3u8 = "#EXTINF:5.0,\nhttps://live.example.com/seg.ts\n";
        let out = rewrite_m3u8(m3u8, "https://live.example.com/index.m3u8", 0, LIVE_STREAM_BASE);
        assert!(out.contains("/api/live/stream?url="));
        assert!(!out.contains("/api/proxy?url="));
    }

    #[test]
    fn detects_m3u8_target_with_query() {
        assert!(is_m3u8_target_url("https://x.com/a.m3u8?token=1"));
        assert!(is_m3u8_target_url("https://x.com/a.m3u8"));
        assert!(!is_m3u8_target_url("https://x.com/a.ts"));
    }

    #[test]
    fn make_absolute_relative() {
        assert_eq!(
            make_absolute("sub/frag.ts", "https://x.com/path/index.m3u8"),
            "https://x.com/path/sub/frag.ts"
        );
        assert_eq!(
            make_absolute("https://y.com/a.ts", "https://x.com/index.m3u8"),
            "https://y.com/a.ts"
        );
    }
}
