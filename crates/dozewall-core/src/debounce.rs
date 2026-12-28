//! 全屏独占检测防抖器（跨平台共用，避免瞬时截屏遮罩、切屏动画或启动闪屏误触发深度休眠）。
//!
//! 规则：
//! - 某块显示器持续满足全屏条件达到阈值（默认 2 秒）后，才向上游报告 `has_fullscreen_game = true`；
//! - 期间环境探测器仍保持 `is_occluded = true`，视频壁纸立即暂停解码（0% 解码负载），但暂不拆窗；
//! - 一旦退出全屏（`raw_fullscreen == false`），立刻重置计时并返回 `false`，确保返回桌面瞬间零延迟唤醒。

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::model::DisplayId;

/// 默认全屏防抖持续时长：2 秒（既挡住截屏遮罩/瞬时弹窗，又对真实全屏游戏几乎无感）。
pub const DEFAULT_FULLSCREEN_DEBOUNCE: Duration = Duration::from_secs(2);

/// 按物理显示器独立计时的全屏防抖状态机。
#[derive(Debug)]
pub struct FullscreenDebouncer {
    threshold: Duration,
    fullscreen_since: HashMap<DisplayId, Instant>,
}

impl Default for FullscreenDebouncer {
    fn default() -> Self {
        Self::new(DEFAULT_FULLSCREEN_DEBOUNCE)
    }
}

impl FullscreenDebouncer {
    pub fn new(threshold: Duration) -> Self {
        Self {
            threshold,
            fullscreen_since: HashMap::new(),
        }
    }

    /// 喂入单块显示器在 `now` 时刻的原始全屏探测结果，返回经过防抖确认后的稳定全屏状态。
    pub fn observe(&mut self, display_id: &DisplayId, raw_fullscreen: bool, now: Instant) -> bool {
        if !raw_fullscreen {
            self.fullscreen_since.remove(display_id);
            return false;
        }

        let started = *self
            .fullscreen_since
            .entry(display_id.clone())
            .or_insert(now);
        now.saturating_duration_since(started) >= self.threshold
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_fullscreen_under_threshold_is_suppressed_and_sustained_triggers() {
        let mut debouncer = FullscreenDebouncer::default();
        let dev = DisplayId::new("win-path:main");
        let t0 = Instant::now();

        assert!(!debouncer.observe(&dev, true, t0));
        assert!(!debouncer.observe(&dev, true, t0 + Duration::from_millis(1999)));
        assert!(debouncer.observe(&dev, true, t0 + Duration::from_secs(2)));
        assert!(debouncer.observe(&dev, true, t0 + Duration::from_secs(5)));

        // 退出全屏立即复位，下次重新满 2 秒才再次触发
        assert!(!debouncer.observe(&dev, false, t0 + Duration::from_secs(6)));
        assert!(!debouncer.observe(&dev, true, t0 + Duration::from_secs(7)));
        assert!(debouncer.observe(&dev, true, t0 + Duration::from_secs(9)));
    }

    #[test]
    fn debouncer_tracks_displays_independently() {
        let mut debouncer = FullscreenDebouncer::default();
        let main = DisplayId::new("win-path:main");
        let side = DisplayId::new("win-path:side");
        let t0 = Instant::now();

        assert!(!debouncer.observe(&main, true, t0));
        assert!(!debouncer.observe(&side, true, t0 + Duration::from_secs(1)));

        // t0 + 2s：主屏达到阈值，副屏仅 1s 仍未触发
        assert!(debouncer.observe(&main, true, t0 + Duration::from_secs(2)));
        assert!(!debouncer.observe(&side, true, t0 + Duration::from_secs(2)));

        // t0 + 3s：副屏达到阈值
        assert!(debouncer.observe(&side, true, t0 + Duration::from_secs(3)));
    }
}
