//! `dozewall-core`：跨平台核心业务与标准接口层。
//!
//! 本模块严禁引入任何 Windows 或 macOS 专属系统依赖，
//! 仅定义壁纸模型、分屏运行状态机、配置持久化结构、前后台通信协议以及平台适配接口。

pub mod config;
pub mod coordinator;
pub mod debounce;
pub mod hotkeys;
pub mod ipc;
pub mod layout;
pub mod logging;
pub mod model;
pub mod traits;
