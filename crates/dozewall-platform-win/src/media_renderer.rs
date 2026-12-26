#[cfg(target_os = "windows")]
use std::collections::{HashMap, VecDeque};
#[cfg(target_os = "windows")]
use std::sync::{Arc, Mutex};

use dozewall_core::model::{DisplayId, RenderState, WallpaperAsset, WallpaperKind};
use dozewall_core::traits::{
    LoadOutcome, PlatformError, RendererAsyncEvent, RendererEventKind, WallpaperRenderer,
};

use crate::surface_registry::SharedSurfaceRegistry;

pub use crate::mf_video::VideoDiagnostics;
#[cfg(target_os = "windows")]
use crate::mf_video::{RawMfEngineSignal, SharedMfSignalQueue, WinVideoSession};
#[cfg(target_os = "windows")]
use crate::wic_image::decode_and_scale_to_screen_bitmap;

#[cfg(target_os = "windows")]
#[derive(Debug, Default)]
struct DisplayVideoSlots {
    /// 已在桌面上显示并就绪的视频会话。
    active: Option<WinVideoSession>,
    /// 正在后台异步初始化、尚未上台显示的下一个视频会话（就绪后才替换 `active`，失败则静默丢弃以保留旧画面）。
    pending: Option<WinVideoSession>,
}

/// Windows 原生硬件壁纸渲染器（静态图片 WIC 流式高清缩放 + 动态视频 `IMFMediaEngine` / `DirectComposition` 零拷贝硬解）。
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

    /// 排空底层 Media Foundation 工作线程投递的所有信号，完成视口对齐与无闪烁窗口切换，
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
                            && pending.request_id == item.request_id
                        {
                            pending.sync_video_viewport(placement);
                        } else if let Some(active) = &mut slots.active
                            && active.request_id == item.request_id
                        {
                            active.sync_video_viewport(placement);
                        }
                    }
                    RawMfEngineSignal::CanPlay => {
                        // 仅当匹配的会话仍在 pending 待上台槽位时执行晋升切换
                        let is_matching_pending = slots
                            .pending
                            .as_ref()
                            .is_some_and(|p| p.request_id == item.request_id);

                        if is_matching_pending {
                            let mut ready_session = slots.pending.take().expect("checked pending");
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
                            && active.request_id == item.request_id
                        {
                            // 已在 active 播放时后续到达的 LOADEDDATA / CANPLAY 信号顺带同步一次视口裁剪框
                            active.sync_video_viewport(placement);
                        }
                    }
                    RawMfEngineSignal::Ended => {
                        if let Some(active) = &slots.active
                            && active.request_id == item.request_id
                        {
                            active.restart_if_ended();
                        }
                    }
                    RawMfEngineSignal::Error { code, hresult } => {
                        let reason = format!(
                            "Windows MediaEngine 视频解码错误 (code={code}, hr=0x{hresult:08X})"
                        );
                        if slots
                            .pending
                            .as_ref()
                            .is_some_and(|p| p.request_id == item.request_id)
                        {
                            // 待上台新视频损坏：直接销毁 pending，桌面上原有的旧画面毫发无损
                            slots.pending = None;
                            out.push(RendererAsyncEvent {
                                display_id: item.display_id,
                                request_id: item.request_id,
                                kind: RendererEventKind::Failed { reason },
                            });
                        } else if slots
                            .active
                            .as_ref()
                            .is_some_and(|a| a.request_id == item.request_id)
                        {
                            slots.active = None;
                            self.surfaces.set_active_video_hwnd(&item.display_id, None);
                            out.push(RendererAsyncEvent {
                                display_id: item.display_id,
                                request_id: item.request_id,
                                kind: RendererEventKind::Failed { reason },
                            });
                        }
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
                    }

                    let session = WinVideoSession::start_async(
                        display_id.clone(),
                        req_id,
                        &asset.path,
                        volume_percent,
                        asset.scale_mode,
                        placement,
                        Arc::clone(&self.signal_queue),
                    )?;

                    self.videos
                        .entry(display_id.clone())
                        .or_default()
                        .pending = Some(session);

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
