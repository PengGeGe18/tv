//! SSRF / DNS Rebinding 防护。
//!
//! 移植自 `src/lib/ssrf.ts`：
//! - 私有/保留/CGNAT/链路本地 CIDR 黑名单（应用层 + 连接层）；
//! - URL 字面量校验：协议白名单 + 主机名/字面量 IP 黑名单；
//! - DNS 解析后校验，防止域名解析到内网；
//! - 出网代理（HTTPS_PROXY / NO_PROXY）配置读取。
//!
//! 连接层防护（每次连接前复查 DNS）由 `http_client` 的自定义 resolver 实现，
//! 复用本模块的 `is_private_ip` 判断。

use ipnet::IpNet;
use std::net::IpAddr;
use std::sync::OnceLock;

use crate::config::Config;

/// 去掉 URL.hostname 对 IPv6 附加的方括号（"[::1]" → "::1"）
fn strip_brackets(host: &str) -> &str {
    host.trim().trim_start_matches('[').trim_end_matches(']')
}

fn blocked_networks() -> &'static [IpNet] {
    static NETS: OnceLock<Vec<IpNet>> = OnceLock::new();
    NETS.get_or_init(|| {
        [
            "0.0.0.0/8",       // 当前网络
            "10.0.0.0/8",      // 私有
            "100.64.0.0/10",   // CGNAT
            "127.0.0.0/8",     // 回环
            "169.254.0.0/16",  // 链路本地 / 云元数据
            "172.16.0.0/12",   // 私有
            "192.0.0.0/24",    // IETF 协议分配
            "192.168.0.0/16",  // 私有
            "198.18.0.0/15",   // 基准测试
            "224.0.0.0/4",     // 组播
            "240.0.0.0/4",     // 保留
            "::/128",          // 未指定
            "::1/128",         // 回环
            "fc00::/7",        // 唯一本地地址
            "fe80::/10",       // 链路本地
            "ff00::/8",        // 组播
        ]
        .iter()
        .map(|s| s.parse().expect("valid CIDR"))
        .collect()
    })
}

/// 判断 IP（字符串）是否为私有/回环/链路本地/保留地址。
pub fn is_private_ip(ip_str: &str) -> bool {
    let clean = strip_brackets(ip_str.trim());
    let ip: IpAddr = match clean.parse() {
        Ok(ip) => ip,
        Err(_) => return false,
    };
    // IPv4-mapped IPv6（::ffff:192.168.1.1 / ::ffff:c0a8:164）还原为 IPv4 再判定，
    // 否则会被当成公网 IPv6 放行。
    let check = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        other => other,
    };
    blocked_networks().iter().any(|net| net.contains(&check))
}

const BLOCKED_HOSTNAMES: &[&str] = &["localhost", "127.0.0.1", "0.0.0.0", "::1"];

fn is_literal_ip(host: &str) -> bool {
    host.parse::<IpAddr>().is_ok() || host.contains(':')
}

/// URL 字面量校验：协议白名单 + 主机名/字面量 IP 黑名单。
pub fn is_valid_proxy_url(url_string: &str) -> bool {
    let parsed = match url::Url::parse(url_string) {
        Ok(u) => u,
        Err(_) => return false,
    };
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return false;
    }
    let host = strip_brackets(parsed.host_str().unwrap_or(""));
    if host.is_empty() {
        return false;
    }
    if BLOCKED_HOSTNAMES.contains(&host.to_lowercase().as_str()) {
        return false;
    }
    if is_literal_ip(host) && is_private_ip(host) {
        return false;
    }
    true
}

fn hostname_of(url_string: &str) -> Option<String> {
    let parsed = url::Url::parse(url_string).ok()?;
    Some(strip_brackets(parsed.host_str()?).to_string())
}

/// DNS 解析后校验目标主机名是否解析到内网/保留地址。
/// 字面量 IP 直接判定；解析失败不阻断（交给后续请求处理）。
pub async fn is_blocked_by_dns(url_string: &str) -> bool {
    let Some(host) = hostname_of(url_string) else {
        return false;
    };
    if is_literal_ip(&host) {
        return is_private_ip(&host);
    }
    let looked = tokio::net::lookup_host((host.as_str(), 0)).await;
    match looked {
        Ok(addrs) => addrs.map(|sa| sa.ip()).any(|ip| is_private_ip(&ip.to_string())),
        Err(_) => false,
    }
}

#[derive(Debug, Clone)]
pub enum UpstreamVerdict {
    Ok,
    Denied { reason: String },
}

impl UpstreamVerdict {
    pub fn is_ok(&self) -> bool {
        matches!(self, UpstreamVerdict::Ok)
    }
    pub fn reason(&self) -> &str {
        match self {
            UpstreamVerdict::Denied { reason } => reason,
            _ => "",
        }
    }
}

/// 出网请求统一校验入口：字面量校验 + DNS 解析校验。
pub async fn check_upstream_allowed(url_string: &str) -> UpstreamVerdict {
    if !is_valid_proxy_url(url_string) {
        return UpstreamVerdict::Denied {
            reason: "目标地址不在允许范围内（仅支持公网 http/https）".into(),
        };
    }
    if is_blocked_by_dns(url_string).await {
        return UpstreamVerdict::Denied {
            reason: "目标地址解析到私有/保留网络".into(),
        };
    }
    UpstreamVerdict::Ok
}

/// 直播场景是否放行内网地址（自建 IPTV）；由部署者显式开启。
pub fn allow_live_private(config: &Config) -> bool {
    config.live_allow_private
}

/// 直播地址专用校验：协议必须 http(s)，默认拒绝内网，
/// 部署者可用 LIVE_ALLOW_PRIVATE=1 放行。
pub async fn check_live_url_allowed(url_string: &str, config: &Config) -> UpstreamVerdict {
    match url::Url::parse(url_string) {
        Ok(parsed) if parsed.scheme() == "http" || parsed.scheme() == "https" => {}
        _ => {
            return UpstreamVerdict::Denied {
                reason: "直播地址仅支持 http/https 协议".into(),
            }
        }
    }
    if allow_live_private(config) {
        return UpstreamVerdict::Ok;
    }
    check_upstream_allowed(url_string).await
}

/// 目标主机是否命中 NO_PROXY（命中则直连，不走代理）。
pub fn is_no_proxy_host(hostname: &str, no_proxy: &[String]) -> bool {
    let host = strip_brackets(hostname).to_lowercase();
    for entry in no_proxy {
        let item = entry.trim().to_lowercase();
        if item.is_empty() {
            continue;
        }
        if item == "*" {
            return true;
        }
        let bare = item.strip_prefix('.').unwrap_or(&item);
        if host == bare || host.ends_with(&format!(".{}", bare)) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_private_ipv4() {
        assert!(is_private_ip("127.0.0.1"));
        assert!(is_private_ip("10.0.0.5"));
        assert!(is_private_ip("192.168.1.1"));
        assert!(is_private_ip("172.16.0.1"));
        assert!(is_private_ip("169.254.1.1"));
        assert!(is_private_ip("100.64.0.1"));
        assert!(is_private_ip("0.0.0.0"));
    }

    #[test]
    fn allows_public_ipv4() {
        assert!(!is_private_ip("8.8.8.8"));
        assert!(!is_private_ip("1.1.1.1"));
        assert!(!is_private_ip("203.0.113.5"));
    }

    #[test]
    fn blocks_ipv6_private_and_mapped() {
        assert!(is_private_ip("::1"));
        assert!(is_private_ip("fe80::1"));
        assert!(is_private_ip("fc00::1"));
        // IPv4-mapped IPv6 必须命中 IPv4 私网规则
        assert!(is_private_ip("::ffff:192.168.1.1"));
        assert!(is_private_ip("::ffff:127.0.0.1"));
        assert!(!is_private_ip("::ffff:8.8.8.8"));
        assert!(!is_private_ip("2606:4700:4700::1111"));
    }

    #[test]
    fn url_validation_protocol_and_host() {
        assert!(is_valid_proxy_url("https://example.com/path"));
        assert!(is_valid_proxy_url("http://example.com:8080/x"));
        assert!(!is_valid_proxy_url("ftp://example.com"));
        assert!(!is_valid_proxy_url("file:///etc/passwd"));
        assert!(!is_valid_proxy_url("not a url"));
        assert!(!is_valid_proxy_url("http://localhost/x"));
        assert!(!is_valid_proxy_url("http://127.0.0.1/x"));
        assert!(!is_valid_proxy_url("http://[::1]/x"));
        assert!(!is_valid_proxy_url("http://192.168.0.1/x"));
    }

    #[test]
    fn literal_ip_dns_check_short_circuits() {
        // 字面量私网 IP 不发起 DNS 即被拦截
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            assert!(is_blocked_by_dns("http://127.0.0.1/x").await);
            assert!(is_blocked_by_dns("http://[::1]/x").await);
            assert!(!is_blocked_by_dns("http://8.8.8.8/x").await);
        });
    }

    #[test]
    fn no_proxy_matching() {
        let list = vec![
            "127.0.0.1".into(),
            "localhost".into(),
            ".cdn.example.com".into(),
            "example.org".into(),
        ];
        assert!(is_no_proxy_host("127.0.0.1", &list));
        assert!(is_no_proxy_host("localhost", &list));
        assert!(is_no_proxy_host("cdn.example.com", &list));
        assert!(is_no_proxy_host("a.b.cdn.example.com", &list));
        assert!(is_no_proxy_host("example.org", &list));
        assert!(!is_no_proxy_host("notexample.org", &list));
        assert!(!is_no_proxy_host("evil.com", &list));
    }

    #[test]
    fn no_proxy_wildcard() {
        assert!(is_no_proxy_host("anything.com", &["*".into()]));
    }
}
