#[cfg(target_os = "windows")]
use std::collections::{HashMap, VecDeque};
#[cfg(target_os = "windows")]
use std::path::PathBuf;
#[cfg(target_os = "windows")]
use std::sync::{Arc, Mutex};

#[cfg(target_os = "windows")]
use dozewall_core::model::ScaleMode;
use dozewall_core::model::{DisplayId, RenderState, WallpaperAsset, WallpaperKind};
use dozewall_core::traits::{
    LoadOutcome, PlatformError, RendererAsyncEvent, RendererEventKind, WallpaperRenderer,
};

#[cfg(target_os = "windows")]
use crate::d3d_video::D3dZeroCopyVideoSession;
#[cfg(target_os = "windows")]
use crate::surface_registry::HostMountPlacement;
use crate::surface_registry::SharedSurfaceRegistry;

pub use crate::mf_video::VideoDiagnostics;
#[cfg(target_os = "windows")]
use crate::mf_video::{MfVideoSession, RawMfEngineSignal, SharedMfSignalQueue};
#[cfg(target_os = "windows")]
use crate::wic_image::decode_and_scale_to_screen_bitmap;

#[cfg(target_os = "windows")]
#[derive(Debug)]
enum WinVideoSession {
    D3dZeroCopy(D3dZeroCopyVideoSession),
    MediaEngine(MfVideoSession),
}

#[cfg(target_os = "windows")]
impl WinVideoSession {
    fn request_id(&self) -> u64 {
        match self {
            Self::D3dZeroCopy(s) => s.request_id,
            Self::MediaEngine(s) => s.request_id,
        }
    }

    fn video_hwnd_raw(&self) -> isize {
        match self {
            Self::D3dZeroCopy(s) => s.video_hwnd_raw(),
            Self::MediaEngine(s) => s.video_hwnd_raw(),
        }
    }

    fn query_diagnostics(&self) -> VideoDiagnostics {
        match self {
            Self::D3dZeroCopy(s) => s.query_diagnostics(),
            Self::MediaEngine(s) => s.query_diagnostics(),
        }
    }

    fn sync_video_viewport(&mut self, placement: HostMountPlacement) {
        match self {
            Self::D3dZeroCopy(s) => s.sync_video_viewport(placement),
            Self::MediaEngine(s) => s.sync_video_viewport(placement),
        }
    }

    fn present_window(&mut self, placement: HostMountPlacement) -> Result<(), PlatformError> {
        match self {
            Self::D3dZeroCopy(s) => s.present_window(placement),
            Self::MediaEngine(s) => s.present_window(placement),
        }
    }

    fn play(&mut self) -> Result<(), PlatformError> {
        match self {
            Self::D3dZeroCopy(s) => s.play(),
            Self::MediaEngine(s) => s.play(),
        }
    }

    fn pause(&self) -> Result<(), PlatformError> {
        match self {
            Self::D3dZeroCopy(s) => s.pause(),
            Self::MediaEngine(s) => s.pause(),
        }
    }

    fn restart_if_ended(&self) {
        if let Self::MediaEngine(s) = self {
            s.restart_if_ended();
        }
    }
}

#[cfg(target_os = "windows")]
#[derive(Debug, Clone)]
struct PendingFallbackSpec {
    request_id: u64,
    path: PathBuf,
    volume_percent: u8,
    scale_mode: ScaleMode,
}

#[cfg(target_os = "windows")]
#[derive(Debug, Default)]
struct DisplayVideoSlots {
    /// 已在桌面上显示并就绪的视频会话。
    active: Option<WinVideoSession>,
    /// 正在后台异步初始化、尚未上台显示的下一个视频会话（就绪后才替换 `active`，失败则静默丢弃以保留旧画面）。
    pending: Option<WinVideoSession>,
    /// 当极简 D3D11 零拷贝直出引擎遇到不支持硬件 DXVA 的视频时，用于无感回退至 `IMFMediaEngine` 的参数快照。
    pending_fallback: Option<PendingFallbackSpec>,
}

/// Windows 原生硬件壁纸渲染器（静态图片 WIC 流式高清缩放 + 静音视频 D3D11 零拷贝直出 / 有声视频 `IMFMediaEngine`）。
#[derive(Debug)]
pub struct WinMediaRenderer {
    surfaces: SharedSurfaceRegistry,
    #[cfg(target_os = "windows")]
    next_request_id: u64,
    #[cfg(target_os = "windows")]
    videos: HashMap<DisplayId, DisplayVideoSlots>,
    #[cfg(target_os = "windows")]
    signal_queue: SharedMfSignalQueue,
}

impl WinMediaRenderer {
    pub fn new(surfaces: SharedSurfaceRegistry) -> Self {
        Self {
            surfaces,
            #[cfg(target_os = "windows")]
            next_request_id: 0,
            #[cfg(target_os = "windows")]
            videos: HashMap::new(),
            #[cfg(target_os = "windows")]
            signal_queue: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    /// 查询指定显示器上当前活动视频会话的分辨率与显卡显存诊断快照。
    pub fn video_diagnostics(&self, display_id: &DisplayId) -> Option<VideoDiagnostics> {
        #[cfg(target_os = "windows")]
        {
            self.videos
                .get(display_id)
                .and_then(|slots| slots.active.as_ref())
                .map(WinVideoSession::query_diagnostics)
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = display_id;
            None
        }
    }

    /// 排空底层视频引擎工作线程投递的所有信号，完成视口对齐、无感引擎回退与无闪烁窗口切换，
    /// 并将关键状态变更转换为跨平台 `RendererAsyncEvent` 交给核心调度器处理。
    pub fn drain_async_events(&mut self) -> Vec<RendererAsyncEvent> {
        #[cfg(target_os = "windows")]
        {
            let signals: Vec<_> = match self.signal_queue.lock() {
                Ok(mut q) => q.drain(..).collect(),
                Err(_) => return Vec::new(),
            };

            let mut out = Vec::new();
            for item in signals {
                let Some(placement) = self.surfaces.mount_placement(&item.display_id) else {
                    continue;
                };
                let Some(slots) = self.videos.get_mut(&item.display_id) else {
                    continue;
                };

                match item.signal {
                    RawMfEngineSignal::ViewportReady => {
                        if let Some(pending) = &mut slots.pending
                            && pending.request_id() == item.request_id
                        {
                            pending.sync_video_viewport(placement);
                        } else if let Some(active) = &mut slots.active
                            && active.request_id() == item.request_id
                        {
                            active.sync_video_viewport(placement);
                        }
                    }
                    RawMfEngineSignal::CanPlay => {
                        // 仅当匹配的会话仍在 pending 待上台槽位时执行晋升切换
                        let is_matching_pending = slots
                            .pending
                            .as_ref()
                            .is_some_and(|p| p.request_id() == item.request_id);

                        if is_matching_pending {
                            let mut ready_session = slots.pending.take().expect("checked pending");
                            slots.pending_fallback = None;
                            if let Err(err) = ready_session.present_window(placement) {
                                out.push(RendererAsyncEvent {
                                    display_id: item.display_id,
                                    request_id: item.request_id,
                                    kind: RendererEventKind::Failed {
                                        reason: err.to_string(),
                                    },
                                });
                                continue;
                            }

                            let new_vid_hwnd = ready_session.video_hwnd_raw();
                            // 替换旧视频会话（旧 WinVideoSession 自动 Drop 关闭解码器并销毁旧视频窗口）
                            slots.active = Some(ready_session);
                            // 隐藏底层静态图窗口并释放静态位图内存
                            self.surfaces.hide_gdi_and_release_bitmap(&item.display_id);
                            self.surfaces
                                .set_active_video_hwnd(&item.display_id, Some(new_vid_hwnd));

                            out.push(RendererAsyncEvent {
                                display_id: item.display_id,
                                request_id: item.request_id,
                                kind: RendererEventKind::Ready,
                            });
                        } else if let Some(active) = &mut slots.active
                            && active.request_id() == item.request_id
                        {
                            // 已在 active 播放时后续到达的 LOADEDDATA / CANPLAY 信号顺带同步一次视口裁剪框
                            active.sync_video_viewport(placement);
                        }
                    }
                    RawMfEngineSignal::Ended => {
                        if let Some(active) = &slots.active
                            && active.request_id() == item.request_id
                        {
                            active.restart_if_ended();
                        }
                    }
                    RawMfEngineSignal::FallbackToMediaEngine { reason } => {
                        let matches_pending = slots
                            .pending
                            .as_ref()
                            .is_some_and(|p| p.request_id() == item.request_id);
                        if !matches_pending {
                            continue;
                        }
                        eprintln!(
                            "提示 [屏幕: {}]: D3D11 零拷贝直出引擎初始化未通过（{reason}），已自动回退至 MediaEngine 全能引擎",
                            item.display_id
                        );
                        // 先彻底停止并回收失败的 D3D11 pending 会话，再用相同 request_id 无感启动 IMFMediaEngine 兜底
                        slots.pending = None;
                        if let Some(spec) = slots.pending_fallback.take()
                            && spec.request_id == item.request_id
                        {
                            match MfVideoSession::start_async(
                                item.display_id.clone(),
                                item.request_id,
                                &spec.path,
                                spec.volume_percent,
                                spec.scale_mode,
                                placement,
                                Arc::clone(&self.signal_queue),
                            ) {
                                Ok(fallback_session) => {
                                    slots.pending =
                                        Some(WinVideoSession::MediaEngine(fallback_session));
                                }
                                Err(err) => {
                                    out.push(RendererAsyncEvent {
                                        display_id: item.display_id,
                                        request_id: item.request_id,
                                        kind: RendererEventKind::Failed {
                                            reason: err.to_string(),
                                        },
                                    });
                                }
                            }
                        }
                    }
                    RawMfEngineSignal::Error { code, hresult } => {
                        let reason = format!(
                            "Windows MediaEngine 视频解码错误 (code={code}, hr=0x{hresult:08X})"
                        );
                        handle_session_error(
                            &self.surfaces,
                            slots,
                            item.display_id,
                            item.request_id,
                            reason,
                            &mut out,
                        );
                    }
                    RawMfEngineSignal::ErrorMessage { reason } => {
                        handle_session_error(
                            &self.surfaces,
                            slots,
                            item.display_id,
                            item.request_id,
                            reason,
                            &mut out,
                        );
                    }
                }
            }
            out
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = RendererEventKind::Ready;
            Vec::new()
        }
    }
}

#[cfg(target_os = "windows")]
fn handle_session_error(
    surfaces: &SharedSurfaceRegistry,
    slots: &mut DisplayVideoSlots,
    display_id: DisplayId,
    request_id: u64,
    reason: String,
    out: &mut Vec<RendererAsyncEvent>,
) {
    if slots
        .pending
        .as_ref()
        .is_some_and(|p| p.request_id() == request_id)
    {
        // 待上台新视频损坏：直接销毁 pending，桌面上原有的旧画面毫发无损
        slots.pending = None;
        slots.pending_fallback = None;
        out.push(RendererAsyncEvent {
            display_id,
            request_id,
            kind: RendererEventKind::Failed { reason },
        });
    } else if slots
        .active
        .as_ref()
        .is_some_and(|a| a.request_id() == request_id)
    {
        slots.active = None;
        surfaces.set_active_video_hwnd(&display_id, None);
        out.push(RendererAsyncEvent {
            display_id,
            request_id,
            kind: RendererEventKind::Failed { reason },
        });
    }
}

impl WallpaperRenderer for WinMediaRenderer {
    fn load_wallpaper(
        &mut self,
        display_id: &DisplayId,
        asset: &WallpaperAsset,
    ) -> Result<LoadOutcome, PlatformError> {
        #[cfg(target_os = "windows")]
        {
            let placement = self
                .surfaces
                .mount_placement(display_id)
                .ok_or_else(|| PlatformError::new("目标显示器的桌面承载窗口尚未初始化"))?;

            match asset.kind {
                WallpaperKind::StaticImage => {
                    let bitmap = decode_and_scale_to_screen_bitmap(
                        &asset.path,
                        placement.width,
                        placement.height,
                        asset.scale_mode,
                    )?;
                    // 新静态图已解码成功：关闭该显示器上的任何视频会话并切换回静态图显示
                    self.videos.remove(display_id);
                    if !self.surfaces.set_bitmap(display_id, bitmap) {
                        return Err(PlatformError::new("绑定屏幕位图失败：未找到对应显示器窗口"));
                    }
                    Ok(LoadOutcome::ReadyNow)
                }
                WallpaperKind::Video { volume_percent } => {
                    self.next_request_id += 1;
                    let req_id = self.next_request_id;

                    // 先取消前一次尚未就绪的异步加载请求（若有），保留当前已上屏的旧画面不闪黑
                    if let Some(slots) = self.videos.get_mut(display_id) {
                        slots.pending = None;
                        slots.pending_fallback = None;
                    }

                    // 静音视频且非 24H2 分层子窗口时优先走极简 D3D11 零拷贝直出引擎；
                    // 若开启声音、处于 24H2 分层模式或同步初始化失败，则平滑使用 IMFMediaEngine 兜底。
                    let prefer_d3d_zero_copy =
                        volume_percent == 0 && !placement.needs_layered_child;

                    let (session, fallback_spec) = if prefer_d3d_zero_copy {
                        match D3dZeroCopyVideoSession::start_async(
                            display_id.clone(),
                            req_id,
                            &asset.path,
                            asset.scale_mode,
                            placement,
                            Arc::clone(&self.signal_queue),
                        ) {
                            Ok(d3d_session) => (
                                WinVideoSession::D3dZeroCopy(d3d_session),
                                Some(PendingFallbackSpec {
                                    request_id: req_id,
                                    path: asset.path.clone(),
                                    volume_percent,
                                    scale_mode: asset.scale_mode,
                                }),
                            ),
                            Err(_) => {
                                let mf_session = MfVideoSession::start_async(
                                    display_id.clone(),
                                    req_id,
                                    &asset.path,
                                    volume_percent,
                                    asset.scale_mode,
                                    placement,
                                    Arc::clone(&self.signal_queue),
                                )?;
                                (WinVideoSession::MediaEngine(mf_session), None)
                            }
                        }
                    } else {
                        let mf_session = MfVideoSession::start_async(
                            display_id.clone(),
                            req_id,
                            &asset.path,
                            volume_percent,
                            asset.scale_mode,
                            placement,
                            Arc::clone(&self.signal_queue),
                        )?;
                        (WinVideoSession::MediaEngine(mf_session), None)
                    };

                    let slots = self.videos.entry(display_id.clone()).or_default();
                    slots.pending = Some(session);
                    slots.pending_fallback = fallback_spec;

                    Ok(LoadOutcome::PendingAsync { request_id: req_id })
                }
            }
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = (
                &self.surfaces,
                display_id,
                asset,
                WallpaperKind::StaticImage,
                LoadOutcome::ReadyNow,
            );
            Err(PlatformError::new(
                "WinMediaRenderer 仅可在 Windows 系统上运行",
            ))
        }
    }

    fn apply_render_state(
        &mut self,
        display_id: &DisplayId,
        state: RenderState,
    ) -> Result<(), PlatformError> {
        #[cfg(target_os = "windows")]
        {
            match state {
                RenderState::Playing => {
                    if let Some(active) =
                        self.videos.get_mut(display_id).and_then(|s| s.active.as_mut())
                    {
                        active.play()?;
                    }
                }
                RenderState::PausedKeepFrame => {
                    if let Some(active) = self.videos.get(display_id).and_then(|s| s.active.as_ref())
                    {
                        active.pause()?;
                    }
                }
                RenderState::SuspendedZeroVram => {
                    self.videos.remove(display_id);
                    self.surfaces.set_active_video_hwnd(display_id, None);
                    self.surfaces.clear_bitmap(display_id);
                }
            }
            Ok(())
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = (display_id, state);
            Err(PlatformError::new(
                "WinMediaRenderer 仅可在 Windows 系统上运行",
            ))
        }
    }

    fn clear_display(&mut self, display_id: &DisplayId) -> Result<(), PlatformError> {
        #[cfg(target_os = "windows")]
        {
            self.videos.remove(display_id);
            self.surfaces.set_active_video_hwnd(display_id, None);
            self.surfaces.clear_bitmap(display_id);
        }
        #[cfg(not(target_os = "windows"))]
        let _ = display_id;

        Ok(())
    }
}
