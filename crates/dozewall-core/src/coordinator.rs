use std::collections::HashMap;

use crate::ipc::{DaemonResponse, DisplayStatusSnapshot, UiToDaemonCommand};
use crate::model::{
    DisplayEnvironment, DisplayId, DisplayInfo, FailureStep, OperationError, PowerPolicy,
    RenderState, ResourceState, SystemEnvironment, WallpaperAsset, WallpaperKind,
};
use crate::traits::{
    DesktopLayerHost, EnvironmentProbe, LoadOutcome, PlatformError, RendererAsyncEvent,
    RendererEventKind, WallpaperRenderer,
};

/// 单屏自动恢复的最大重试次数（达到上限后停止自动重试，防止损坏文件持续消耗 CPU）。
pub const MAX_AUTO_RETRIES: u32 = 3;

/// 根据策略与当前环境计算某块显示器上的壁纸应处于哪一级运行状态（纯函数，无副作用）。
pub fn decide_render_state(
    asset: &WallpaperAsset,
    policy: PowerPolicy,
    system_env: SystemEnvironment,
    display_env: DisplayEnvironment,
) -> RenderState {
    if system_env.is_session_locked_or_display_off {
        return RenderState::SuspendedZeroVram;
    }

    // 静态图片本身不启动视频解码子进程、几乎不占用显存：全屏窗口或截屏遮罩出现时保留静帧承载窗口，
    // 避免反复拆窗重建导致闪现系统底图；锁屏/息屏时仍进入深度休眠释放位图缓冲。
    if matches!(asset.kind, WallpaperKind::StaticImage) {
        return RenderState::PausedKeepFrame;
    }

    if policy.release_vram_on_fullscreen_game && display_env.has_fullscreen_game {
        return RenderState::SuspendedZeroVram;
    }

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
    /// 实际画面：此刻屏幕上真正绑定的壁纸资源（无画面时为 `None`；异步换片加载期间仍为正在显示的旧画面）。
    active_wallpaper: Option<WallpaperAsset>,
    /// 上一次成功渲染或发起加载时的屏幕物理宽高。
    rendered_resolution: Option<(u32, u32)>,
    /// 发起异步加载时的显示器尺寸（在收到异步 Ready 通知时写入 `rendered_resolution`）。
    pending_resolution: Option<(u32, u32)>,
    /// 目标运行状态：当前环境策略下的期望运行级别。
    target_state: RenderState,
    /// 实际资源状态：`Released` / `Loading { request_id }` / `Ready` / `Failed`。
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
        self.cooldown_ticks_remaining = if exhausted {
            0
        } else {
            1u32 << self.retry_count
        };
        self.pending_resolution = None;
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
    manual_paused: bool,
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
            manual_paused: false,
            slots: HashMap::new(),
        }
    }

    /// 返回当前是否处于用户手动暂停状态。
    pub fn is_manual_paused(&self) -> bool {
        self.manual_paused
    }

    /// 返回当前生效的省电与遮挡休眠策略。
    pub fn power_policy(&self) -> PowerPolicy {
        self.policy
    }

    /// 获取底层桌面宿主只读引用（用于查询当前生效的平台桌面挂载模式等诊断信息）。
    pub fn host(&self) -> &H {
        &self.host
    }

    /// 获取底层媒体渲染器只读引用（用于查询硬件解码分辨率、显卡显存等运行诊断信息）。
    pub fn renderer(&self) -> &R {
        &self.renderer
    }

    /// 获取底层媒体渲染器可变引用（供平台主循环排空底层引擎队列并生成 `RendererAsyncEvent`）。
    pub fn renderer_mut(&mut self) -> &mut R {
        &mut self.renderer
    }

    /// 处理底层媒体引擎投递回来的异步加载完成或报错通知（对应 P1-2 异步视频状态机）。
    ///
    /// - 若该屏幕已切换新视频（`request_id` 不匹配）或已进入深度休眠/已清除（不再处于 `Loading`），直接忽略迟到通知；
    /// - 若匹配且就绪，按当前最新的省电/遮挡目标状态立即应用 `Playing` 或 `PausedKeepFrame`；
    /// - 若匹配但报错，若原本保留着完好旧画面则回退到旧画面并记录错误原因，否则卸载空承载窗口并标记失败。
    pub fn handle_renderer_event(&mut self, event: RendererAsyncEvent) {
        let Some(current_req_id) = self.slots.get(&event.display_id).and_then(|slot| {
            if let ResourceState::Loading { request_id } = slot.resource_state {
                Some(request_id)
            } else {
                None
            }
        }) else {
            // 该屏幕当前不在异步加载态（例如加载途中进入了锁屏休眠 Released 或已被清除），忽略迟到通知
            return;
        };

        if current_req_id != event.request_id {
            // 连续换片时已被更新的 request_id 取代，直接丢弃旧通知
            return;
        }

        match event.kind {
            RendererEventKind::Notice { .. } => {
                // 非致命运行提示（如引擎回退说明）不影响加载状态机，交由外层守护记录持久化日志
            }
            RendererEventKind::Ready => {
                let target_state = {
                    let slot = self
                        .slots
                        .get_mut(&event.display_id)
                        .expect("slot verified");
                    if slot.target_state == RenderState::SuspendedZeroVram {
                        None
                    } else {
                        slot.active_wallpaper = Some(slot.desired_wallpaper.clone());
                        if let Some(res) = slot.pending_resolution.take() {
                            slot.rendered_resolution = Some(res);
                        }
                        Some(slot.target_state)
                    }
                };

                let Some(state_to_apply) = target_state else {
                    let _ = self.suspend_display_to_zero_vram(&event.display_id);
                    return;
                };

                if let Err(err) = self
                    .renderer
                    .apply_render_state(&event.display_id, state_to_apply)
                {
                    if let Some(slot) = self.slots.get_mut(&event.display_id) {
                        slot.mark_failed(FailureStep::ApplyState, err.to_string());
                    }
                    return;
                }

                if let Some(slot) = self.slots.get_mut(&event.display_id) {
                    slot.resource_state = ResourceState::Ready;
                    slot.last_error = None;
                    slot.reset_retry_budget();
                }
            }
            RendererEventKind::Failed { reason } => {
                let host_alive = self.host.is_host_valid(&event.display_id);
                let has_intact_fallback = host_alive
                    && self
                        .slots
                        .get(&event.display_id)
                        .is_some_and(|s| s.active_wallpaper.is_some());

                if has_intact_fallback {
                    // 异步新视频损坏，但旧壁纸画面仍完好显示在屏幕上：回退保持旧画面就绪，并如实记录本次错误
                    if let Some(slot) = self.slots.get_mut(&event.display_id)
                        && let Some(old_active) = slot.active_wallpaper.clone()
                    {
                        slot.desired_wallpaper = old_active;
                        slot.pending_resolution = None;
                        slot.resource_state = ResourceState::Ready;
                        slot.last_error = Some(OperationError {
                            step: FailureStep::LoadMedia,
                            reason,
                        });
                    }
                } else {
                    // 无旧画面可保留：卸载空承载窗口避免黑框遮挡桌面，并进入退避重试状态
                    let _ = self.host.detach_display(&event.display_id);
                    if let Some(slot) = self.slots.get_mut(&event.display_id) {
                        slot.active_wallpaper = None;
                        slot.rendered_resolution = None;
                        slot.mark_failed(FailureStep::LoadMedia, reason);
                    }
                }
            }
        }
    }

    /// 处理来自托盘菜单或独立管理界面的控制指令。
    pub fn handle_command(&mut self, command: UiToDaemonCommand) -> DaemonResponse {
        match command {
            UiToDaemonCommand::Ping => DaemonResponse::Pong {
                version: env!("CARGO_PKG_VERSION").to_string(),
            },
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
            UiToDaemonCommand::QueryDiagnostics => DaemonResponse::Error {
                reason: "实时诊断快照需由守护进程层聚合返回".to_string(),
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
            UiToDaemonCommand::SetManualPause(paused) => {
                self.manual_paused = paused;
                if let Err(err) = self.refresh_environment_states() {
                    return DaemonResponse::Error {
                        reason: err.to_string(),
                    };
                }
                DaemonResponse::Ack
            }
            UiToDaemonCommand::ReattachDesktop => match self.on_shell_restarted() {
                Ok(()) => DaemonResponse::Ack,
                Err(err) => DaemonResponse::Error {
                    reason: err.to_string(),
                },
            },
            UiToDaemonCommand::ReloadExtensions
            | UiToDaemonCommand::UpdateDesktopIconPreferences(_)
            | UiToDaemonCommand::SetStaticSystemWallpaperSync(_) => DaemonResponse::Ack,
            UiToDaemonCommand::ShutdownDaemon => match self.shutdown() {
                Ok(()) => DaemonResponse::Ack,
                Err(err) => DaemonResponse::Error {
                    reason: err.to_string(),
                },
            },
        }
    }

    /// 当桌面外壳进程重启（如 Windows `explorer.exe` 重启收到 `TaskbarCreated`）时调用。
    pub fn on_shell_restarted(&mut self) -> Result<(), PlatformError> {
        if self.slots.is_empty() {
            return Ok(());
        }

        let _ = self.host.detach_all();
        for (id, slot) in &mut self.slots {
            let _ = self.renderer.clear_display(id);
            slot.active_wallpaper = None;
            slot.rendered_resolution = None;
            slot.pending_resolution = None;
            slot.resource_state = ResourceState::Released;
            slot.reset_retry_budget();
        }

        self.reconcile_online_displays(false, true)
    }

    /// 当显示器拓扑、主副屏设置、分辨率变化或插拔扩展坞（如收到 `WM_DISPLAYCHANGE`）时调用。
    pub fn on_display_layout_changed(&mut self) -> Result<(), PlatformError> {
        if self.slots.is_empty() {
            return Ok(());
        }

        let displays = self.host.list_displays()?;
        let online_map: HashMap<&DisplayId, &DisplayInfo> =
            displays.iter().map(|d| (&d.id, d)).collect();

        let configured_ids: Vec<DisplayId> = self.slots.keys().cloned().collect();
        for id in configured_ids {
            if !online_map.contains_key(&id) {
                let _ = self.renderer.clear_display(&id);
                let _ = self.host.detach_display(&id);
                if let Some(slot) = self.slots.get_mut(&id) {
                    slot.active_wallpaper = None;
                    slot.rendered_resolution = None;
                    slot.pending_resolution = None;
                    slot.resource_state = ResourceState::Released;
                    slot.reset_retry_budget();
                }
            }
        }

        for display in &displays {
            if let Some(slot) = self.slots.get_mut(&display.id) {
                slot.reset_retry_budget();
            }
        }

        self.reconcile_with_display_list(&displays, false, true)
    }

    /// 环境巡检：检查窗口存活健康度、遮挡与省电状态，驱动休眠释放、唤醒重建与失败屏幕的退避重试。
    pub fn refresh_environment_states(&mut self) -> Result<(), PlatformError> {
        if self.slots.is_empty() {
            return Ok(());
        }
        self.reconcile_online_displays(true, false)
    }

    fn reconcile_online_displays(
        &mut self,
        honor_retry_backoff: bool,
        realign_host: bool,
    ) -> Result<(), PlatformError> {
        let displays = self.host.list_displays()?;
        self.reconcile_with_display_list(&displays, honor_retry_backoff, realign_host)
    }

    fn reconcile_with_display_list(
        &mut self,
        displays: &[DisplayInfo],
        honor_retry_backoff: bool,
        realign_host: bool,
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
            if let Err(err) = self.reconcile_single_display(
                display,
                system_env,
                honor_retry_backoff,
                realign_host,
            ) {
                errors.push(format!("显示器 [{}]: {}", display.id, err));
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(PlatformError::new(errors.join("; ")))
        }
    }

    fn compute_effective_render_state(
        &self,
        asset: &WallpaperAsset,
        system_env: SystemEnvironment,
        display_env: DisplayEnvironment,
    ) -> RenderState {
        let state = decide_render_state(asset, self.policy, system_env, display_env);
        if self.manual_paused && state == RenderState::Playing {
            RenderState::PausedKeepFrame
        } else {
            state
        }
    }

    fn reconcile_single_display(
        &mut self,
        display: &DisplayInfo,
        system_env: SystemEnvironment,
        honor_retry_backoff: bool,
        realign_host: bool,
    ) -> Result<(), PlatformError> {
        let host_alive = self.host.is_host_valid(&display.id);
        if !host_alive
            && let Some(slot) = self.slots.get_mut(&display.id)
            && matches!(
                slot.resource_state,
                ResourceState::Ready | ResourceState::Loading { .. }
            )
        {
            let _ = self.renderer.clear_display(&display.id);
            slot.active_wallpaper = None;
            slot.rendered_resolution = None;
            slot.pending_resolution = None;
            slot.resource_state = ResourceState::Released;
            slot.reset_retry_budget();
        }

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

        let desired_for_calc = self
            .slots
            .get(&display.id)
            .expect("slot checked")
            .desired_wallpaper
            .clone();
        let next_target =
            self.compute_effective_render_state(&desired_for_calc, system_env, display_env);

        let (desired, prev_target, res_state, same_active, same_resolution) = {
            let slot = self.slots.get_mut(&display.id).expect("slot checked");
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

        // 1. 目标为深度休眠：即使当前正处于 Loading 异步加载途中，也立即取消会话、释放缓冲并销毁窗口
        if next_target == RenderState::SuspendedZeroVram {
            let need_release = res_state != ResourceState::Released || host_alive;
            if !need_release {
                return Ok(());
            }
            return self.suspend_display_to_zero_vram(&display.id);
        }

        // 2. 若正在异步加载中（且未改变分辨率），继续等待异步通知并在通知到达时按最新 target_state 应用
        if matches!(res_state, ResourceState::Loading { .. }) {
            let pending_same_res = self
                .slots
                .get(&display.id)
                .and_then(|s| s.pending_resolution)
                == Some((display.bounds.width, display.bounds.height));
            if pending_same_res && host_alive {
                if realign_host {
                    return self.host.ensure_host_ready(display);
                }
                return Ok(());
            }
        }

        // 3. 画面与分辨率均已就绪
        if res_state == ResourceState::Ready && same_active && same_resolution && host_alive {
            if realign_host
                && let Err(err) = self.host.ensure_host_ready(display)
            {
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

        // 4. 失败退避重试检查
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

        let target_state =
            self.compute_effective_render_state(&new_asset, system_env, display_env);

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
                        slot.pending_resolution = None;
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
                    pending_resolution: None,
                    target_state: RenderState::SuspendedZeroVram,
                    resource_state: ResourceState::Released,
                    last_error: None,
                    retry_count: 0,
                    cooldown_ticks_remaining: 0,
                },
            );
            return Ok(());
        }

        if let Err(err) = self.host.ensure_host_ready(display) {
            self.record_assign_precheck_failure(
                &display_id,
                &new_asset,
                FailureStep::EnsureHost,
                err.to_string(),
            );
            return Err(err);
        }

        let outcome = match self.renderer.load_wallpaper(&display_id, &new_asset) {
            Ok(outcome) => outcome,
            Err(err) => {
                let host_still_valid = self.host.is_host_valid(&display_id);
                let has_intact_old_picture = host_still_valid
                    && self.slots.get(&display_id).is_some_and(|s| {
                        s.active_wallpaper.is_some() && s.resource_state == ResourceState::Ready
                    });

                if has_intact_old_picture {
                    if let Some(slot) = self.slots.get_mut(&display_id) {
                        slot.last_error = Some(OperationError {
                            step: FailureStep::LoadMedia,
                            reason: err.to_string(),
                        });
                    }
                } else {
                    let _ = self.host.detach_display(&display_id);
                    let mut failed_slot = ScreenSlot {
                        desired_wallpaper: new_asset,
                        active_wallpaper: None,
                        rendered_resolution: None,
                        pending_resolution: None,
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
        };

        let resolution = (display.bounds.width, display.bounds.height);

        match outcome {
            LoadOutcome::PendingAsync { request_id } => {
                // 异步加载已提交：保留此刻仍在显示的旧 active_wallpaper（若有），状态置为 Loading { request_id }
                let preserved_active = self
                    .slots
                    .get(&display_id)
                    .and_then(|s| s.active_wallpaper.clone());
                let preserved_res = self
                    .slots
                    .get(&display_id)
                    .and_then(|s| s.rendered_resolution);

                self.slots.insert(
                    display_id,
                    ScreenSlot {
                        desired_wallpaper: new_asset,
                        active_wallpaper: preserved_active,
                        rendered_resolution: preserved_res,
                        pending_resolution: Some(resolution),
                        target_state,
                        resource_state: ResourceState::Loading { request_id },
                        last_error: None,
                        retry_count: 0,
                        cooldown_ticks_remaining: 0,
                    },
                );
                Ok(())
            }
            LoadOutcome::ReadyNow => {
                if let Err(err) = self.renderer.apply_render_state(&display_id, target_state) {
                    let mut partial_slot = ScreenSlot {
                        desired_wallpaper: new_asset.clone(),
                        active_wallpaper: Some(new_asset),
                        rendered_resolution: Some(resolution),
                        pending_resolution: None,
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
                        pending_resolution: None,
                        target_state,
                        resource_state: ResourceState::Ready,
                        last_error: None,
                        retry_count: 0,
                        cooldown_ticks_remaining: 0,
                    },
                );
                Ok(())
            }
        }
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

        let outcome = match self.renderer.load_wallpaper(&display.id, desired) {
            Ok(out) => out,
            Err(err) => {
                let has_old = self
                    .slots
                    .get(&display.id)
                    .is_some_and(|s| s.active_wallpaper.is_some());
                if !has_old {
                    let _ = self.host.detach_display(&display.id);
                }
                if let Some(slot) = self.slots.get_mut(&display.id) {
                    slot.mark_failed(FailureStep::LoadMedia, err.to_string());
                }
                return Err(err);
            }
        };

        let resolution = (display.bounds.width, display.bounds.height);
        match outcome {
            LoadOutcome::PendingAsync { request_id } => {
                if let Some(slot) = self.slots.get_mut(&display.id) {
                    slot.pending_resolution = Some(resolution);
                    slot.resource_state = ResourceState::Loading { request_id };
                }
                Ok(())
            }
            LoadOutcome::ReadyNow => {
                if let Some(slot) = self.slots.get_mut(&display.id) {
                    slot.active_wallpaper = Some(desired.clone());
                    slot.rendered_resolution = Some(resolution);
                    slot.pending_resolution = None;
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
        }
    }

    fn suspend_display_to_zero_vram(&mut self, display_id: &DisplayId) -> Result<(), PlatformError> {
        if let Err(err) = self.renderer.clear_display(display_id) {
            self.record_release_failure(display_id, None, err.to_string());
            return Err(err);
        }

        if let Some(slot) = self.slots.get_mut(display_id) {
            slot.active_wallpaper = None;
            slot.rendered_resolution = None;
            slot.pending_resolution = None;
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
        if let Err(err) = self.renderer.clear_display(display_id) {
            self.record_release_failure(display_id, None, err.to_string());
            return Err(err);
        }

        if let Some(slot) = self.slots.get_mut(display_id) {
            slot.active_wallpaper = None;
            slot.rendered_resolution = None;
            slot.pending_resolution = None;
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
                pending_resolution: None,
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
                    let effective_resource = if !host_alive
                        && matches!(
                            slot.resource_state,
                            ResourceState::Ready | ResourceState::Loading { .. }
                        ) {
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
                slot.pending_resolution = None;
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
        pending_async: HashMap<DisplayId, (u64, WallpaperAsset)>,
        next_request_id: u64,
        async_video_mode: bool,
        states: HashMap<DisplayId, RenderState>,
        load_counts: HashMap<DisplayId, usize>,
        fail_next_load_for: HashSet<DisplayId>,
        always_fail_load_for: HashSet<DisplayId>,
        fail_next_apply_for: HashSet<DisplayId>,
        fail_next_clear_for: HashSet<DisplayId>,
    }

    impl FakeRenderer {
        fn complete_async_ready(&mut self, display_id: &DisplayId, req_id: u64) -> RendererAsyncEvent {
            if let Some((cur_id, asset)) = self.pending_async.get(display_id).cloned()
                && cur_id == req_id
            {
                self.pending_async.remove(display_id);
                self.displayed_assets.insert(display_id.clone(), asset);
            }
            RendererAsyncEvent {
                display_id: display_id.clone(),
                request_id: req_id,
                kind: RendererEventKind::Ready,
            }
        }
    }

    impl WallpaperRenderer for FakeRenderer {
        fn load_wallpaper(
            &mut self,
            display_id: &DisplayId,
            asset: &WallpaperAsset,
        ) -> Result<LoadOutcome, PlatformError> {
            *self.load_counts.entry(display_id.clone()).or_insert(0) += 1;
            if self.always_fail_load_for.contains(display_id)
                || self.fail_next_load_for.remove(display_id)
            {
                return Err(PlatformError::new("模拟解码或加载媒体资源失败"));
            }

            if self.async_video_mode && matches!(asset.kind, WallpaperKind::Video { .. }) {
                self.next_request_id += 1;
                let req_id = self.next_request_id;
                self.pending_async
                    .insert(display_id.clone(), (req_id, asset.clone()));
                return Ok(LoadOutcome::PendingAsync { request_id: req_id });
            }

            self.pending_async.remove(display_id);
            self.displayed_assets
                .insert(display_id.clone(), asset.clone());
            Ok(LoadOutcome::ReadyNow)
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
            self.pending_async.remove(display_id);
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

        coordinator.host.displays = vec![
            make_display("win-path:lg-b", 1, 0, 1920, 1080, true),
            make_display("win-path:dell-a", 2, 1920, 2560, 1440, false),
        ];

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

        coordinator.host.displays = vec![make_display("win-path:lg-b", 1, 0, 1920, 1080, true)];
        coordinator.on_display_layout_changed().unwrap();

        assert!(!coordinator.host.is_host_valid(&dev_a));
        assert!(!coordinator.renderer.displayed_assets.contains_key(&dev_a));
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_b).active_wallpaper,
            Some(image_asset("b.png"))
        );
        assert_eq!(coordinator.renderer.load_counts.get(&dev_b), Some(&1));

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

        coordinator.renderer.fail_next_load_for.insert(dev_a.clone());
        assert!(coordinator.on_shell_restarted().is_err());

        assert!(!coordinator.host.is_host_valid(&dev_a));
        let snap_a = query_snapshot(&mut coordinator, &dev_a);
        assert_eq!(snap_a.desired_wallpaper, Some(image_asset("a.png")));
        assert_eq!(snap_a.active_wallpaper, None);

        let snap_b = query_snapshot(&mut coordinator, &dev_b);
        assert_eq!(snap_b.active_wallpaper, Some(image_asset("b.png")));
        assert_eq!(snap_b.resource_state, ResourceState::Ready);
        assert_eq!(coordinator.renderer.load_counts.get(&dev_b), Some(&2));

        coordinator.refresh_environment_states().unwrap();
        assert_eq!(query_snapshot(&mut coordinator, &dev_a).active_wallpaper, None);

        coordinator.refresh_environment_states().unwrap();
        let recovered_a = query_snapshot(&mut coordinator, &dev_a);
        assert_eq!(recovered_a.active_wallpaper, Some(image_asset("a.png")));
        assert_eq!(recovered_a.resource_state, ResourceState::Ready);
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

        coordinator.renderer.always_fail_load_for.remove(&dev_a);
        assert_eq!(
            coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
                display_id: dev_a.clone(),
                asset: image_asset("good.png"),
            }),
            DaemonResponse::Ack
        );
        let loads_before = *coordinator.renderer.load_counts.get(&dev_a).unwrap();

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

        coordinator.probe.sys_env.is_session_locked_or_display_off = true;
        assert_eq!(
            coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
                display_id: dev_a.clone(),
                asset: image_asset("lock_set.png"),
            }),
            DaemonResponse::Ack
        );
        assert_eq!(
            coordinator
                .renderer
                .load_counts
                .get(&dev_a)
                .copied()
                .unwrap_or(0),
            0
        );

        coordinator.probe.sys_env.is_session_locked_or_display_off = false;
        coordinator.refresh_environment_states().unwrap();
        assert_eq!(coordinator.renderer.load_counts.get(&dev_a), Some(&1));

        coordinator.probe.fail_next_sys_probe = true;
        assert!(matches!(
            coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
                display_id: dev_a.clone(),
                asset: image_asset("new1.png"),
            }),
            DaemonResponse::Error { .. }
        ));
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).active_wallpaper,
            Some(image_asset("lock_set.png"))
        );

        coordinator.renderer.fail_next_load_for.insert(dev_a.clone());
        assert!(matches!(
            coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
                display_id: dev_a.clone(),
                asset: image_asset("broken.png"),
            }),
            DaemonResponse::Error { .. }
        ));
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).active_wallpaper,
            Some(image_asset("lock_set.png"))
        );

        coordinator.renderer.fail_next_apply_for.insert(dev_a.clone());
        assert!(matches!(
            coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
                display_id: dev_a.clone(),
                asset: video_asset("new_video.mp4"),
            }),
            DaemonResponse::Error { .. }
        ));
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).active_wallpaper,
            Some(video_asset("new_video.mp4"))
        );

        coordinator.renderer.fail_next_clear_for.insert(dev_a.clone());
        assert!(matches!(
            coordinator.handle_command(UiToDaemonCommand::ClearWallpaper {
                display_id: dev_a.clone(),
            }),
            DaemonResponse::Error { .. }
        ));
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).active_wallpaper,
            Some(video_asset("new_video.mp4"))
        );

        assert_eq!(
            coordinator.handle_command(UiToDaemonCommand::ClearWallpaper {
                display_id: dev_a.clone(),
            }),
            DaemonResponse::Ack
        );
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

        coordinator.probe.per_display.insert(
            dev_a.clone(),
            DisplayEnvironment {
                is_occluded: true,
                has_fullscreen_game: true,
            },
        );
        coordinator.refresh_environment_states().unwrap();
        assert!(!coordinator.host.is_host_valid(&dev_a));
        assert!(coordinator.host.is_host_valid(&dev_b));

        coordinator
            .probe
            .per_display
            .insert(dev_a.clone(), DisplayEnvironment::default());
        coordinator.refresh_environment_states().unwrap();
        assert!(coordinator.host.is_host_valid(&dev_a));
    }

    #[test]
    fn p1_2_rapid_async_video_switching_ignores_stale_notifications() {
        let dev_a = DisplayId::new("win-path:dell-a");
        let host = FakeHost {
            displays: vec![make_display("win-path:dell-a", 1, 0, 2560, 1440, true)],
            ..Default::default()
        };
        let renderer = FakeRenderer {
            async_video_mode: true,
            ..Default::default()
        };

        let mut coordinator =
            WallpaperCoordinator::new(host, renderer, FakeProbe::default(), PowerPolicy::default());

        // 先放一张静态图 base.png
        coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
            display_id: dev_a.clone(),
            asset: image_asset("base.png"),
        });

        // 快速连点两个视频 first.mp4 (req 1) -> second.mp4 (req 2)
        coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
            display_id: dev_a.clone(),
            asset: video_asset("first.mp4"),
        });
        coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
            display_id: dev_a.clone(),
            asset: video_asset("second.mp4"),
        });

        // 加载期间实际显示的仍然是 base.png（不闪黑），资源状态为 Loading { request_id: 2 }
        let loading_snap = query_snapshot(&mut coordinator, &dev_a);
        assert_eq!(loading_snap.desired_wallpaper, Some(video_asset("second.mp4")));
        assert_eq!(loading_snap.active_wallpaper, Some(image_asset("base.png")));
        assert_eq!(
            loading_snap.resource_state,
            ResourceState::Loading { request_id: 2 }
        );

        // 第一个视频迟到的 Ready (req 1) 到达 -> 必须被直接忽略！
        coordinator.handle_renderer_event(RendererAsyncEvent {
            display_id: dev_a.clone(),
            request_id: 1,
            kind: RendererEventKind::Ready,
        });
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).active_wallpaper,
            Some(image_asset("base.png"))
        );

        // 第二个视频 (req 2) 就绪通知到达 -> 切换为 second.mp4 并按策略自动启动 Playing
        let ev2 = coordinator.renderer_mut().complete_async_ready(&dev_a, 2);
        coordinator.handle_renderer_event(ev2);

        let ready_snap = query_snapshot(&mut coordinator, &dev_a);
        assert_eq!(ready_snap.active_wallpaper, Some(video_asset("second.mp4")));
        assert_eq!(ready_snap.resource_state, ResourceState::Ready);
        assert_eq!(coordinator.renderer.states.get(&dev_a), Some(&RenderState::Playing));
    }

    #[test]
    fn p1_2_async_video_error_preserves_old_wallpaper_and_suspend_blocks_late_wake() {
        let dev_a = DisplayId::new("win-path:dell-a");
        let host = FakeHost {
            displays: vec![make_display("win-path:dell-a", 1, 0, 2560, 1440, true)],
            ..Default::default()
        };
        let renderer = FakeRenderer {
            async_video_mode: true,
            ..Default::default()
        };

        let mut coordinator =
            WallpaperCoordinator::new(host, renderer, FakeProbe::default(), PowerPolicy::default());

        // 1) 已有 base.png 时切换到损坏视频 bad.mp4，收到异步错误后完好保留 base.png 并记录错误
        coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
            display_id: dev_a.clone(),
            asset: image_asset("base.png"),
        });
        coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
            display_id: dev_a.clone(),
            asset: video_asset("bad.mp4"),
        });
        coordinator.handle_renderer_event(RendererAsyncEvent {
            display_id: dev_a.clone(),
            request_id: 1,
            kind: RendererEventKind::Failed {
                reason: "不支持的视频编码".into(),
            },
        });

        let fallback_snap = query_snapshot(&mut coordinator, &dev_a);
        assert_eq!(fallback_snap.active_wallpaper, Some(image_asset("base.png")));
        assert_eq!(fallback_snap.resource_state, ResourceState::Ready);
        assert_eq!(
            fallback_snap.last_error.as_ref().map(|e| e.step),
            Some(FailureStep::LoadMedia)
        );

        // 2) 加载 good.mp4 (req 2) 途中突然锁屏进入深度休眠 -> 迟到的 Ready (req 2) 绝不能唤醒播放！
        coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
            display_id: dev_a.clone(),
            asset: video_asset("good.mp4"),
        });
        coordinator.probe.sys_env.is_session_locked_or_display_off = true;
        coordinator.refresh_environment_states().unwrap();
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).resource_state,
            ResourceState::Released
        );

        // 迟到的 req 2 Ready 通知到达
        coordinator.handle_renderer_event(RendererAsyncEvent {
            display_id: dev_a.clone(),
            request_id: 2,
            kind: RendererEventKind::Ready,
        });
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).resource_state,
            ResourceState::Released
        );
        assert!(!coordinator.renderer.states.contains_key(&dev_a));
    }

    #[test]
    fn renderer_notice_does_not_interrupt_pending_async_video_load() {
        let dev_a = DisplayId::new("win-path:main-a");
        let host = FakeHost {
            displays: vec![make_display("win-path:main-a", 1, 0, 2560, 1600, true)],
            ..Default::default()
        };
        let renderer = FakeRenderer {
            async_video_mode: true,
            ..Default::default()
        };
        let mut coordinator =
            WallpaperCoordinator::new(host, renderer, FakeProbe::default(), PowerPolicy::default());
        coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
            display_id: dev_a.clone(),
            asset: video_asset("4k.mp4"),
        });
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).resource_state,
            ResourceState::Loading { request_id: 1 }
        );

        // 回退告警通知到达期间，加载状态机必须仍保持 Loading 等待后续 Ready
        coordinator.handle_renderer_event(RendererAsyncEvent {
            display_id: dev_a.clone(),
            request_id: 1,
            kind: RendererEventKind::Notice {
                message: "D3D11 零拷贝回退至 MediaEngine".to_string(),
            },
        });
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).resource_state,
            ResourceState::Loading { request_id: 1 }
        );

        coordinator.handle_renderer_event(RendererAsyncEvent {
            display_id: dev_a.clone(),
            request_id: 1,
            kind: RendererEventKind::Ready,
        });
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).resource_state,
            ResourceState::Ready
        );
    }

    #[test]
    fn p1_3_dual_monitor_fullscreen_game_suspends_only_covered_display_and_follows_move() {
        let dev_a = DisplayId::new("win-path:main-a");
        let dev_b = DisplayId::new("win-path:side-b");
        let host = FakeHost {
            displays: vec![
                make_display("win-path:main-a", 1, 0, 2560, 1440, true),
                make_display("win-path:side-b", 2, 2560, 1920, 1080, false),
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
            asset: video_asset("main.mp4"),
        });
        coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
            display_id: dev_b.clone(),
            asset: video_asset("side.mp4"),
        });

        // 1) 主屏启动全屏游戏，副屏无遮挡 -> 仅主屏进入深度休眠并卸载窗口，副屏继续 Playing
        coordinator.probe.per_display.insert(
            dev_a.clone(),
            DisplayEnvironment {
                is_occluded: true,
                has_fullscreen_game: true,
            },
        );
        coordinator.refresh_environment_states().unwrap();

        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).target_state,
            RenderState::SuspendedZeroVram
        );
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).resource_state,
            ResourceState::Released
        );
        assert!(!coordinator.host.mounted_windows.contains_key(&dev_a));
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_b).target_state,
            RenderState::Playing
        );
        assert_eq!(
            coordinator.renderer.states.get(&dev_b),
            Some(&RenderState::Playing)
        );

        // 2) 将全屏游戏移到副屏，主屏露出桌面 -> 主屏自动唤醒恢复播放，副屏转入深度休眠
        coordinator.probe.per_display.insert(
            dev_a.clone(),
            DisplayEnvironment {
                is_occluded: false,
                has_fullscreen_game: false,
            },
        );
        coordinator.probe.per_display.insert(
            dev_b.clone(),
            DisplayEnvironment {
                is_occluded: true,
                has_fullscreen_game: true,
            },
        );
        coordinator.refresh_environment_states().unwrap();

        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).target_state,
            RenderState::Playing
        );
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).resource_state,
            ResourceState::Ready
        );
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_b).target_state,
            RenderState::SuspendedZeroVram
        );
        assert!(!coordinator.host.mounted_windows.contains_key(&dev_b));
    }

    #[test]
    fn manual_pause_freezes_video_and_lockscreen_still_overrides_to_suspend() {
        let dev_a = DisplayId::new("win-path:main-a");
        let host = FakeHost {
            displays: vec![make_display("win-path:main-a", 1, 0, 2560, 1440, true)],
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
            asset: video_asset("live.mp4"),
        });
        assert_eq!(
            coordinator.renderer.states.get(&dev_a),
            Some(&RenderState::Playing)
        );

        // 手动暂停 -> 冻结当前帧
        assert_eq!(
            coordinator.handle_command(UiToDaemonCommand::SetManualPause(true)),
            DaemonResponse::Ack
        );
        assert!(coordinator.is_manual_paused());
        assert_eq!(
            coordinator.renderer.states.get(&dev_a),
            Some(&RenderState::PausedKeepFrame)
        );

        // 手动暂停期间锁屏 -> 依然升级为深度休眠释放显存
        coordinator.probe.sys_env.is_session_locked_or_display_off = true;
        coordinator.refresh_environment_states().unwrap();
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).resource_state,
            ResourceState::Released
        );

        // 解锁后保持在用户要求的手动暂停态；点恢复后重新 Playing
        coordinator.probe.sys_env.is_session_locked_or_display_off = false;
        coordinator.refresh_environment_states().unwrap();
        assert_eq!(
            coordinator.renderer.states.get(&dev_a),
            Some(&RenderState::PausedKeepFrame)
        );

        assert_eq!(
            coordinator.handle_command(UiToDaemonCommand::SetManualPause(false)),
            DaemonResponse::Ack
        );
        assert_eq!(
            coordinator.renderer.states.get(&dev_a),
            Some(&RenderState::Playing)
        );
    }

    #[test]
    fn static_image_stays_mounted_during_fullscreen_game_but_suspends_on_lockscreen() {
        let dev_a = DisplayId::new("win-path:main-a");
        let host = FakeHost {
            displays: vec![make_display("win-path:main-a", 1, 0, 2560, 1440, true)],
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
            asset: image_asset("calm.png"),
        });
        assert!(coordinator.host.is_host_valid(&dev_a));

        // 出现全屏游戏/全屏窗口 -> 静态图几乎零显存占用，保持静帧窗口不拆窗
        coordinator.probe.per_display.insert(
            dev_a.clone(),
            DisplayEnvironment {
                is_occluded: true,
                has_fullscreen_game: true,
            },
        );
        coordinator.refresh_environment_states().unwrap();
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).target_state,
            RenderState::PausedKeepFrame
        );
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).resource_state,
            ResourceState::Ready
        );
        assert!(coordinator.host.is_host_valid(&dev_a));

        // 真正锁屏/息屏时依然释放位图与承载窗口
        coordinator.probe.sys_env.is_session_locked_or_display_off = true;
        coordinator.refresh_environment_states().unwrap();
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).target_state,
            RenderState::SuspendedZeroVram
        );
        assert_eq!(
            query_snapshot(&mut coordinator, &dev_a).resource_state,
            ResourceState::Released
        );
        assert!(!coordinator.host.is_host_valid(&dev_a));
    }
}
