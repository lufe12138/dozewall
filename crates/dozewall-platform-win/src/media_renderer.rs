use dozewall_core::model::{DisplayId, RenderState, WallpaperAsset, WallpaperKind};
use dozewall_core::traits::{PlatformError, WallpaperRenderer};

use crate::surface_registry::SharedSurfaceRegistry;

#[cfg(target_os = "windows")]
use crate::wic_image::decode_and_scale_to_screen_bitmap;

/// Windows 原生硬件壁纸渲染器。
#[derive(Debug)]
pub struct WinMediaRenderer {
    surfaces: SharedSurfaceRegistry,
}

impl WinMediaRenderer {
    pub fn new(surfaces: SharedSurfaceRegistry) -> Self {
        Self { surfaces }
    }
}

impl WallpaperRenderer for WinMediaRenderer {
    fn load_wallpaper(
        &mut self,
        display_id: &DisplayId,
        asset: &WallpaperAsset,
    ) -> Result<(), PlatformError> {
        #[cfg(target_os = "windows")]
        {
            let (_, width, height) = self
                .surfaces
                .window_dimensions(display_id)
                .ok_or_else(|| PlatformError::new("目标显示器的桌面承载窗口尚未初始化"))?;

            match asset.kind {
                WallpaperKind::StaticImage => {
                    // 先完成新图片解码缩放，若文件不存在或损坏直接报错返回，绝不破坏该窗口原本已显示的旧画面
                    let bitmap = decode_and_scale_to_screen_bitmap(
                        &asset.path,
                        width,
                        height,
                        asset.scale_mode,
                    )?;
                    if !self.surfaces.set_bitmap(display_id, bitmap) {
                        return Err(PlatformError::new("绑定屏幕位图失败：未找到对应显示器窗口"));
                    }
                    Ok(())
                }
                WallpaperKind::Video { .. } => Err(PlatformError::new(
                    "动态视频硬件解码将在阶段二（MVP 2）接入，当前阶段请传入静态图片（JPG/PNG/BMP/WebP）",
                )),
            }
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = (&self.surfaces, display_id, asset, WallpaperKind::StaticImage);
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
            if state == RenderState::SuspendedZeroVram {
                self.surfaces.clear_bitmap(display_id);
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
            self.surfaces.clear_bitmap(display_id);
        }
        #[cfg(not(target_os = "windows"))]
        let _ = display_id;

        Ok(())
    }
}
