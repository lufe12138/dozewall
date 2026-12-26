// 正式构建时不弹出黑色命令行窗口
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use dozewall_core::ipc::UiToDaemonCommand;

fn main() {
    // 按需启动的壁纸管理窗口入口：
    // 平时完全不运行（0 MB 常驻内存），由托盘图标按需拉起，
    // 通过本地进程通信向 `dozewalld` 发送 `UiToDaemonCommand`，窗口关闭时直接退出当前进程。
    let initial_request = UiToDaemonCommand::QueryStatus;
    #[cfg(debug_assertions)]
    println!("dozewall-ui 按需管理界面骨架已就绪，待发送指令: {initial_request:?}");
    #[cfg(not(debug_assertions))]
    let _ = initial_request;
}
