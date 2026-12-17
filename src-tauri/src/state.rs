//! axum 处理器共享状态。

use std::sync::Arc;

use crate::config::Config;
use crate::http_client::HttpClient;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub http: HttpClient,
}

impl AppState {
    pub fn new(config: Config) -> anyhow::Result<Self> {
        let config = Arc::new(config);
        let http = HttpClient::new(config.clone())?;
        Ok(Self { config, http })
    }
}
