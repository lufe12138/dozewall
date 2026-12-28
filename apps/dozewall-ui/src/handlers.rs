//! `dozewall-ui` 命令路由层：高内聚串联本地配置、守护进程 IPC、`dozewall-sources` 与系统能力。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dozewall_core::config::{
    AppConfig, DEFAULT_UPDATE_MANIFEST_URL, DesktopIconPreferences, ExtensionPreferences,
    LocalWallpaperItem, SyncPreferences, UiPreferences, UpdatePreferences, WallpaperSourceConfig,
    WallpaperSourceKind, app_data_dir, thumbnail_cache_dir, updates_download_dir,
    wallpapers_download_dir,
};
use dozewall_core::ipc::{DaemonDiagnostics, DaemonResponse, UiToDaemonCommand};
use dozewall_core::model::{DisplayId, PowerPolicy, ScaleMode, WallpaperAsset, WallpaperKind};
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
    save_secret, set_autostart_enabled,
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
        Ok(()) => UiRpcResponse::ok(req.id, json!({ "ok": true, "endpoint_url": tested_url })),
        Err(err) => UiRpcResponse::err(req.id, err.to_string()),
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
        Ok(r) => r,
        Err(err) => return UiRpcResponse::err(req.id, err.to_string()),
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
