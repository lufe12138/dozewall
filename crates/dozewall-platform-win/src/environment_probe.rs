use dozewall_core::model::{DisplayEnvironment, DisplayInfo, SystemEnvironment};
use dozewall_core::traits::{EnvironmentProbe, PlatformError};

/// Windows 屏幕遮挡与系统电源环境探测器。
#[derive(Debug, Default)]
pub struct WinEnvironmentProbe;

impl WinEnvironmentProbe {
    pub fn new() -> Self {
        Self
    }
}

impl EnvironmentProbe for WinEnvironmentProbe {
    fn sample_system_environment(&mut self) -> Result<SystemEnvironment, PlatformError> {
        #[cfg(target_os = "windows")]
        {
            // 阶段三（MVP 3）在此接入 GetSystemPowerStatus 与会话锁屏通知（WTSRegisterSessionNotification）。
            Ok(SystemEnvironment::default())
        }

        #[cfg(not(target_os = "windows"))]
        {
            Ok(SystemEnvironment::default())
        }
    }

    fn sample_display_environment(
        &mut self,
        _display: &DisplayInfo,
    ) -> Result<DisplayEnvironment, PlatformError> {
        #[cfg(target_os = "windows")]
        {
            // 阶段三（MVP 3）在此接入分屏网格遮挡率计算与 SHQueryUserNotificationState 全屏独占游戏识别。
            Ok(DisplayEnvironment::default())
        }

        #[cfg(not(target_os = "windows"))]
        {
            Ok(DisplayEnvironment::default())
        }
    }
}
