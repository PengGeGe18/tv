//! 服务端聚合搜索：多源并行、源级死线、NDJSON 流式推送、结果聚合。
//! 移植自 `src/app/api/search/route.ts`。

use std::time::Instant;

use futures::Stream;
use serde_json::Value;

use crate::cache;
use crate::cms::{cms_request_headers, filter_adult_results, filter_relevant_results, normalize_title, parse_search_list};
use crate::http_client::{FetchOptions, HttpError};
use crate::ssrf::check_upstream_allowed;
use crate::state::AppState;
use crate::types::{
    SearchFailure, SearchResponse, SearchResultItem, SearchStreamEvent, SourceConfig,
    SourceSearchOutcome,
};

const SEARCH_CACHE_TTL: u64 = 60 * 1000;

fn search_cache_key(wd: &str, sources: &[SourceConfig], filter_adult: bool) -> String {
    let mut urls: Vec<String> = sources
        .iter()
        .map(|s| s.url.trim_end_matches('/').to_string())
        .collect();
    urls.sort();
    format!("search:{}\n{}\n{}", wd, if filter_adult { 1 } else { 0 }, urls.join("|"))
}

fn finish(outcome: &mut SourceSearchOutcome, start: Instant) {
    outcome.ms = start.elapsed().as_millis() as u64;
}

/// 单源搜索：取第一页读 pagecount，再并行抓取后续页；整源受源级死线约束。
pub async fn search_source(state: &AppState, source: &SourceConfig, wd: &str) -> SourceSearchOutcome {
    let start = Instant::now();
    let mut outcome = SourceSearchOutcome {
        source_key: source.key.clone(),
        ok: false,
        list: vec![],
        error: None,
        timed_out: None,
        ms: 0,
    };

    let url = source.url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        outcome.error = Some("无效的源地址".into());
        finish(&mut outcome, start);
        return outcome;
    }
    let verdict = check_upstream_allowed(url).await;
    if !verdict.is_ok() {
        outcome.error = Some(verdict.reason().to_string());
        finish(&mut outcome, start);
        return outcome;
    }

    let base = url.trim_end_matches('/').to_string();
    let source_timeout = state.config.search_source_timeout_ms;
    let max_pages = state.config.search_max_pages as usize;

    let run = async {
        let fetch_page = |page: usize| {
            let base = base.clone();
            let wd = wd.to_string();
            let state = state.clone();
            async move {
                let api = format!(
                    "{}?ac=videolist&wd={}&pg={}",
                    base,
                    urlencoding::encode(&wd),
                    page
                );
                let mut opts = FetchOptions::default();
                opts.method = reqwest::Method::GET;
                opts.timeout_ms = Some(8000);
                opts.headers = crate::http_client::header_map(&cms_request_headers());
                let result = state.http.fetch_upstream(&api, opts).await?;
                let value: Value = result.response.json().await.map_err(|e| HttpError::Upstream(e.to_string()))?;
                Ok::<Value, HttpError>(value)
            }
        };

        let first = fetch_page(1).await?;
        let mut list = parse_search_list(&first, source).map_err(|e| HttpError::Upstream(e))?;
        let raw_pagecount = first
            .get("pagecount")
            .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok())))
            .unwrap_or(1);
        let page_count = std::cmp::min(std::cmp::max(raw_pagecount, 1) as usize, max_pages);
        if page_count > 1 {
            let extra: Vec<Result<Vec<SearchResultItem>, HttpError>> =
                futures::future::join_all((2..=page_count).map(|page| async move {
                    let data = fetch_page(page).await?;
                    parse_search_list(&data, source).map_err(|e| HttpError::Upstream(e))
                }))
                .await;
            for page_result in extra {
                if let Ok(items) = page_result {
                    list.extend(items);
                }
            }
        }
        Ok::<Vec<SearchResultItem>, HttpError>(list)
    };

    match tokio::time::timeout(std::time::Duration::from_millis(source_timeout), run).await {
        Ok(Ok(list)) => {
            outcome.ok = true;
            outcome.list = list;
        }
        Ok(Err(e)) => {
            outcome.error = Some(e.to_string());
            outcome.timed_out = Some(e.is_timeout());
        }
        Err(_) => {
            outcome.error = Some(format!("请求超时（>{}s）", source_timeout / 1000));
            outcome.timed_out = Some(true);
        }
    }
    finish(&mut outcome, start);
    outcome
}

/// 合并 + 去重 + 过滤 + 排序（stream 与非 stream 共用）。
pub fn aggregate_outcomes(
    outcomes: &[SourceSearchOutcome],
    wd: &str,
    filter_adult: bool,
) -> SearchResponse {
    use std::collections::HashSet;
    let mut seen: HashSet<String> = HashSet::new();
    let mut list: Vec<SearchResultItem> = outcomes
        .iter()
        .flat_map(|o| o.list.iter().cloned())
        .filter(|item| {
            let key = format!("{}_{}", item.source_key, item.vod_id);
            seen.insert(key)
        })
        .collect();

    list = filter_adult_results(&list, filter_adult, |i| i.type_name.clone());
    list = filter_relevant_results(&list, wd, |i| i.name.clone());

    let exact = normalize_title(wd);
    list.sort_by(|a, b| {
        let a_exact = if normalize_title(&a.name) == exact { 0 } else { 1 };
        let b_exact = if normalize_title(&b.name) == exact { 0 } else { 1 };
        if a_exact != b_exact {
            return a_exact.cmp(&b_exact);
        }
        let name_cmp = a.name.cmp(&b.name);
        if name_cmp != std::cmp::Ordering::Equal {
            return name_cmp;
        }
        a.source_name.cmp(&b.source_name)
    });

    let failures = outcomes
        .iter()
        .filter(|o| !o.ok)
        .map(|o| SearchFailure {
            source_key: o.source_key.clone(),
            error: o.error.clone().unwrap_or_else(|| "请求失败".into()),
            timed_out: o.timed_out,
        })
        .collect();

    SearchResponse { list, failures }
}

/// 非流式：并行请求所有源后聚合。
pub async fn run_search(
    state: &AppState,
    wd: &str,
    sources: &[SourceConfig],
    filter_adult: bool,
) -> SearchResponse {
    let outcomes: Vec<SourceSearchOutcome> =
        futures::future::join_all(sources.iter().map(|s| search_source(state, s, wd))).await;
    aggregate_outcomes(&outcomes, wd, filter_adult)
}

/// 命中缓存时直接返回（路由层调用）。
pub fn cached(key: &str) -> Option<SearchResponse> {
    cache::get::<SearchResponse>(key)
}
pub fn store_cache(key: &str, value: &SearchResponse) {
    cache::set(key, value, SEARCH_CACHE_TTL);
}

/// 流式：逐源结算即推送 NDJSON 事件，最后推送聚合 done。
pub fn search_events(
    state: AppState,
    wd: String,
    sources: Vec<SourceConfig>,
    filter_adult: bool,
) -> impl Stream<Item = SearchStreamEvent> {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<SearchStreamEvent>(64);
    tokio::spawn(async move {
        let n = sources.len();
        let mut collected: Vec<Option<SourceSearchOutcome>> = vec![None; n];
        let mut handles = Vec::with_capacity(n);
        for (i, source) in sources.into_iter().enumerate() {
            let state = state.clone();
            let wd = wd.clone();
            let tx = tx.clone();
            handles.push(tokio::spawn(async move {
                let outcome = search_source(&state, &source, &wd).await;
                let _ = tx.send(SearchStreamEvent::Source(outcome.clone())).await;
                (i, outcome)
            }));
        }
        for h in handles {
            if let Ok((i, o)) = h.await {
                collected[i] = Some(o);
            }
        }
        let outcomes: Vec<SourceSearchOutcome> = collected.into_iter().flatten().collect();
        let payload = aggregate_outcomes(&outcomes, &wd, filter_adult);
        let _ = tx
            .send(SearchStreamEvent::Done {
                list: payload.list,
                failures: payload.failures,
            })
            .await;
    });
    futures::stream::poll_fn(move |cx| rx.poll_recv(cx))
}

pub fn make_cache_key(wd: &str, sources: &[SourceConfig], filter_adult: bool) -> String {
    search_cache_key(wd, sources, filter_adult)
}
