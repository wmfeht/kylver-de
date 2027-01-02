// SPDX-License-Identifier: MIT

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use kylver_core::{OutputId, Size};
use kylver_gpu::{ExplicitSyncPool, MemfdPanelHost, PanelTargetMode, VulkanHostContext};
use smithay::{
    backend::{
        drm::{DrmDevice, DrmDeviceFd, DrmDeviceNotifier, DrmNode},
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
    connectors::{
        DiscoveredConnector, allocate_connector_crtcs, choose_seat_drm_gpus,
        discover_connected_outputs,
    },
    cursor_sync::sync_all_hw_cursors,
    dpms_lid::{load_power_button_action_default, poll_drm_logind},
    formats::drm_node_id_from_drm_node,
    gamma::sync_drm_gamma_and_night_light,
    gpu_discovery::is_dumb_only_gpu,
    gpu_hotplug::{build_active_drm_gpu, open_secondary_startup_gpu},
    gpu_state::{DrmGpuLifecycle, DrmGpuMetadata, DrmGpuSlot},
    hdr::{
        clear_slot_crtc_atomic,
        validator::{
            DrmValidatorSnapshot, build_drm_hdr_capability_resolver, build_drm_output_validator,
            refresh_drm_validator_snapshot,
        },
    },
    input::{KeyboardLedTracker, drain_pending_libinput_events, flush_pending_drm_keyboard_leds},
    modes::{non_empty_str, resolve_connector_mode_and_scale},
    outputs_multi_gpu::disambiguate_all_connected_output_names,
    outputs_reconcile::select_crtc_candidates,
    runtime::{DrmLoopReadiness, DrmOutputSlot, DrmRuntime, DrmWgpuMaintenance, LateLatchTimer},
    session_events::{DrmCalloopSources, register_all_calloop_sources},
    startup_outputs::{InitialOutputsState, init_startup_outputs},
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
    session::{SessionEnv, SessionEnvSync},
    shell_protocol::ExternalShellTrustConfig,
    signals::ShutdownSignalWatcher,
    spawn_initial_command,
    state::KylverState,
    syncobj::PendingReleaseSyncQueue,
    xwayland::XWaylandHost,
};

pub(super) struct OpenedDrmDevice {
    // Drop order is load-bearing on startup error unwind: caches/GBM/DRM device handles drop
    // before closing the underlying DRM fd and releasing the libseat session.
    pub(super) gpus: HashMap<DrmNode, DrmGpuSlot>,
    session: LibSeatSession,
    seat_name: String,
    pub(super) primary_node: DrmNode,
    render_node: DrmNode,
    allow_dormant_secondary: bool,
    dormant_teardown_delay: Duration,
    secondary_copy_mode: kylver_tokens::SecondaryCopyMode,
    secondary_gpu_filter: super::gpu_discovery::SecondaryGpuFilter,
    presentation_clk_id: u32,
}

struct DrmStartupNotifiers {
    // Drop order mirrors `drm.rs` reverse declaration order: DRM notifiers before session notifier.
    drm_notifiers: Vec<(DrmNode, DrmDeviceNotifier)>,
    session_notifier: LibSeatSessionNotifier,
}

pub(super) struct DrmHardwareSetup {
    // Drop order is load-bearing on startup error unwind: `explicit_sync` destroys Vulkan
    // semaphores/fences via `VkDevice` and must drop before `scene` and `panel_host`
    // (`VulkanHostContext`), which must drop before GBM/DRM/libseat (`dev`).
    explicit_sync: ExplicitSyncPool,
    scene: StageBSceneHost,
    pub(super) panel_host: MemfdPanelHost,
    pub(super) saved_monitors: MonitorConfigStore,
    pub(super) discovered: Vec<(DrmNode, DiscoveredConnector)>,
    pub(super) allocated_map: HashMap<(DrmNode, connector::Handle), crtc::Handle>,
    pub(super) dev: OpenedDrmDevice,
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
    pub(super) session_env_sync: SessionEnvSync,
    pub(super) session_env_published: bool,
}

fn open_primary_gpu_slot(
    session: &mut LibSeatSession,
    selected: super::gpu_discovery::SelectedGpu,
) -> anyhow::Result<(DrmNode, DrmNode, DrmGpuSlot, DrmDeviceNotifier, u32)> {
    let gpu_path = selected.card_path.clone();
    let fd = session
        .open(
            &gpu_path,
            OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
        )
        .map_err(|err| {
            anyhow::anyhow!("failed to open DRM device {}: {err}", gpu_path.display())
        })?;
    let drm_fd = DrmDeviceFd::new(DeviceFd::from(fd));
    let (primary_node, render_node) = selected.resolve_drm_nodes()?;
    let (drm, notifier) =
        DrmDevice::new(drm_fd.clone(), true).context("failed to initialize Smithay DRM device")?;
    let dumb_only = is_dumb_only_gpu(selected.render_node, &selected.driver);
    let meta = DrmGpuMetadata {
        primary_node,
        render_node,
        card_path: gpu_path.clone(),
        pci_bus_id: selected.pci_bus_id,
        driver: selected.driver,
        boot_vga: selected.boot_vga,
        gpu_class: selected.gpu_class,
    };
    let active = build_active_drm_gpu(&meta, drm, drm_fd, dumb_only);
    if !dumb_only && active.gbm.is_none() {
        bail!("failed to initialize GBM device for {}", gpu_path.display());
    }
    let clk_id = active.presentation_clk_id;
    info!(
        presentation_clk_id = clk_id,
        dumb_only,
        boot_vga = meta.boot_vga,
        atomic_async_flip = active.async_flip_caps.atomic_async_flip,
        legacy_async_flip = active.async_flip_caps.legacy_async_flip,
        "probed primary DRM presentation clock and async page-flip capabilities"
    );
    Ok((
        primary_node,
        render_node,
        DrmGpuSlot {
            meta,
            state: DrmGpuLifecycle::Active(Box::new(active)),
        },
        notifier,
        clk_id,
    ))
}

fn open_drm_device_and_nodes(
    config: &CompositorConfig,
    saved_monitors: &MonitorConfigStore,
) -> anyhow::Result<(OpenedDrmDevice, DrmStartupNotifiers)> {
    let (mut session, session_notifier) = LibSeatSession::new().context(
        "failed to open libseat session (launch from a Linux VT with seatd or systemd-logind)",
    )?;
    let seat_name = session.seat();
    let seat_selection = choose_seat_drm_gpus(&seat_name, config, saved_monitors)?;
    let selected = seat_selection.primary;
    info!(
        gpu = %selected.card_path.display(),
        pci_bus_id = ?selected.pci_bus_id,
        seat = %seat_name,
        discovered_gpus = selected.discovered_gpus,
        "opening primary DRM device"
    );
    let (primary_node, render_node, primary_slot, primary_notifier, presentation_clk_id) =
        open_primary_gpu_slot(&mut session, selected)?;

    let mut gpus = HashMap::from([(primary_node, primary_slot)]);
    let mut drm_notifiers = vec![(primary_node, primary_notifier)];
    for secondary in seat_selection.secondaries {
        let Some((sec_node, slot, maybe_notifier)) = open_secondary_startup_gpu(
            &mut session,
            secondary,
            seat_selection.allow_dormant_secondary,
        ) else {
            continue;
        };
        if let Some(notifier) = maybe_notifier {
            drm_notifiers.push((sec_node, notifier));
        }
        gpus.insert(sec_node, slot);
    }

    Ok((
        OpenedDrmDevice {
            gpus,
            session,
            seat_name,
            primary_node,
            render_node,
            allow_dormant_secondary: seat_selection.allow_dormant_secondary,
            dormant_teardown_delay: seat_selection.dormant_teardown_delay,
            secondary_copy_mode: seat_selection.secondary_copy_mode,
            secondary_gpu_filter: seat_selection.secondary_gpu_filter,
            presentation_clk_id,
        },
        DrmStartupNotifiers {
            drm_notifiers,
            session_notifier,
        },
    ))
}

struct DiscoveredStartupOutputs {
    discovered: Vec<(DrmNode, DiscoveredConnector)>,
    allocated_map: HashMap<(DrmNode, connector::Handle), crtc::Handle>,
}

fn discover_startup_outputs(
    dev: &OpenedDrmDevice,
    saved_monitors: &MonitorConfigStore,
) -> anyhow::Result<DiscoveredStartupOutputs> {
    let mut discovered = Vec::new();
    let mut allocated_map = HashMap::new();
    for (&node, gpu_slot) in &dev.gpus {
        let Some(active) = gpu_slot.active() else {
            continue;
        };
        let gpu_discovered = match discover_connected_outputs(
            &active.drm,
            true,
            gpu_slot.meta.pci_bus_id.as_deref(),
        ) {
            Ok(list) => list,
            Err(err) if node == dev.primary_node => return Err(err),
            Err(err) => {
                warn!(?node, error = %err, "failed to probe connectors on secondary DRM GPU");
                continue;
            }
        };
        let candidates = select_crtc_candidates(
            &gpu_discovered,
            saved_monitors,
            &HashSet::new(),
            &HashSet::new(),
        );
        for (conn, crtc) in allocate_connector_crtcs(&candidates, &[]) {
            allocated_map.insert((node, conn), crtc);
        }
        discovered.extend(gpu_discovered.into_iter().map(|disc| (node, disc)));
    }
    Ok(DiscoveredStartupOutputs {
        discovered,
        allocated_map,
    })
}

fn open_drm_hardware(
    config: &CompositorConfig,
) -> anyhow::Result<(DrmHardwareSetup, DrmStartupNotifiers)> {
    let saved_monitors = MonitorConfigStore::load_default();
    let (dev, notifiers) = open_drm_device_and_nodes(config, &saved_monitors)?;
    let DiscoveredStartupOutputs {
        discovered,
        allocated_map,
    } = discover_startup_outputs(&dev, &saved_monitors)?;
    if discovered.is_empty() {
        bail!("no connected DRM output found");
    }
    if allocated_map.is_empty() {
        bail!("no connected DRM output with an available CRTC found");
    }

    let primary_node_id = drm_node_id_from_drm_node(dev.primary_node);
    let vulkan_ctx = VulkanHostContext::new_for_drm_node(Some(primary_node_id))
        .context("failed to initialize Stage B VulkanHostContext for DRM device")?;
    info!(
        adapter = %vulkan_ctx.capabilities().adapter_name,
        primary_node = ?primary_node_id,
        dmabuf_export = vulkan_ctx.supports_dmabuf_export(),
        explicit_sync = vulkan_ctx.supports_explicit_sync(),
        active_gpus = dev.gpus.values().filter(|g| g.is_active()).count(),
        dormant_gpus = dev.gpus.values().filter(|g| g.is_dormant()).count(),
        connected_outputs = discovered.len(),
        allocated_crtcs = allocated_map.len(),
        "initialized Stage B VulkanHostContext for bare-metal multi-GPU DRM backend"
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

    Ok((
        DrmHardwareSetup {
            dev,
            saved_monitors,
            discovered,
            allocated_map,
            panel_host,
            scene,
            explicit_sync,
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
    let (_, primary_disc) = hw
        .discovered
        .iter()
        .find(|(node, d)| {
            *node == hw.dev.primary_node && hw.allocated_map.contains_key(&(*node, d.connector))
        })
        .or_else(|| {
            hw.discovered
                .iter()
                .find(|(node, d)| hw.allocated_map.contains_key(&(*node, d.connector)))
        })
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
    state.set_presentation_clock_id(hw.dev.presentation_clk_id);
    state.max_outcome_strength = Some(kylver_protocol::automation::OutcomeStrength::Presented);
    crate::apply_startup_shell_config(&mut state, config);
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
        .filter(|slot| slot.gpu_node == hw.dev.primary_node)
        .or_else(|| {
            initial_outputs
                .outputs
                .values()
                .find(|slot| slot.gpu_node == hw.dev.primary_node && slot.enabled)
        })
        .or_else(|| {
            initial_outputs
                .outputs
                .values()
                .find(|slot| slot.gpu_node == hw.dev.primary_node)
        })
        .map(|slot| slot.primary_plane_formats.clone())
        .unwrap_or_default();
    let capture_modifiers = if hw
        .panel_host
        .context()
        .capabilities()
        .supports_dmabuf_export
    {
        hw.panel_host.context().capture_format_modifiers()
    } else {
        &[]
    };
    let dmabuf_advertised = display_ctx.state.init_dmabuf_from_vulkan_with_capture(
        hw.panel_host.context().drm_format_modifiers(),
        capture_modifiers,
        Some(&initial_dmabuf_formats),
        Some(hw.dev.render_node.dev_id()),
    );
    configure_recording_gpu_context(&mut display_ctx.state, &hw.dev, hw.panel_host.context());
    let primary_drm_fd = hw
        .dev
        .gpus
        .get(&hw.dev.primary_node)
        .and_then(DrmGpuSlot::active)
        .map(|g| g.drm_fd.clone());
    let syncobj_status = display_ctx.state.init_drm_syncobj(
        primary_drm_fd,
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

fn configure_recording_gpu_context(
    state: &mut KylverState,
    dev: &OpenedDrmDevice,
    vulkan_ctx: &VulkanHostContext,
) {
    let is_nvidia = dev.gpus.get(&dev.primary_node).is_some_and(|slot| {
        let driver = slot.meta.driver.as_str();
        driver.eq_ignore_ascii_case("nvidia-drm") || driver.eq_ignore_ascii_case("nvidia")
    });
    let render_node_path = (dev.render_node != dev.primary_node)
        .then(|| dev.render_node.dev_path())
        .flatten();
    state
        .capture
        .set_recording_gpu_context(crate::capture::RecordingGpuContext {
            render_node_path,
            is_nvidia,
            is_software: vulkan_ctx.capabilities().is_software_rasterizer,
            allow_nvenc: false,
        });
    state.capture.start_recorder_probe();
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
    let external_trust = (config.effective_base_shell_ownership()
        == ShellOwnershipMode::ExternalSystemd)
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
    display_ctx
        .state
        .shell
        .set_runtime_environment(&prepared.session_env_pairs);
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
        shell_disable_reason = ?display_ctx.state.shell_disable_reason.map(kylver_tokens::ShellDisableReason::as_str),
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
    drm_notifier_tokens: Vec<(DrmNode, smithay::reexports::calloop::RegistrationToken)>,
    libinput_context: Libinput,
    loop_handle: LoopHandle<'static, DrmRuntime>,
    display_ctx: StartupDisplayContext,
    hw: DrmHardwareSetup,
    config: CompositorConfig,
    signal_watcher: Arc<ShutdownSignalWatcher>,
}

fn attach_drm_notifier_tokens(
    gpus: &mut HashMap<DrmNode, DrmGpuSlot>,
    tokens: Vec<(DrmNode, smithay::reexports::calloop::RegistrationToken)>,
) {
    for (node, token) in tokens {
        if let Some(active) = gpus.get_mut(&node).and_then(DrmGpuSlot::active_mut) {
            active.notifier_token = Some(token);
        }
    }
}

fn build_and_prime_drm_runtime(
    mut inputs: RuntimeBuildInputs,
) -> (DrmRuntime, Display<KylverState>, ListeningSocket, String) {
    let lock_policy = DrmLockPowerPolicy::load_default();
    let power_button_action = load_power_button_action_default();
    let dpms = init_dpms_controller(&lock_policy, &inputs.initial_outputs.outputs);
    inputs
        .display_ctx
        .state
        .dispatch(kylver_core::Action::SetLidPolicy(
            lock_policy.lid_close_action,
        ));
    inputs
        .display_ctx
        .state
        .dispatch(kylver_core::Action::SetPowerSessionActive(true));
    let mut gpus = inputs.hw.dev.gpus;
    attach_drm_notifier_tokens(&mut gpus, inputs.drm_notifier_tokens);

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
        allow_dormant_secondary: inputs.hw.dev.allow_dormant_secondary,
        dormant_teardown_delay: inputs.hw.dev.dormant_teardown_delay,
        secondary_copy_mode: inputs.hw.dev.secondary_copy_mode,
        secondary_gpu_filter: inputs.hw.dev.secondary_gpu_filter,
        frame_scheduling_mode_override: inputs.config.frame_scheduling,
        render_margin_us_override: inputs.config.render_margin_us,
        late_latch_timer: LateLatchTimer::new(),
        crtc_to_output: inputs.initial_outputs.crtc_to_output,
        overflow_connectors: inputs.initial_outputs.overflow_connectors,
        connector_identities: super::display_batch::ConnectorIdentities::seeded(
            &inputs.hw.discovered,
        ),
        pinned_slots: crate::image_capture::OutputSlotPinRegistry::new(),
        deferred_pin_releaser: super::runtime::DeferredGpuPinReleaser::new(),
        dst_wait_tokens: HashMap::new(),
        async_dmabuf_tokens: HashMap::new(),
        recorder_ipc_token: None,
        outputs: inputs.initial_outputs.outputs,
        explicit_sync: inputs.hw.explicit_sync,
        pending_release_syncs: PendingReleaseSyncQueue::new(),
        wgpu_maintenance: DrmWgpuMaintenance::new(),
        loop_readiness: DrmLoopReadiness::initial(),
        scene: inputs.hw.scene,
        panel_host: inputs.hw.panel_host,
        validator_snapshot: None,
        gpus,
        ipc_server: inputs.ipc_server,
        dbus_bridge: inputs.dbus_bridge,
        logind: inputs.logind,
        dpms,
        lock_policy,
        power_button_action,
        suspend_barrier_deadline: None,
        locked_frame_submitted: false,
        consumed_ssd_buttons: HashSet::new(),
        session_active: true,
        last_inactive_frame_cb: Instant::now(),
        vt_switch_hdr_recovery_deadline: None,
        last_empty_output_reprobe: None,
        surface_feedback_cache: HashMap::new(),
    };
    prime_drm_runtime(&mut rt, inputs.signal_watcher);

    (
        rt,
        inputs.display_ctx.display,
        inputs.display_ctx.listener,
        inputs.display_ctx.socket_name,
    )
}

fn prime_drm_runtime(rt: &mut DrmRuntime, signal_watcher: Arc<ShutdownSignalWatcher>) {
    disambiguate_all_connected_output_names(rt);
    super::cross_gpu::probe_all_active_secondary_gpu_tiers(rt);
    let validator_snapshot =
        std::rc::Rc::new(std::cell::RefCell::new(DrmValidatorSnapshot::default()));
    rt.validator_snapshot = Some(std::rc::Rc::clone(&validator_snapshot));
    refresh_drm_validator_snapshot(rt);
    rt.state
        .output_management
        .set_validator(Some(build_drm_output_validator(std::rc::Rc::clone(
            &validator_snapshot,
        ))));
    rt.state
        .set_hdr_capability_resolver(Some(build_drm_hdr_capability_resolver(std::rc::Rc::clone(
            &validator_snapshot,
        ))));
    drain_pending_libinput_events(rt);
    let _ = poll_drm_logind(rt, false, Instant::now());
    flush_pending_drm_keyboard_leds(rt);
    sync_all_hw_cursors(rt);
    sync_drm_gamma_and_night_light(rt);
    super::gpu_telemetry::sync_gpu_telemetry(rt);

    if let Some(sig) = signal_watcher.drain_signal() {
        info!(
            signal = %sig,
            "received shutdown signal during startup; stopping DRM compositor"
        );
        rt.state.should_quit = true;
    }
}

struct EventLoopInitOutcome {
    event_loop: EventLoop<'static, DrmRuntime>,
    loop_handle: LoopHandle<'static, DrmRuntime>,
    libinput_context: Libinput,
    dbus_bridge: DbusBridge,
    logind: LogindBridge,
    drm_notifier_tokens: Vec<(DrmNode, smithay::reexports::calloop::RegistrationToken)>,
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
    let registered = register_all_calloop_sources(
        &loop_handle,
        DrmCalloopSources {
            seat_name: &inputs.hw.dev.seat_name,
            session_notifier: inputs.notifiers.session_notifier,
            drm_notifiers: inputs.notifiers.drm_notifiers,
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
        dbus_bridge: registered.dbus_bridge,
        logind: registered.logind,
        drm_notifier_tokens: registered.drm_notifier_tokens,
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
        session_env_sync: i.supervisors.session_env_sync,
        session_env_published: i.supervisors.session_env_published,
    }
}

pub(super) fn initialize_drm_session(config: CompositorConfig) -> anyhow::Result<DrmSessionBundle> {
    let signal_watcher = Arc::new(
        ShutdownSignalWatcher::new().context("failed to register POSIX shutdown signal watcher")?,
    );
    let (mut hw, notifiers) = open_drm_hardware(&config)?;
    let (mut display_ctx, initial_logical_size) = init_wayland_and_state(&config, &hw)?;
    let initial_outputs =
        init_startup_outputs(&mut hw, &mut display_ctx.state, initial_logical_size)?;
    display_ctx.state.sync_output_exclusive_insets();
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
        drm_notifier_tokens: loop_init.drm_notifier_tokens,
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
    }))
}

fn reset_slot_for_teardown(
    slot: &mut DrmOutputSlot,
    gpus: &HashMap<DrmNode, DrmGpuSlot>,
    session_active: bool,
) {
    slot.hw_cursor.release();
    let Some(gpu) = gpus.get(&slot.gpu_node).and_then(DrmGpuSlot::active) else {
        return;
    };
    slot.ctm.reset(&gpu.drm, slot.crtc);
    slot.gamma.reset(&gpu.drm, slot.crtc);
    if session_active {
        clear_slot_crtc_atomic(&gpu.drm, slot, true);
    } else {
        slot.hdr.destroy_active_blob(&gpu.drm);
    }
}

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
    bundle.rt.state.shutdown_session_state();
    for slot in bundle.rt.outputs.values_mut() {
        reset_slot_for_teardown(slot, &bundle.rt.gpus, bundle.rt.session_active);
    }
    // Clear validator snapshot and callbacks before dropping GPUs so no cloned DRM/GBM handles
    // survive past `gpus` or `session`.
    bundle.rt.state.output_management.set_validator(None);
    bundle.rt.state.set_hdr_capability_resolver(None);
    if let Some(ref shared) = bundle.rt.validator_snapshot {
        shared.borrow_mut().gpus.clear();
    }
    bundle.rt.validator_snapshot = None;
    let loop_handle = bundle.rt.loop_handle.clone();
    let mut evicted_staging_ids = Vec::new();
    for gpu_slot in bundle.rt.gpus.values_mut() {
        if let Some(active) = gpu_slot.active_mut() {
            evicted_staging_ids.extend(active.prepare_for_drop(&loop_handle));
        }
    }
    if !evicted_staging_ids.is_empty() {
        let _ = bundle
            .rt
            .scene
            .dmabuf_cache
            .evict_foreign_staging(&evicted_staging_ids);
    }
    bundle.rt.pending_release_syncs.signal_all_and_clear();
    bundle.rt.cleanup_async_capture_for_teardown();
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
