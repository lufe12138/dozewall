//! macOS 原生媒体渲染器：
//! - 静态壁纸：`NSImage` + `CALayer`（原生支持 PNG/JPEG/WebP/HEIC 与 Retina 缩放）；
//! - 动态视频：`AVQueuePlayer` + `AVPlayerLooper` + `AVPlayerLayer`（苹果芯片 VideoToolbox 硬件零拷贝无缝循环）。

use std::collections::HashMap;
use std::path::PathBuf;

use dozewall_core::model::{DisplayId, RenderState, WallpaperAsset};
use dozewall_core::traits::{LoadOutcome, PlatformError, RendererAsyncEvent, WallpaperRenderer};

use crate::surface_registry::SharedMacSurfaceRegistry;

/// 与 Windows 端对齐的视频实时诊断结构体，供 `dozewalld` 统一汇报。
#[derive(Debug, Clone)]
pub struct MacVideoDiagnostics {
    pub engine_label: String,
    pub worker_pid: Option<u32>,
    pub worker_private_working_set_bytes: Option<u64>,
    pub worker_working_set_bytes: Option<u64>,
    pub worker_private_commit_bytes: Option<u64>,
    pub native_size: Option<(u32, u32)>,
    pub target_size: (u32, u32),
    pub gpu_name: Option<String>,
    pub gpu_dedicated_capacity_bytes: Option<u64>,
    pub gpu_local_usage_bytes: Option<u64>,
    pub gpu_non_local_usage_bytes: Option<u64>,
}

#[cfg(target_os = "macos")]
struct ActiveMediaSlot {
    asset_path: PathBuf,
    is_video: bool,
    target_size: (u32, u32),
    layer: objc2::rc::Retained<objc2_quartz_core::CALayer>,
    video: Option<MacVideoPipeline>,
}

#[cfg(target_os = "macos")]
struct MacVideoPipeline {
    player: objc2::rc::Retained<objc2_av_foundation::AVQueuePlayer>,
    _looper: objc2::rc::Retained<objc2_av_foundation::AVPlayerLooper>,
    _player_layer: objc2::rc::Retained<objc2_av_foundation::AVPlayerLayer>,
}

/// macOS 硬件壁纸渲染器。
pub struct MacMediaRenderer {
    surfaces: SharedMacSurfaceRegistry,
    #[cfg(target_os = "macos")]
    active: HashMap<DisplayId, ActiveMediaSlot>,
    #[cfg(not(target_os = "macos"))]
    active: HashMap<DisplayId, PathBuf>,
}

impl MacMediaRenderer {
    pub fn new(surfaces: SharedMacSurfaceRegistry) -> Self {
        Self {
            surfaces,
            active: HashMap::new(),
        }
    }

    /// 排空异步事件（macOS AVPlayerLayer 同步构建并立即挂载，预留接口与 Windows 保持一致）。
    pub fn drain_async_events(&mut self) -> Vec<RendererAsyncEvent> {
        Vec::new()
    }

    /// 查询指定屏幕当前活跃视频渲染诊断信息。
    pub fn video_diagnostics(&self, display_id: &DisplayId) -> Option<MacVideoDiagnostics> {
        #[cfg(target_os = "macos")]
        {
            let slot = self.active.get(display_id)?;
            if !slot.is_video {
                return None;
            }
            let _ = &slot.asset_path;
            Some(MacVideoDiagnostics {
                engine_label: "macOS AVPlayerLayer (Apple VideoToolbox 硬件零拷贝)".to_string(),
                worker_pid: None,
                worker_private_working_set_bytes: None,
                worker_working_set_bytes: None,
                worker_private_commit_bytes: None,
                native_size: None,
                target_size: slot.target_size,
                gpu_name: Some("Apple Silicon Unified GPU".to_string()),
                gpu_dedicated_capacity_bytes: None,
                gpu_local_usage_bytes: None,
                gpu_non_local_usage_bytes: None,
            })
        }

        #[cfg(not(target_os = "macos"))]
        {
            let _ = display_id;
            None
        }
    }
}

impl WallpaperRenderer for MacMediaRenderer {
    fn load_wallpaper(
        &mut self,
        display_id: &DisplayId,
        asset: &WallpaperAsset,
    ) -> Result<LoadOutcome, PlatformError> {
        if !asset.path.is_file() {
            return Err(PlatformError::new(format!(
                "壁纸文件不存在: {}",
                asset.path.display()
            )));
        }

        #[cfg(target_os = "macos")]
        {
            mac_impl::load_on_surface(&self.surfaces, &mut self.active, display_id, asset)
        }

        #[cfg(not(target_os = "macos"))]
        {
            let _ = (display_id, &self.surfaces, &self.active);
            Err(PlatformError::new("macOS 媒体渲染仅在 macOS 上可用"))
        }
    }

    fn apply_render_state(
        &mut self,
        display_id: &DisplayId,
        state: RenderState,
    ) -> Result<(), PlatformError> {
        #[cfg(target_os = "macos")]
        {
            match state {
                RenderState::Playing => {
                    if let Some(slot) = self.active.get(display_id)
                        && let Some(video) = &slot.video
                    {
                        unsafe { video.player.play() };
                    }
                    Ok(())
                }
                RenderState::PausedKeepFrame => {
                    if let Some(slot) = self.active.get(display_id)
                        && let Some(video) = &slot.video
                    {
                        unsafe { video.player.pause() };
                    }
                    Ok(())
                }
                RenderState::SuspendedZeroVram => self.clear_display(display_id),
            }
        }

        #[cfg(not(target_os = "macos"))]
        {
            let _ = (display_id, state);
            Ok(())
        }
    }

    fn clear_display(&mut self, display_id: &DisplayId) -> Result<(), PlatformError> {
        #[cfg(target_os = "macos")]
        {
            if let Some(slot) = self.active.remove(display_id) {
                if let Some(video) = &slot.video {
                    unsafe {
                        video.player.pause();
                        video.player.removeAllItems();
                    }
                }
                slot.layer.removeFromSuperlayer();
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.active.remove(display_id);
        }
        Ok(())
    }
}

impl Drop for MacMediaRenderer {
    fn drop(&mut self) {
        let ids: Vec<DisplayId> = self.active.keys().cloned().collect();
        for id in ids {
            let _ = self.clear_display(&id);
        }
    }
}

#[cfg(target_os = "macos")]
mod mac_impl {
    use std::collections::HashMap;

    use dozewall_core::model::{DisplayId, ScaleMode, WallpaperAsset, WallpaperKind};
    use dozewall_core::traits::{LoadOutcome, PlatformError};
    use objc2::AnyThread;
    use objc2::rc::Retained;
    use objc2_app_kit::NSImage;
    use objc2_av_foundation::{
        AVLayerVideoGravityResize, AVLayerVideoGravityResizeAspect,
        AVLayerVideoGravityResizeAspectFill, AVPlayerActionAtItemEnd, AVPlayerItem, AVPlayerLayer,
        AVPlayerLooper, AVQueuePlayer,
    };
    use objc2_foundation::{NSString, NSURL};
    use objc2_quartz_core::{
        CALayer, CATransaction, kCAGravityResize, kCAGravityResizeAspect,
        kCAGravityResizeAspectFill,
    };

    use super::{ActiveMediaSlot, MacVideoPipeline};
    use crate::surface_registry::SharedMacSurfaceRegistry;

    pub(super) fn load_on_surface(
        surfaces: &SharedMacSurfaceRegistry,
        active: &mut HashMap<DisplayId, ActiveMediaSlot>,
        display_id: &DisplayId,
        asset: &WallpaperAsset,
    ) -> Result<LoadOutcome, PlatformError> {
        let (root_layer, bounds_rect, target_size) = surfaces
            .with_surface(display_id, |surf| {
                let view = surf.window.contentView()?;
                view.setWantsLayer(true);
                let layer = view.layer()?;
                Some((layer, view.bounds(), (surf.bounds.width, surf.bounds.height)))
            })
            .flatten()
            .ok_or_else(|| PlatformError::new(format!("屏幕 {display_id} 尚未挂载 macOS 桌面窗口")))?;

        let new_slot = match asset.kind {
            WallpaperKind::StaticImage => {
                let path_str = NSString::from_str(&asset.path.to_string_lossy());
                let image = NSImage::initWithContentsOfFile(NSImage::alloc(), &path_str)
                    .ok_or_else(|| {
                        PlatformError::new(format!(
                            "无法解码静态壁纸图片: {}",
                            asset.path.display()
                        ))
                    })?;

                let img_layer = CALayer::layer();
                img_layer.setFrame(bounds_rect);
                img_layer.setMasksToBounds(true);
                unsafe {
                    let gravity = match asset.scale_mode {
                        ScaleMode::Fill => kCAGravityResizeAspectFill,
                        ScaleMode::Fit => kCAGravityResizeAspect,
                        ScaleMode::Stretch => kCAGravityResize,
                    };
                    img_layer.setContentsGravity(gravity);
                    img_layer.setContents(Some(&image));
                }

                ActiveMediaSlot {
                    asset_path: asset.path.clone(),
                    is_video: false,
                    target_size,
                    layer: img_layer,
                    video: None,
                }
            }
            WallpaperKind::Video { volume_percent } => {
                let path_str = NSString::from_str(&asset.path.to_string_lossy());
                let file_url = NSURL::fileURLWithPath(&path_str);
                let mtm = objc2::MainThreadMarker::new()
                    .ok_or_else(|| PlatformError::new("macOS 视频播放器必须在主线程创建"))?;
                let template_item = unsafe { AVPlayerItem::playerItemWithURL(&file_url, mtm) };
                let player = unsafe { AVQueuePlayer::queuePlayerWithItems(&objc2_foundation::NSArray::new(), mtm) };
                let looper = unsafe {
                    AVPlayerLooper::playerLooperWithPlayer_templateItem(&player, &template_item)
                };

                unsafe {
                    player.setActionAtItemEnd(AVPlayerActionAtItemEnd::None);
                    // 关键：绝不阻止 Mac 自动息屏休眠
                    player.setPreventsDisplaySleepDuringVideoPlayback(false);
                    player.setMuted(volume_percent == 0);
                    player.setVolume(f32::from(volume_percent) / 100.0);
                }

                let player_layer: Retained<AVPlayerLayer> =
                    unsafe { AVPlayerLayer::playerLayerWithPlayer(Some(&player)) };
                player_layer.setFrame(bounds_rect);
                player_layer.setMasksToBounds(true);
                unsafe {
                    let gravity = match asset.scale_mode {
                        ScaleMode::Fill => AVLayerVideoGravityResizeAspectFill,
                        ScaleMode::Fit => AVLayerVideoGravityResizeAspect,
                        ScaleMode::Stretch => AVLayerVideoGravityResize,
                    };
                    if let Some(gravity) = gravity {
                        player_layer.setVideoGravity(gravity);
                    }
                    player.play();
                }

                let base_layer: Retained<CALayer> = player_layer.clone().into_super();
                ActiveMediaSlot {
                    asset_path: asset.path.clone(),
                    is_video: true,
                    target_size,
                    layer: base_layer,
                    video: Some(MacVideoPipeline {
                        player,
                        _looper: looper,
                        _player_layer: player_layer,
                    }),
                }
            }
        };

        // 原子替换新图层，再清理旧图层，切换壁纸时零闪黑
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        root_layer.addSublayer(&new_slot.layer);
        if let Some(old_slot) = active.insert(display_id.clone(), new_slot) {
            if let Some(old_video) = &old_slot.video {
                unsafe {
                    old_video.player.pause();
                    old_video.player.removeAllItems();
                }
            }
            old_slot.layer.removeFromSuperlayer();
        }
        CATransaction::commit();

        Ok(LoadOutcome::ReadyNow)
    }
}
