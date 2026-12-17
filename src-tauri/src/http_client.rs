//! 出网 HTTP 客户端：连接级 SSRF 防护 + 逐跳安全重定向 + 出网代理。
//!
//! 移植自 `src/lib/ssrf.ts`（连接层防护）与 `src/lib/fetch-utils.ts`（安全重定向/超时/重试）。
//!
//! 核心机制：
//! - 直连时使用自定义 DNS resolver：解析后只要有任一私网/保留 IP 即中断连接，
//!   杜绝 DNS Rebinding 的 TOCTOU 绕过（对齐原项目 `safeLookup`/`ssrfConnect`）；
//! - 手动逐跳跟随 3xx，每跳重新执行应用层 SSRF 校验；
//! - 配了出网代理且目标未命中 NO_PROXY 时走代理（连接层校验由代理完成，应用层校验仍保留）。

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use reqwest::dns::{Name, Resolve};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, LOCATION};
use url::Url;

use crate::config::Config;
use crate::ssrf::{check_live_url_allowed, check_upstream_allowed, is_no_proxy_host, is_private_ip};

const REDIRECT_STATUSES: &[u16] = &[301, 302, 303, 307, 308];
const MAX_REDIRECT_HOPS: usize = 5;

#[derive(thiserror::Error, Debug)]
pub enum HttpError {
    #[error("请求超时")]
    Timeout,
    #[error("等待响应头超时")]
    HeaderTimeout,
    #[error("跳转目标被拒绝: {0}")]
    RedirectDenied(String),
    #[error("重定向次数过多")]
    TooManyRedirects,
    #[error("上游请求失败: {0}")]
    Upstream(String),
    #[error("{0}")]
    Reqwest(#[from] reqwest::Error),
}

impl HttpError {
    /// 原项目 `isSSRFRejection`：消息含「被拒绝」即视为 SSRF 拦截（映射 403）。
    pub fn is_ssrf_rejection(&self) -> bool {
        matches!(self, HttpError::RedirectDenied(_))
    }
    pub fn is_timeout(&self) -> bool {
        matches!(self, HttpError::Timeout | HttpError::HeaderTimeout)
    }
}

/// 连接级 SSRF 防护 resolver：替换 reqwest 默认解析，解析后拦截私网 IP。
#[derive(Clone)]
struct SafeResolver {
    allow_private: bool,
}

impl Resolve for SafeResolver {
    fn resolve(&self, name: Name) -> reqwest::dns::Resolving {
        let allow = self.allow_private;
        Box::pin(async move {
            let host = name.as_str();
            // 字面量 IP 直接判定（不发起 DNS）
            if let Ok(ip) = host.parse::<IpAddr>() {
                if !allow && is_private_ip(&ip.to_string()) {
                    return Err(box_err(format!("目标地址属于私有/保留网络 ({host})")));
                }
                return Ok(Box::new(std::iter::once(SocketAddr::new(ip, 0)))
                    as Box<dyn Iterator<Item = SocketAddr> + Send>);
            }
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, 0))
                .await
                .map_err(|e| box_err(e.to_string()))?
                .collect();
            if addrs.is_empty() {
                return Err(box_err(format!("未找到主机地址: {host}")));
            }
            if !allow {
                for sa in &addrs {
                    let ip = sa.ip();
                    if is_private_ip(&ip.to_string()) {
                        return Err(box_err(format!(
                            "目标地址解析到私有/保留网络 ({ip})"
                        )));
                    }
                }
            }
            Ok(Box::new(addrs.into_iter()) as Box<dyn Iterator<Item = SocketAddr> + Send>)
        })
    }
}

fn box_err(msg: String) -> Box<dyn std::error::Error + Send + Sync> {
    Box::new(std::io::Error::new(std::io::ErrorKind::Other, msg))
}

#[derive(Clone)]
pub struct FetchOptions {
    pub method: reqwest::Method,
    pub headers: HeaderMap,
    pub body: Option<Vec<u8>>,
    pub timeout_ms: Option<u64>,
    pub header_timeout_ms: Option<u64>,
    pub allow_private: bool,
}

impl Default for FetchOptions {
    fn default() -> Self {
        Self {
            method: reqwest::Method::GET,
            headers: HeaderMap::new(),
            body: None,
            timeout_ms: None,
            header_timeout_ms: None,
            allow_private: false,
        }
    }
}

pub struct FetchResult {
    pub response: reqwest::Response,
    /// 跟随重定向后的最终 URL（解析相对地址必须用它）。
    pub final_url: String,
}

#[derive(Clone)]
pub struct HttpClient {
    config: Arc<Config>,
    direct: reqwest::Client,
    direct_allow: reqwest::Client,
    proxy: Option<reqwest::Client>,
}

impl HttpClient {
    pub fn new(config: Arc<Config>) -> anyhow::Result<Self> {
        let direct = Self::build_client(false, None, &config.user_agent)?;
        let direct_allow = Self::build_client(true, None, &config.user_agent)?;
        let proxy = match config.upstream_proxy.as_deref() {
            Some(raw) => {
                let parsed = Url::parse(raw).ok();
                match parsed {
                    Some(u)
                        if u.scheme() == "http"
                            || u.scheme() == "https"
                            || u.scheme() == "socks5" =>
                    {
                        Some(Self::build_client(
                            false,
                            Some(u.as_str()),
                            &config.user_agent,
                        )?)
                    }
                    _ => None,
                }
            }
            None => None,
        };
        Ok(Self { config, direct, direct_allow, proxy })
    }

    fn build_client(
        allow_private: bool,
        proxy_url: Option<&str>,
        user_agent: &str,
    ) -> anyhow::Result<reqwest::Client> {
        let mut builder = reqwest::Client::builder()
            .user_agent(user_agent)
            .redirect(reqwest::redirect::Policy::none()) // 手动逐跳跟随
            .connect_timeout(Duration::from_secs(10))
            .tcp_nodelay(true);
        if let Some(p) = proxy_url {
            builder = builder.proxy(reqwest::Proxy::all(p)?);
        } else {
            builder = builder.dns_resolver(std::sync::Arc::new(SafeResolver { allow_private }));
        }
        Ok(builder.build()?)
    }

    /// 按目标地址与是否放行内网选择客户端（代理 > 直连）。
    fn client_for(&self, url: &str, connect_allow_private: bool) -> &reqwest::Client {
        if let Some(proxy_client) = &self.proxy {
            if let Ok(parsed) = Url::parse(url) {
                if let Some(host) = parsed.host_str() {
                    if !is_no_proxy_host(host, &self.config.no_proxy) {
                        return proxy_client;
                    }
                }
            }
        }
        if connect_allow_private {
            &self.direct_allow
        } else {
            &self.direct
        }
    }

    /// 手动逐跳跟随重定向，每一跳重新执行 SSRF 校验。
    pub async fn fetch_with_safe_redirects(
        &self,
        url: &str,
        opts: FetchOptions,
    ) -> Result<FetchResult, HttpError> {
        // 取交集：连接层是否放行内网 = 直播口径 && 部署开关（对齐原项目 #980）
        let connect_allow_private = opts.allow_private && self.config.live_allow_private;
        let mut current = url.to_string();
        for _hop in 0..=MAX_REDIRECT_HOPS {
            let verdict = if opts.allow_private {
                check_live_url_allowed(&current, &self.config).await
            } else {
                check_upstream_allowed(&current).await
            };
            if !verdict.is_ok() {
                return Err(HttpError::RedirectDenied(verdict.reason().to_string()));
            }
            let client = self.client_for(&current, connect_allow_private);
            let mut req = client
                .request(opts.method.clone(), &current)
                .headers(opts.headers.clone());
            if let Some(body) = &opts.body {
                req = req.body(body.clone());
            }
            let send_fut = req.send();
            let response = if let Some(ht) = opts.header_timeout_ms {
                match tokio::time::timeout(Duration::from_millis(ht), send_fut).await {
                    Ok(r) => r?,
                    Err(_) => return Err(HttpError::HeaderTimeout),
                }
            } else if let Some(t) = opts.timeout_ms {
                match tokio::time::timeout(Duration::from_millis(t), send_fut).await {
                    Ok(r) => r?,
                    Err(_) => return Err(HttpError::Timeout),
                }
            } else {
                send_fut.await?
            };

            let status = response.status().as_u16();
            if !REDIRECT_STATUSES.contains(&status) {
                return Ok(FetchResult { response, final_url: current });
            }
            let Some(loc) = response.headers().get(LOCATION) else {
                return Ok(FetchResult { response, final_url: current });
            };
            let loc_str = loc.to_str().unwrap_or("");
            current = Url::options()
                .base_url(Some(&Url::parse(&current).map_err(|e| HttpError::Upstream(e.to_string()))?))
                .parse(loc_str)
                .map_err(|e| HttpError::Upstream(e.to_string()))?
                .to_string();
        }
        Err(HttpError::TooManyRedirects)
    }

    /// 带超时 + 重试的上游请求（默认逐跳安全重定向）。
    pub async fn fetch_upstream(
        &self,
        url: &str,
        opts: FetchOptions,
    ) -> Result<FetchResult, HttpError> {
        let max_retries = self.config.max_retries;
        let mut last: Option<HttpError> = None;
        for attempt in 0..=max_retries {
            match self.fetch_with_safe_redirects(url, opts.clone()).await {
                Ok(r) => return Ok(r),
                Err(e) => {
                    // SSRF 拒绝不会因重试改变，直接返回
                    if e.is_ssrf_rejection() {
                        return Err(e);
                    }
                    last = Some(e);
                }
            }
            let _ = attempt;
        }
        Err(last.unwrap_or(HttpError::Upstream("未知错误".into())))
    }
}

/// 便捷构造带常见头的 HeaderMap。
pub fn header_map(pairs: &[(&str, &str)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (k, v) in pairs {
        if let (Ok(name), Ok(val)) = (
            k.parse::<HeaderName>(),
            HeaderValue::from_str(v),
        ) {
            map.insert(name, val);
        }
    }
    map
}
