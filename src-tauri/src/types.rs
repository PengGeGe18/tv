//! 与前端 `src/lib/types.ts` 对齐的共享数据结构（camelCase 序列化）。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceConfig {
    pub key: String,
    pub name: String,
    pub url: String,
    /// 可选：详情页根地址（部分源需要爬详情页提取 m3u8）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default)]
    pub is_adult: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SearchResultItem {
    pub source_key: String,
    pub source_name: String,
    pub vod_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub type_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remarks: Option<String>,
    pub source_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_adult: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceSearchOutcome {
    pub source_key: String,
    pub ok: bool,
    pub list: Vec<SearchResultItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timed_out: Option<bool>,
    pub ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchFailure {
    pub source_key: String,
    pub error: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timed_out: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SearchResponse {
    pub list: Vec<SearchResultItem>,
    pub failures: Vec<SearchFailure>,
}

/// /api/search?stream=1 的 NDJSON 行协议
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum SearchStreamEvent {
    #[serde(rename = "source")]
    Source(SourceSearchOutcome),
    Done {
        list: Vec<SearchResultItem>,
        failures: Vec<SearchFailure>,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthStatusResponse {
    pub version: String,
    pub default_sources: Vec<serde_json::Value>,
    pub default_live_sources: Vec<serde_json::Value>,
    pub default_subscriptions: Vec<serde_json::Value>,
    pub default_recommend_source: Option<String>,
    pub default_image_mode: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchBody {
    pub wd: String,
    pub sources: Vec<SourceConfig>,
    #[serde(default)]
    pub filter_adult: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct VideoInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub type_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub director: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remarks: Option<String>,
    pub source_key: String,
    pub source_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoDetail {
    pub episodes: Vec<String>,
    pub video_info: VideoInfo,
}

// —— 直播 / IPTV ——

/// 单个直播频道（由 M3U 解析得到）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveChannel {
    pub id: String,
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tvg_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LivePlaylistResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub channels: Vec<LiveChannel>,
    pub groups: Vec<String>,
}

/// 单条节目单条目（XMLTV programme），start/stop 为 epoch ms
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpgProgram {
    pub channel_id: String,
    pub start: i64,
    pub stop: i64,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desc: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveEpgResponse {
    pub channel_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<EpgProgram>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<EpgProgram>,
    pub programs: Vec<EpgProgram>,
}

/// 单条测活结果（JSON 与 NDJSON 流共用）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveProbeResult {
    pub url: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timed_out: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kbps: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LiveProbeBody {
    #[serde(default)]
    pub urls: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LiveProbeResponse {
    pub results: Vec<LiveProbeResult>,
}

// —— 推荐（豆瓣 / Bangumi / 热榜） ——

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DoubanItem {
    pub id: String,
    pub title: String,
    pub cover: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_tv: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoubanResponse {
    pub items: Vec<DoubanItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BangumiCalendarDay {
    pub weekday: u32,
    pub items: Vec<DoubanItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BangumiCalendarResponse {
    pub days: Vec<BangumiCalendarDay>,
}

// —— 数据源订阅 ——

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionSource {
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_adult: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionLiveSource {
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epg: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionParseStats {
    /// libretv / tvbox / source-catalog
    pub format: String,
    pub skipped: u32,
    pub skipped_by_reason: std::collections::BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped_samples: Option<Vec<String>>,
    pub truncated: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SourceListPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub sources: Vec<SubscriptionSource>,
    pub live_sources: Vec<SubscriptionLiveSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<SubscriptionParseStats>,
}

/// /api/publish 请求体（白名单式，只取已知字段）
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PublishBody {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub sources: Vec<SubscriptionSource>,
    #[serde(default)]
    pub live_sources: Vec<SubscriptionLiveSource>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishResponse {
    pub url: String,
    pub provider: String,
    pub sources: usize,
    pub live_sources: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SourceTestBody {
    #[serde(default)]
    pub url: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceTestResponse {
    pub ok: bool,
    pub ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// —— 画质探测 ——

#[derive(Debug, Clone, Deserialize)]
pub struct QualityProbeItem {
    pub source: SourceConfig,
    pub id: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct QualityProbeBody {
    #[serde(default)]
    pub items: Vec<QualityProbeItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QualityProbeResult {
    pub source_key: String,
    pub vod_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct QualityProbeResponse {
    pub results: Vec<QualityProbeResult>,
}
