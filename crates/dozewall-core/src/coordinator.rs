use std::collections::HashMap;

use crate::ipc::{DaemonResponse, DisplayStatusSnapshot, UiToDaemonCommand};
use crate::model::{
    DisplayEnvironment, DisplayId, DisplayInfo, FailureStep, OperationError, PowerPolicy,
    RenderState, ResourceState, SystemEnvironment, WallpaperAsset, WallpaperKind,
};
use crate::traits::{DesktopLayerHost, EnvironmentProbe, PlatformError, WallpaperRenderer};

/// 单屏自动恢复的最大重试次数（达到上限后停止自动重试，防止损坏文件持续消耗 CPU）。
pub const MAX_AUTO_RETRIES: u32 = 3;

/// 根据策略与当前环境计算某块显示器上的壁纸应处于哪一级运行状态（纯函数，无副作用）。
pub fn decide_render_state(
    asset: &WallpaperAsset,
    policy: PowerPolicy,
    system_env: SystemEnvironment,
    display_env: DisplayEnvironment,
) -> RenderState {
    // 1. 锁屏或显示器息屏时，一律进入深度休眠释放显存与承载窗口
    if system_env.is_session_locked_or_display_off {
        return RenderState::SuspendedZeroVram;
    }

    // 2. 全屏独占游戏运行时，若开启释放显存策略，进入深度休眠让出全部显卡资源并卸载窗口
    if policy.release_vram_on_fullscreen_game && display_env.has_fullscreen_game {
        return RenderState::SuspendedZeroVram;
    }

    // 3. 静态图片本身没有持续解码消耗，只要未进入深度休眠即可保持静态帧与承载窗口驻留
    if matches!(asset.kind, WallpaperKind::StaticImage) {
        return RenderState::PausedKeepFrame;
    }

    // 4. 动态视频：处于电池省电模式或该显示器被最大化窗口遮挡时，暂停解码保留当前帧
    if (policy.pause_on_battery_saver && system_env.is_battery_saver_active)
        || (policy.pause_when_occluded && display_env.is_occluded)
    {
        return RenderState::PausedKeepFrame;
    }

    RenderState::Playing
}

/// 每块物理设备的独立三类状态槽位（按稳定硬件 `DisplayId` 索引，不随主屏或坐标序号移动）。
struct ScreenSlot {
    /// 用户配置：用户希望这块设备显示什么。
    desired_wallpaper: WallpaperAsset,
    /// 实际画面：此刻屏幕上真正绑定的壁纸资源（无画面时为 `None`）。
    active_wallpaper: Option<WallpaperAsset>,
    /// 上一次成功渲染 `active_wallpaper` 时的物理屏幕像素宽高（用于布局变化时判断是否需要重新解码）。
    rendered_resolution: Option<(u32, u32)>,
    /// 目标运行状态：当前环境策略下的期望运行级别。
    target_state: RenderState,
    /// 实际资源状态：画面是否可用、是否已释放或失败待重试。
    resource_state: ResourceState,
    /// 最近一次操作或恢复失败详情（成功后自动清零）。
    last_error: Option<OperationError>,
    /// 当前连续自动恢复已重试次数。
    retry_count: u32,
    /// 距离下一次自动恢复尝试还需等待的巡检冷却轮数（指数退避：1 -> 2 -> 4）。
    cooldown_ticks_remaining: u32,
}

impl ScreenSlot {
    fn mark_failed(&mut self, step: FailureStep, reason: String) {
        let error = OperationError { step, reason };
        let exhausted = self.retry_count >= MAX_AUTO_RETRIES;
        // 指数退避冷却：首次失败等待 1 轮，第 1 次重试失败等待 2 轮，第 2 次重试失败等待 4 轮
        self.cooldown_ticks_remaining = if exhausted {
            0
        } else {
            1u32 << self.retry_count
        };
        self.resource_state = ResourceState::Failed {
            error: error.clone(),
            retry_count: self.retry_count,
            retries_exhausted: exhausted,
        };
        self.last_error = Some(error);
    }

    fn reset_retry_budget(&mut self) {
        self.retry_count = 0;
        self.cooldown_ticks_remaining = 0;
    }
}

/// 跨平台壁纸核心调度器：协调桌面宿主、硬件渲染器与环境探测器，按硬件设备身份独立维护每屏生命周期。
pub struct WallpaperCoordinator<H, R, P> {
    host: H,
    renderer: R,
    probe: P,
    policy: PowerPolicy,
    slots: HashMap<DisplayId, ScreenSlot>,
}

impl<H, R, P> WallpaperCoordinator<H, R, P>
where
    H: DesktopLayerHost,
    R: WallpaperRenderer,
    P: EnvironmentProbe,
{
    pub fn new(host: H, renderer: R, probe: P, policy: PowerPolicy) -> Self {
        Self {
            host,
            renderer,
            probe,
            policy,
            slots: HashMap::new(),
        }
    }

    /// 获取底层桌面宿主只读引用（用于查询当前生效的平台桌面挂载模式等诊断信息）。
    pub fn host(&self) -> &H {
        &self.host
    }

    /// 处理来自托盘菜单或独立管理界面的控制指令。
    pub fn handle_command(&mut self, command: UiToDaemonCommand) -> DaemonResponse {
        match command {
            UiToDaemonCommand::QueryStatus => match self.collect_status() {
                Ok((displays, offline_configured_displays)) => DaemonResponse::Status {
                    displays,
                    offline_configured_displays,
                    policy: self.policy,
                },
                Err(err) => DaemonResponse::Error {
                    reason: err.to_string(),
                },
            },
            UiToDaemonCommand::SetWallpaper { display_id, asset } => {
                match self.assign_wallpaper(display_id, asset) {
                    Ok(()) => DaemonResponse::Ack,
                    Err(err) => DaemonResponse::Error {
                        reason: err.to_string(),
                    },
                }
            }
            UiToDaemonCommand::ClearWallpaper { display_id } => {
                match self.remove_wallpaper(&display_id) {
                    Ok(()) => DaemonResponse::Ack,
                    Err(err) => DaemonResponse::Error {
                        reason: err.to_string(),
                    },
                }
            }
            UiToDaemonCommand::UpdatePowerPolicy(new_policy) => {
                self.policy = new_policy;
                if let Err(err) = self.refresh_environment_states() {
                    return DaemonResponse::Error {
                        reason: err.to_string(),
                    };
                }
                DaemonResponse::Ack
            }
            UiToDaemonCommand::ShutdownDaemon => match self.shutdown() {
                Ok(()) => DaemonResponse::Ack,
                Err(err) => DaemonResponse::Error {
                    reason: err.to_string(),
                },
            },
        }
    }

    /// 当桌面外壳进程重启（如 Windows `explorer.exe` 重启收到 `TaskbarCreated`）时调用：
    /// 旧桌面容器已整体换代，先统一标记旧窗口资源失效，再逐屏独立重建（单屏失败绝不阻断其他屏幕）。
    pub fn on_shell_restarted(&mut self) -> Result<(), PlatformError> {
        if self.slots.is_empty() {
            return Ok(());
        }

        let _ = self.host.detach_all();
        for (id, slot) in &mut self.slots {
            let _ = self.renderer.clear_display(id);
            slot.active_wallpaper = None;
            slot.rendered_resolution = None;
            slot.resource_state = ResourceState::Released;
            slot.reset_retry_budget();
        }

        self.reconcile_online_displays(false)
    }

    /// 当显示器拓扑、主副屏设置、分辨率变化或插拔扩展坞（如收到 `WM_DISPLAYCHANGE`）时调用：
    /// - 离线屏幕：卸载单屏残留窗口并保留用户配置，不被其他屏幕继承；
    /// - 仍在线且窗口有效、分辨率未变的屏幕：仅校准窗口新坐标，不重复解码加载；
    /// - 新重连上线或分辨率改变的屏幕：独立建立窗口并加载壁纸。
    pub fn on_display_layout_changed(&mut self) -> Result<(), PlatformError> {
        if self.slots.is_empty() {
            return Ok(());
        }

        let displays = self.host.list_displays()?;
        let online_map: HashMap<&DisplayId, &DisplayInfo> =
            displays.iter().map(|d| (&d.id, d)).collect();

        // 1. 清理刚离线的设备资源，但保留其 desired_wallpaper 配置以便重连后自动恢复
        let configured_ids: Vec<DisplayId> = self.slots.keys().cloned().collect();
        for id in configured_ids {
            if !online_map.contains_key(&id) {
                let _ = self.renderer.clear_display(&id);
                let _ = self.host.detach_display(&id);
                if let Some(slot) = self.slots.get_mut(&id) {
                    slot.active_wallpaper = None;
                    slot.rendered_resolution = None;
                    slot.resource_state = ResourceState::Released;
                    slot.reset_retry_budget();
                }
            }
        }

        // 2. 对在线屏幕重置重试预算（设备拓扑变化属于新恢复契机）并逐屏对账
        for display in &displays {
            if let Some(slot) = self.slots.get_mut(&display.id) {
                slot.reset_retry_budget();
            }
        }

        self.reconcile_with_display_list(&displays, false)
    }

    /// 环境巡检：检查窗口存活健康度、遮挡与省电状态，驱动休眠释放、唤醒重建与失败屏幕的退避重试。
    pub fn refresh_environment_states(&mut self) -> Result<(), PlatformError> {
        if self.slots.is_empty() {
            return Ok(());
        }
        self.reconcile_online_displays(true)
    }

    fn reconcile_online_displays(&mut self, honor_retry_backoff: bool) -> Result<(), PlatformError> {
        let displays = self.host.list_displays()?;
        self.reconcile_with_display_list(&displays, honor_retry_backoff)
    }

    fn reconcile_with_display_list(
        &mut self,
        displays: &[DisplayInfo],
        honor_retry_backoff: bool,
    ) -> Result<(), PlatformError> {
        let system_env = match self.probe.sample_system_environment() {
            Ok(env) => env,
            Err(err) => {
                for display in displays {
                    if let Some(slot) = self.slots.get_mut(&display.id) {
                        slot.last_error = Some(OperationError {
                            step: FailureStep::ProbeEnvironment,
                            reason: err.to_string(),
                        });
                    }
                }
                return Err(err);
            }
        };

        let mut errors: Vec<String> = Vec::new();

        for display in displays {
            if !self.slots.contains_key(&display.id) {
                continue;
            }
            if let Err(err) =
                self.reconcile_single_display(display, system_env, honor_retry_backoff)
            {
                errors.push(format!("显示器 [{}]: {}", display.id, err));
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(PlatformError::new(errors.join("; ")))
        }
    }

    fn reconcile_single_display(
        &mut self,
        display: &DisplayInfo,
        system_env: SystemEnvironment,
        honor_retry_backoff: bool,
    ) -> Result<(), PlatformError> {
        // 1. 检测原有桌面承载窗口是否意外失效：若已失效，立即将实际资源状态置为不可用（Released）
        let host_alive = self.host.is_host_valid(&display.id);
        if !host_alive
            && let Some(slot) = self.slots.get_mut(&display.id)
            && slot.resource_state == ResourceState::Ready
        {
            let _ = self.renderer.clear_display(&display.id);
            slot.active_wallpaper = None;
            slot.rendered_resolution = None;
            slot.resource_state = ResourceState::Released;
            slot.reset_retry_budget();
        }

        // 2. 采样该屏幕遮挡与全屏游戏状态
        let display_env = match self.probe.sample_display_environment(display) {
            Ok(env) => env,
            Err(err) => {
                if let Some(slot) = self.slots.get_mut(&display.id) {
                    if slot.active_wallpaper.is_some() && slot.resource_state == ResourceState::Ready
                    {
                        slot.last_error = Some(OperationError {
                            step: FailureStep::ProbeEnvironment,
                            reason: err.to_string(),
                        });
                    } else {
                        slot.mark_failed(FailureStep::ProbeEnvironment, err.to_string());
                    }
                }
                return Err(err);
            }
        };

        let (desired, prev_target, res_state, same_active, same_resolution) = {
            let slot = self.slots.get_mut(&display.id).expect("slot checked");
            let next_target =
                decide_render_state(&slot.desired_wallpaper, self.policy, system_env, display_env);
            let prev = slot.target_state;
            slot.target_state = next_target;

            (
                slot.desired_wallpaper.clone(),
                prev,
                slot.resource_state.clone(),
                slot.active_wallpaper.as_ref() == Some(&slot.desired_wallpaper),
                slot.rendered_resolution == Some((display.bounds.width, display.bounds.height)),
            )
        };

        let next_target = self
            .slots
            .get(&display.id)
            .expect("slot checked")
            .target_state;

        // 3. 目标为深度休眠：释放媒体缓冲并销毁单屏承载窗口以露出系统底图（不留黑窗）
        if next_target == RenderState::SuspendedZeroVram {
            let need_release = res_state != ResourceState::Released || host_alive;
            if !need_release {
                return Ok(());
            }
            return self.suspend_display_to_zero_vram(&display.id);
        }

        // 4. 目标需要显示画面（Playing 或 PausedKeepFrame）
        if res_state == ResourceState::Ready && same_active && same_resolution && host_alive {
            // 画面与分辨率均有效：仅校准宿主窗口坐标（应对主副屏切换或平移），并在状态变化时切换运行态，绝不重复解码
            if let Err(err) = self.host.ensure_host_ready(display) {
                if let Some(slot) = self.slots.get_mut(&display.id) {
                    slot.last_error = Some(OperationError {
                        step: FailureStep::EnsureHost,
                        reason: err.to_string(),
                    });
                }
                return Err(err);
            }

            if next_target != prev_target
                && let Err(err) = self.renderer.apply_render_state(&display.id, next_target)
            {
                if let Some(slot) = self.slots.get_mut(&display.id) {
                    slot.mark_failed(FailureStep::ApplyState, err.to_string());
                }
                return Err(err);
            }
            return Ok(());
        }

        // 5. 若此前处于失败状态，执行指数退避冷却与最大重试次数检查
        if let ResourceState::Failed {
            retries_exhausted, ..
        } = res_state
        {
            if retries_exhausted {
                return Ok(());
            }
            if honor_retry_backoff {
                let slot = self.slots.get_mut(&display.id).expect("slot checked");
                if slot.cooldown_ticks_remaining > 0 {
                    slot.cooldown_ticks_remaining -= 1;
                    return Ok(());
                }
                slot.retry_count += 1;
            }
        }

        // 6. 建立宿主窗口 -> 装载媒体画面 -> 应用目标运行状态
        self.establish_display_presentation(display, &desired, next_target)
    }

    fn assign_wallpaper(
        &mut self,
        display_id: DisplayId,
        new_asset: WallpaperAsset,
    ) -> Result<(), PlatformError> {
        let displays = self.host.list_displays()?;
        let display = displays
            .iter()
            .find(|d| d.id == display_id)
            .ok_or_else(|| PlatformError::new(format!("未找到目标显示器: {display_id}")))?;

        // 1. 前置检查环境（零副作用，若失败绝不破坏当前已显示的旧画面）
        let system_env = match self.probe.sample_system_environment() {
            Ok(env) => env,
            Err(err) => {
                self.record_assign_precheck_failure(
                    &display_id,
                    &new_asset,
                    FailureStep::ProbeEnvironment,
                    err.to_string(),
                );
                return Err(err);
            }
        };
        let display_env = match self.probe.sample_display_environment(display) {
            Ok(env) => env,
            Err(err) => {
                self.record_assign_precheck_failure(
                    &display_id,
                    &new_asset,
                    FailureStep::ProbeEnvironment,
                    err.to_string(),
                );
                return Err(err);
            }
        };

        let target_state = decide_render_state(&new_asset, self.policy, system_env, display_env);

        // 2. 若当前处于锁屏或全屏游戏（深度休眠）：只记录待应用的配置并释放旧资源，绝不触发新图片解码
        if target_state == RenderState::SuspendedZeroVram {
            if self.slots.contains_key(&display_id) || self.host.is_host_valid(&display_id) {
                if let Err(err) = self.renderer.clear_display(&display_id) {
                    self.record_release_failure(&display_id, Some(new_asset), err.to_string());
                    return Err(err);
                }
                if let Err(err) = self.host.detach_display(&display_id) {
                    if let Some(slot) = self.slots.get_mut(&display_id) {
                        slot.active_wallpaper = None;
                        slot.rendered_resolution = None;
                    }
                    self.record_release_failure(&display_id, Some(new_asset), err.to_string());
                    return Err(err);
                }
            }

            self.slots.insert(
                display_id,
                ScreenSlot {
                    desired_wallpaper: new_asset,
                    active_wallpaper: None,
                    rendered_resolution: None,
                    target_state: RenderState::SuspendedZeroVram,
                    resource_state: ResourceState::Released,
                    last_error: None,
                    retry_count: 0,
                    cooldown_ticks_remaining: 0,
                },
            );
            return Ok(());
        }

        // 3. 当前需要立即显示：先确保承载窗口就绪，准备好新画面后再替换记录
        if let Err(err) = self.host.ensure_host_ready(display) {
            self.record_assign_precheck_failure(
                &display_id,
                &new_asset,
                FailureStep::EnsureHost,
                err.to_string(),
            );
            return Err(err);
        }

        if let Err(err) = self.renderer.load_wallpaper(&display_id, &new_asset) {
            let host_still_valid = self.host.is_host_valid(&display_id);
            let has_intact_old_picture = host_still_valid
                && self
                    .slots
                    .get(&display_id)
                    .is_some_and(|s| s.active_wallpaper.is_some() && s.resource_state == ResourceState::Ready);

            if has_intact_old_picture {
                // 新资源解码失败但旧画面完好保留在窗口上：保持原配置与原 active_wallpaper，仅记录失败原因
                if let Some(slot) = self.slots.get_mut(&display_id) {
                    slot.last_error = Some(OperationError {
                        step: FailureStep::LoadMedia,
                        reason: err.to_string(),
                    });
                }
            } else {
                // 原本无旧画面：销毁刚建出的空白承载窗口（避免留下黑框），并记录失败槽位
                let _ = self.host.detach_display(&display_id);
                let mut failed_slot = ScreenSlot {
                    desired_wallpaper: new_asset,
                    active_wallpaper: None,
                    rendered_resolution: None,
                    target_state,
                    resource_state: ResourceState::Released,
                    last_error: None,
                    retry_count: 0,
                    cooldown_ticks_remaining: 0,
                };
                failed_slot.mark_failed(FailureStep::LoadMedia, err.to_string());
                self.slots.insert(display_id, failed_slot);
            }
            return Err(err);
        }

        // 4. 新画面已成功绑定上屏：立即同步更新 desired_wallpaper 与 active_wallpaper，保证画面与记录一致
        let resolution = (display.bounds.width, display.bounds.height);
        if let Err(err) = self.renderer.apply_render_state(&display_id, target_state) {
            let mut partial_slot = ScreenSlot {
                desired_wallpaper: new_asset.clone(),
                active_wallpaper: Some(new_asset),
                rendered_resolution: Some(resolution),
                target_state,
                resource_state: ResourceState::Released,
                last_error: None,
                retry_count: 0,
                cooldown_ticks_remaining: 0,
            };
            partial_slot.mark_failed(FailureStep::ApplyState, err.to_string());
            self.slots.insert(display_id, partial_slot);
            return Err(err);
        }

        self.slots.insert(
            display_id,
            ScreenSlot {
                desired_wallpaper: new_asset.clone(),
                active_wallpaper: Some(new_asset),
                rendered_resolution: Some(resolution),
                target_state,
                resource_state: ResourceState::Ready,
                last_error: None,
                retry_count: 0,
                cooldown_ticks_remaining: 0,
            },
        );
        Ok(())
    }

    fn establish_display_presentation(
        &mut self,
        display: &DisplayInfo,
        desired: &WallpaperAsset,
        target_state: RenderState,
    ) -> Result<(), PlatformError> {
        if let Err(err) = self.host.ensure_host_ready(display) {
            if let Some(slot) = self.slots.get_mut(&display.id) {
                if !self.host.is_host_valid(&display.id) {
                    slot.active_wallpaper = None;
                    slot.rendered_resolution = None;
                }
                slot.mark_failed(FailureStep::EnsureHost, err.to_string());
            }
            return Err(err);
        }

        if let Err(err) = self.renderer.load_wallpaper(&display.id, desired) {
            let has_old = self
                .slots
                .get(&display.id)
                .is_some_and(|s| s.active_wallpaper.is_some());
            if !has_old {
                // 恢复加载失败且无旧画面时，立即卸载空窗口避免黑框遮挡系统底图
                let _ = self.host.detach_display(&display.id);
            }
            if let Some(slot) = self.slots.get_mut(&display.id) {
                slot.mark_failed(FailureStep::LoadMedia, err.to_string());
            }
            return Err(err);
        }

        // 新画面已装载上屏
        if let Some(slot) = self.slots.get_mut(&display.id) {
            slot.active_wallpaper = Some(desired.clone());
            slot.rendered_resolution = Some((display.bounds.width, display.bounds.height));
        }

        if let Err(err) = self.renderer.apply_render_state(&display.id, target_state) {
            if let Some(slot) = self.slots.get_mut(&display.id) {
                slot.mark_failed(FailureStep::ApplyState, err.to_string());
            }
            return Err(err);
        }

        if let Some(slot) = self.slots.get_mut(&display.id) {
            slot.resource_state = ResourceState::Ready;
            slot.last_error = None;
            slot.reset_retry_budget();
        }
        Ok(())
    }

    fn suspend_display_to_zero_vram(&mut self, display_id: &DisplayId) -> Result<(), PlatformError> {
        if let Err(err) = self.renderer.clear_display(display_id) {
            self.record_release_failure(display_id, None, err.to_string());
            return Err(err);
        }

        if let Some(slot) = self.slots.get_mut(display_id) {
            slot.active_wallpaper = None;
            slot.rendered_resolution = None;
        }

        if let Err(err) = self.host.detach_display(display_id) {
            self.record_release_failure(display_id, None, err.to_string());
            return Err(err);
        }

        if let Some(slot) = self.slots.get_mut(display_id) {
            slot.resource_state = ResourceState::Released;
            slot.last_error = None;
            slot.reset_retry_budget();
        }
        Ok(())
    }

    fn remove_wallpaper(&mut self, display_id: &DisplayId) -> Result<(), PlatformError> {
        // 先释放媒体资源、再销毁单屏承载窗口；全部成功后才移除分配记录
        if let Err(err) = self.renderer.clear_display(display_id) {
            self.record_release_failure(display_id, None, err.to_string());
            return Err(err);
        }

        if let Some(slot) = self.slots.get_mut(display_id) {
            slot.active_wallpaper = None;
            slot.rendered_resolution = None;
        }

        if let Err(err) = self.host.detach_display(display_id) {
            self.record_release_failure(display_id, None, err.to_string());
            return Err(err);
        }

        self.slots.remove(display_id);
        Ok(())
    }

    fn record_assign_precheck_failure(
        &mut self,
        display_id: &DisplayId,
        attempted_asset: &WallpaperAsset,
        step: FailureStep,
        reason: String,
    ) {
        let host_alive = self.host.is_host_valid(display_id);
        if let Some(existing) = self.slots.get_mut(display_id) {
            if existing.active_wallpaper.is_some()
                && existing.resource_state == ResourceState::Ready
                && host_alive
            {
                // 旧画面完好保留，只记录最近一次尝试失败的原因
                existing.last_error = Some(OperationError { step, reason });
                return;
            }
            if !host_alive {
                existing.active_wallpaper = None;
                existing.rendered_resolution = None;
            }
            existing.desired_wallpaper = attempted_asset.clone();
            existing.mark_failed(step, reason);
        } else {
            let mut slot = ScreenSlot {
                desired_wallpaper: attempted_asset.clone(),
                active_wallpaper: None,
                rendered_resolution: None,
                target_state: RenderState::SuspendedZeroVram,
                resource_state: ResourceState::Released,
                last_error: None,
                retry_count: 0,
                cooldown_ticks_remaining: 0,
            };
            slot.mark_failed(step, reason);
            self.slots.insert(display_id.clone(), slot);
        }
    }

    fn record_release_failure(
        &mut self,
        display_id: &DisplayId,
        updated_desired: Option<WallpaperAsset>,
        reason: String,
    ) {
        if let Some(slot) = self.slots.get_mut(display_id) {
            if let Some(new_desired) = updated_desired {
                slot.desired_wallpaper = new_desired;
            }
            slot.mark_failed(FailureStep::ReleaseResource, reason);
        }
    }

    fn collect_status(
        &self,
    ) -> Result<(Vec<DisplayStatusSnapshot>, Vec<DisplayId>), PlatformError> {
        let displays = self.host.list_displays()?;
        let online_ids: std::collections::HashSet<&DisplayId> =
            displays.iter().map(|d| &d.id).collect();

        let mut offline_configured: Vec<DisplayId> = self
            .slots
            .keys()
            .filter(|id| !online_ids.contains(id))
            .cloned()
            .collect();
        offline_configured.sort();

        let snapshots = displays
            .into_iter()
            .map(|display| {
                if let Some(slot) = self.slots.get(&display.id) {
                    let host_alive = self.host.is_host_valid(&display.id);
                    let effective_active = if host_alive {
                        slot.active_wallpaper.clone()
                    } else {
                        None
                    };
                    let effective_resource =
                        if !host_alive && slot.resource_state == ResourceState::Ready {
                            ResourceState::Released
                        } else {
                            slot.resource_state.clone()
                        };

                    DisplayStatusSnapshot {
                        display,
                        desired_wallpaper: Some(slot.desired_wallpaper.clone()),
                        active_wallpaper: effective_active,
                        target_state: slot.target_state,
                        resource_state: effective_resource,
                        last_error: slot.last_error.clone(),
                    }
                } else {
                    DisplayStatusSnapshot {
                        display,
                        desired_wallpaper: None,
                        active_wallpaper: None,
                        target_state: RenderState::SuspendedZeroVram,
                        resource_state: ResourceState::Released,
                        last_error: None,
                    }
                }
            })
            .collect();

        Ok((snapshots, offline_configured))
    }

    fn shutdown(&mut self) -> Result<(), PlatformError> {
        let mut errors: Vec<String> = Vec::new();
        let active_ids: Vec<DisplayId> = self.slots.keys().cloned().collect();
        for id in active_ids {
            if let Err(err) = self.renderer.clear_display(&id) {
                errors.push(format!("释放屏幕 [{id}] 渲染资源失败: {err}"));
            } else if let Some(slot) = self.slots.get_mut(&id) {
                slot.active_wallpaper = None;
                slot.rendered_resolution = None;
                slot.resource_state = ResourceState::Released;
            }
        }
        if let Err(err) = self.host.detach_all() {
            errors.push(format!("卸载全部桌面窗口失败: {err}"));
        }
        if errors.is_empty() {
            self.slots.clear();
            Ok(())
        } else {
            Err(PlatformError::new(errors.join("; ")))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::path::PathBuf;

    use super::*;
    use crate::model::{DisplayBounds, ScaleMode};

    #[derive(Default)]
    struct FakeHost {
        displays: Vec<DisplayInfo>,
        mounted_windows: HashMap<DisplayId, DisplayBounds>,
        fail_next_ensure_for: HashSet<DisplayId>,
        fail_next_detach_for: HashSet<DisplayId>,
    }

    impl DesktopLayerHost for FakeHost {
        fn list_displays(&self) -> Result<Vec<DisplayInfo>, PlatformError> {
            Ok(self.displays.clone())
        }

        fn is_host_valid(&self, display_id: &DisplayId) -> bool {
            self.mounted_windows.contains_key(display_id)
        }

        fn ensure_host_ready(&mut self, display: &DisplayInfo) -> Result<(), PlatformError> {
            if self.fail_next_ensure_for.remove(&display.id) {
                return Err(PlatformError::new("模拟创建或定位承载窗口失败"));
            }
            self.mounted_windows
                .insert(display.id.clone(), display.bounds);
            Ok(())
        }

        fn detach_display(&mut self, display_id: &DisplayId) -> Result<(), PlatformError> {
            if self.fail_next_detach_for.remove(display_id) {
                return Err(PlatformError::new("模拟销毁单屏承载窗口失败"));
            }
            self.mounted_windows.remove(display_id);
            Ok(())
        }

        fn detach_all(&mut self) -> Result<(), PlatformError> {
            self.mounted_windows.clear();
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakeRenderer {
        displayed_assets: HashMap<DisplayId, WallpaperAsset>,
        states: HashMap<DisplayId, RenderState>,
        load_counts: HashMap<DisplayId, usize>,
        fail_next_load_for: HashSet<DisplayId>,
        always_fail_load_for: HashSet<DisplayId>,
        fail_next_apply_for: HashSet<DisplayId>,
        fail_next_clear_for: HashSet<DisplayId>,
    }

    impl WallpaperRenderer for FakeRenderer {
        fn load_wallpaper(
            &mut self,
            display_id: &DisplayId,
            asset: &WallpaperAsset,
        ) -> Result<(), PlatformError> {
            *self.load_counts.entry(display_id.clone()).or_insert(0) += 1;
            if self.always_fail_load_for.contains(display_id)
                || self.fail_next_load_for.remove(display_id)
            {
                // 遵循契约：解码/准备失败时不覆盖该屏幕原本已绑定的旧画面
                return Err(PlatformError::new("模拟解码或加载媒体资源失败"));
            }
            self.displayed_assets
                .insert(display_id.clone(), asset.clone());
            Ok(())
        }

        fn apply_render_state(
            &mut self,
            display_id: &DisplayId,
            state: RenderState,
        ) -> Result<(), PlatformError> {
            if self.fail_next_apply_for.remove(display_id) {
                return Err(PlatformError::new("模拟切换渲染状态失败"));
            }
            self.states.insert(display_id.clone(), state);
            Ok(())
        }

        fn clear_display(&mut self, display_id: &DisplayId) -> Result<(), PlatformError> {
            if self.fail_next_clear_for.remove(display_id) {
                return Err(PlatformError::new("模拟释放媒体资源失败"));
            }
            self.displayed_assets.remove(display_id);
            self.states.remove(display_id);
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakeProbe {
        sys_env: SystemEnvironment,
        per_display: HashMap<DisplayId, DisplayEnvironment>,
        fail_next_sys_probe: bool,
        fail_next_display_probe_for: HashSet<DisplayId>,
    }

    impl EnvironmentProbe for FakeProbe {
        fn sample_system_environment(&mut self) -> Result<SystemEnvironment, PlatformError> {
            if self.fail_next_sys_probe {
                self.fail_next_sys_probe = false;
                return Err(PlatformError::new("模拟系统电源与锁屏探测失败"));
            }
            Ok(self.sys_env)
        }

        fn sample_display_environment(
            &mut self,
            display: &DisplayInfo,
        ) -> Result<DisplayEnvironment, PlatformError> {
            if self.fail_next_display_probe_for.remove(&display.id) {
                return Err(PlatformError::new("模拟单屏遮挡探测失败"));
            }
            Ok(self
                .per_display
                .get(&display.id)
                .copied()
                .unwrap_or_default())
        }
    }

    fn make_display(
        hw_id: &str,
        index: u32,
        x: i32,
        width: u32,
        height: u32,
        is_primary: bool,
    ) -> DisplayInfo {
        DisplayInfo {
            id: DisplayId::new(hw_id),
            display_index: index,
            name: hw_id.to_string(),
            bounds: DisplayBounds {
                x,
                y: 0,
                width,
                height,
            },
            is_primary,
            identity_reliable: true,
        }
    }

    fn image_asset(name: &str) -> WallpaperAsset {
        WallpaperAsset {
            path: PathBuf::from(name),
            kind: WallpaperKind::StaticImage,
            scale_mode: ScaleMode::Fill,
        }
    }

    fn video_asset(name: &str) -> WallpaperAsset {
        WallpaperAsset {
            path: PathBuf::from(name),
            kind: WallpaperKind::Video { volume_percent: 0 },
            scale_mode: ScaleMode::Fill,
        }
    }

    fn query_snapshot(
        coordinator: &mut WallpaperCoordinator<FakeHost, FakeRenderer, FakeProbe>,
        id: &DisplayId,
    ) -> DisplayStatusSnapshot {
        match coordinator.handle_command(UiToDaemonCommand::QueryStatus) {
            DaemonResponse::Status { displays, .. } => displays
                .into_iter()
                .find(|s| &s.display.id == id)
                .expect("snapshot must exist"),
            other => panic!("expected Status response, got {other:?}"),
        }
    }

    #[test]
    fn p0_1_switching_primary_and_coordinates_preserves_device_wallpapers() {
        let dev_a = DisplayId::new("win-path:dell-a");
        let dev_b = DisplayId::new("win-path:lg-b");

        let host = FakeHost {
            displays: vec![
                make_display("win-path:dell-a", 1, 0, 2560, 1440, true),
                make_display("win-path:lg-b", 2, 2560, 1920, 1080, false),
            ],
            ..Default::default()
        };

        let mut coordinator = WallpaperCoordinator::new(
            host,
            FakeRenderer::default(),
            FakeProbe::default(),
            PowerPolicy::default(),
        );

        assert_eq!(
            coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
                display_id: dev_a.clone(),
                asset: image_asset("a.png"),
            }),
            DaemonResponse::Ack
        );
        assert_eq!(
            coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
                display_id: dev_b.clone(),
                asset: image_asset("b.png"),
            }),
            DaemonResponse::Ack
        );

        // 将 B 切换为主屏（展示编号变为 1，坐标变为 0），A 变为副屏（展示编号变为 2，坐标移到右侧）
        coordinator.host.displays = vec![
            make_display("win-path:lg-b", 1, 0, 1920, 1080, true),
            make_display("win-path:dell-a", 2, 1920, 2560, 1440, false),
        ];

        // 1) 布局变化：保留已有窗口与位图，仅更新坐标，不重复解码
        coordinator.on_display_layout_changed().unwrap();
        assert_eq!(
            coordinator.renderer.displayed_assets.get(&dev_a),
            Some(&image_asset("a.png"))
        );
        assert_eq!(
            coordinator.renderer.displayed_assets.get(&dev_b),
            Some(&image_asset("b.png"))
        );
        assert_eq!(coordinator.renderer.load_counts.get(&dev_a), Some(&1));
        assert_eq!(coordinator.renderer.load_counts.get(&dev_b), Some(&1));

        // 2) 资源管理器重启：即使重建窗口，A 依然显示 a.png，B 依然显示 b.png
        coordinator.on_shell_restarted().unwrap();
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).active_wallpaper,
            Some(image_asset("a.png"))
        );
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_b).active_wallpaper,
            Some(image_asset("b.png"))
        );
    }

    #[test]
    fn p0_1_offline_device_is_not_inherited_and_restores_on_reconnect() {
        let dev_a = DisplayId::new("win-path:dell-a");
        let dev_b = DisplayId::new("win-path:lg-b");

        let host = FakeHost {
            displays: vec![
                make_display("win-path:dell-a", 1, 0, 2560, 1440, true),
                make_display("win-path:lg-b", 2, 2560, 1920, 1080, false),
            ],
            ..Default::default()
        };

        let mut coordinator = WallpaperCoordinator::new(
            host,
            FakeRenderer::default(),
            FakeProbe::default(),
            PowerPolicy::default(),
        );

        coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
            display_id: dev_a.clone(),
            asset: image_asset("a.png"),
        });
        coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
            display_id: dev_b.clone(),
            asset: image_asset("b.png"),
        });

        // 拔掉主屏 A，此时只剩 B 在线且 B 的展示编号变为 1
        coordinator.host.displays = vec![make_display("win-path:lg-b", 1, 0, 1920, 1080, true)];
        coordinator.on_display_layout_changed().unwrap();

        // A 的窗口与渲染资源已卸载，B 保持 b.png 绝不继承 a.png
        assert!(!coordinator.host.is_host_valid(&dev_a));
        assert!(!coordinator.renderer.displayed_assets.contains_key(&dev_a));
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_b).active_wallpaper,
            Some(image_asset("b.png"))
        );
        assert_eq!(coordinator.renderer.load_counts.get(&dev_b), Some(&1));

        if let DaemonResponse::Status {
            offline_configured_displays,
            ..
        } = coordinator.handle_command(UiToDaemonCommand::QueryStatus)
        {
            assert_eq!(offline_configured_displays, vec![dev_a.clone()]);
        } else {
            panic!("expected Status");
        }

        // 重新插回扩展坞，A 恢复上线 -> 自动恢复 a.png，B 全程不重复加载
        coordinator.host.displays = vec![
            make_display("win-path:lg-b", 1, 0, 1920, 1080, true),
            make_display("win-path:dell-a", 2, 1920, 2560, 1440, false),
        ];
        coordinator.on_display_layout_changed().unwrap();

        assert!(coordinator.host.is_host_valid(&dev_a));
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).active_wallpaper,
            Some(image_asset("a.png"))
        );
        assert_eq!(coordinator.renderer.load_counts.get(&dev_b), Some(&1));
    }

    #[test]
    fn p0_2_single_screen_failure_isolates_fault_and_recovers_with_backoff() {
        let dev_a = DisplayId::new("win-path:dell-a");
        let dev_b = DisplayId::new("win-path:lg-b");

        let host = FakeHost {
            displays: vec![
                make_display("win-path:dell-a", 1, 0, 1920, 1080, true),
                make_display("win-path:lg-b", 2, 1920, 1920, 1080, false),
            ],
            ..Default::default()
        };

        let mut coordinator = WallpaperCoordinator::new(
            host,
            FakeRenderer::default(),
            FakeProbe::default(),
            PowerPolicy::default(),
        );

        coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
            display_id: dev_a.clone(),
            asset: image_asset("a.png"),
        });
        coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
            display_id: dev_b.clone(),
            asset: image_asset("b.png"),
        });

        // 模拟桌面重启，同时注入屏幕 A 首次恢复加载失败
        coordinator.renderer.fail_next_load_for.insert(dev_a.clone());
        assert!(coordinator.on_shell_restarted().is_err());

        // 验收点 1：A 失败但未留黑窗，后台能查到 A 的失败原因且无实际画面；B 在本轮照常恢复成功！
        assert!(!coordinator.host.is_host_valid(&dev_a));
        let snap_a = query_snapshot(&mut coordinator, &dev_a);
        assert_eq!(snap_a.desired_wallpaper, Some(image_asset("a.png")));
        assert_eq!(snap_a.active_wallpaper, None);
        assert!(matches!(
            snap_a.resource_state,
            ResourceState::Failed {
                error: OperationError {
                    step: FailureStep::LoadMedia,
                    ..
                },
                retry_count: 0,
                retries_exhausted: false,
            }
        ));

        let snap_b = query_snapshot(&mut coordinator, &dev_b);
        assert_eq!(snap_b.active_wallpaper, Some(image_asset("b.png")));
        assert_eq!(snap_b.resource_state, ResourceState::Ready);
        assert_eq!(coordinator.renderer.load_counts.get(&dev_b), Some(&2));

        // 验收点 2：故障已解除。第 1 次环境刷新处于退避冷却期（延迟重试），第 2 次刷新 A 独立恢复，B 全程不再重复加载！
        coordinator.refresh_environment_states().unwrap();
        assert_eq!(query_snapshot(&mut coordinator, &dev_a).active_wallpaper, None);

        coordinator.refresh_environment_states().unwrap();
        let recovered_a = query_snapshot(&mut coordinator, &dev_a);
        assert_eq!(recovered_a.active_wallpaper, Some(image_asset("a.png")));
        assert_eq!(recovered_a.resource_state, ResourceState::Ready);
        assert_eq!(recovered_a.last_error, None);
        // B 的加载次数依然保持为 2，未被牵连重载
        assert_eq!(coordinator.renderer.load_counts.get(&dev_b), Some(&2));
    }

    #[test]
    fn p0_2_persistent_failure_caps_retries_and_invalid_window_auto_rebuilds() {
        let dev_a = DisplayId::new("win-path:dell-a");
        let host = FakeHost {
            displays: vec![make_display("win-path:dell-a", 1, 0, 1920, 1080, true)],
            ..Default::default()
        };

        let mut coordinator = WallpaperCoordinator::new(
            host,
            FakeRenderer::default(),
            FakeProbe::default(),
            PowerPolicy::default(),
        );

        // 持续损坏的文件：初始失败 1 次 + 自动重试最多 MAX_AUTO_RETRIES (3) 次 = 总共最多尝试 4 次
        coordinator
            .renderer
            .always_fail_load_for
            .insert(dev_a.clone());
        let _ = coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
            display_id: dev_a.clone(),
            asset: image_asset("corrupt.png"),
        });

        for _ in 0..25 {
            let _ = coordinator.refresh_environment_states();
        }

        assert_eq!(
            coordinator.renderer.load_counts.get(&dev_a),
            Some(&(1 + MAX_AUTO_RETRIES as usize))
        );
        let snap = query_snapshot(&mut coordinator, &dev_a);
        assert!(matches!(
            snap.resource_state,
            ResourceState::Failed {
                retry_count: MAX_AUTO_RETRIES,
                retries_exhausted: true,
                ..
            }
        ));

        // 换上正常图片成功后，模拟窗口意外失效（目标状态一直保持 PausedKeepFrame 未变），巡检也能发现并自动重建
        coordinator.renderer.always_fail_load_for.remove(&dev_a);
        assert_eq!(
            coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
                display_id: dev_a.clone(),
                asset: image_asset("good.png"),
            }),
            DaemonResponse::Ack
        );
        let loads_before = *coordinator.renderer.load_counts.get(&dev_a).unwrap();

        // 模拟桌面窗口意外丢失
        coordinator.host.mounted_windows.remove(&dev_a);
        assert_eq!(query_snapshot(&mut coordinator, &dev_a).active_wallpaper, None);

        coordinator.refresh_environment_states().unwrap();
        assert!(coordinator.host.is_host_valid(&dev_a));
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).active_wallpaper,
            Some(image_asset("good.png"))
        );
        assert_eq!(
            coordinator.renderer.load_counts.get(&dev_a),
            Some(&(loads_before + 1))
        );
    }

    #[test]
    fn p0_3_state_consistency_across_failures_and_lockscreen_zero_decode() {
        let dev_a = DisplayId::new("win-path:dell-a");
        let host = FakeHost {
            displays: vec![make_display("win-path:dell-a", 1, 0, 1920, 1080, true)],
            ..Default::default()
        };

        let mut coordinator = WallpaperCoordinator::new(
            host,
            FakeRenderer::default(),
            FakeProbe::default(),
            PowerPolicy::default(),
        );

        // 1) 锁屏期间设置壁纸：只保存配置，不触发任何图片解码加载
        coordinator.probe.sys_env.is_session_locked_or_display_off = true;
        assert_eq!(
            coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
                display_id: dev_a.clone(),
                asset: image_asset("lock_set.png"),
            }),
            DaemonResponse::Ack
        );
        assert_eq!(coordinator.renderer.load_counts.get(&dev_a).copied().unwrap_or(0), 0);
        let locked_snap = query_snapshot(&mut coordinator, &dev_a);
        assert_eq!(locked_snap.desired_wallpaper, Some(image_asset("lock_set.png")));
        assert_eq!(locked_snap.active_wallpaper, None);
        assert_eq!(locked_snap.resource_state, ResourceState::Released);

        // 解锁后刷新：自动完成首次加载
        coordinator.probe.sys_env.is_session_locked_or_display_off = false;
        coordinator.refresh_environment_states().unwrap();
        assert_eq!(coordinator.renderer.load_counts.get(&dev_a), Some(&1));
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).active_wallpaper,
            Some(image_asset("lock_set.png"))
        );

        // 2) 更换壁纸时【环境探测失败】：屏幕上保持原图 lock_set.png，查询结果一致且附带错误原因
        coordinator.probe.fail_next_sys_probe = true;
        assert!(matches!(
            coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
                display_id: dev_a.clone(),
                asset: image_asset("new1.png"),
            }),
            DaemonResponse::Error { .. }
        ));
        let snap_env_fail = query_snapshot(&mut coordinator, &dev_a);
        assert_eq!(
            snap_env_fail.active_wallpaper,
            Some(image_asset("lock_set.png"))
        );
        assert_eq!(
            snap_env_fail.last_error.as_ref().map(|e| e.step),
            Some(FailureStep::ProbeEnvironment)
        );

        // 3) 更换壁纸时【新图加载失败】：原画面完好保留，active_wallpaper 仍为 lock_set.png
        coordinator.renderer.fail_next_load_for.insert(dev_a.clone());
        assert!(matches!(
            coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
                display_id: dev_a.clone(),
                asset: image_asset("broken.png"),
            }),
            DaemonResponse::Error { .. }
        ));
        let snap_load_fail = query_snapshot(&mut coordinator, &dev_a);
        assert_eq!(
            snap_load_fail.active_wallpaper,
            Some(image_asset("lock_set.png"))
        );
        assert_eq!(
            snap_load_fail.last_error.as_ref().map(|e| e.step),
            Some(FailureStep::LoadMedia)
        );

        // 4) 更换壁纸时【新画面已上屏但切换状态失败】：active_wallpaper 如实报告已变为 new_video.mp4 并报错 ApplyState
        coordinator.renderer.fail_next_apply_for.insert(dev_a.clone());
        assert!(matches!(
            coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
                display_id: dev_a.clone(),
                asset: video_asset("new_video.mp4"),
            }),
            DaemonResponse::Error { .. }
        ));
        let snap_apply_fail = query_snapshot(&mut coordinator, &dev_a);
        assert_eq!(
            snap_apply_fail.active_wallpaper,
            Some(video_asset("new_video.mp4"))
        );
        assert!(matches!(
            snap_apply_fail.resource_state,
            ResourceState::Failed {
                error: OperationError {
                    step: FailureStep::ApplyState,
                    ..
                },
                ..
            }
        ));

        // 5) 清除壁纸时【释放资源失败】：记录不丢失，active_wallpaper 仍如实报告 new_video.mp4
        coordinator.renderer.fail_next_clear_for.insert(dev_a.clone());
        assert!(matches!(
            coordinator.handle_command(UiToDaemonCommand::ClearWallpaper {
                display_id: dev_a.clone(),
            }),
            DaemonResponse::Error { .. }
        ));
        let snap_clear_fail = query_snapshot(&mut coordinator, &dev_a);
        assert_eq!(
            snap_clear_fail.active_wallpaper,
            Some(video_asset("new_video.mp4"))
        );
        assert_eq!(
            snap_clear_fail.last_error.as_ref().map(|e| e.step),
            Some(FailureStep::ReleaseResource)
        );

        // 解除故障再次清除：资源释放、窗口卸载、分配记录彻底清空
        assert_eq!(
            coordinator.handle_command(UiToDaemonCommand::ClearWallpaper {
                display_id: dev_a.clone(),
            }),
            DaemonResponse::Ack
        );
        let snap_cleared = query_snapshot(&mut coordinator, &dev_a);
        assert_eq!(snap_cleared.desired_wallpaper, None);
        assert_eq!(snap_cleared.active_wallpaper, None);
        assert!(!coordinator.host.is_host_valid(&dev_a));
    }

    #[test]
    fn p0_4_single_screen_suspend_and_clear_detach_window_preserving_sibling() {
        let dev_a = DisplayId::new("win-path:dell-a");
        let dev_b = DisplayId::new("win-path:lg-b");

        let host = FakeHost {
            displays: vec![
                make_display("win-path:dell-a", 1, 0, 2560, 1440, true),
                make_display("win-path:lg-b", 2, 2560, 1920, 1080, false),
            ],
            ..Default::default()
        };

        let mut coordinator = WallpaperCoordinator::new(
            host,
            FakeRenderer::default(),
            FakeProbe::default(),
            PowerPolicy::default(),
        );

        coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
            display_id: dev_a.clone(),
            asset: video_asset("rain_a.mp4"),
        });
        coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
            display_id: dev_b.clone(),
            asset: video_asset("rain_b.mp4"),
        });

        // 1) 主屏普通窗口遮挡 -> PausedKeepFrame（保留窗口与画面）；副屏继续 Playing
        coordinator.probe.per_display.insert(
            dev_a.clone(),
            DisplayEnvironment {
                is_occluded: true,
                has_fullscreen_game: false,
            },
        );
        coordinator.refresh_environment_states().unwrap();
        assert!(coordinator.host.is_host_valid(&dev_a));
        assert_eq!(
            coordinator.renderer.states.get(&dev_a),
            Some(&RenderState::PausedKeepFrame)
        );
        assert_eq!(
            coordinator.renderer.states.get(&dev_b),
            Some(&RenderState::Playing)
        );

        // 2) 主屏启动全屏游戏 -> 深度休眠：销毁主屏承载窗口以露出系统底图（绝不留黑窗），副屏不受影响
        coordinator.probe.per_display.insert(
            dev_a.clone(),
            DisplayEnvironment {
                is_occluded: true,
                has_fullscreen_game: true,
            },
        );
        coordinator.refresh_environment_states().unwrap();
        assert!(!coordinator.host.is_host_valid(&dev_a));
        assert!(!coordinator.renderer.displayed_assets.contains_key(&dev_a));
        assert!(coordinator.host.is_host_valid(&dev_b));
        assert_eq!(
            coordinator.renderer.displayed_assets.get(&dev_b),
            Some(&video_asset("rain_b.mp4"))
        );

        // 3) 退出全屏游戏 -> 主屏自动重建窗口并恢复播放
        coordinator
            .probe
            .per_display
            .insert(dev_a.clone(), DisplayEnvironment::default());
        coordinator.refresh_environment_states().unwrap();
        assert!(coordinator.host.is_host_valid(&dev_a));
        assert_eq!(
            coordinator.renderer.displayed_assets.get(&dev_a),
            Some(&video_asset("rain_a.mp4"))
        );
    }
}
