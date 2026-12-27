//! `dozewall-ui` 命令路由层：高内聚串联本地配置、守护进程 IPC、`dozewall-sources` 与系统能力。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dozewall_core::config::{
    AppConfig, DEFAULT_UPDATE_MANIFEST_URL, ExtensionPreferences, LocalWallpaperItem,
    UiPreferences, UpdatePreferences, WallpaperSourceConfig, WallpaperSourceKind,
    thumbnail_cache_dir, updates_download_dir, wallpapers_download_dir,
};
use dozewall_core::ipc::{DaemonDiagnostics, DaemonResponse, UiToDaemonCommand};
use dozewall_core::model::{DisplayId, PowerPolicy, ScaleMode, WallpaperAsset, WallpaperKind};
use dozewall_platform_win::autostart::{is_autostart_enabled, set_autostart_enabled};
use dozewall_sources::downloader::download_remote_wallpaper;
use dozewall_sources::{RemoteWallpaperItem, SourceRegistry, validate_public_http_url};
use dozewall_updater::{
    check_for_updates, detect_is_installed_mode, download_and_verify_installer,
    launch_verified_installer, validate_https_update_url,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tao::event_loop::EventLoopProxy;

use crate::daemon_client::{
    ensure_daemon_ready_for_ui, query_live_diagnostics, send_command, start_daemon_and_wait,
};
use crate::library::{
    clear_thumbnail_cache, compute_cache_size_bytes, is_video_path, reveal_in_file_manager,
};
use crate::rpc::{UiHostEvent, UiPushEvent, UiRpcRequest, UiRpcResponse};

/// 跨协议处理器与 RPC 工作线程共享的 UI 应用状态。
pub struct UiAppState {
    pub config: Mutex<AppConfig>,
    pub sources: SourceRegistry,
}

impl UiAppState {
    pub fn load() -> Self {
        let mut cfg = AppConfig::load_default_or_fallback();
        // 清理磁盘上已被手动删掉的失效条目，保持壁纸库整洁（保留远端下载记录或仅标记？仅过滤明显不存在的）
        cfg.autostart_enabled = is_autostart_enabled();
        Self {
            config: Mutex::new(cfg),
            sources: SourceRegistry::with_builtin_providers(),
        }
    }

    pub fn snapshot_config(&self) -> AppConfig {
        self.config
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn update_config<F>(&self, mutate: F) -> Result<AppConfig, String>
    where
        F: FnOnce(&mut AppConfig) -> Result<(), String>,
    {
        let mut guard = self
            .config
            .lock()
            .map_err(|_| "配置锁异常".to_string())?;
        mutate(&mut guard)?;
        guard.save_default()?;
        Ok(guard.clone())
    }
}

#[derive(Debug, Serialize)]
struct BootstrapPayload {
    version: &'static str,
    is_installed_mode: bool,
    default_manifest_url: &'static str,
    config: AppConfig,
    cache_bytes: u64,
    cache_dir_display: String,
    daemon_online: bool,
    diagnostics: Option<DaemonDiagnostics>,
}

/// 在后台线程执行 RPC 请求，并通过 `EventLoopProxy` 回传给 WebView 主线程。
pub fn handle_rpc_async(
    state: Arc<UiAppState>,
    req: UiRpcRequest,
    proxy: EventLoopProxy<UiHostEvent>,
) {
    let response = dispatch_action(&state, &req, &proxy);
    let _ = proxy.send_event(UiHostEvent::RpcReply(response));
}

/// 主线程完成原生文件选择后，将新选壁纸写入本地库并返回最新配置。
pub fn commit_imported_items(
    state: &UiAppState,
    new_items: Vec<LocalWallpaperItem>,
) -> Result<Value, String> {
    if new_items.is_empty() {
        return Ok(json!({
            "added": 0,
            "config": state.snapshot_config(),
        }));
    }

    let mut added_count = 0usize;
    let updated = state.update_config(|cfg| {
        for item in new_items {
            if !cfg.local_library.iter().any(|existing| existing.path == item.path) {
                cfg.local_library.insert(0, item);
                added_count += 1;
            }
        }
        Ok(())
    })?;

    let _ = send_command(&UiToDaemonCommand::ReloadExtensions);
    Ok(json!({
        "added": added_count,
        "config": updated,
    }))
}

fn dispatch_action(
    state: &UiAppState,
    req: &UiRpcRequest,
    proxy: &EventLoopProxy<UiHostEvent>,
) -> UiRpcResponse {
    match req.action.as_str() {
        "bootstrap" => {
            let mut cfg = state.snapshot_config();
            cfg.autostart_enabled = is_autostart_enabled();
            let diag = ensure_daemon_ready_for_ui();
            UiRpcResponse::ok(
                req.id,
                BootstrapPayload {
                    version: env!("CARGO_PKG_VERSION"),
                    is_installed_mode: detect_is_installed_mode(),
                    default_manifest_url: DEFAULT_UPDATE_MANIFEST_URL,
                    config: cfg,
                    cache_bytes: compute_cache_size_bytes(),
                    cache_dir_display: thumbnail_cache_dir().display().to_string(),
                    daemon_online: diag.is_some(),
                    diagnostics: diag,
                },
            )
        }
        "refresh_daemon" => {
            let diag = query_live_diagnostics();
            UiRpcResponse::ok(
                req.id,
                json!({
                    "daemon_online": diag.is_some(),
                    "diagnostics": diag,
                }),
            )
        }
        "start_daemon" => match start_daemon_and_wait() {
            Ok(diag) => UiRpcResponse::ok(
                req.id,
                json!({
                    "daemon_online": diag.is_some(),
                    "diagnostics": diag,
                }),
            ),
            Err(err) => UiRpcResponse::err(req.id, err),
        },
        "shutdown_daemon" => match send_command(&UiToDaemonCommand::ShutdownDaemon) {
            Ok(DaemonResponse::Ack) => UiRpcResponse::ok(req.id, json!({ "daemon_online": false })),
            Ok(DaemonResponse::Error { reason }) => UiRpcResponse::err(req.id, reason),
            Err(err) => UiRpcResponse::err(req.id, err),
            _ => UiRpcResponse::ok(req.id, json!({ "daemon_online": false })),
        },
        "apply_wallpaper" => handle_apply_wallpaper(state, req),
        "clear_display_wallpaper" => handle_clear_display(state, req),
        "set_manual_pause" => handle_set_manual_pause(req),
        "update_power_policy" => handle_update_power_policy(state, req),
        "reattach_desktop" => match send_command(&UiToDaemonCommand::ReattachDesktop) {
            Ok(DaemonResponse::Ack) => UiRpcResponse::ok(req.id, json!({ "ok": true })),
            Ok(DaemonResponse::Error { reason }) => UiRpcResponse::err(req.id, reason),
            Err(err) => UiRpcResponse::err(req.id, err),
            _ => UiRpcResponse::ok(req.id, json!({ "ok": true })),
        },
        "remove_local_wallpaper" => handle_remove_local_wallpaper(state, req),
        "reveal_local_wallpaper" => handle_reveal_local_wallpaper(state, req),
        "fetch_discover" => handle_fetch_discover(state, req),
        "download_and_apply" => handle_download_and_apply(state, req, proxy),
        "add_source" => handle_add_source(state, req),
        "toggle_source" => handle_toggle_source(state, req),
        "remove_source" => handle_remove_source(state, req),
        "update_extensions" => handle_update_extensions(state, req),
        "update_ui_preferences" => handle_update_ui_preferences(state, req),
        "complete_onboarding" => handle_complete_onboarding(state, req),
        "update_update_preferences" => handle_update_update_preferences(state, req),
        "check_updates" => handle_check_updates(state, req),
        "download_and_install_update" => handle_download_and_install_update(req, proxy),
        "set_autostart" => handle_set_autostart(state, req),
        "clear_cache" => match clear_thumbnail_cache() {
            Ok(freed) => UiRpcResponse::ok(
                req.id,
                json!({
                    "freed_bytes": freed,
                    "cache_bytes": compute_cache_size_bytes(),
                }),
            ),
            Err(err) => UiRpcResponse::err(req.id, err),
        },
        other => UiRpcResponse::err(req.id, format!("未知指令: {other}")),
    }
}

#[derive(Deserialize)]
struct ApplyWallpaperPayload {
    display_id: String,
    wallpaper_id: Option<String>,
    path: Option<String>,
    scale_mode: ScaleMode,
    volume_percent: u8,
}

fn handle_apply_wallpaper(state: &UiAppState, req: &UiRpcRequest) -> UiRpcResponse {
    let payload: ApplyWallpaperPayload = match serde_json::from_value(req.payload.clone()) {
        Ok(p) => p,
        Err(e) => return UiRpcResponse::err(req.id, format!("参数格式错误: {e}")),
    };

    let cfg = state.snapshot_config();
    let target_path: PathBuf = if let Some(wp_id) = &payload.wallpaper_id {
        match cfg.local_library.iter().find(|w| &w.id == wp_id) {
            Some(item) => item.path.clone(),
            None => return UiRpcResponse::err(req.id, "本地壁纸库中未找到目标壁纸"),
        }
    } else if let Some(raw_path) = &payload.path {
        PathBuf::from(raw_path)
    } else {
        return UiRpcResponse::err(req.id, "缺少目标壁纸路径或条目 ID");
    };

    if !target_path.is_file() {
        return UiRpcResponse::err(req.id, "壁纸文件不存在或已被移动");
    }

    let kind = if is_video_path(&target_path) {
        WallpaperKind::Video {
            volume_percent: payload.volume_percent.min(100),
        }
    } else {
        WallpaperKind::StaticImage
    };
    let asset = WallpaperAsset {
        path: target_path,
        kind,
        scale_mode: payload.scale_mode,
    };
    let display_id = DisplayId::new(payload.display_id);

    match send_command(&UiToDaemonCommand::SetWallpaper {
        display_id: display_id.clone(),
        asset: asset.clone(),
    }) {
        Ok(DaemonResponse::Ack) => {
            let _ = state.update_config(|c| {
                c.displays.insert(display_id, asset);
                Ok(())
            });
            let diag = query_live_diagnostics();
            UiRpcResponse::ok(req.id, json!({ "diagnostics": diag }))
        }
        Ok(DaemonResponse::Error { reason }) => UiRpcResponse::err(req.id, reason),
        Err(err) => UiRpcResponse::err(req.id, err),
        _ => UiRpcResponse::ok(req.id, json!({ "diagnostics": query_live_diagnostics() })),
    }
}

#[derive(Deserialize)]
struct ClearDisplayPayload {
    display_id: String,
}

fn handle_clear_display(state: &UiAppState, req: &UiRpcRequest) -> UiRpcResponse {
    let payload: ClearDisplayPayload = match serde_json::from_value(req.payload.clone()) {
        Ok(p) => p,
        Err(e) => return UiRpcResponse::err(req.id, format!("参数格式错误: {e}")),
    };
    let display_id = DisplayId::new(payload.display_id);
    match send_command(&UiToDaemonCommand::ClearWallpaper {
        display_id: display_id.clone(),
    }) {
        Ok(DaemonResponse::Ack) => {
            let _ = state.update_config(|c| {
                c.displays.remove(&display_id);
                Ok(())
            });
            UiRpcResponse::ok(req.id, json!({ "diagnostics": query_live_diagnostics() }))
        }
        Ok(DaemonResponse::Error { reason }) => UiRpcResponse::err(req.id, reason),
        Err(err) => UiRpcResponse::err(req.id, err),
        _ => UiRpcResponse::ok(req.id, json!({ "diagnostics": query_live_diagnostics() })),
    }
}

#[derive(Deserialize)]
struct ManualPausePayload {
    paused: bool,
}

fn handle_set_manual_pause(req: &UiRpcRequest) -> UiRpcResponse {
    let payload: ManualPausePayload = match serde_json::from_value(req.payload.clone()) {
        Ok(p) => p,
        Err(e) => return UiRpcResponse::err(req.id, format!("参数格式错误: {e}")),
    };
    match send_command(&UiToDaemonCommand::SetManualPause(payload.paused)) {
        Ok(DaemonResponse::Ack) => {
            UiRpcResponse::ok(req.id, json!({ "diagnostics": query_live_diagnostics() }))
        }
        Ok(DaemonResponse::Error { reason }) => UiRpcResponse::err(req.id, reason),
        Err(err) => UiRpcResponse::err(req.id, err),
        _ => UiRpcResponse::ok(req.id, json!({ "diagnostics": query_live_diagnostics() })),
    }
}

fn handle_update_power_policy(state: &UiAppState, req: &UiRpcRequest) -> UiRpcResponse {
    let policy: PowerPolicy = match serde_json::from_value(req.payload.clone()) {
        Ok(p) => p,
        Err(e) => return UiRpcResponse::err(req.id, format!("省电策略参数错误: {e}")),
    };
    let updated_cfg = match state.update_config(|c| {
        c.power_policy = policy;
        Ok(())
    }) {
        Ok(c) => c,
        Err(err) => return UiRpcResponse::err(req.id, err),
    };

    let _ = send_command(&UiToDaemonCommand::UpdatePowerPolicy(policy));
    UiRpcResponse::ok(
        req.id,
        json!({
            "config": updated_cfg,
            "diagnostics": query_live_diagnostics(),
        }),
    )
}

#[derive(Deserialize)]
struct WallpaperIdPayload {
    id: String,
}

fn handle_remove_local_wallpaper(state: &UiAppState, req: &UiRpcRequest) -> UiRpcResponse {
    let payload: WallpaperIdPayload = match serde_json::from_value(req.payload.clone()) {
        Ok(p) => p,
        Err(e) => return UiRpcResponse::err(req.id, format!("参数格式错误: {e}")),
    };

    let mut removed_path: Option<PathBuf> = None;
    let updated_cfg = match state.update_config(|c| {
        if let Some(pos) = c.local_library.iter().position(|w| w.id == payload.id) {
            removed_path = Some(c.local_library.remove(pos).path);
        }
        Ok(())
    }) {
        Ok(c) => c,
        Err(err) => return UiRpcResponse::err(req.id, err),
    };

    if let Some(path) = removed_path {
        let affected_displays: Vec<DisplayId> = updated_cfg
            .displays
            .iter()
            .filter(|(_, asset)| asset.path == path)
            .map(|(id, _)| id.clone())
            .collect();
        for id in affected_displays {
            let _ = send_command(&UiToDaemonCommand::ClearWallpaper {
                display_id: id.clone(),
            });
            let _ = state.update_config(|c| {
                c.displays.remove(&id);
                Ok(())
            });
        }
    }
    let _ = send_command(&UiToDaemonCommand::ReloadExtensions);

    UiRpcResponse::ok(
        req.id,
        json!({
            "config": state.snapshot_config(),
            "diagnostics": query_live_diagnostics(),
        }),
    )
}

fn handle_reveal_local_wallpaper(state: &UiAppState, req: &UiRpcRequest) -> UiRpcResponse {
    let payload: WallpaperIdPayload = match serde_json::from_value(req.payload.clone()) {
        Ok(p) => p,
        Err(e) => return UiRpcResponse::err(req.id, format!("参数格式错误: {e}")),
    };
    let cfg = state.snapshot_config();
    let Some(item) = cfg.local_library.iter().find(|w| w.id == payload.id) else {
        return UiRpcResponse::err(req.id, "未找到该本地壁纸条目");
    };
    match reveal_in_file_manager(&item.path) {
        Ok(()) => UiRpcResponse::ok(req.id, json!({ "ok": true })),
        Err(err) => UiRpcResponse::err(req.id, err),
    }
}

#[derive(Deserialize)]
struct FetchDiscoverPayload {
    #[serde(default)]
    source_id: Option<String>,
    #[serde(default)]
    query: Option<String>,
}

fn handle_fetch_discover(state: &UiAppState, req: &UiRpcRequest) -> UiRpcResponse {
    let payload: FetchDiscoverPayload =
        serde_json::from_value(req.payload.clone()).unwrap_or(FetchDiscoverPayload {
            source_id: None,
            query: None,
        });
    let cfg = state.snapshot_config();
    let only_src = payload
        .source_id
        .as_deref()
        .filter(|s| !s.is_empty() && *s != "all");
    let catalog = state
        .sources
        .fetch_all_enabled(&cfg.sources, only_src, payload.query.as_deref());
    UiRpcResponse::ok(req.id, catalog)
}

#[derive(Deserialize)]
struct DownloadAndApplyPayload {
    item: RemoteWallpaperItem,
    display_id: Option<String>,
    scale_mode: Option<ScaleMode>,
}

fn handle_download_and_apply(
    state: &UiAppState,
    req: &UiRpcRequest,
    proxy: &EventLoopProxy<UiHostEvent>,
) -> UiRpcResponse {
    let payload: DownloadAndApplyPayload = match serde_json::from_value(req.payload.clone()) {
        Ok(p) => p,
        Err(e) => return UiRpcResponse::err(req.id, format!("下载参数格式错误: {e}")),
    };

    let item = payload.item;
    let item_id = item.id.clone();
    let mut last_pct: u8 = 0;

    let downloaded = match download_remote_wallpaper(
        &item,
        &wallpapers_download_dir(),
        &thumbnail_cache_dir(),
        |done, total| {
            let pct = total
                .filter(|&t| t > 0)
                .map(|t| ((done.saturating_mul(100)) / t).min(99) as u8)
                .unwrap_or(50);
            if pct >= last_pct.saturating_add(5) || last_pct == 0 {
                last_pct = pct;
                let _ = proxy.send_event(UiHostEvent::Push(UiPushEvent {
                    event: "download_progress".to_string(),
                    payload: json!({
                        "remote_id": item_id,
                        "percent": pct,
                    }),
                }));
            }
        },
    ) {
        Ok(res) => res,
        Err(err) => return UiRpcResponse::err(req.id, err.to_string()),
    };

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);

    let local_item = LocalWallpaperItem {
        id: format!("remote-{now_ms}"),
        title: item.title.clone(),
        kind: item.kind.clone(),
        path: downloaded.file_path.clone(),
        thumbnail_path: downloaded.thumbnail_path,
        resolution: item.resolution.clone(),
        size_bytes: downloaded.bytes_written,
        fps_label: item.fps_label.clone(),
        source_name: item.source_name.clone(),
        remote_item_id: Some(item.id.clone()),
    };

    if let Err(err) = state.update_config(|c| {
        c.local_library
            .retain(|existing| existing.remote_item_id.as_deref() != Some(item.id.as_str()));
        c.local_library.insert(0, local_item.clone());
        Ok(())
    }) {
        return UiRpcResponse::err(req.id, err);
    }

    if let Some(display_id_str) = payload.display_id {
        let asset = WallpaperAsset {
            path: downloaded.file_path,
            kind: if item.kind == "video" {
                WallpaperKind::Video { volume_percent: 0 }
            } else {
                WallpaperKind::StaticImage
            },
            scale_mode: payload.scale_mode.unwrap_or(ScaleMode::Fill),
        };
        let display_id = DisplayId::new(display_id_str);
        if matches!(
            send_command(&UiToDaemonCommand::SetWallpaper {
                display_id: display_id.clone(),
                asset: asset.clone(),
            }),
            Ok(DaemonResponse::Ack)
        ) {
            let _ = state.update_config(|c| {
                c.displays.insert(display_id, asset);
                Ok(())
            });
        }
    }
    let _ = send_command(&UiToDaemonCommand::ReloadExtensions);

    UiRpcResponse::ok(
        req.id,
        json!({
            "local_item": local_item,
            "config": state.snapshot_config(),
            "cache_bytes": compute_cache_size_bytes(),
            "diagnostics": query_live_diagnostics(),
        }),
    )
}

#[derive(Deserialize)]
struct AddSourcePayload {
    name: String,
    url: String,
    #[serde(default)]
    kind: WallpaperSourceKind,
}

fn handle_add_source(state: &UiAppState, req: &UiRpcRequest) -> UiRpcResponse {
    let payload: AddSourcePayload = match serde_json::from_value(req.payload.clone()) {
        Ok(p) => p,
        Err(e) => return UiRpcResponse::err(req.id, format!("源配置参数错误: {e}")),
    };
    let name = payload.name.trim().to_string();
    if name.is_empty() {
        return UiRpcResponse::err(req.id, "请填写动态壁纸源名称");
    }
    let url = match validate_public_http_url(&payload.url) {
        Ok(u) => u,
        Err(err) => return UiRpcResponse::err(req.id, err.to_string()),
    };

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let new_src = WallpaperSourceConfig {
        id: format!("src-custom-{now_ms}"),
        name,
        kind: payload.kind,
        url,
        enabled: true,
        builtin: false,
    };

    let updated = match state.update_config(|c| {
        c.sources.push(new_src.clone());
        Ok(())
    }) {
        Ok(c) => c,
        Err(err) => return UiRpcResponse::err(req.id, err),
    };

    UiRpcResponse::ok(req.id, json!({ "source": new_src, "config": updated }))
}

#[derive(Deserialize)]
struct ToggleSourcePayload {
    id: String,
    enabled: bool,
}

fn handle_toggle_source(state: &UiAppState, req: &UiRpcRequest) -> UiRpcResponse {
    let payload: ToggleSourcePayload = match serde_json::from_value(req.payload.clone()) {
        Ok(p) => p,
        Err(e) => return UiRpcResponse::err(req.id, format!("参数格式错误: {e}")),
    };
    let updated = match state.update_config(|c| {
        let Some(src) = c.sources.iter_mut().find(|s| s.id == payload.id) else {
            return Err("未找到目标壁纸源".to_string());
        };
        src.enabled = payload.enabled;
        Ok(())
    }) {
        Ok(c) => c,
        Err(err) => return UiRpcResponse::err(req.id, err),
    };
    UiRpcResponse::ok(req.id, json!({ "config": updated }))
}

#[derive(Deserialize)]
struct RemoveSourcePayload {
    id: String,
}

fn handle_remove_source(state: &UiAppState, req: &UiRpcRequest) -> UiRpcResponse {
    let payload: RemoveSourcePayload = match serde_json::from_value(req.payload.clone()) {
        Ok(p) => p,
        Err(e) => return UiRpcResponse::err(req.id, format!("参数格式错误: {e}")),
    };
    let updated = match state.update_config(|c| {
        c.sources.retain(|s| s.id != payload.id || s.builtin);
        Ok(())
    }) {
        Ok(c) => c,
        Err(err) => return UiRpcResponse::err(req.id, err),
    };
    UiRpcResponse::ok(req.id, json!({ "config": updated }))
}

fn handle_update_extensions(state: &UiAppState, req: &UiRpcRequest) -> UiRpcResponse {
    let ext: ExtensionPreferences = match serde_json::from_value(req.payload.clone()) {
        Ok(p) => p,
        Err(e) => return UiRpcResponse::err(req.id, format!("扩展参数格式错误: {e}")),
    };
    let updated = match state.update_config(|c| {
        c.extensions = ext;
        Ok(())
    }) {
        Ok(c) => c,
        Err(err) => return UiRpcResponse::err(req.id, err),
    };
    let _ = send_command(&UiToDaemonCommand::ReloadExtensions);
    UiRpcResponse::ok(req.id, json!({ "config": updated }))
}

fn handle_update_ui_preferences(state: &UiAppState, req: &UiRpcRequest) -> UiRpcResponse {
    let prefs: UiPreferences = match serde_json::from_value(req.payload.clone()) {
        Ok(p) => p,
        Err(e) => return UiRpcResponse::err(req.id, format!("外观偏好参数错误: {e}")),
    };
    let updated = match state.update_config(|c| {
        c.ui = prefs;
        Ok(())
    }) {
        Ok(c) => c,
        Err(err) => return UiRpcResponse::err(req.id, err),
    };
    let _ = send_command(&UiToDaemonCommand::ReloadExtensions);
    UiRpcResponse::ok(req.id, json!({ "config": updated }))
}

#[derive(Deserialize)]
struct SetAutostartPayload {
    enabled: bool,
}

fn handle_set_autostart(state: &UiAppState, req: &UiRpcRequest) -> UiRpcResponse {
    let payload: SetAutostartPayload = match serde_json::from_value(req.payload.clone()) {
        Ok(p) => p,
        Err(e) => return UiRpcResponse::err(req.id, format!("参数格式错误: {e}")),
    };

    let daemon_path = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.join("dozewalld.exe")))
        .unwrap_or_else(|| PathBuf::from("dozewalld.exe"));

    if let Err(err) = set_autostart_enabled(payload.enabled, &daemon_path) {
        return UiRpcResponse::err(req.id, err.to_string());
    }

    let updated = match state.update_config(|c| {
        c.autostart_enabled = payload.enabled;
        Ok(())
    }) {
        Ok(c) => c,
        Err(err) => return UiRpcResponse::err(req.id, err),
    };
    UiRpcResponse::ok(req.id, json!({ "config": updated }))
}

fn handle_complete_onboarding(state: &UiAppState, req: &UiRpcRequest) -> UiRpcResponse {
    let updated = match state.update_config(|c| {
        c.onboarding_completed = true;
        Ok(())
    }) {
        Ok(c) => c,
        Err(err) => return UiRpcResponse::err(req.id, err),
    };
    UiRpcResponse::ok(req.id, json!({ "config": updated }))
}

fn handle_update_update_preferences(state: &UiAppState, req: &UiRpcRequest) -> UiRpcResponse {
    let mut prefs: UpdatePreferences = match serde_json::from_value(req.payload.clone()) {
        Ok(p) => p,
        Err(e) => return UiRpcResponse::err(req.id, format!("更新偏好参数错误: {e}")),
    };

    if prefs.manifest_url.trim().is_empty() {
        prefs.manifest_url = DEFAULT_UPDATE_MANIFEST_URL.to_string();
    } else {
        match validate_https_update_url(&prefs.manifest_url) {
            Ok(valid) => prefs.manifest_url = valid,
            Err(err) => return UiRpcResponse::err(req.id, err.to_string()),
        }
    }

    let updated = match state.update_config(|c| {
        c.updates = prefs;
        Ok(())
    }) {
        Ok(c) => c,
        Err(err) => return UiRpcResponse::err(req.id, err),
    };
    UiRpcResponse::ok(req.id, json!({ "config": updated }))
}

#[derive(Deserialize)]
struct CheckUpdatesPayload {
    #[serde(default)]
    manifest_url: Option<String>,
}

fn handle_check_updates(state: &UiAppState, req: &UiRpcRequest) -> UiRpcResponse {
    let payload: CheckUpdatesPayload =
        serde_json::from_value(req.payload.clone()).unwrap_or(CheckUpdatesPayload {
            manifest_url: None,
        });
    let cfg = state.snapshot_config();
    let url = payload
        .manifest_url
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| cfg.updates.manifest_url.clone());

    let result = match check_for_updates(&url, env!("CARGO_PKG_VERSION")) {
        Ok(res) => res,
        Err(err) => return UiRpcResponse::err(req.id, err.to_string()),
    };

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let updated_cfg = state
        .update_config(|c| {
            c.updates.last_checked_unix_secs = now_secs;
            Ok(())
        })
        .unwrap_or(cfg);

    UiRpcResponse::ok(
        req.id,
        json!({
            "result": result,
            "config": updated_cfg,
        }),
    )
}

#[derive(Deserialize)]
struct InstallUpdatePayload {
    installer_url: String,
    installer_sha256: String,
    version: String,
    #[serde(default)]
    silent: bool,
}

fn handle_download_and_install_update(
    req: &UiRpcRequest,
    proxy: &EventLoopProxy<UiHostEvent>,
) -> UiRpcResponse {
    let payload: InstallUpdatePayload = match serde_json::from_value(req.payload.clone()) {
        Ok(p) => p,
        Err(e) => return UiRpcResponse::err(req.id, format!("安装更新参数错误: {e}")),
    };

    let mut last_pct: u8 = 0;
    let _ = proxy.send_event(UiHostEvent::Push(UiPushEvent {
        event: "update_progress".to_string(),
        payload: json!({ "stage": "downloading", "percent": 2 }),
    }));

    let verified_path = match download_and_verify_installer(
        &payload.installer_url,
        &payload.installer_sha256,
        &payload.version,
        &updates_download_dir(),
        |done, total| {
            let pct = total
                .filter(|&t| t > 0)
                .map(|t| ((done.saturating_mul(95)) / t).min(95) as u8)
                .unwrap_or(50);
            if pct >= last_pct.saturating_add(4) || last_pct == 0 {
                last_pct = pct;
                let _ = proxy.send_event(UiHostEvent::Push(UiPushEvent {
                    event: "update_progress".to_string(),
                    payload: json!({ "stage": "downloading", "percent": pct }),
                }));
            }
        },
    ) {
        Ok(path) => path,
        Err(err) => return UiRpcResponse::err(req.id, err.to_string()),
    };

    let _ = proxy.send_event(UiHostEvent::Push(UiPushEvent {
        event: "update_progress".to_string(),
        payload: json!({ "stage": "verifying_done", "percent": 98 }),
    }));

    // 启动安装程序前优雅停止后台守护，彻底解除 dozewalld.exe 的文件占用
    if query_live_diagnostics().is_some() {
        let _ = send_command(&UiToDaemonCommand::ShutdownDaemon);
        for _ in 0..15 {
            thread::sleep(Duration::from_millis(100));
            if query_live_diagnostics().is_none() {
                break;
            }
        }
    }

    if let Err(err) = launch_verified_installer(&verified_path, payload.silent) {
        return UiRpcResponse::err(req.id, err.to_string());
    }

    let _ = proxy.send_event(UiHostEvent::Push(UiPushEvent {
        event: "update_progress".to_string(),
        payload: json!({ "stage": "launching", "percent": 100 }),
    }));

    // 延迟 350ms 退出管理中心，确保前端收到回复后释放 dozewall-ui.exe 文件句柄供安装器覆盖
    let exit_proxy = proxy.clone();
    let _ = thread::Builder::new()
        .name("dozewall-update-exit".to_string())
        .spawn(move || {
            thread::sleep(Duration::from_millis(350));
            let _ = exit_proxy.send_event(UiHostEvent::ExitApp);
        });

    UiRpcResponse::ok(req.id, json!({ "launched": true }))
}
