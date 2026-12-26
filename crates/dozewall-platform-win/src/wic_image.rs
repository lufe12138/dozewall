#[cfg(target_os = "windows")]
use std::ffi::c_void;
#[cfg(target_os = "windows")]
use std::os::windows::ffi::OsStrExt;
#[cfg(target_os = "windows")]
use std::path::Path;

#[cfg(target_os = "windows")]
use dozewall_core::layout::compute_image_placement;
#[cfg(target_os = "windows")]
use dozewall_core::model::ScaleMode;
#[cfg(target_os = "windows")]
use dozewall_core::traits::PlatformError;

#[cfg(target_os = "windows")]
use crate::surface_registry::OwnedBitmap;

#[cfg(target_os = "windows")]
use windows::Win32::Foundation::GENERIC_READ;
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS,
};
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeHighQualityCubic,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand, WICRect,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
#[cfg(target_os = "windows")]
use windows::core::PCWSTR;

/// 使用 Windows 内置 WIC 组件加载静态图片，按指定填充模式高质量缩放到目标屏幕分辨率，
/// 并在生成屏幕等大 `HBITMAP` 后立即释放原图解码缓冲（避免 4K/8K 原图长期驻留内存）。
#[cfg(target_os = "windows")]
pub fn decode_and_scale_to_screen_bitmap(
    path: &Path,
    target_width: u32,
    target_height: u32,
    scale_mode: ScaleMode,
) -> Result<OwnedBitmap, PlatformError> {
    if !path.exists() {
        return Err(PlatformError::new(format!(
            "壁纸图片文件不存在: {}",
            path.display()
        )));
    }
    if target_width == 0 || target_height == 0 {
        return Err(PlatformError::new("目标显示器宽高无效（不能为 0）"));
    }

    let wide_path: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| PlatformError::new(format!("初始化 WIC 图像工厂失败: {e}")))?;

        let decoder = factory
            .CreateDecoderFromFilename(
                PCWSTR(wide_path.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .map_err(|e| {
                PlatformError::new(format!("无法解码图片文件 ({}): {e}", path.display()))
            })?;

        let frame = decoder
            .GetFrame(0)
            .map_err(|e| PlatformError::new(format!("读取图片首帧失败: {e}")))?;

        let mut src_width = 0u32;
        let mut src_height = 0u32;
        frame
            .GetSize(&mut src_width, &mut src_height)
            .map_err(|e| PlatformError::new(format!("读取原图尺寸失败: {e}")))?;

        let placement = compute_image_placement(
            src_width,
            src_height,
            target_width,
            target_height,
            scale_mode,
        )
        .ok_or_else(|| PlatformError::new("原图或目标屏幕尺寸为 0，无法计算缩放布局"))?;

        // 1. 先统一转换为 32 位预乘 Alpha BGRA 格式，兼容索引色 PNG/GIF 与带透明通道图像
        let converter = factory
            .CreateFormatConverter()
            .map_err(|e| PlatformError::new(format!("创建 WIC 像素格式转换器失败: {e}")))?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|e| PlatformError::new(format!("转换图片为 32 位 BGRA 格式失败: {e}")))?;

        // 2. 使用双三次高质量插值（HighQualityCubic）缩放到布局计算的尺寸
        let scaler = factory
            .CreateBitmapScaler()
            .map_err(|e| PlatformError::new(format!("创建 WIC 高清缩放器失败: {e}")))?;
        scaler
            .Initialize(
                &converter,
                placement.scaled_width,
                placement.scaled_height,
                WICBitmapInterpolationModeHighQualityCubic,
            )
            .map_err(|e| PlatformError::new(format!("执行图片缩放初始化失败: {e}")))?;

        // 3. 创建与屏幕物理像素等大的自顶向下（负高度）32 位 DIBSection 位图
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: target_width as i32,
                biHeight: -(target_height as i32), // Top-down，与 WIC 行顺序一致
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        let hbitmap = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
            .map_err(|e| PlatformError::new(format!("分配屏幕位图缓冲失败: {e}")))?;

        if hbitmap.is_invalid() || bits_ptr.is_null() {
            return Err(PlatformError::new("CreateDIBSection 返回了空位图指针"));
        }
        // 立即用 RAII 包装，若后续步骤报错会自动释放 hbitmap
        let owned_bitmap = OwnedBitmap(hbitmap);

        let stride = target_width
            .checked_mul(4)
            .ok_or_else(|| PlatformError::new("目标屏幕行字节跨度溢出"))?;
        let total_bytes = (stride as usize)
            .checked_mul(target_height as usize)
            .ok_or_else(|| PlatformError::new("目标屏幕像素缓冲区大小溢出"))?;

        let pixel_buf = std::slice::from_raw_parts_mut(bits_ptr.cast::<u8>(), total_bytes);
        // 初始化画布底色为不透明纯黑（Fit 模式留黑边区域即呈现干净纯黑）
        for pixel in pixel_buf.as_chunks_mut::<4>().0 {
            *pixel = [0, 0, 0, 0xFF];
        }

        // 4. 流式直写：仅解码并输出落入屏幕可视区的裁剪框，零临时中转大图内存
        let start_offset =
            (placement.dst_y as usize) * (stride as usize) + (placement.dst_x as usize) * 4;
        let needed_bytes = ((placement.copy_height as usize - 1) * (stride as usize))
            + (placement.copy_width as usize * 4);

        let crop_rect = WICRect {
            X: placement.crop_x as i32,
            Y: placement.crop_y as i32,
            Width: placement.copy_width as i32,
            Height: placement.copy_height as i32,
        };

        scaler
            .CopyPixels(
                &crop_rect,
                stride,
                &mut pixel_buf[start_offset..start_offset + needed_bytes],
            )
            .map_err(|e| PlatformError::new(format!("写入缩放后壁纸像素失败: {e}")))?;

        // 将所有像素 Alpha 通道锁定为 0xFF，防止在 Win11 24H2 分层桌面窗口下出现半透明透底
        for pixel in pixel_buf.as_chunks_mut::<4>().0 {
            pixel[3] = 0xFF;
        }

        Ok(owned_bitmap)
    }
}
