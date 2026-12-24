// SPDX-License-Identifier: MIT

//! DRM backend startup initialization (libseat, DRM/GBM/Vulkan devices, initial output slots,
//! Wayland/IPC/XWayland, session environment, shell/locker supervisors) and deterministic teardown.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use kylver_core::{OutputId, Rect, Size};
use kylver_gpu::{
    ExplicitSyncPool, MemfdPanelHost, PanelTargetMode, TearingPolicy, VulkanHostContext,
};
use kylver_protocol::ipc::VrrMode;
use smithay::{
    backend::{
        allocator::gbm::GbmDevice,
        drm::{
            DrmDevice, DrmDeviceFd, DrmDeviceNotifier, DrmNode, NodeType,
            exporter::gbm::GbmFramebufferExporter,
        },
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        session::{
            Session,
            libseat::{LibSeatSession, LibSeatSessionNotifier},
        },
    },
    reexports::{
        calloop::{EventLoop, LoopHandle},
        drm::control::{connector, crtc},
        input::Libinput,
        rustix::fs::OFlags,
        wayland_server::{Display, ListeningSocket},
    },
    utils::DeviceFd,
};
use tracing::{debug, info, warn};

use super::{
    MAX_CLIENT_FB_CACHE_ENTRIES,
    buffers::ClientFramebufferCache,
    connectors::{
        DiscoveredConnector, allocate_connector_crtcs, discover_connected_outputs,
        discover_primary_gpu,
    },
    cursor_sync::sync_all_hw_cursors,
    dpms_lid::{load_power_button_action_default, poll_drm_logind},
    formats::drm_node_id_from_drm_node,
    gamma::sync_drm_gamma_and_night_light,
    hdr::{
        clear_slot_crtc_atomic,
        validator::{
            CrtcFreeHdrProbe, DrmValidatorSnapshot, build_drm_output_validator,
            connector_is_hdr_capable_crtc_free, refresh_drm_validator_snapshot,
        },
    },
    input::{KeyboardLedTracker, drain_pending_libinput_events, flush_pending_drm_keyboard_leds},
    modes::{
        OutputSummarySpec, build_output_summary_for_connector, mode_refresh_mhz, non_empty_str,
        resolve_connector_mode_and_scale,
    },
    outputs_reconcile::{
        OutputSlotBuildSpec, OutputSlotDevices, create_drm_output_slot, select_crtc_candidates,
        slot_is_hdr_capable,
    },
    runtime::{DrmLoopReadiness, DrmOutputSlot, DrmRuntime, DrmWgpuMaintenance, LateLatchTimer},
    session_events::{DrmCalloopSources, register_all_calloop_sources},
};
use crate::{
    CompositorConfig, LockerSupervisor, SdNotifyGuard, ShellOwnershipMode, ShellSupervisor,
    autostart::AutostartRunner,
    backend::scene::StageBSceneHost,
    build_session_env,
    dbus::DbusBridge,
    dpms::{DpmsController, DrmLockPowerPolicy, OutputPowerState},
    input_config::DeviceRegistry,
    ipc::{IpcServer, resolve_control_socket_path},
    logind::LogindBridge,
    monitors::{MonitorConfigStore, logical_output_size},
    presentation::{DrmAsyncFlipCaps, probe_drm_presentation_clock_id},
    session::{SessionEnv, SessionEnvSync},
    shell_protocol::ExternalShellTrustConfig,
    signals::ShutdownSignalWatcher,
    spawn_initial_command,
    state::KylverState,
    syncobj::PendingReleaseSyncQueue,
    xwayland::XWaylandHost,
};

struct OpenedDrmDevice {
    // Drop order is load-bearing on startup error unwind: GBM/DRM device handles must drop
    // before closing the underlying DRM fd and releasing the libseat session.
    gbm: GbmDevice<DrmDeviceFd>,
    drm: DrmDevice,
    drm_fd: DrmDeviceFd,
    session: LibSeatSession,
    seat_name: String,
    primary_node: DrmNode,
    render_node: DrmNode,
    async_flip_caps: DrmAsyncFlipCaps,
    presentation_clk_id: u32,
}

struct DrmStartupNotifiers {
    // Drop order mirrors `drm.rs` reverse declaration order: DRM notifier before session notifier.
    drm_notifier: DrmDeviceNotifier,
    session_notifier: LibSeatSessionNotifier,
}

struct DrmHardwareSetup {
    // Drop order is load-bearing on startup error unwind: `explicit_sync` destroys Vulkan
    // semaphores/fences via `VkDevice` and must drop before `scene` and `panel_host`
    // (`VulkanHostContext`), which must drop before GBM/DRM/libseat (`dev`).
    explicit_sync: ExplicitSyncPool,
    scene: StageBSceneHost,
    panel_host: MemfdPanelHost,
    exporter: GbmFramebufferExporter<DrmDeviceFd>,
    saved_monitors: MonitorConfigStore,
    discovered: Vec<DiscoveredConnector>,
    allocated_map: HashMap<connector::Handle, crtc::Handle>,
    dev: OpenedDrmDevice,
}

struct InitialOutputsState {
    outputs: BTreeMap<OutputId, DrmOutputSlot>,
    crtc_to_output: HashMap<crtc::Handle, OutputId>,
    overflow_connectors: BTreeMap<OutputId, DiscoveredConnector>,
}

struct StartupSupervisors {
    shell_supervisor: ShellSupervisor,
    locker_supervisor: LockerSupervisor,
    external_trust: Option<ExternalShellTrustConfig>,
    session_env: SessionEnv,
    session_env_pairs: Vec<(String, String)>,
    session_env_sync: SessionEnvSync,
    session_env_published: bool,
    sd_notify: SdNotifyGuard,
}

struct PreparedStartupEnv {
    shell_supervisor: ShellSupervisor,
    locker_supervisor: LockerSupervisor,
    external_trust: Option<ExternalShellTrustConfig>,
    session_env: SessionEnv,
    session_env_pairs: Vec<(String, String)>,
    session_env_sync: SessionEnvSync,
    session_env_published: bool,
}

struct StartupDisplayContext {
    // Drop order mirrors reverse declaration order: state -> listener -> display.
    state: KylverState,
    listener: ListeningSocket,
    display: Display<KylverState>,
    socket_name: String,
}

struct StartupServices {
    ipc_server: Option<IpcServer>,
    xwayland: Option<XWaylandHost>,
    dmabuf_advertised: bool,
    syncobj_status: crate::syncobj::SyncobjInitStatus,
}

/// Complete initialized DRM session ready to execute the event loop and then tear down cleanly.
pub(super) struct DrmSessionBundle {
    // Drop order is defensive for panic unwinds: supervisors, sockets, and `event_loop` (holding
    // `drm_notifier`/`session_notifier`/`libinput_backend`) drop before `rt`, and `rt` before `display`.
    pub(super) xwayland: Option<XWaylandHost>,
    pub(super) locker_supervisor: LockerSupervisor,
    pub(super) shell_supervisor: ShellSupervisor,
    pub(super) listener: ListeningSocket,
    pub(super) sd_notify: SdNotifyGuard,
    pub(super) event_loop: EventLoop<'static, DrmRuntime>,
    pub(super) signal_watcher: Arc<ShutdownSignalWatcher>,
    pub(super) rt: DrmRuntime,
    pub(super) display: Display<KylverState>,
    pub(super) external_trust: Option<ExternalShellTrustConfig>,
    pub(super) socket_name: String,
    pub(super) session_env_pairs: Vec<(String, String)>,
    pub(super) shell_ownership: ShellOwnershipMode,
    pub(super) session_env_sync: SessionEnvSync,
    pub(super) session_env_published: bool,
}

fn open_drm_device_and_nodes() -> anyhow::Result<(OpenedDrmDevice, DrmStartupNotifiers)> {
    let (mut session, session_notifier) = LibSeatSession::new().context(
        "failed to open libseat session (launch from a Linux VT with seatd or systemd-logind)",
    )?;
    let seat_name = session.seat();
    let gpu_path = discover_primary_gpu(&seat_name)?;
    info!(gpu = %gpu_path.display(), seat = %seat_name, "opening primary DRM device");

    let fd = session
        .open(
            &gpu_path,
            OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
        )
        .map_err(|err| {
            anyhow::anyhow!("failed to open DRM device {}: {err}", gpu_path.display())
        })?;
    let drm_fd = DrmDeviceFd::new(DeviceFd::from(fd));

    let primary_node = DrmNode::from_path(&gpu_path).map_err(|err| {
        anyhow::anyhow!(
            "failed to resolve DrmNode for {}: {err}",
            gpu_path.display()
        )
    })?;
    let render_node = primary_node
        .node_with_type(NodeType::Render)
        .and_then(Result::ok)
        .unwrap_or(primary_node);

    let (drm, drm_notifier) =
        DrmDevice::new(drm_fd.clone(), true).context("failed to initialize Smithay DRM device")?;
    let gbm = GbmDevice::new(drm_fd.clone()).context("failed to initialize GBM device")?;
    let async_flip_caps = DrmAsyncFlipCaps::probe(&drm);
    let presentation_clk_id = probe_drm_presentation_clock_id(&drm);
    info!(
        presentation_clk_id,
        atomic_async_flip = async_flip_caps.atomic_async_flip,
        legacy_async_flip = async_flip_caps.legacy_async_flip,
        "probed DRM presentation clock and async page-flip capabilities"
    );

    Ok((
        OpenedDrmDevice {
            session,
            seat_name,
            drm_fd,
            primary_node,
            render_node,
            drm,
            gbm,
            async_flip_caps,
            presentation_clk_id,
        },
        DrmStartupNotifiers {
            session_notifier,
            drm_notifier,
        },
    ))
}

fn open_drm_hardware() -> anyhow::Result<(DrmHardwareSetup, DrmStartupNotifiers)> {
    let (dev, notifiers) = open_drm_device_and_nodes()?;
    let saved_monitors = MonitorConfigStore::load_default();
    let discovered = discover_connected_outputs(&dev.drm, true)?;
    if discovered.is_empty() {
        bail!("no connected DRM output found");
    }

    let enabled_candidates = select_crtc_candidates(
        &discovered,
        &saved_monitors,
        &HashSet::new(),
        &HashSet::new(),
    );
    let allocations = allocate_connector_crtcs(&enabled_candidates, &[]);
    if allocations.is_empty() {
        bail!("no connected DRM output with an available CRTC found");
    }
    let allocated_map: HashMap<connector::Handle, crtc::Handle> =
        allocations.iter().copied().collect();

    let primary_node_id = drm_node_id_from_drm_node(dev.primary_node);
    let vulkan_ctx = VulkanHostContext::new_for_drm_node(Some(primary_node_id))
        .context("failed to initialize Stage B VulkanHostContext for DRM device")?;
    info!(
        adapter = %vulkan_ctx.capabilities().adapter_name,
        primary_node = ?primary_node_id,
        dmabuf_export = vulkan_ctx.supports_dmabuf_export(),
        explicit_sync = vulkan_ctx.supports_explicit_sync(),
        connected_outputs = discovered.len(),
        allocated_crtcs = allocations.len(),
        "initialized Stage B VulkanHostContext for bare-metal multi-CRTC DRM backend"
    );

    // Prefer zero-copy Vulkan DMA-BUF panel targets on hardware Vulkan DRM so panels can both be
    // sampled directly in `SceneCompositor` (`texture_view()`) and promoted onto KMS hardware
    // overlay planes (`exported_dmabuf()`), falling back to `InternalTexture` on software Vulkan.
    let panel_target_mode = if vulkan_ctx.supports_dmabuf_export() {
        PanelTargetMode::DmabufOrPixels
    } else {
        PanelTargetMode::InternalTexture
    };
    let panel_host = MemfdPanelHost::with_target_mode(vulkan_ctx, panel_target_mode);
    let scene = StageBSceneHost::new(panel_host.context())
        .context("failed to initialize StageBSceneHost for DRM backend")?;
    let explicit_sync = ExplicitSyncPool::new(panel_host.context());
    let exporter = GbmFramebufferExporter::new(dev.gbm.clone(), Some(dev.render_node));

    Ok((
        DrmHardwareSetup {
            dev,
            saved_monitors,
            discovered,
            allocated_map,
            panel_host,
            scene,
            explicit_sync,
            exporter,
        },
        notifiers,
    ))
}

fn bind_wayland_listener(config: &CompositorConfig) -> anyhow::Result<(ListeningSocket, String)> {
    let listener = match config.socket_name.as_deref() {
        Some(name) => ListeningSocket::bind(name)
            .with_context(|| format!("failed to bind Wayland socket `{name}`"))?,
        None => ListeningSocket::bind_auto("wayland", 1..33)
            .context("failed to bind automatic Wayland socket")?,
    };
    let socket_name = listener
        .socket_name()
        .and_then(|s| s.to_str())
        .context("bound Wayland socket has non-UTF-8 name")?
        .to_owned();
    Ok((listener, socket_name))
}

fn compute_initial_logical_size(hw: &DrmHardwareSetup) -> anyhow::Result<Size> {
    let primary_disc = hw
        .discovered
        .iter()
        .find(|d| hw.allocated_map.contains_key(&d.connector))
        .context("primary allocated DRM connector disappeared during startup")?;
    let primary_saved = hw
        .saved_monitors
        .get_for_output(&primary_disc.name, non_empty_str(&primary_disc.serial))
        .cloned();
    let (primary_mode, primary_scale_120, primary_transform) =
        resolve_connector_mode_and_scale(primary_disc, primary_saved.as_ref());
    let (primary_w, primary_h) = primary_mode.size();
    Ok(logical_output_size(
        u32::from(primary_w),
        u32::from(primary_h),
        primary_scale_120,
        primary_transform,
    ))
}

fn init_wayland_and_state(
    config: &CompositorConfig,
    hw: &DrmHardwareSetup,
) -> anyhow::Result<(StartupDisplayContext, Size)> {
    let display: Display<KylverState> = crate::backend::create_wayland_display()?;
    let (listener, socket_name) = bind_wayland_listener(config)?;
    let theme_store = match config.user_theme_path.clone() {
        Some(path) => kylver_tokens::ThemeStore::load_from_paths(None, Some(path)),
        None => kylver_tokens::ThemeStore::load_default(),
    };
    let initial_logical_size = compute_initial_logical_size(hw)?;
    let mut state = KylverState::new_with_config_paths(
        display.handle(),
        socket_name.clone(),
        initial_logical_size,
        true,
        config.layouts_dir.as_deref(),
        config.workflows_dir.as_deref(),
        config.active_layout.as_deref(),
        theme_store,
        config.keybinds_path.clone(),
        config.settings_socket_path.clone(),
    )?;
    #[cfg(debug_assertions)]
    if crate::ipc::stop_drill_requested()
        || crate::ipc::audio_demo_requested()
        || crate::ipc::panel_inspection_requested()
        || crate::ipc::window_inspection_requested()
        || crate::ipc::launcher_inspection_requested()
    {
        state.suppress_activation_env = true;
    }
    state.set_presentation_clock_id(hw.dev.presentation_clk_id);
    state.max_outcome_strength = Some(kylver_protocol::automation::OutcomeStrength::Presented);
    Ok((
        StartupDisplayContext {
            display,
            listener,
            socket_name,
            state,
        },
        initial_logical_size,
    ))
}

fn log_initialized_slot(
    disc: &DiscoveredConnector,
    slot: &DrmOutputSlot,
    slot_async_capable: bool,
) {
    info!(
        output_id = ?slot.output_id,
        connector = %slot.name,
        crtc_handle = ?slot.crtc,
        width = slot.physical_size.width,
        height = slot.physical_size.height,
        refresh_hz = f64::from(mode_refresh_mhz(&slot.current_mode)) / 1000.0,
        scale = f64::from(slot.scale_120) / 120.0,
        transform = slot.transform,
        in_fence_fd = slot.supports_in_fence,
        primary_plane_formats = slot.primary_plane_formats.len(),
        overlay_planes = slot.overlay_plane_caps.len(),
        hw_cursor = slot.hw_cursor.is_available(),
        hw_ctm = slot.ctm.supported(),
        hw_content_type = slot.content_type.supported(),
        async_flip_capable = slot_async_capable,
        tearing = ?slot.tearing_policy,
        vrr_mode = ?slot.vrr.mode(),
        vrr_capable = slot.vrr.is_capable(),
        gamma_size = slot.gamma.gamma_size(),
        edid_make = %disc.make,
        edid_model = %disc.model,
        "initialized DRM output slot"
    );
}

struct StartupConnectorPlan<'a> {
    disc: &'a DiscoveredConnector,
    summary_spec: OutputSummarySpec,
    hdr_enabled: bool,
    force_hdr_capable: bool,
    explicitly_disabled: bool,
}

struct StartupOutputInitCtx<'a> {
    hw: &'a mut DrmHardwareSetup,
    state: &'a mut KylverState,
    first_configured: bool,
    out: InitialOutputsState,
}

fn build_startup_connector_plan<'a>(
    disc: &'a DiscoveredConnector,
    hw: &DrmHardwareSetup,
    state: &KylverState,
    first_configured: bool,
) -> StartupConnectorPlan<'a> {
    let serial = non_empty_str(&disc.serial);
    let saved_cfg = hw
        .saved_monitors
        .get_for_output(&disc.name, serial)
        .cloned();
    let force_hdr_capable = state
        .hdr_store
        .output_config_for(&disc.name, serial)
        .is_some_and(|c| c.force_hdr_capable);
    let (mode, scale_120, transform) = resolve_connector_mode_and_scale(disc, saved_cfg.as_ref());
    let (x, y) = match saved_cfg.as_ref().and_then(|c| c.x.zip(c.y)) {
        Some(pos) => pos,
        None if !first_configured => (0, 0),
        None => state.outputs.auto_place_origin(),
    };
    let driver_async_capable = hw
        .dev
        .async_flip_caps
        .supports_for_surface(!hw.dev.drm.is_atomic());
    StartupConnectorPlan {
        disc,
        summary_spec: OutputSummarySpec {
            mode,
            scale_120,
            transform,
            x,
            y,
            enabled: true,
            focused: !first_configured,
            mirror_of: saved_cfg.as_ref().and_then(|c| c.mirror_of.clone()),
            vrr: saved_cfg.as_ref().map_or(VrrMode::Off, |c| c.vrr),
            tearing: saved_cfg.as_ref().map_or(TearingPolicy::Off, |c| c.tearing),
            async_flip_capable: driver_async_capable,
        },
        hdr_enabled: saved_cfg.as_ref().is_some_and(|c| c.hdr),
        force_hdr_capable,
        explicitly_disabled: saved_cfg.as_ref().and_then(|c| c.enabled) == Some(false),
    }
}

fn disable_failed_startup_slot(
    ctx: &mut StartupOutputInitCtx<'_>,
    target: (OutputId, crtc::Handle),
    disc: &DiscoveredConnector,
    err: &anyhow::Error,
) {
    let (output_id, crtc_handle) = target;
    warn!(
        ?output_id,
        connector = %disc.name,
        ?crtc_handle,
        error = %err,
        "failed to initialize DRM output slot; leaving disabled"
    );
    if let Some(mut info) = ctx.state.outputs.get(output_id).map(|m| m.info.clone()) {
        info.enabled = false;
        info.vrr_active = false;
        let _ = ctx.state.reconfigure_output(output_id, info);
    }
    ctx.state.set_output_gamma_size(output_id, 0);
    ctx.out.overflow_connectors.insert(output_id, disc.clone());
}

fn init_allocated_startup_output(
    ctx: &mut StartupOutputInitCtx<'_>,
    plan: StartupConnectorPlan<'_>,
    crtc_handle: crtc::Handle,
) {
    let build_mode = plan.summary_spec.mode;
    let build_scale_120 = plan.summary_spec.scale_120;
    let build_transform = plan.summary_spec.transform;
    let build_tearing = plan.summary_spec.tearing;
    let build_vrr = plan.summary_spec.vrr;
    let build_hdr = plan.hdr_enabled;
    let build_force_hdr = plan.force_hdr_capable;
    let summary = build_output_summary_for_connector(plan.disc, plan.summary_spec);
    let output_id = if !ctx.first_configured {
        ctx.state.configure_primary_output(summary);
        ctx.first_configured = true;
        let id = ctx
            .state
            .primary_output()
            .map_or(OutputId::DEFAULT, |primary| primary.id);
        ctx.state
            .dispatch(kylver_core::Action::SetOutputMonitorIdentity {
                output: id,
                identity: Box::new(plan.disc.monitor_identity.clone()),
            });
        id
    } else {
        ctx.state
            .add_output_with_identity(summary, plan.disc.monitor_identity.clone())
    };

    ctx.state
        .color_management
        .set_output_edid_primaries(output_id, plan.disc.edid_hdr_caps.chromaticity);
    let build_spec = OutputSlotBuildSpec {
        output_id,
        disc: plan.disc,
        crtc_handle,
        mode: build_mode,
        scale_120: build_scale_120,
        transform: build_transform,
        mirror_of: ctx.state.outputs.get(output_id).and_then(|m| m.mirror_of),
        tearing_policy: build_tearing,
        vrr_mode: build_vrr,
        hdr_enabled: build_hdr,
        force_hdr_capable: build_force_hdr,
    };
    let devices = OutputSlotDevices {
        drm: &mut ctx.hw.dev.drm,
        drm_fd: &ctx.hw.dev.drm_fd,
        gbm: &ctx.hw.dev.gbm,
        vulkan_ctx: ctx.hw.panel_host.context(),
    };
    match create_drm_output_slot(devices, build_spec, true) {
        Ok(slot) => {
            finalize_startup_slot_state(ctx, output_id, &slot, (plan.disc, build_force_hdr));
            ctx.out.crtc_to_output.insert(crtc_handle, output_id);
            ctx.out.outputs.insert(output_id, slot);
        }
        Err(err) => disable_failed_startup_slot(ctx, (output_id, crtc_handle), plan.disc, &err),
    }
}

fn finalize_startup_slot_state(
    ctx: &mut StartupOutputInitCtx<'_>,
    output_id: OutputId,
    slot: &DrmOutputSlot,
    disc_and_force: (&DiscoveredConnector, bool),
) {
    let (disc, build_force_hdr) = disc_and_force;
    let slot_async_capable = slot.async_flip_capable(ctx.hw.dev.async_flip_caps);
    let can_hdr = slot_is_hdr_capable(
        slot,
        ctx.hw.dev.drm.is_atomic(),
        ctx.hw.panel_host.context().supports_dmabuf_export(),
        ctx.hw.panel_host.context().drm_format_modifiers(),
        build_force_hdr,
    );
    if let Some(managed) = ctx.state.outputs.get_mut(output_id) {
        managed.info.async_flip_capable = slot_async_capable;
        managed.info.hdr_capable = can_hdr;
        managed.info.hdr_enabled = slot.hdr_enabled;
    }
    ctx.state
        .set_output_gamma_size(output_id, slot.gamma.gamma_size());
    ctx.state.set_output_hdr_active(output_id, slot.hdr_enabled);
    if let Some(info) = ctx.state.outputs.get(output_id).map(|m| m.info.clone()) {
        let _ = ctx
            .state
            .reload_output_calibration_with_primaries(output_id, &info);
    }
    let _ = ctx
        .state
        .set_output_vrr_state(output_id, slot.vrr.is_capable(), slot.vrr.is_active());
    log_initialized_slot(disc, slot, slot_async_capable);
}

fn init_overflow_startup_output(
    ctx: &mut StartupOutputInitCtx<'_>,
    mut plan: StartupConnectorPlan<'_>,
) {
    if !plan.explicitly_disabled {
        warn!(
            connector = %plan.disc.name,
            connected_outputs = ctx.hw.discovered.len(),
            allocated_crtcs = ctx.hw.allocated_map.len(),
            "DRM CRTC starvation: no free CRTC for connected display; leaving disabled in OutputRegistry"
        );
    }
    plan.summary_spec.enabled = false;
    plan.summary_spec.focused = false;
    let mut summary = build_output_summary_for_connector(plan.disc, plan.summary_spec);
    let hdr_ctrl = super::hdr::DrmHdrController::probe(&ctx.hw.dev.drm, plan.disc.connector);
    summary.hdr_capable = connector_is_hdr_capable_crtc_free(
        &ctx.hw.dev.drm,
        CrtcFreeHdrProbe {
            is_atomic: ctx.hw.dev.drm.is_atomic(),
            supports_dmabuf_export: ctx.hw.panel_host.context().supports_dmabuf_export(),
            hdr_props_supported: hdr_ctrl.is_supported(),
            edid_is_hdr_capable: plan.disc.edid_hdr_caps.is_hdr_capable(),
            force_hdr_capable: plan.force_hdr_capable,
            possible_crtcs: &plan.disc.possible_crtcs,
            vulkan_modifiers: ctx.hw.panel_host.context().drm_format_modifiers(),
        },
    );
    let output_id = ctx
        .state
        .add_output_with_identity(summary, plan.disc.monitor_identity.clone());
    ctx.state
        .color_management
        .set_output_edid_primaries(output_id, plan.disc.edid_hdr_caps.chromaticity);
    ctx.state.set_output_gamma_size(output_id, 0);
    ctx.state.set_output_hdr_active(output_id, false);
    ctx.out
        .overflow_connectors
        .insert(output_id, plan.disc.clone());
}

fn init_startup_outputs(
    hw: &mut DrmHardwareSetup,
    state: &mut KylverState,
    initial_logical_size: Size,
) -> anyhow::Result<InitialOutputsState> {
    let discovered = hw.discovered.clone();
    let mut ctx = StartupOutputInitCtx {
        hw,
        state,
        first_configured: false,
        out: InitialOutputsState {
            outputs: BTreeMap::new(),
            crtc_to_output: HashMap::new(),
            overflow_connectors: BTreeMap::new(),
        },
    };

    for disc in &discovered {
        let plan = build_startup_connector_plan(disc, ctx.hw, ctx.state, ctx.first_configured);
        if let Some(&crtc_handle) = ctx.hw.allocated_map.get(&disc.connector) {
            init_allocated_startup_output(&mut ctx, plan, crtc_handle);
        } else {
            init_overflow_startup_output(&mut ctx, plan);
        }
    }

    if ctx.out.outputs.is_empty() {
        bail!("failed to initialize any active DRM output surface");
    }

    // Resolve any `mirror_of` targets after all startup outputs are registered.
    for (&output_id, slot) in &mut ctx.out.outputs {
        slot.mirror_of = ctx.state.outputs.get(output_id).and_then(|m| m.mirror_of);
    }

    ctx.state.reload_workspace_layouts();

    let primary_rect = ctx
        .state
        .primary_output()
        .map(|o| o.logical_rect)
        .unwrap_or_else(|| {
            Rect::new(
                0.0,
                0.0,
                initial_logical_size.width as f32,
                initial_logical_size.height as f32,
            )
        });
    ctx.state.place_initial_pointer_at_rect_center(primary_rect);
    Ok(ctx.out)
}

fn init_ipc_dmabuf_and_xwayland(
    config: &CompositorConfig,
    hw: &DrmHardwareSetup,
    display_ctx: &mut StartupDisplayContext,
    initial_outputs: &InitialOutputsState,
) -> StartupServices {
    let control_socket_path =
        resolve_control_socket_path(config.control_socket.as_deref(), &display_ctx.socket_name);
    let ipc_server = match IpcServer::bind_with_broker(
        control_socket_path,
        config.broker_binary.as_deref(),
    ) {
        Ok(srv) => Some(srv),
        Err(err) => {
            warn!(error = %err, "failed to bind DRM control IPC socket; continuing without kylverctl IPC");
            None
        }
    };

    // Advertise Vulkan-driven zwp_linux_dmabuf_v1 (with KMS SCANOUT preference tranche) and
    // wp_linux_drm_syncobj_manager_v1 for zero-copy explicit-sync clients.
    let initial_dmabuf_formats = display_ctx
        .state
        .primary_output()
        .and_then(|o| initial_outputs.outputs.get(&o.id))
        .or_else(|| initial_outputs.outputs.values().next())
        .map(|slot| slot.primary_plane_formats.clone())
        .unwrap_or_default();
    let dmabuf_advertised = display_ctx.state.init_dmabuf_from_vulkan(
        hw.panel_host.context().drm_format_modifiers(),
        Some(&initial_dmabuf_formats),
        Some(hw.dev.render_node.dev_id()),
    );
    let syncobj_status = display_ctx.state.init_drm_syncobj(
        Some(hw.dev.drm_fd.clone()),
        hw.panel_host.context().supports_explicit_sync(),
    );

    let xwayland = match XWaylandHost::start(&mut display_ctx.state) {
        Ok(xw) => Some(xw),
        Err(err) => {
            warn!(error = %err, "XWayland disabled; continuing with native Wayland only");
            None
        }
    };

    StartupServices {
        ipc_server,
        xwayland,
        dmabuf_advertised,
        syncobj_status,
    }
}

fn init_libinput_for_seat(
    session: &LibSeatSession,
    seat_name: &str,
) -> anyhow::Result<(Libinput, LibinputInputBackend)> {
    let mut libinput_context =
        Libinput::new_with_udev(LibinputSessionInterface::from(session.clone()));
    libinput_context
        .udev_assign_seat(seat_name)
        .map_err(|()| anyhow::anyhow!("failed to assign libinput seat `{seat_name}`"))?;
    let libinput_backend = LibinputInputBackend::new(libinput_context.clone());
    Ok((libinput_context, libinput_backend))
}

fn publish_startup_session_env(
    config: &CompositorConfig,
    display_ctx: &StartupDisplayContext,
    services: &StartupServices,
) -> (SessionEnv, Vec<(String, String)>, SessionEnvSync, bool) {
    let session_env = build_session_env(
        &display_ctx.socket_name,
        services.ipc_server.as_ref().map(IpcServer::socket_path),
        config.enable_keyring,
    );
    let session_env_pairs = session_env.as_pairs();
    let session_env_sync = SessionEnvSync::new();
    let session_env_published = if display_ctx.state.should_publish_activation_env() {
        let report = session_env_sync.publish_startup(&session_env);
        debug!(
            systemd_updated = report.systemd_updated,
            dbus_updated = report.dbus_updated,
            "published compositor startup session environment"
        );
        report.systemd_updated
    } else {
        false
    };
    (
        session_env,
        session_env_pairs,
        session_env_sync,
        session_env_published,
    )
}

fn prepare_supervisors_and_publish_env(
    config: &CompositorConfig,
    display_ctx: &mut StartupDisplayContext,
    services: &StartupServices,
) -> PreparedStartupEnv {
    let external_trust = (config.shell_ownership == ShellOwnershipMode::ExternalSystemd)
        .then(|| ExternalShellTrustConfig::for_current_user(config.shell_binary.as_deref()));
    let (session_env, session_env_pairs, session_env_sync, session_env_published) =
        publish_startup_session_env(config, display_ctx, services);

    let shell_supervisor =
        ShellSupervisor::with_defaults(config.shell_ownership, config.shell_binary.clone());
    let locker_supervisor = LockerSupervisor::with_defaults(config.shell_binary.clone());
    display_ctx.state.sync_shell_supervisor_telemetry(
        shell_supervisor.mode(),
        shell_supervisor.status(),
        shell_supervisor.restart_count(),
    );

    PreparedStartupEnv {
        shell_supervisor,
        locker_supervisor,
        external_trust,
        session_env,
        session_env_pairs,
        session_env_sync,
        session_env_published,
    }
}

struct ReadyFileFailureCleanup {
    display_ctx: StartupDisplayContext,
    services: StartupServices,
    loop_init: EventLoopInitOutcome,
    prepared: PreparedStartupEnv,
    signal_watcher: Arc<ShutdownSignalWatcher>,
}

fn cleanup_after_ready_file_error(mut cleanup: ReadyFileFailureCleanup) {
    if let Some(ref mut xw) = cleanup.services.xwayland {
        xw.shutdown(&mut cleanup.display_ctx.state);
    }
    drop(cleanup.services.ipc_server);
    drop(cleanup.display_ctx.listener);
    drop(cleanup.loop_init.event_loop);
    if cleanup.prepared.session_env_published {
        let _ = cleanup.prepared.session_env_sync.unset_session_env();
    }
    drop(cleanup.signal_watcher);
}

fn activate_supervisors_and_sd_notify(
    display_ctx: &mut StartupDisplayContext,
    mut prepared: PreparedStartupEnv,
) -> StartupSupervisors {
    let sd_notify = SdNotifyGuard::notify_ready(&format!(
        "kylver DRM compositor listening on {}",
        display_ctx.socket_name
    ));
    prepared.shell_supervisor.start_initial(
        &display_ctx.display.handle(),
        &display_ctx.socket_name,
        &prepared.session_env_pairs,
        Instant::now(),
    );
    display_ctx.state.sync_shell_supervisor_telemetry(
        prepared.shell_supervisor.mode(),
        prepared.shell_supervisor.status(),
        prepared.shell_supervisor.restart_count(),
    );

    StartupSupervisors {
        shell_supervisor: prepared.shell_supervisor,
        locker_supervisor: prepared.locker_supervisor,
        external_trust: prepared.external_trust,
        session_env: prepared.session_env,
        session_env_pairs: prepared.session_env_pairs,
        session_env_sync: prepared.session_env_sync,
        session_env_published: prepared.session_env_published,
        sd_notify,
    }
}

fn log_startup_banner(
    display_ctx: &StartupDisplayContext,
    services: &StartupServices,
    supervisors: &StartupSupervisors,
    outputs: &BTreeMap<OutputId, DrmOutputSlot>,
) {
    let active_names: Vec<&str> = outputs.values().map(|s| s.name.as_str()).collect();
    let any_hw_ctm = outputs.values().any(|s| s.ctm.supported());
    info!(
        wayland_display = %display_ctx.socket_name,
        control_socket = ?services.ipc_server.as_ref().map(IpcServer::socket_path),
        shell_ownership = supervisors.shell_supervisor.mode().as_str(),
        outputs = ?active_names,
        dmabuf_advertised = services.dmabuf_advertised,
        hw_ctm = any_hw_ctm,
        syncobj_status = ?services.syncobj_status,
        active_layout = %display_ctx.state.layout_registry.active_id(),
        luau_layout_loaded = display_ctx.state.layout_registry.is_plugin_loaded(),
        workflows = ?display_ctx.state.workflow_registry.loaded_ids(),
        "kylver Stage B Vulkan multi-CRTC DRM compositor started (Mod: Super, Ctrl+Alt+F1..F12: switch VT, Mod+Return: terminal, Mod+1..0: workspaces, Mod+Slash: shortcuts, Mod+Shift+E: quit)"
    );
}

fn init_dpms_controller(
    lock_policy: &DrmLockPowerPolicy,
    outputs: &BTreeMap<OutputId, DrmOutputSlot>,
) -> DpmsController {
    let mut dpms = DpmsController::with_wake_grace(lock_policy.wake_grace);
    dpms.set_lid_close_action(lock_policy.lid_close_action);
    for slot in outputs.values() {
        dpms.register_output(&slot.name, OutputPowerState::On);
    }
    dpms
}

fn launch_startup_commands_and_autostart(
    config: &CompositorConfig,
    state: &KylverState,
    session_env: &SessionEnv,
    session_env_sync: &SessionEnvSync,
) {
    spawn_initial_command(&config.spawn_command, session_env);
    if config.enable_autostart && !state.headless_mode {
        let systemd_autostart_active = session_env_sync.is_systemd_autostart_active();
        let report =
            AutostartRunner::launch_if_not_systemd_managed(session_env, systemd_autostart_active);
        debug!(
            skipped_systemd = report.skipped_systemd,
            launched = report.launched_immediate.len(),
            delayed = report.scheduled_delayed.len(),
            failed = report.failed.len(),
            "completed XDG autostart evaluation"
        );
    }
}

struct RuntimeBuildInputs {
    // Drop order is defensive for panic unwinds: output slots (`initial_outputs`) and client/IPC
    // state drop before Vulkan/GBM/DRM/libseat (`hw`).
    initial_outputs: InitialOutputsState,
    ipc_server: Option<IpcServer>,
    dbus_bridge: DbusBridge,
    logind: LogindBridge,
    libinput_context: Libinput,
    loop_handle: LoopHandle<'static, DrmRuntime>,
    display_ctx: StartupDisplayContext,
    hw: DrmHardwareSetup,
    config: CompositorConfig,
    signal_watcher: Arc<ShutdownSignalWatcher>,
}

fn build_and_prime_drm_runtime(
    inputs: RuntimeBuildInputs,
) -> (DrmRuntime, Display<KylverState>, ListeningSocket, String) {
    let lock_policy = DrmLockPowerPolicy::load_default();
    let power_button_action = load_power_button_action_default();
    let dpms = init_dpms_controller(&lock_policy, &inputs.initial_outputs.outputs);
    let last_core_dpms_on = inputs.display_ctx.state.core.is_dpms_on();

    let mut rt = DrmRuntime {
        state: inputs.display_ctx.state,
        display_handle: inputs.display_ctx.display.handle(),
        loop_handle: inputs.loop_handle,
        session: inputs.hw.dev.session,
        libinput_context: inputs.libinput_context,
        devices: DeviceRegistry::new(),
        keyboard_leds: KeyboardLedTracker::new(),
        primary_node: inputs.hw.dev.primary_node,
        render_node: inputs.hw.dev.render_node,
        async_flip_caps: inputs.hw.dev.async_flip_caps,
        frame_scheduling_mode_override: inputs.config.frame_scheduling,
        render_margin_us_override: inputs.config.render_margin_us,
        late_latch_timer: LateLatchTimer::new(),
        crtc_to_output: inputs.initial_outputs.crtc_to_output,
        overflow_connectors: inputs.initial_outputs.overflow_connectors,
        outputs: inputs.initial_outputs.outputs,
        explicit_sync: inputs.hw.explicit_sync,
        pending_release_syncs: PendingReleaseSyncQueue::new(),
        wgpu_maintenance: DrmWgpuMaintenance::new(),
        loop_readiness: DrmLoopReadiness::initial(),
        scene: inputs.hw.scene,
        panel_host: inputs.hw.panel_host,
        exporter: inputs.hw.exporter,
        client_fb_cache: ClientFramebufferCache::new(MAX_CLIENT_FB_CACHE_ENTRIES),
        overlay_fb_cache: HashMap::new(),
        gbm: inputs.hw.dev.gbm,
        drm: inputs.hw.dev.drm,
        drm_fd: inputs.hw.dev.drm_fd,
        ipc_server: inputs.ipc_server,
        dbus_bridge: inputs.dbus_bridge,
        logind: inputs.logind,
        dpms,
        lock_policy,
        power_button_action,
        last_core_dpms_on,
        locked_frame_submitted: false,
        consumed_ssd_buttons: HashSet::new(),
        session_active: true,
        last_inactive_frame_cb: Instant::now(),
        vt_switch_hdr_recovery_deadline: None,
        last_empty_output_reprobe: None,
        clamshell_disabled_outputs: HashSet::new(),
        validator_snapshot: None,
    };
    let validator_snapshot =
        std::rc::Rc::new(std::cell::RefCell::new(DrmValidatorSnapshot::default()));
    rt.validator_snapshot = Some(std::rc::Rc::clone(&validator_snapshot));
    refresh_drm_validator_snapshot(&rt);
    rt.state
        .output_management
        .set_validator(Some(build_drm_output_validator(
            rt.drm_fd.clone(),
            rt.gbm.clone(),
            std::rc::Rc::clone(&validator_snapshot),
        )));
    let resolver_snapshot = std::rc::Rc::clone(&validator_snapshot);
    let resolver_drm_fd = rt.drm_fd.clone();
    rt.state.set_hdr_capability_resolver(Some(Box::new(
        move |output_id, _summary, force_hdr_capable| {
            let snap = resolver_snapshot.borrow();
            if let Some(active) = snap.active_slots.iter().find(|s| s.output_id == output_id) {
                let has_10bit = super::formats::negotiate_scanout_format_for_hdr(
                    &active.primary_plane_formats,
                    &snap.vulkan_modifiers,
                    snap.supports_dmabuf_export,
                    true,
                )
                .is_some();
                return super::hdr::HdrCapabilityInputs {
                    is_atomic: snap.is_atomic,
                    supports_dmabuf_export: snap.supports_dmabuf_export,
                    hdr_props_supported: active.hdr_props.is_supported(),
                    has_shared_10bit_pq_format: has_10bit,
                    edid_is_hdr_capable: active.edid_is_hdr_capable,
                    force_hdr_capable,
                }
                .is_hdr_capable();
            }
            if let Some(overflow) = snap
                .overflow_connectors
                .iter()
                .find(|o| o.output_id == output_id)
            {
                return connector_is_hdr_capable_crtc_free(
                    &resolver_drm_fd,
                    CrtcFreeHdrProbe {
                        is_atomic: snap.is_atomic,
                        supports_dmabuf_export: snap.supports_dmabuf_export,
                        hdr_props_supported: overflow.hdr_props.is_supported(),
                        edid_is_hdr_capable: overflow.edid_is_hdr_capable,
                        force_hdr_capable,
                        possible_crtcs: &overflow.possible_crtcs,
                        vulkan_modifiers: &snap.vulkan_modifiers,
                    },
                );
            }
            false
        },
    )));
    drain_pending_libinput_events(&mut rt);
    let _ = poll_drm_logind(&mut rt, false, Instant::now());
    flush_pending_drm_keyboard_leds(&mut rt);
    sync_all_hw_cursors(&mut rt);
    sync_drm_gamma_and_night_light(&mut rt);

    if let Some(sig) = inputs.signal_watcher.drain_signal() {
        info!(
            signal = %sig,
            "received shutdown signal during startup; stopping DRM compositor"
        );
        rt.state.should_quit = true;
    }

    (
        rt,
        inputs.display_ctx.display,
        inputs.display_ctx.listener,
        inputs.display_ctx.socket_name,
    )
}

struct EventLoopInitOutcome {
    event_loop: EventLoop<'static, DrmRuntime>,
    loop_handle: LoopHandle<'static, DrmRuntime>,
    libinput_context: Libinput,
    dbus_bridge: DbusBridge,
    logind: LogindBridge,
}

struct CalloopSetupInputs<'a> {
    hw: &'a DrmHardwareSetup,
    notifiers: DrmStartupNotifiers,
    display_ctx: &'a mut StartupDisplayContext,
    services: &'a StartupServices,
    signal_watcher: Arc<ShutdownSignalWatcher>,
}

fn setup_calloop_and_bridges(
    inputs: CalloopSetupInputs<'_>,
) -> anyhow::Result<EventLoopInitOutcome> {
    let (libinput_context, libinput_backend) =
        init_libinput_for_seat(&inputs.hw.dev.session, &inputs.hw.dev.seat_name)?;
    let event_loop: EventLoop<DrmRuntime> =
        EventLoop::try_new().context("failed to create calloop EventLoop")?;
    let loop_handle = event_loop.handle();
    let (dbus_bridge, logind) = register_all_calloop_sources(
        &loop_handle,
        DrmCalloopSources {
            seat_name: &inputs.hw.dev.seat_name,
            session_notifier: inputs.notifiers.session_notifier,
            drm_notifier: inputs.notifiers.drm_notifier,
            libinput_backend,
            listener: &inputs.display_ctx.listener,
            display: &mut inputs.display_ctx.display,
            xwayland: inputs.services.xwayland.as_ref(),
            ipc_server: inputs.services.ipc_server.as_ref(),
            signal_watcher: inputs.signal_watcher,
            state: &inputs.display_ctx.state,
        },
    )?;
    Ok(EventLoopInitOutcome {
        event_loop,
        loop_handle,
        libinput_context,
        dbus_bridge,
        logind,
    })
}

struct SessionBundleInputs {
    xwayland: Option<XWaylandHost>,
    supervisors: StartupSupervisors,
    event_loop: EventLoop<'static, DrmRuntime>,
    signal_watcher: Arc<ShutdownSignalWatcher>,
    rt: DrmRuntime,
    display: Display<KylverState>,
    listener: ListeningSocket,
    socket_name: String,
    shell_ownership: ShellOwnershipMode,
}

fn assemble_drm_session_bundle(i: SessionBundleInputs) -> DrmSessionBundle {
    DrmSessionBundle {
        xwayland: i.xwayland,
        locker_supervisor: i.supervisors.locker_supervisor,
        shell_supervisor: i.supervisors.shell_supervisor,
        listener: i.listener,
        sd_notify: i.supervisors.sd_notify,
        event_loop: i.event_loop,
        signal_watcher: i.signal_watcher,
        rt: i.rt,
        display: i.display,
        external_trust: i.supervisors.external_trust,
        socket_name: i.socket_name,
        session_env_pairs: i.supervisors.session_env_pairs,
        shell_ownership: i.shell_ownership,
        session_env_sync: i.supervisors.session_env_sync,
        session_env_published: i.supervisors.session_env_published,
    }
}

/// Initializes DRM/GBM/Vulkan hardware, Wayland/IPC/XWayland sockets, `calloop` sources, session
/// environment, and shell/locker supervisors.
pub(super) fn initialize_drm_session(config: CompositorConfig) -> anyhow::Result<DrmSessionBundle> {
    let signal_watcher = Arc::new(
        ShutdownSignalWatcher::new().context("failed to register POSIX shutdown signal watcher")?,
    );
    let (mut hw, notifiers) = open_drm_hardware()?;
    let (mut display_ctx, initial_logical_size) = init_wayland_and_state(&config, &hw)?;
    let initial_outputs =
        init_startup_outputs(&mut hw, &mut display_ctx.state, initial_logical_size)?;
    let services = init_ipc_dmabuf_and_xwayland(&config, &hw, &mut display_ctx, &initial_outputs);
    let loop_init = setup_calloop_and_bridges(CalloopSetupInputs {
        hw: &hw,
        notifiers,
        display_ctx: &mut display_ctx,
        services: &services,
        signal_watcher: Arc::clone(&signal_watcher),
    })?;

    let prepared = prepare_supervisors_and_publish_env(&config, &mut display_ctx, &services);
    if let Some(path) = config.ready_file.as_deref()
        && let Err(err) = crate::write_ready_file(path, &display_ctx.socket_name)
    {
        cleanup_after_ready_file_error(ReadyFileFailureCleanup {
            display_ctx,
            services,
            loop_init,
            prepared,
            signal_watcher,
        });
        return Err(err);
    }
    let supervisors = activate_supervisors_and_sd_notify(&mut display_ctx, prepared);
    log_startup_banner(
        &display_ctx,
        &services,
        &supervisors,
        &initial_outputs.outputs,
    );
    launch_startup_commands_and_autostart(
        &config,
        &display_ctx.state,
        &supervisors.session_env,
        &supervisors.session_env_sync,
    );

    let shell_ownership = config.shell_ownership;
    let (rt, display, listener, socket_name) = build_and_prime_drm_runtime(RuntimeBuildInputs {
        config,
        hw,
        display_ctx,
        initial_outputs,
        ipc_server: services.ipc_server,
        libinput_context: loop_init.libinput_context,
        loop_handle: loop_init.loop_handle,
        dbus_bridge: loop_init.dbus_bridge,
        logind: loop_init.logind,
        signal_watcher: Arc::clone(&signal_watcher),
    });

    Ok(assemble_drm_session_bundle(SessionBundleInputs {
        xwayland: services.xwayland,
        supervisors,
        event_loop: loop_init.event_loop,
        signal_watcher,
        rt,
        display,
        listener,
        socket_name,
        shell_ownership,
    }))
}

/// Executes the deterministic DRM teardown sequence (XWayland, supervisors, hardware cursor/CTM/
/// gamma reset, pending explicit syncs, sockets, systemd env unset, and `STOPPING=1`).
pub(super) fn teardown_drm_session(mut bundle: DrmSessionBundle) {
    // 1. Stop XWayland first (suppresses automatic restarts during shutdown).
    if let Some(ref mut xw) = bundle.xwayland {
        xw.shutdown(&mut bundle.rt.state);
    }
    // 2. Gracefully stop any compositor-owned kylver-shell and built-in locker child processes.
    bundle.locker_supervisor.shutdown(Duration::from_secs(2));
    bundle.shell_supervisor.shutdown(Duration::from_secs(2));
    // 3. Revert unconfirmed HDR outputs, flush hdr.toml, release cursors, reset CTM/gamma/HDR.
    bundle.rt.state.shutdown_hdr_state();
    for slot in bundle.rt.outputs.values_mut() {
        slot.hw_cursor.release();
        slot.ctm.reset(&bundle.rt.drm, slot.crtc);
        slot.gamma.reset(&bundle.rt.drm, slot.crtc);
        if bundle.rt.session_active {
            clear_slot_crtc_atomic(&bundle.rt.drm, slot, true);
        } else {
            slot.hdr.destroy_active_blob(&bundle.rt.drm);
        }
    }
    bundle.rt.pending_release_syncs.signal_all_and_clear();
    // 4. Drop control IPC server (flushes pending responses & removes socket) and Wayland listener.
    drop(bundle.rt.ipc_server.take());
    drop(bundle.listener);
    // 5. Unset exported systemd user session environment keys if published on startup.
    if bundle.session_env_published {
        let _ = bundle.session_env_sync.unset_session_env();
    }
    // 6. Emit STOPPING=1 via SdNotifyGuard drop.
    drop(bundle.sd_notify);
    drop(bundle.event_loop);
    drop(bundle.signal_watcher);

    info!(wayland_display = %bundle.socket_name, "kylver Stage B DRM compositor exited");
}
