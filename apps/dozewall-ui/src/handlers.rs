//! `dozewall-ui` 命令路由层：高内聚串联本地配置、守护进程 IPC、`dozewall-sources` 与系统能力。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dozewall_core::config::{
    AppConfig, DEFAULT_UPDATE_MANIFEST_URL, DesktopIconPreferences, ExtensionPreferences,
    LocalWallpaperItem, SyncPreferences, UiPreferences, UpdatePreferences, WallpaperSourceConfig,
    WallpaperSourceKind, app_data_dir, logs_dir, thumbnail_cache_dir, updates_download_dir,
    wallpapers_download_dir,
};
use dozewall_core::ipc::{DaemonDiagnostics, DaemonResponse, UiToDaemonCommand};
use dozewall_core::logging::{
    LogLevel, append_default_log, clear_log_files, compute_logs_size_bytes,
    read_merged_recent_logs,
};
use dozewall_core::model::{
    DisplayId, PowerPolicy, RenderState, ResourceState, ScaleMode, WallpaperAsset, WallpaperKind,
};
use dozewall_sources::downloader::download_remote_wallpaper;
use dozewall_sources::{RemoteWallpaperItem, SourceRegistry, validate_public_http_url};
use dozewall_sync::webdav::{WebDavAccount, normalize_webdav_folder_url};
use dozewall_sync::{SyncMode, run_webdav_sync, test_webdav_account};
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
    clear_thumbnail_cache, compute_cache_size_bytes, compute_directory_size_bytes, is_video_path,
    migrate_wallpapers_directory, open_folder_in_file_manager, reveal_in_file_manager,
};
use crate::platform::{
    WEBDAV_CREDENTIAL_TARGET, delete_secret, has_secret, is_autostart_enabled, load_secret,
    local_datetime_ymdhms, save_secret, set_autostart_enabled,
};
use crate::rpc::{UiHostEvent, UiPushEvent, UiRpcRequest, UiRpcResponse};
use crate::uninstall::{detect_uninstall_mode, perform_uninstall};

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
    platform: &'static str,
    is_installed_mode: bool,
    uninstall_mode: &'static str,
    app_data_dir_display: String,
    default_manifest_url: &'static str,
    config: AppConfig,
    wallpapers_dir_display: String,
    wallpapers_bytes: u64,
    is_custom_wallpapers_dir: bool,
    cache_bytes: u64,
    cache_dir_display: String,
    has_sync_password: bool,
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

/// 主线程完成目录选择后，迁移已下载壁纸到新目录并持久化新的壁纸存储路径。
pub fn commit_wallpapers_dir_change(
    state: &UiAppState,
    picked: Option<PathBuf>,
) -> Result<Value, String> {
    let Some(new_dir) = picked else {
        let cur = state.snapshot_config();
        let wp_dir = cur.effective_wallpapers_dir();
        return Ok(json!({
            "changed": false,
            "moved": 0,
            "wallpapers_dir_display": wp_dir.display().to_string(),
            "wallpapers_bytes": compute_directory_size_bytes(&wp_dir),
            "is_custom_wallpapers_dir": cur.custom_wallpapers_dir.is_some(),
            "config": cur,
        }));
    };

    let old_dir = state.snapshot_config().effective_wallpapers_dir();
    if old_dir == new_dir {
        let cur = state.snapshot_config();
        return Ok(json!({
            "changed": false,
            "moved": 0,
            "wallpapers_dir_display": new_dir.display().to_string(),
            "wallpapers_bytes": compute_directory_size_bytes(&new_dir),
            "is_custom_wallpapers_dir": cur.custom_wallpapers_dir.is_some(),
            "config": cur,
        }));
    }

    let mut moved_count = 0usize;
    let default_dir = wallpapers_download_dir();
    let updated = state.update_config(|cfg| {
        moved_count = migrate_wallpapers_directory(cfg, &old_dir, &new_dir)?;
        cfg.custom_wallpapers_dir = if new_dir == default_dir {
            None
        } else {
            Some(new_dir.clone())
        };
        Ok(())
    })?;

    let _ = send_command(&UiToDaemonCommand::ReloadExtensions);
    Ok(json!({
        "changed": true,
        "moved": moved_count,
        "wallpapers_dir_display": new_dir.display().to_string(),
        "wallpapers_bytes": compute_directory_size_bytes(&new_dir),
        "is_custom_wallpapers_dir": updated.custom_wallpapers_dir.is_some(),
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
            let wp_dir = cfg.effective_wallpapers_dir();
            let is_custom_wp_dir = cfg.custom_wallpapers_dir.is_some();
            let diag = ensure_daemon_ready_for_ui();
            UiRpcResponse::ok(
                req.id,
                BootstrapPayload {
                    version: env!("CARGO_PKG_VERSION"),
                    platform: std::env::consts::OS,
                    is_installed_mode: detect_is_installed_mode(),
                    uninstall_mode: detect_uninstall_mode(),
                    app_data_dir_display: app_data_dir().display().to_string(),
                    default_manifest_url: DEFAULT_UPDATE_MANIFEST_URL,
                    config: cfg,
                    wallpapers_dir_display: wp_dir.display().to_string(),
                    wallpapers_bytes: compute_directory_size_bytes(&wp_dir),
                    is_custom_wallpapers_dir: is_custom_wp_dir,
                    cache_bytes: compute_cache_size_bytes(),
                    cache_dir_display: thumbnail_cache_dir().display().to_string(),
                    has_sync_password: has_secret(WEBDAV_CREDENTIAL_TARGET),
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
            Ok(diag) => {
                ui_log(LogLevel::Info, "通过管理中心成功拉起后台守护 dozewalld");
                UiRpcResponse::ok(
                    req.id,
                    json!({
                        "daemon_online": diag.is_some(),
                        "diagnostics": diag,
                    }),
                )
            }
            Err(err) => {
                ui_log(LogLevel::Error, &format!("拉起后台守护失败: {err}"));
                UiRpcResponse::err(req.id, err)
            }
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
        "update_desktop_icon_preferences" => handle_update_desktop_icon_preferences(state, req),
        "set_static_system_wallpaper_sync" => handle_set_static_system_wallpaper_sync(state, req),
        "complete_onboarding" => handle_complete_onboarding(state, req),
        "update_update_preferences" => handle_update_update_preferences(state, req),
        "check_updates" => handle_check_updates(state, req),
        "download_and_install_update" => handle_download_and_install_update(req, proxy),
        "open_wallpapers_dir" => {
            let wp_dir = state.snapshot_config().effective_wallpapers_dir();
            match open_folder_in_file_manager(&wp_dir) {
                Ok(()) => UiRpcResponse::ok(req.id, json!({ "ok": true })),
                Err(err) => UiRpcResponse::err(req.id, err),
            }
        }
        "reset_wallpapers_dir" => {
            let default_dir = wallpapers_download_dir();
            match commit_wallpapers_dir_change(state, Some(default_dir)) {
                Ok(data) => UiRpcResponse::ok(req.id, data),
                Err(err) => UiRpcResponse::err(req.id, err),
            }
        }
        "save_sync_config" => handle_save_sync_config(state, req),
        "clear_sync_password" => match delete_secret(WEBDAV_CREDENTIAL_TARGET) {
            Ok(()) => UiRpcResponse::ok(req.id, json!({ "has_sync_password": false })),
            Err(err) => UiRpcResponse::err(req.id, err.to_string()),
        },
        "test_webdav_connection" => handle_test_webdav_connection(state, req),
        "run_webdav_sync" => handle_run_webdav_sync(state, req, proxy),
        "set_autostart" => handle_set_autostart(state, req),
        "uninstall_app" => handle_uninstall_app(req, proxy),
        "get_diagnostics_bundle" => handle_get_diagnostics_bundle(state, req),
        "export_diagnostics_report" => handle_export_diagnostics_report(state, req),
        "open_logs_dir" => handle_open_logs_dir(req),
        "clear_logs" => handle_clear_logs(req),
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
        c.extensions
            .playlist_wallpaper_ids
            .retain(|id| id != &payload.id);
        if c.extensions.daynight_day_wallpaper_id.as_deref() == Some(payload.id.as_str()) {
            c.extensions.daynight_day_wallpaper_id = None;
        }
        if c.extensions.daynight_night_wallpaper_id.as_deref() == Some(payload.id.as_str()) {
            c.extensions.daynight_night_wallpaper_id = None;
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

    let download_dir = state.snapshot_config().effective_wallpapers_dir();
    let downloaded = match download_remote_wallpaper(
        &item,
        &download_dir,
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
        content_sha256: None,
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

    let wp_dir = state.snapshot_config().effective_wallpapers_dir();
    UiRpcResponse::ok(
        req.id,
        json!({
            "local_item": local_item,
            "config": state.snapshot_config(),
            "wallpapers_bytes": compute_directory_size_bytes(&wp_dir),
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
    UiRpcResponse::ok(
        req.id,
        json!({
            "config": updated,
            "diagnostics": query_live_diagnostics(),
        }),
    )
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

fn handle_update_desktop_icon_preferences(
    state: &UiAppState,
    req: &UiRpcRequest,
) -> UiRpcResponse {
    let prefs: DesktopIconPreferences = match serde_json::from_value(req.payload.clone()) {
        Ok(p) => p,
        Err(e) => return UiRpcResponse::err(req.id, format!("桌面图标偏好参数错误: {e}")),
    };

    if let Ok(DaemonResponse::Error { reason }) =
        send_command(&UiToDaemonCommand::UpdateDesktopIconPreferences(prefs))
    {
        return UiRpcResponse::err(req.id, reason);
    }

    let updated = match state.update_config(|c| {
        c.desktop_icons = prefs;
        Ok(())
    }) {
        Ok(c) => c,
        Err(err) => return UiRpcResponse::err(req.id, err),
    };

    UiRpcResponse::ok(
        req.id,
        json!({
            "config": updated,
            "diagnostics": query_live_diagnostics(),
        }),
    )
}

#[derive(Deserialize)]
struct SetStaticSystemWallpaperSyncPayload {
    enabled: bool,
}

fn handle_set_static_system_wallpaper_sync(
    state: &UiAppState,
    req: &UiRpcRequest,
) -> UiRpcResponse {
    let payload: SetStaticSystemWallpaperSyncPayload = match serde_json::from_value(req.payload.clone()) {
        Ok(p) => p,
        Err(e) => return UiRpcResponse::err(req.id, format!("静态壁纸系统同步参数错误: {e}")),
    };

    if let Ok(DaemonResponse::Error { reason }) =
        send_command(&UiToDaemonCommand::SetStaticSystemWallpaperSync(payload.enabled))
    {
        return UiRpcResponse::err(req.id, reason);
    }

    let updated = match state.update_config(|c| {
        c.sync_static_to_system_wallpaper = payload.enabled;
        Ok(())
    }) {
        Ok(c) => c,
        Err(err) => return UiRpcResponse::err(req.id, err),
    };

    UiRpcResponse::ok(
        req.id,
        json!({
            "config": updated,
            "diagnostics": query_live_diagnostics(),
        }),
    )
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

    let daemon_bin_name = if cfg!(windows) {
        "dozewalld.exe"
    } else {
        "dozewalld"
    };
    let daemon_path = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.join(daemon_bin_name)))
        .unwrap_or_else(|| PathBuf::from(daemon_bin_name));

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

#[derive(Deserialize)]
struct UninstallAppPayload {
    #[serde(default)]
    remove_user_data: bool,
}

fn handle_uninstall_app(
    req: &UiRpcRequest,
    proxy: &EventLoopProxy<UiHostEvent>,
) -> UiRpcResponse {
    let payload: UninstallAppPayload =
        serde_json::from_value(req.payload.clone()).unwrap_or(UninstallAppPayload {
            remove_user_data: false,
        });
    match perform_uninstall(payload.remove_user_data, proxy) {
        Ok(data) => UiRpcResponse::ok(req.id, data),
        Err(err) => UiRpcResponse::err(req.id, err),
    }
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

#[derive(Deserialize)]
struct SaveSyncConfigPayload {
    sync: SyncPreferences,
    #[serde(default)]
    password: Option<String>,
}

fn handle_save_sync_config(state: &UiAppState, req: &UiRpcRequest) -> UiRpcResponse {
    let payload: SaveSyncConfigPayload = match serde_json::from_value(req.payload.clone()) {
        Ok(p) => p,
        Err(e) => return UiRpcResponse::err(req.id, format!("同步配置参数错误: {e}")),
    };

    let mut next_sync = payload.sync;
    if !next_sync.endpoint_url.trim().is_empty() {
        match normalize_webdav_folder_url(&next_sync.endpoint_url) {
            Ok(norm) => next_sync.endpoint_url = norm,
            Err(err) => return UiRpcResponse::err(req.id, err.to_string()),
        }
    }
    next_sync.username = next_sync.username.trim().to_string();

    if let Some(pwd) = payload.password.as_deref().filter(|p| !p.is_empty()) {
        let user_for_cred = if next_sync.username.is_empty() {
            "webdav"
        } else {
            &next_sync.username
        };
        if let Err(err) = save_secret(WEBDAV_CREDENTIAL_TARGET, user_for_cred, pwd) {
            return UiRpcResponse::err(req.id, err.to_string());
        }
    }

    let updated = match state.update_config(|c| {
        // 保留既有上次同步时间与摘要，不因修改开关而被前端旧值覆盖
        let prev_ts = c.sync.last_sync_unix_secs;
        let prev_summary = c.sync.last_sync_summary.clone();
        c.sync = next_sync;
        if c.sync.last_sync_unix_secs == 0 {
            c.sync.last_sync_unix_secs = prev_ts;
            c.sync.last_sync_summary = prev_summary;
        }
        Ok(())
    }) {
        Ok(c) => c,
        Err(err) => return UiRpcResponse::err(req.id, err),
    };

    UiRpcResponse::ok(
        req.id,
        json!({
            "config": updated,
            "has_sync_password": has_secret(WEBDAV_CREDENTIAL_TARGET),
        }),
    )
}

#[derive(Deserialize)]
struct TestWebDavPayload {
    #[serde(default)]
    endpoint_url: Option<String>,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    password: Option<String>,
}

fn resolve_webdav_account(
    cfg: &AppConfig,
    endpoint_override: Option<&str>,
    username_override: Option<&str>,
    password_override: Option<&str>,
) -> Result<WebDavAccount, String> {
    // 只有未传字段（None）时才回退到已保存配置；前端显式传入当前输入框内容（含空串）时直接按用户输入校验
    let raw_url = match endpoint_override {
        Some(v) => v.trim(),
        None => cfg.sync.endpoint_url.trim(),
    };
    let norm_url = normalize_webdav_folder_url(raw_url).map_err(|e| e.to_string())?;

    let user = match username_override {
        Some(v) => v.trim(),
        None => cfg.sync.username.trim(),
    };
    if user.is_empty() {
        return Err("请填写 WebDAV 用户名".to_string());
    }

    let pwd = match password_override.filter(|p| !p.is_empty()) {
        Some(p) => p.to_string(),
        None => load_secret(WEBDAV_CREDENTIAL_TARGET)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| {
                "请填写 WebDAV 密码（坚果云等网盘需填写应用专用密码；若此前已保存则可留空）"
                    .to_string()
            })?,
    };
    WebDavAccount::new(&norm_url, user, &pwd).map_err(|e| e.to_string())
}

fn handle_test_webdav_connection(state: &UiAppState, req: &UiRpcRequest) -> UiRpcResponse {
    let payload: TestWebDavPayload =
        serde_json::from_value(req.payload.clone()).unwrap_or(TestWebDavPayload {
            endpoint_url: None,
            username: None,
            password: None,
        });
    let cfg = state.snapshot_config();
    let account = match resolve_webdav_account(
        &cfg,
        payload.endpoint_url.as_deref(),
        payload.username.as_deref(),
        payload.password.as_deref(),
    ) {
        Ok(acc) => acc,
        Err(err) => return UiRpcResponse::err(req.id, err),
    };
    let tested_url = account.base_url.clone();

    match test_webdav_account(account) {
        Ok(()) => {
            ui_log(LogLevel::Info, "WebDAV 连接测试通过");
            UiRpcResponse::ok(req.id, json!({ "ok": true, "endpoint_url": tested_url }))
        }
        Err(err) => {
            let msg = err.to_string();
            ui_log(LogLevel::Warn, &format!("WebDAV 连接测试失败: {msg}"));
            UiRpcResponse::err(req.id, msg)
        }
    }
}

#[derive(Deserialize)]
struct RunSyncPayload {
    mode: SyncMode,
    #[serde(default)]
    endpoint_url: Option<String>,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    password: Option<String>,
}

fn handle_run_webdav_sync(
    state: &UiAppState,
    req: &UiRpcRequest,
    proxy: &EventLoopProxy<UiHostEvent>,
) -> UiRpcResponse {
    let payload: RunSyncPayload = match serde_json::from_value(req.payload.clone()) {
        Ok(p) => p,
        Err(e) => return UiRpcResponse::err(req.id, format!("同步参数错误: {e}")),
    };

    let mut working_cfg = state.snapshot_config();
    let account = match resolve_webdav_account(
        &working_cfg,
        payload.endpoint_url.as_deref(),
        payload.username.as_deref(),
        payload.password.as_deref(),
    ) {
        Ok(acc) => acc,
        Err(err) => return UiRpcResponse::err(req.id, err),
    };

    working_cfg.sync.endpoint_url = account.base_url.clone();
    working_cfg.sync.username = account.username.clone();
    let account_user = account.username.clone();

    let report = match run_webdav_sync(account, &mut working_cfg, payload.mode, |progress| {
        let _ = proxy.send_event(UiHostEvent::Push(UiPushEvent {
            event: "sync_progress".to_string(),
            payload: serde_json::to_value(progress).unwrap_or_default(),
        }));
    }) {
        Ok(r) => {
            ui_log(LogLevel::Info, &format!("WebDAV 同步完成: {}", r.summary));
            r
        }
        Err(err) => {
            let msg = err.to_string();
            ui_log(LogLevel::Error, &format!("WebDAV 同步失败: {msg}"));
            return UiRpcResponse::err(req.id, msg);
        }
    };

    // 仅在同步验证成功后才把本次新输入的密码持久化到系统凭据管理器，避免输错时覆盖原有效密码
    if let Some(ref pwd) = payload.password
        && !pwd.is_empty()
    {
        let _ = save_secret(WEBDAV_CREDENTIAL_TARGET, &account_user, pwd);
    }

    let saved_cfg = match state.update_config(|c| {
        *c = working_cfg.clone();
        Ok(())
    }) {
        Ok(c) => c,
        Err(err) => return UiRpcResponse::err(req.id, err),
    };

    // 若同步更新了省电策略或外观/托盘偏好，实时通知后台守护同步生效
    let _ = send_command(&UiToDaemonCommand::UpdatePowerPolicy(saved_cfg.power_policy));
    let _ = send_command(&UiToDaemonCommand::ReloadExtensions);

    // 若用户开启了「拉取后自动应用主屏壁纸」，同步把主屏切换为云端最新主屏壁纸
    if let Some(ref wp_id) = report.suggested_primary_wallpaper_id
        && let Some(item) = saved_cfg.local_library.iter().find(|w| &w.id == wp_id)
        && let Some(diag) = query_live_diagnostics()
        && let Some(primary) = diag
            .displays
            .iter()
            .find(|d| d.display.is_primary)
            .or_else(|| diag.displays.first())
    {
        let asset = WallpaperAsset {
            path: item.path.clone(),
            kind: if is_video_path(&item.path) {
                WallpaperKind::Video { volume_percent: 0 }
            } else {
                WallpaperKind::StaticImage
            },
            scale_mode: ScaleMode::Fill,
        };
        let _ = send_command(&UiToDaemonCommand::SetWallpaper {
            display_id: primary.display.id.clone(),
            asset,
        });
    }

    let wp_dir = saved_cfg.effective_wallpapers_dir();
    UiRpcResponse::ok(
        req.id,
        json!({
            "report": report,
            "config": saved_cfg,
            "wallpapers_bytes": compute_directory_size_bytes(&wp_dir),
            "has_sync_password": has_secret(WEBDAV_CREDENTIAL_TARGET),
            "diagnostics": query_live_diagnostics(),
        }),
    )
}

fn ui_log(level: LogLevel, message: &str) {
    append_default_log("dozewall-ui", level, &local_datetime_ymdhms(), message);
}

fn bytes_to_mb_f64(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn render_state_cn(state: RenderState, manual_paused: bool) -> &'static str {
    match state {
        RenderState::Playing => "播放中",
        RenderState::PausedKeepFrame if manual_paused => "手动暂停保帧",
        RenderState::PausedKeepFrame => "静态/省电保帧",
        RenderState::SuspendedZeroVram => "深度休眠（已释放显存）",
    }
}

fn resource_state_cn(state: &ResourceState) -> String {
    match state {
        ResourceState::Released => "已释放".to_string(),
        ResourceState::Loading { request_id } => format!("异步加载中 (#{request_id})"),
        ResourceState::Ready => "已就绪".to_string(),
        ResourceState::Failed {
            error,
            retry_count,
            retries_exhausted,
        } => {
            let suffix = if *retries_exhausted {
                "已停重试"
            } else {
                "待重试"
            };
            format!("失败({suffix}, 已重试 {retry_count} 次): {}", error.reason)
        }
    }
}

/// 生成面向 Bug 反馈与排障的完整脱敏诊断文本（不含任何密码、账号或敏感目录隐私）。
fn build_diagnostics_report_text(
    cfg: &AppConfig,
    diag: Option<&DaemonDiagnostics>,
    merged_logs: &[String],
) -> String {
    let mut lines = Vec::new();
    lines.push("================ DozeWall 诊断与排障报告 ================".to_string());
    lines.push(format!("生成时间: {}", local_datetime_ymdhms()));
    lines.push(format!(
        "管理界面版本: v{} ({}/{}) | 安装形态: {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        detect_uninstall_mode()
    ));

    if let Some(d) = diag {
        lines.push(format!(
            "后台守护状态: 在线 (v{}) | 桌面挂载模式: {}",
            d.daemon_version, d.desktop_mode_label
        ));
        lines.push(format!(
            "省电策略: 遮挡暂停={} | 全屏释放显存={} | 省电保帧={} | 手动暂停={}",
            if d.policy.pause_when_occluded { "开" } else { "关" },
            if d.policy.release_vram_on_fullscreen_game { "开" } else { "关" },
            if d.policy.pause_on_battery_saver { "开" } else { "关" },
            if d.manual_paused { "是" } else { "否" }
        ));
        if cfg!(target_os = "windows") {
            let icons_str = match d.desktop_icons_hidden {
                Some(true) => "已隐藏",
                Some(false) => "显示中",
                None => "未探测",
            };
            lines.push(format!(
                "Windows 特性: 桌面图标={icons_str} | 双击空白切换={} | 静态图同步系统桌面={}",
                if cfg.desktop_icons.double_click_toggle { "开" } else { "关" },
                if cfg.sync_static_to_system_wallpaper { "开" } else { "关" }
            ));
        }
        if !d.hotkey_errors.is_empty() {
            lines.push(format!("全局快捷键冲突: {}", d.hotkey_errors.join("；")));
        }
        let pws = d
            .daemon_private_working_set_bytes
            .map(|b| format!("{:.1} MB", bytes_to_mb_f64(b)))
            .unwrap_or_else(|| "不支持".to_string());
        lines.push(format!(
            "主守护内存 (dozewalld): 专用工作集={pws} | 总工作集={:.1} MB | 专用提交={:.1} MB",
            bytes_to_mb_f64(d.daemon_working_set_bytes),
            bytes_to_mb_f64(d.daemon_private_commit_bytes)
        ));

        for snap in &d.displays {
            let disp = &snap.display;
            let wp_label = snap
                .desired_wallpaper
                .as_ref()
                .map(|w| {
                    let kind = match w.kind {
                        WallpaperKind::StaticImage => "静态图",
                        WallpaperKind::Video { .. } => "动态视频",
                    };
                    let name = w
                        .path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("unknown");
                    format!("{kind} ({name}, {:?})", w.scale_mode)
                })
                .unwrap_or_else(|| "未设置".to_string());
            lines.push(format!(
                "\n[屏幕 #{}] {} ({}x{}, {}) | 壁纸: {} | 目标: {} | 资源: {}",
                disp.display_index,
                disp.name,
                disp.bounds.width,
                disp.bounds.height,
                if disp.is_primary { "主屏" } else { "副屏" },
                wp_label,
                render_state_cn(snap.target_state, d.manual_paused),
                resource_state_cn(&snap.resource_state)
            ));
            if let Some(vm) = d.video_metrics.iter().find(|m| m.display_id == disp.id) {
                let res = vm
                    .native_size
                    .map(|(w, h)| format!("{w}x{h}"))
                    .unwrap_or_else(|| "未知".to_string());
                let wpws = vm
                    .worker_private_working_set_bytes
                    .map(|b| format!("{:.1} MB", bytes_to_mb_f64(b)))
                    .unwrap_or_else(|| "未知".to_string());
                let local_v = vm
                    .gpu_local_usage_bytes
                    .map(|b| format!("{:.1} MB", bytes_to_mb_f64(b)))
                    .unwrap_or_else(|| "未知".to_string());
                let shared_v = vm
                    .gpu_non_local_usage_bytes
                    .map(|b| format!("{:.1} MB", bytes_to_mb_f64(b)))
                    .unwrap_or_else(|| "未知".to_string());
                let pid_label = vm
                    .worker_pid
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "未知".to_string());
                lines.push(format!(
                    "  解码子进程: PID {pid_label} | 内存={wpws} | 内核={} | 源分辨率={res} -> {}x{}",
                    vm.engine_label, vm.target_size.0, vm.target_size.1
                ));
                lines.push(format!(
                    "  显卡与显存: {} | 专用显存={local_v} | 共享显存={shared_v}",
                    vm.gpu_name.as_deref().unwrap_or("未知显卡")
                ));
            }
        }
    } else {
        lines.push("后台守护状态: 未运行或暂未连接".to_string());
    }

    lines.push(format!(
        "\n---------------- 持久化运行日志（最新 {} 条，已自动脱敏） ----------------",
        merged_logs.len()
    ));
    if merged_logs.is_empty() {
        lines.push("(暂无持久化运行日志)".to_string());
    } else {
        // 报告文本按时间正序输出，便于开发者顺着复现时间线排查
        for line in merged_logs.iter().rev() {
            lines.push(line.clone());
        }
    }
    lines.push("=========================================================".to_string());
    lines.join("\n")
}

fn handle_get_diagnostics_bundle(state: &UiAppState, req: &UiRpcRequest) -> UiRpcResponse {
    let dir = logs_dir();
    let cfg = state.snapshot_config();
    let diag = query_live_diagnostics();
    let merged_logs = read_merged_recent_logs(&dir, 120);
    let report_text = build_diagnostics_report_text(&cfg, diag.as_ref(), &merged_logs);
    let logs_bytes = compute_logs_size_bytes(&dir);

    UiRpcResponse::ok(
        req.id,
        json!({
            "report_text": report_text,
            "log_lines": merged_logs,
            "logs_dir_display": dir.display().to_string(),
            "logs_bytes": logs_bytes,
            "diagnostics": diag,
        }),
    )
}

fn handle_export_diagnostics_report(state: &UiAppState, req: &UiRpcRequest) -> UiRpcResponse {
    let dir = logs_dir();
    if let Err(err) = std::fs::create_dir_all(&dir) {
        return UiRpcResponse::err(req.id, format!("创建日志目录失败: {err}"));
    }
    let cfg = state.snapshot_config();
    let diag = query_live_diagnostics();
    let merged_logs = read_merged_recent_logs(&dir, 200);
    let report_text = build_diagnostics_report_text(&cfg, diag.as_ref(), &merged_logs);

    let report_path = dir.join("dozewall-diagnostics.txt");
    if let Err(err) = std::fs::write(&report_path, report_text.as_bytes()) {
        ui_log(LogLevel::Error, &format!("导出诊断报告失败: {err}"));
        return UiRpcResponse::err(req.id, format!("写入诊断报告文件失败: {err}"));
    }
    ui_log(LogLevel::Info, "已导出脱敏排障诊断报告 dozewall-diagnostics.txt");

    if reveal_in_file_manager(&report_path).is_err() {
        let _ = open_folder_in_file_manager(&dir);
    }

    UiRpcResponse::ok(
        req.id,
        json!({
            "path_display": report_path.display().to_string(),
            "logs_bytes": compute_logs_size_bytes(&dir),
        }),
    )
}

fn handle_open_logs_dir(req: &UiRpcRequest) -> UiRpcResponse {
    let dir = logs_dir();
    let _ = std::fs::create_dir_all(&dir);
    match open_folder_in_file_manager(&dir) {
        Ok(()) => UiRpcResponse::ok(req.id, json!({ "ok": true })),
        Err(err) => UiRpcResponse::err(req.id, err),
    }
}

fn handle_clear_logs(req: &UiRpcRequest) -> UiRpcResponse {
    let dir = logs_dir();
    match clear_log_files(&dir) {
        Ok(freed) => UiRpcResponse::ok(
            req.id,
            json!({
                "freed_bytes": freed,
                "logs_bytes": compute_logs_size_bytes(&dir),
                "log_lines": Vec::<String>::new(),
            }),
        ),
        Err(err) => UiRpcResponse::err(req.id, err),
    }
}
