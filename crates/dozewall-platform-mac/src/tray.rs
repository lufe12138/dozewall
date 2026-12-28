//! macOS 顶部菜单栏原生状态图标（`NSStatusBar` + `NSMenu`）与原生对话框（`NSAlert`）。
//!
//! 菜单由 macOS 系统原生渲染，自动适配明暗外观、毛玻璃质感与高分屏，常驻内存接近于零。

use dozewall_core::traits::PlatformError;

/// 菜单栏下拉菜单触发的动作（与 Windows 托盘菜单语义完全一致）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayMenuAction {
    OpenManager,
    TogglePause,
    ShowDiagnostics,
    ToggleOcclusionPause,
    ToggleGameSuspend,
    ReattachDesktop,
    Quit,
}

/// 供菜单栏实时刷新展示的状态摘要。
#[derive(Debug, Clone)]
pub struct MacTrayState {
    pub status_label: String,
    pub memory_badge: String,
    pub version_label: String,
    pub is_manual_paused: bool,
    pub pause_on_occluded: bool,
    pub release_on_game: bool,
}

/// 弹出 macOS 原生信息提示框（供「查看实时内存体检」使用）。
pub fn show_info_dialog(title: &str, body: &str) {
    #[cfg(target_os = "macos")]
    mac_impl::show_alert(title, body, false);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (title, body);
    }
}

/// 弹出 macOS 原生错误提示框。
pub fn show_error_dialog(title: &str, body: &str) {
    #[cfg(target_os = "macos")]
    mac_impl::show_alert(title, body, true);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (title, body);
    }
}

/// macOS 顶部菜单栏状态图标守卫（Drop 时自动从菜单栏移除）。
pub struct MacSystemTray {
    #[cfg(target_os = "macos")]
    inner: mac_impl::TrayHandle,
}

impl MacSystemTray {
    pub fn new(tooltip: &str, initial_state: &MacTrayState) -> Result<Self, PlatformError> {
        #[cfg(target_os = "macos")]
        {
            Ok(Self {
                inner: mac_impl::TrayHandle::new(tooltip, initial_state)?,
            })
        }

        #[cfg(not(target_os = "macos"))]
        {
            let _ = (tooltip, initial_state);
            Ok(Self {})
        }
    }

    pub fn update_tooltip(&self, tooltip: &str) {
        #[cfg(target_os = "macos")]
        self.inner.update_tooltip(tooltip);
        #[cfg(not(target_os = "macos"))]
        let _ = tooltip;
    }

    pub fn update_menu_state(&self, state: &MacTrayState) {
        #[cfg(target_os = "macos")]
        self.inner.update_menu_state(state);
        #[cfg(not(target_os = "macos"))]
        let _ = state;
    }
}

#[cfg(target_os = "macos")]
mod mac_impl {
    use dozewall_core::traits::PlatformError;
    use objc2::rc::Retained;
    use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
    use objc2_app_kit::{
        NSAlert, NSAlertStyle, NSApplication, NSControlStateValueOff, NSControlStateValueOn,
        NSImage, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
    };
    use objc2_foundation::{NSData, NSObject, NSSize, NSString};

    use super::{MacTrayState, TrayMenuAction};
    use crate::runtime::{MacDesktopEvent, post_mac_event};

    /// 72×72（@4x Retina）单色模板菜单栏图标：启用 `setTemplate(true)` 后由 macOS 自动在深色/液态玻璃菜单栏染成纯白、浅色菜单栏染成深黑。
    const MENUBAR_TEMPLATE_PNG: &[u8] = include_bytes!("../assets/menubar_template.png");

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "DozeWallMenuTarget"]
        struct MenuActionTarget;

        impl MenuActionTarget {
            #[unsafe(method(onOpenManager:))]
            fn on_open_manager(&self, _sender: Option<&NSObject>) {
                post_mac_event(MacDesktopEvent::TrayAction(TrayMenuAction::OpenManager));
            }

            #[unsafe(method(onTogglePause:))]
            fn on_toggle_pause(&self, _sender: Option<&NSObject>) {
                post_mac_event(MacDesktopEvent::TrayAction(TrayMenuAction::TogglePause));
            }

            #[unsafe(method(onShowDiagnostics:))]
            fn on_show_diagnostics(&self, _sender: Option<&NSObject>) {
                post_mac_event(MacDesktopEvent::TrayAction(TrayMenuAction::ShowDiagnostics));
            }

            #[unsafe(method(onToggleOcclusion:))]
            fn on_toggle_occlusion(&self, _sender: Option<&NSObject>) {
                post_mac_event(MacDesktopEvent::TrayAction(TrayMenuAction::ToggleOcclusionPause));
            }

            #[unsafe(method(onToggleGame:))]
            fn on_toggle_game(&self, _sender: Option<&NSObject>) {
                post_mac_event(MacDesktopEvent::TrayAction(TrayMenuAction::ToggleGameSuspend));
            }

            #[unsafe(method(onReattachDesktop:))]
            fn on_reattach_desktop(&self, _sender: Option<&NSObject>) {
                post_mac_event(MacDesktopEvent::TrayAction(TrayMenuAction::ReattachDesktop));
            }

            #[unsafe(method(onQuit:))]
            fn on_quit(&self, _sender: Option<&NSObject>) {
                post_mac_event(MacDesktopEvent::TrayAction(TrayMenuAction::Quit));
            }
        }
    );

    impl MenuActionTarget {
        fn new(mtm: MainThreadMarker) -> Retained<Self> {
            let this = mtm.alloc::<Self>().set_ivars(());
            unsafe { msg_send![super(this), init] }
        }
    }

    pub(super) struct TrayHandle {
        status_item: Retained<NSStatusItem>,
        _target: Retained<MenuActionTarget>,
        header_item: Retained<NSMenuItem>,
        pause_item: Retained<NSMenuItem>,
        occlusion_item: Retained<NSMenuItem>,
        game_item: Retained<NSMenuItem>,
    }

    impl TrayHandle {
        pub(super) fn new(tooltip: &str, state: &MacTrayState) -> Result<Self, PlatformError> {
            let mtm = MainThreadMarker::new()
                .ok_or_else(|| PlatformError::new("创建 macOS 菜单栏图标必须在主线程执行"))?;
            let bar = NSStatusBar::systemStatusBar();
            let status_item = bar.statusItemWithLength(NSVariableStatusItemLength);

            if let Some(button) = status_item.button(mtm) {
                let data = NSData::with_bytes(MENUBAR_TEMPLATE_PNG);
                if let Some(img) = NSImage::initWithData(NSImage::alloc(), &data) {
                    img.setSize(NSSize::new(18.0, 18.0));
                    img.setTemplate(true);
                    button.setImage(Some(&img));
                } else {
                    button.setTitle(&NSString::from_str("DW"));
                }
                button.setToolTip(Some(&NSString::from_str(tooltip)));
            }

            let target = MenuActionTarget::new(mtm);
            let menu = NSMenu::new(mtm);
            menu.setAutoenablesItems(false);

            let header_item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str("DozeWall · 运行中"),
                    None,
                    &NSString::from_str(""),
                )
            };
            header_item.setEnabled(false);
            menu.addItem(&header_item);
            menu.addItem(&NSMenuItem::separatorItem(mtm));

            let add_action = |title: &str, action: objc2::runtime::Sel| -> Retained<NSMenuItem> {
                let item = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        mtm.alloc(),
                        &NSString::from_str(title),
                        Some(action),
                        &NSString::from_str(""),
                    )
                };
                unsafe { item.setTarget(Some(&target)) };
                menu.addItem(&item);
                item
            };

            let _open_item = add_action("打开壁纸管理中心...", sel!(onOpenManager:));
            let pause_item = add_action("暂停动态壁纸", sel!(onTogglePause:));
            let _diag_item = add_action("查看实时内存体检...", sel!(onShowDiagnostics:));
            menu.addItem(&NSMenuItem::separatorItem(mtm));

            let occlusion_item = add_action("窗口遮挡桌面时自动暂停", sel!(onToggleOcclusion:));
            let game_item = add_action("全屏应用与锁屏时释放资源", sel!(onToggleGame:));
            let _reattach_item = add_action("重新校准桌面壁纸层", sel!(onReattachDesktop:));
            menu.addItem(&NSMenuItem::separatorItem(mtm));

            let _quit_item = add_action("退出 DozeWall 并恢复原桌面", sel!(onQuit:));

            status_item.setMenu(Some(&menu));

            let handle = Self {
                status_item,
                _target: target,
                header_item,
                pause_item,
                occlusion_item,
                game_item,
            };
            handle.update_menu_state(state);
            Ok(handle)
        }

        pub(super) fn update_tooltip(&self, tooltip: &str) {
            if let Some(mtm) = MainThreadMarker::new()
                && let Some(button) = self.status_item.button(mtm)
            {
                button.setToolTip(Some(&NSString::from_str(tooltip)));
            }
        }

        pub(super) fn update_menu_state(&self, state: &MacTrayState) {
            let title = if state.memory_badge.is_empty() {
                format!("DozeWall {} · {}", state.version_label, state.status_label)
            } else {
                format!(
                    "DozeWall {} · {} ({})",
                    state.version_label, state.status_label, state.memory_badge
                )
            };
            self.header_item.setTitle(&NSString::from_str(&title));
            self.pause_item.setTitle(&NSString::from_str(
                if state.is_manual_paused {
                    "恢复动态壁纸播放"
                } else {
                    "暂停动态壁纸"
                },
            ));
            self.occlusion_item.setState(if state.pause_on_occluded {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
            self.game_item.setState(if state.release_on_game {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
        }
    }

    impl Drop for TrayHandle {
        fn drop(&mut self) {
            let bar = NSStatusBar::systemStatusBar();
            bar.removeStatusItem(&self.status_item);
        }
    }

    pub(super) fn show_alert(title: &str, body: &str, is_error: bool) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);

        let alert = NSAlert::new(mtm);
        alert.setAlertStyle(if is_error {
            NSAlertStyle::Critical
        } else {
            NSAlertStyle::Informational
        });
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(body));
        alert.addButtonWithTitle(&NSString::from_str("确定"));
        alert.runModal();
    }
}
