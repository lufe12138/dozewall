use crate::model::ScaleMode;

/// 描述原图在缩放后如何裁剪并放置到目标屏幕画布上的精确像素几何参数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImagePlacement {
    /// 原图先等比或拉伸缩放到的宽度（像素）。
    pub scaled_width: u32,
    /// 原图先等比或拉伸缩放到的高度（像素）。
    pub scaled_height: u32,
    /// 从缩放后图像上截取的起始 X 坐标。
    pub crop_x: u32,
    /// 从缩放后图像上截取的起始 Y 坐标。
    pub crop_y: u32,
    /// 粘贴到目标屏幕画布上的起始 X 坐标。
    pub dst_x: u32,
    /// 粘贴到目标屏幕画布上的起始 Y 坐标。
    pub dst_y: u32,
    /// 实际拷贝到目标屏幕画布的宽度。
    pub copy_width: u32,
    /// 实际拷贝到目标屏幕画布的高度。
    pub copy_height: u32,
}

/// 根据原图尺寸、显示器物理分辨率与填充模式，计算缩放、居中裁剪或留边位置。
///
/// 若任一输入宽高为 `0`，返回 `None`。
pub fn compute_image_placement(
    src_width: u32,
    src_height: u32,
    dst_width: u32,
    dst_height: u32,
    mode: ScaleMode,
) -> Option<ImagePlacement> {
    if src_width == 0 || src_height == 0 || dst_width == 0 || dst_height == 0 {
        return None;
    }

    let src_w = u64::from(src_width);
    let src_h = u64::from(src_height);
    let dst_w = u64::from(dst_width);
    let dst_h = u64::from(dst_height);

    match mode {
        ScaleMode::Stretch => Some(ImagePlacement {
            scaled_width: dst_width,
            scaled_height: dst_height,
            crop_x: 0,
            crop_y: 0,
            dst_x: 0,
            dst_y: 0,
            copy_width: dst_width,
            copy_height: dst_height,
        }),
        ScaleMode::Fill => {
            if src_w * dst_h >= dst_w * src_h {
                // 原图宽高比不小于屏幕（更宽或相等）：高度贴合屏幕，水平居中裁剪
                let scaled_w = ((src_w * dst_h + (src_h / 2)) / src_h).max(dst_w) as u32;
                Some(ImagePlacement {
                    scaled_width: scaled_w,
                    scaled_height: dst_height,
                    crop_x: (scaled_w - dst_width) / 2,
                    crop_y: 0,
                    dst_x: 0,
                    dst_y: 0,
                    copy_width: dst_width,
                    copy_height: dst_height,
                })
            } else {
                // 原图比屏幕更窄/更高：宽度贴合屏幕，垂直居中裁剪
                let scaled_h = ((src_h * dst_w + (src_w / 2)) / src_w).max(dst_h) as u32;
                Some(ImagePlacement {
                    scaled_width: dst_width,
                    scaled_height: scaled_h,
                    crop_x: 0,
                    crop_y: (scaled_h - dst_height) / 2,
                    dst_x: 0,
                    dst_y: 0,
                    copy_width: dst_width,
                    copy_height: dst_height,
                })
            }
        }
        ScaleMode::Fit => {
            if src_w * dst_h >= dst_w * src_h {
                // 原图更宽或相等：宽度贴合屏幕，上下居中留黑边
                let scaled_h = ((src_h * dst_w + (src_w / 2)) / src_w).clamp(1, dst_h) as u32;
                Some(ImagePlacement {
                    scaled_width: dst_width,
                    scaled_height: scaled_h,
                    crop_x: 0,
                    crop_y: 0,
                    dst_x: 0,
                    dst_y: (dst_height - scaled_h) / 2,
                    copy_width: dst_width,
                    copy_height: scaled_h,
                })
            } else {
                // 原图更高：高度贴合屏幕，左右居中留黑边
                let scaled_w = ((src_w * dst_h + (src_h / 2)) / src_h).clamp(1, dst_w) as u32;
                Some(ImagePlacement {
                    scaled_width: scaled_w,
                    scaled_height: dst_height,
                    crop_x: 0,
                    crop_y: 0,
                    dst_x: (dst_width - scaled_w) / 2,
                    dst_y: 0,
                    copy_width: scaled_w,
                    copy_height: dst_height,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_zero_dimensions() {
        assert_eq!(
            compute_image_placement(0, 1080, 1920, 1080, ScaleMode::Fill),
            None
        );
        assert_eq!(
            compute_image_placement(1920, 1080, 1920, 0, ScaleMode::Fit),
            None
        );
    }

    #[test]
    fn fill_mode_crops_ultrawide_horizontally() {
        // 3440x1440 带鱼屏壁纸放到 1920x1080 屏幕上：高度缩放到 1080，宽度缩放到 2580，左右各裁 330
        let placement =
            compute_image_placement(3440, 1440, 1920, 1080, ScaleMode::Fill).unwrap();
        assert_eq!(placement.scaled_width, 2580);
        assert_eq!(placement.scaled_height, 1080);
        assert_eq!(placement.crop_x, 330);
        assert_eq!(placement.crop_y, 0);
        assert_eq!(placement.dst_x, 0);
        assert_eq!(placement.dst_y, 0);
        assert_eq!(placement.copy_width, 1920);
        assert_eq!(placement.copy_height, 1080);
    }

    #[test]
    fn fit_mode_centers_portrait_image_with_side_bars() {
        // 1080x1920 竖屏壁纸按 Fit 放到 1920x1080 横屏上：高度 1080，宽度 608，左右留黑边 (1920 - 608) / 2 = 656
        let placement =
            compute_image_placement(1080, 1920, 1920, 1080, ScaleMode::Fit).unwrap();
        assert_eq!(placement.scaled_width, 608);
        assert_eq!(placement.scaled_height, 1080);
        assert_eq!(placement.crop_x, 0);
        assert_eq!(placement.crop_y, 0);
        assert_eq!(placement.dst_x, 656);
        assert_eq!(placement.dst_y, 0);
        assert_eq!(placement.copy_width, 608);
        assert_eq!(placement.copy_height, 1080);
    }
}
