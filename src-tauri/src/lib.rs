//! 应用入口（桌面与移动端共用）。
//!
//! - 启动内嵌 axum 服务（127.0.0.1 随机端口）；
//! - 桌面端在 setup 中打开指向该服务地址的窗口（前端与 API 同源，cookie/相对路径天然可用）；
//! - 移动端由 Tauri 按 `tauri.android.conf.json` 的窗口配置加载内置资源。

mod api_error;
mod cache;
mod cms;
mod config;
mod download;
mod http_client;
mod history;
mod live;
mod m3u8;
mod probe;
mod proxy;
mod quality;
mod recommend;
mod routes;
mod search;
mod server;
mod source_store;
mod ssrf;
mod state;
mod subscription;
mod types;
mod ui_state;
mod upstream_limits;

use std::sync::Mutex;

#[tauri::command]
fn get_api_base(port: tauri::State<'_, Mutex<u16>>) -> String {
    format!("http://127.0.0.1:{}", *port.lock().unwrap())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 加载配置并启动内嵌 axum 服务
    let config = config::Config::load();
    let state = state::AppState::new(config).expect("初始化应用状态失败");
    let port = tauri::async_runtime::block_on(server::start(state))
        .expect("启动内嵌 API 服务失败");
    eprintln!("TV 内嵌 API 服务已启动: http://127.0.0.1:{port}/");

    tauri::Builder::default()
        .manage(Mutex::new(port))
        .invoke_handler(tauri::generate_handler![get_api_base])
        .setup(move |_app| {
            #[cfg(desktop)]
            {
                let url = format!("http://127.0.0.1:{}/", port);
                let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/128x128.png"))
                    .expect("加载窗口图标失败");
                tauri::WebviewWindowBuilder::new(
                    _app,
                    "main",
                    tauri::WebviewUrl::External(url.parse().expect("valid url")),
                )
                .title("TV")
                .icon(icon)?
                .inner_size(1280.0, 800.0)
                .min_inner_size(800.0, 600.0)
                .build()?;
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("启动 TV 失败");
}
