//! Bare-metal Linux TTY backend using Smithay DRM/KMS, GBM, EGL/GLES, `libseat`, `udev`, and
//! `libinput`.
//!
//! Launches directly from a Linux virtual terminal (`Ctrl+Alt+F2`), supports native monitor modes
//! and refresh rates, renders a software pointer cursor and out-of-process `kylver-shell` panels,
//! advertises `zwp_linux_dmabuf_v1`, and cleanly handles `Ctrl+Alt+F1..F12` VT switching and
//! session pause/resume.

use std::{
    os::fd::AsFd,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use kylver_core::Size;
use kylver_gpu::{DecorationRenderHost, MemfdPanelHost, VulkanHostContext};
use kylver_protocol::ipc::{OutputModeSummary, OutputSummary};
use smithay::{
    backend::{
        allocator::{
            Fourcc,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
        },
        drm::{
            DrmDevice, DrmDeviceFd, DrmEvent, DrmNode, NodeType,
            compositor::{DrmCompositor, FrameFlags, PrimaryPlaneElement},
            exporter::gbm::GbmFramebufferExporter,
        },
        egl::{EGLContext, EGLDisplay},
        input::InputEvent,
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            ImportDma, element::memory::MemoryRenderBuffer, gles::GlesRenderer, sync::SyncPoint,
            utils::Buffer as SmithayBuffer,
        },
        session::{Event as SessionEvent, Session, libseat::LibSeatSession},
        udev,
    },
    output::OutputModeSource,
    reexports::{
        calloop::{
            EventLoop, Interest, LoopHandle, Mode as TriggerMode, PostAction, generic::Generic,
            ping,
        },
        drm::control::{Device as ControlDevice, Mode, ModeTypeFlags, connector, crtc},
        input::Libinput,
        rustix::fs::OFlags,
        wayland_server::{Display, DisplayHandle, ListeningSocket},
    },
    utils::{DeviceFd, Scale},
    wayland::dmabuf::DmabufFeedbackBuilder,
    xwayland::XWaylandClientData,
};
use tracing::{debug, info, warn};

use crate::{
    CompositorConfig, SdNotifyGuard,
    backend::render::{
        SceneRenderState, build_scene_elements, collect_client_buffers, create_cursor_buffer,
        sync_memfd_panels, sync_window_decorations, theme_clear_color,
    },
    dbus::DbusBridge,
    ipc::{IpcServer, resolve_control_socket_path},
    monitors::{
        MonitorConfigStore, PendingOutputChange, is_internal_connector, logical_output_size,
        transform_from_quarter_turns,
    },
    shell_protocol::spawn_trusted_shell,
    state::{ClientState, KylverState},
    xwayland::XWaylandHost,
};

type GbmDrmCompositor =
    DrmCompositor<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, (), DrmDeviceFd>;

struct SelectedConnector {
    connector: connector::Handle,
    crtc: crtc::Handle,
    mode: Mode,
    available_modes: Vec<Mode>,
    name: String,
    refresh_mhz: i32,
    physical_width_mm: u32,
    physical_height_mm: u32,
}

struct DrmRuntime {
    state: KylverState,
    display_handle: DisplayHandle,
    loop_handle: LoopHandle<'static, Self>,
    session: LibSeatSession,
    libinput_context: Libinput,
    drm: DrmDevice,
    compositor: GbmDrmCompositor,
    renderer: GlesRenderer,
    crtc: crtc::Handle,
    available_modes: Vec<Mode>,
    current_mode: Mode,
    cursor_buffer: MemoryRenderBuffer,
    scene: SceneRenderState,
    panel_host: Option<MemfdPanelHost>,
    decoration_host: Option<DecorationRenderHost>,
    ipc_server: Option<IpcServer>,
    dbus_bridge: DbusBridge,
    session_active: bool,
    vblank_pending: bool,
    needs_redraw: bool,
    first_frame: bool,
    last_client_frame_cb: Instant,
}

/// Runs the bare-metal TTY DRM/KMS compositor loop until exit (`Mod+Shift+E` or shutdown).
///
/// # Errors
/// Returns an error if `libseat`, primary GPU DRM/GBM/EGL initialization, connector mode
/// selection, `libinput`, or the Wayland listening socket fails.
pub fn run(config: CompositorConfig) -> anyhow::Result<()> {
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

    let (mut drm, drm_notifier) =
        DrmDevice::new(drm_fd.clone(), true).context("failed to initialize Smithay DRM device")?;
    let gbm = GbmDevice::new(drm_fd.clone()).context("failed to initialize GBM device")?;
    let renderer = init_gles_renderer(gbm.clone())?;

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

    let saved_monitors = MonitorConfigStore::load_default();
    let mut selected = pick_primary_connector(&drm)?;
    let saved_cfg = saved_monitors.get(&selected.name).cloned();
    if let Some(ref saved) = saved_cfg
        && let (Some(sw), Some(sh)) = (saved.width, saved.height)
        && let Some(matched) =
            find_matching_drm_mode(&selected.available_modes, sw, sh, saved.refresh_mhz)
    {
        selected.mode = matched;
        selected.refresh_mhz = mode_refresh_mhz(&matched);
    }
    let initial_scale_120 = saved_cfg
        .as_ref()
        .and_then(|c| c.scale_120)
        .filter(|&s| (60..=480).contains(&s))
        .unwrap_or(120);
    let initial_transform = saved_cfg
        .as_ref()
        .and_then(|c| c.transform)
        .map_or(0, |t| t % 4);
    let initial_x = saved_cfg.as_ref().and_then(|c| c.x).unwrap_or(0);
    let initial_y = saved_cfg.as_ref().and_then(|c| c.y).unwrap_or(0);
    let initial_mirror = saved_cfg.as_ref().and_then(|c| c.mirror_of.clone());
    let (mode_w, mode_h) = selected.mode.size();
    let output_size = Size::new(i32::from(mode_w), i32::from(mode_h));
    let logical_size = logical_output_size(
        u32::from(mode_w),
        u32::from(mode_h),
        initial_scale_120,
        initial_transform,
    );
    info!(
        connector = %selected.name,
        width = output_size.width,
        height = output_size.height,
        refresh_hz = f64::from(selected.refresh_mhz) / 1000.0,
        scale = f64::from(initial_scale_120) / 120.0,
        transform = initial_transform,
        "selected primary DRM output mode"
    );

    let drm_surface = drm
        .create_surface(selected.crtc, selected.mode, &[selected.connector])
        .context("failed to create DRM KMS surface")?;
    let allocator = GbmAllocator::new(
        gbm.clone(),
        GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
    );
    let exporter = GbmFramebufferExporter::new(gbm.clone(), Some(render_node));
    let color_formats = [
        Fourcc::Argb8888,
        Fourcc::Xrgb8888,
        Fourcc::Abgr8888,
        Fourcc::Xbgr8888,
    ];
    let renderer_formats: Vec<_> = renderer
        .egl_context()
        .dmabuf_render_formats()
        .iter()
        .copied()
        .collect();
    let cursor_hw_size = drm.cursor_size();
    let compositor = DrmCompositor::new(
        OutputModeSource::Static {
            size: (output_size.width, output_size.height).into(),
            scale: Scale::from(f64::from(initial_scale_120) / 120.0),
            transform: transform_from_quarter_turns(initial_transform),
        },
        drm_surface,
        None,
        allocator,
        exporter,
        color_formats,
        renderer_formats,
        (cursor_hw_size.w, cursor_hw_size.h).into(),
        Some(gbm),
    )
    .map_err(|err| anyhow::anyhow!("failed to initialize DrmCompositor: {err}"))?;

    let mut display: Display<KylverState> = Display::new().context("failed to create Display")?;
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

    let theme_store = match config.user_theme_path.clone() {
        Some(path) => kylver_tokens::ThemeStore::load_from_paths(None, Some(path)),
        None => kylver_tokens::ThemeStore::load_default(),
    };
    let mut state = KylverState::new_with_config_paths(
        display.handle(),
        socket_name.clone(),
        logical_size,
        true,
        config.layouts_dir.as_deref(),
        config.workflows_dir.as_deref(),
        config.active_layout.as_deref(),
        theme_store,
        config.keybinds_path.clone(),
        config.settings_socket_path.clone(),
    )?;
    let available_mode_summaries: Vec<OutputModeSummary> = selected
        .available_modes
        .iter()
        .map(|m| {
            let (w, h) = m.size();
            OutputModeSummary {
                width: u32::from(w),
                height: u32::from(h),
                refresh_mhz: u32::try_from(mode_refresh_mhz(m).max(1_000)).unwrap_or(60_000),
            }
        })
        .collect();
    state.configure_primary_output(OutputSummary {
        name: selected.name.clone(),
        width: u32::from(mode_w),
        height: u32::from(mode_h),
        refresh_mhz: u32::try_from(selected.refresh_mhz.max(1_000)).unwrap_or(60_000),
        scale_120: initial_scale_120,
        focused: true,
        x: initial_x,
        y: initial_y,
        transform: initial_transform,
        physical_width_mm: selected.physical_width_mm,
        physical_height_mm: selected.physical_height_mm,
        internal: is_internal_connector(&selected.name),
        make: String::new(),
        model: String::new(),
        description: selected.name.clone(),
        mirror_of: initial_mirror,
        available_modes: available_mode_summaries,
    });
    state.pointer_location = (
        f64::from(logical_size.width) * 0.5,
        f64::from(logical_size.height) * 0.5,
    )
        .into();

    let control_socket_path =
        resolve_control_socket_path(config.control_socket.as_deref(), &socket_name);
    let ipc_server = match IpcServer::bind(control_socket_path) {
        Ok(srv) => Some(srv),
        Err(err) => {
            warn!(error = %err, "failed to bind DRM control IPC socket; continuing without kylverctl IPC");
            None
        }
    };

    let (panel_host, decoration_host) = match VulkanHostContext::new() {
        Ok(ctx) => {
            info!(
                dmabuf_export = ctx.supports_dmabuf_export(),
                "initialized Stage A MemfdPanelHost & DecorationRenderHost for DRM backend"
            );
            let deco_host = match DecorationRenderHost::new(&ctx) {
                Ok(h) => Some(h),
                Err(err) => {
                    warn!(error = %err, "failed to initialize DecorationRenderHost on DRM; using fallback borders");
                    None
                }
            };
            (Some(MemfdPanelHost::new(ctx)), deco_host)
        }
        Err(err) => {
            warn!(
                error = %err,
                "failed to initialize VulkanHostContext on DRM; out-of-process shell & Rune SSD GPU rendering disabled"
            );
            (None, None)
        }
    };

    // Advertise zwp_linux_dmabuf_v1 with render-node feedback so GPU clients work seamlessly,
    // plus wp_linux_drm_syncobj_manager_v1 for explicit GPU synchronization (required on NVIDIA).
    let dmabuf_formats = renderer.dmabuf_formats();
    let default_feedback = DmabufFeedbackBuilder::new(render_node.dev_id(), dmabuf_formats.clone())
        .build()
        .ok();
    state.init_dmabuf(dmabuf_formats, default_feedback.as_ref());
    let explicit_sync = state.init_drm_syncobj(drm_fd);

    let mut xwayland = match XWaylandHost::start(&mut state) {
        Ok(xw) => Some(xw),
        Err(err) => {
            warn!(error = %err, "XWayland disabled; continuing with native Wayland only");
            None
        }
    };

    let cursor_buffer = create_cursor_buffer();

    let mut libinput_context =
        Libinput::new_with_udev(LibinputSessionInterface::from(session.clone()));
    libinput_context
        .udev_assign_seat(&seat_name)
        .map_err(|()| anyhow::anyhow!("failed to assign libinput seat `{seat_name}`"))?;
    let libinput_backend = LibinputInputBackend::new(libinput_context.clone());

    let mut event_loop: EventLoop<DrmRuntime> =
        EventLoop::try_new().context("failed to create calloop EventLoop")?;
    let handle = event_loop.handle();

    handle
        .insert_source(session_notifier, |event, (), rt| match event {
            SessionEvent::PauseSession => {
                info!("libseat session paused; suspending libinput and DRM");
                rt.libinput_context.suspend();
                rt.drm.pause();
                rt.session_active = false;
                rt.vblank_pending = false;
                rt.state.shell.flush_frame_dones();
                rt.state.rune_surfaces.flush_frame_dones();
            }
            SessionEvent::ActivateSession => {
                info!("libseat session activated; resuming DRM and libinput");
                if let Err(err) = rt.libinput_context.resume() {
                    warn!(?err, "failed to resume libinput");
                }
                if let Err(err) = rt.drm.activate(true) {
                    warn!(error = %err, "failed to reactivate DRM device");
                }
                rt.compositor.reset_buffers();
                rt.session_active = true;
                rt.vblank_pending = false;
                rt.needs_redraw = true;
                rt.first_frame = true;
            }
        })
        .map_err(|err| anyhow::anyhow!("failed to register libseat notifier: {err}"))?;

    handle
        .insert_source(drm_notifier, |event, _meta, rt| match event {
            DrmEvent::VBlank(crtc) if crtc == rt.crtc => {
                if let Err(err) = rt.compositor.frame_submitted() {
                    warn!(error = %err, "failed to mark DRM frame submitted");
                }
                rt.vblank_pending = false;
                rt.state.record_presented_frame();
                rt.state.send_frame_callbacks();
                rt.last_client_frame_cb = Instant::now();
                rt.state.shell.flush_frame_dones();
                rt.state.rune_surfaces.flush_frame_dones();
            }
            DrmEvent::VBlank(_) => {}
            DrmEvent::Error(err) => {
                warn!(error = %err, "DRM device error event");
            }
        })
        .map_err(|err| anyhow::anyhow!("failed to register DRM notifier: {err}"))?;

    handle
        .insert_source(libinput_backend, |event, (), rt| {
            handle_drm_input(rt, event);
        })
        .map_err(|err| anyhow::anyhow!("failed to register libinput backend: {err}"))?;

    // Wake immediately when a new Wayland client connects or an existing client sends requests.
    // Do NOT unconditionally force a redraw here: `KylverState::commit` / `dispatch` set
    // `state.needs_redraw` only when visible content actually changes.
    let listener_poll_fd = listener
        .as_fd()
        .try_clone_to_owned()
        .context("failed to clone Wayland listener poll fd")?;
    handle
        .insert_source(
            Generic::new(listener_poll_fd, Interest::READ, TriggerMode::Level),
            |_, _, _rt| Ok(PostAction::Continue),
        )
        .map_err(|err| anyhow::anyhow!("failed to register Wayland listener poll fd: {err}"))?;

    let wayland_poll_fd = display
        .backend()
        .poll_fd()
        .try_clone_to_owned()
        .context("failed to clone Wayland display poll fd")?;
    handle
        .insert_source(
            Generic::new(wayland_poll_fd, Interest::READ, TriggerMode::Level),
            |_, _, _rt| Ok(PostAction::Continue),
        )
        .map_err(|err| anyhow::anyhow!("failed to register Wayland poll fd: {err}"))?;

    if let Some(ref xw) = xwayland {
        let xwayland_poll_fd = xw.poll_fd()?;
        handle
            .insert_source(
                Generic::new(xwayland_poll_fd, Interest::READ, TriggerMode::Level),
                |_, _, _rt| Ok(PostAction::Continue),
            )
            .map_err(|err| anyhow::anyhow!("failed to register XWayland poll fd: {err}"))?;
    }

    if let Some(ref srv) = ipc_server {
        let ipc_poll_fd = srv.poll_fd()?;
        handle
            .insert_source(
                Generic::new(ipc_poll_fd, Interest::READ, TriggerMode::Level),
                |_, _, _rt| Ok(PostAction::Continue),
            )
            .map_err(|err| anyhow::anyhow!("failed to register IPC poll fd: {err}"))?;
    }

    let (dbus_ping, dbus_ping_source) =
        ping::make_ping().context("failed to create D-Bus wakeup ping")?;
    handle
        .insert_source(dbus_ping_source, |(), (), _rt| {})
        .map_err(|err| anyhow::anyhow!("failed to register D-Bus wakeup ping: {err}"))?;
    let dbus_bridge = DbusBridge::try_start_with_waker(
        &state,
        Some(Arc::new(move || {
            dbus_ping.ping();
        })),
    );

    if let Some(path) = config.ready_file.as_deref() {
        crate::write_ready_file(path, &socket_name)?;
    }

    let mut shell_child = None;
    if config.spawn_shell {
        match spawn_trusted_shell(&display.handle(), None, &socket_name) {
            Ok((_client, child)) => {
                shell_child = Some(child);
            }
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to spawn trusted kylver-shell on DRM; continuing without shell chrome"
                );
            }
        }
    }

    info!(
        wayland_display = %socket_name,
        control_socket = ?ipc_server.as_ref().map(IpcServer::socket_path),
        connector = %selected.name,
        width = output_size.width,
        height = output_size.height,
        explicit_sync,
        active_layout = %state.layout_registry.active_id(),
        luau_layout_loaded = state.layout_registry.is_plugin_loaded(),
        workflows = ?state.workflow_registry.loaded_ids(),
        "kylver TTY DRM compositor started (Ctrl+Alt+F1..F12: switch VT, Mod+Return: terminal, Mod+1..5: workspaces, Mod+W: close, Mod+Shift+E: quit)"
    );
    crate::spawn_initial_command(&config.spawn_command, &socket_name);
    let _sd_notify =
        SdNotifyGuard::notify_ready(&format!("kylver DRM compositor listening on {socket_name}"));

    let mut rt = DrmRuntime {
        state,
        display_handle: display.handle(),
        loop_handle: handle.clone(),
        session,
        libinput_context,
        drm,
        compositor,
        renderer,
        crtc: selected.crtc,
        available_modes: selected.available_modes,
        current_mode: selected.mode,
        cursor_buffer,
        scene: SceneRenderState::new(),
        panel_host,
        decoration_host,
        ipc_server,
        dbus_bridge,
        session_active: true,
        vblank_pending: false,
        needs_redraw: true,
        first_frame: true,
        last_client_frame_cb: Instant::now(),
    };

    let mut clients = Vec::new();
    let mut animating = false;

    while !rt.state.should_quit {
        let has_render_work = rt.needs_redraw
            || animating
            || rt.scene.has_active_crossfades()
            || rt.state.shell.has_pending_commits()
            || rt.state.rune_surfaces.has_pending_commits()
            || rt.state.capture.has_work_due()
            || rt.first_frame;
        let has_async_wait = rt.state.shell.any_wants_next_frame()
            || rt.state.rune_surfaces.any_wants_next_frame()
            || rt.ipc_server.as_ref().is_some_and(IpcServer::has_active_io);
        let base_timeout = if !rt.session_active {
            // While switched to another VT, sleep deeply until libseat activates us again.
            Duration::from_millis(500)
        } else if has_render_work && !rt.vblank_pending {
            // Frame is ready to render right now; drain pending input/Wayland without blocking.
            Duration::ZERO
        } else if has_async_wait {
            // `wayland_poll_fd` and `ipc_poll_fd` wake epoll_wait immediately on incoming
            // `shell_reply` / `commit_frame` / IPC data; bounded 16ms cap avoids busy-spinning
            // while enforcing IPC read/write/reply deadlines cleanly.
            Duration::from_millis(16)
        } else if has_render_work || rt.vblank_pending {
            // VBlank event will wake us at exact monitor refresh; short safety cap only.
            Duration::from_millis(32)
        } else {
            // Completely idle: sleep in epoll_wait (4 Hz wake solely for `.luau` file reloads).
            Duration::from_millis(250)
        };
        let mut wait_timeout = if rt.session_active {
            match rt.state.capture.next_recording_wait() {
                Some(rec_wait) => base_timeout.min(rec_wait),
                None => base_timeout,
            }
        } else {
            base_timeout
        };
        if rt.session_active && !rt.vblank_pending && rt.state.has_pending_frame_callbacks() {
            let interval = drm_frame_interval(rt.state.output_info.refresh_mhz);
            let remaining = interval.saturating_sub(rt.last_client_frame_cb.elapsed());
            wait_timeout = wait_timeout.min(remaining);
        }

        event_loop
            .dispatch(Some(wait_timeout), &mut rt)
            .context("DRM calloop dispatch failed")?;

        if rt.state.should_quit {
            break;
        }

        // Accept newly connected Wayland clients.
        while let Some(stream) = listener.accept().context("Wayland socket accept failed")? {
            match display
                .handle()
                .insert_client(stream, Arc::new(ClientState::default()))
            {
                Ok(client) => clients.push(client),
                Err(err) => warn!(error = %err, "failed to insert Wayland client"),
            }
        }

        display
            .dispatch_clients(&mut rt.state)
            .context("Wayland client dispatch failed")?;
        register_pending_syncobj_sources(&mut rt);

        if let Some(ref mut xw) = xwayland {
            xw.dispatch(&mut rt.state);
        }

        if let Some(ref mut srv) = rt.ipc_server
            && srv.poll(&mut rt.state)
        {
            rt.needs_redraw = true;
        }

        if rt.dbus_bridge.poll(&mut rt.state) {
            rt.needs_redraw = true;
        }

        rt.state.poll_plugin_reloads();
        let _ = rt.state.poll_capture_completions();

        if let Some(change) = rt.state.take_pending_output_change() {
            apply_drm_output_change(&mut rt, &change);
        }

        if rt.state.take_needs_redraw() {
            rt.needs_redraw = true;
        }

        // Gate both panel Vulkan rendering and compositor animations on VBlank availability so
        // `kylver-shell` animations (`wants_next_frame = true`) are strictly paced to monitor
        // refresh instead of spinning in an unthrottled commit_frame <-> frame_done loop.
        if rt.session_active && !rt.vblank_pending {
            let panels_updated = if let Some(ref mut host) = rt.panel_host {
                sync_memfd_panels(&mut rt.state, host, &mut rt.scene, &mut rt.renderer)
            } else {
                rt.state.ack_headless_shell_frames();
                false
            };
            if panels_updated {
                rt.needs_redraw = true;
            }

            animating = rt.state.tick_animations();
            if rt.state.take_needs_redraw() {
                rt.needs_redraw = true;
            }

            let deco_updated = if let (Some(host), Some(deco_host)) =
                (rt.panel_host.as_ref(), rt.decoration_host.as_mut())
            {
                sync_window_decorations(
                    &mut rt.state,
                    host,
                    deco_host,
                    &mut rt.scene,
                    &mut rt.renderer,
                )
            } else {
                false
            };

            let wallpaper_updated = rt.scene.sync_wallpaper(&rt.state);

            let should_render = rt.needs_redraw
                || animating
                || panels_updated
                || deco_updated
                || wallpaper_updated
                || rt.scene.has_active_crossfades()
                || rt.first_frame;

            if should_render {
                render_drm_frame(&mut rt);
            }

            if rt.state.capture.has_work_due() {
                rt.state.process_gpu_captures(
                    &mut rt.renderer,
                    &mut rt.scene,
                    Some(&rt.cursor_buffer),
                );
            }

            // If no DRM pageflip was queued (e.g. empty damage or render error), release any
            // deferred panel `frame_done` acknowledgements immediately and pace pending Wayland
            // client `wl_surface.frame` callbacks to monitor refresh so empty-damage commits never
            // stall client animations.
            if !rt.vblank_pending {
                rt.state.shell.flush_frame_dones();
                rt.state.rune_surfaces.flush_frame_dones();
                if rt.state.has_pending_frame_callbacks()
                    && rt.last_client_frame_cb.elapsed()
                        >= drm_frame_interval(rt.state.output_info.refresh_mhz)
                {
                    rt.state.send_frame_callbacks();
                    rt.last_client_frame_cb = Instant::now();
                }
            }
        } else if !rt.session_active {
            // While switched away to another VT, never leave `kylver-shell` blocked on pending
            // commits or deferred `frame_done` acknowledgements.
            rt.state.ack_headless_shell_frames();
            rt.state.shell.flush_frame_dones();
            rt.state.rune_surfaces.flush_frame_dones();
        }

        if let Some(child) = shell_child.as_mut() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    warn!(?status, "trusted kylver-shell process exited on DRM");
                    shell_child = None;
                }
                Ok(None) => {}
                Err(err) => {
                    warn!(error = %err, "failed to poll trusted kylver-shell exit status");
                    shell_child = None;
                }
            }
        }

        display
            .flush_clients()
            .context("Wayland client flush failed")?;
    }

    info!(wayland_display = %socket_name, "kylver TTY DRM compositor exited");
    Ok(())
}

fn handle_drm_input(rt: &mut DrmRuntime, event: InputEvent<LibinputInputBackend>) {
    rt.state.handle_input_event::<LibinputInputBackend>(event);
    if let Some(vt) = rt.state.take_pending_vt_switch() {
        info!(vt, "switching virtual terminal via libseat");
        if let Err(err) = rt.session.change_vt(vt) {
            warn!(vt, error = %err, "failed to switch virtual terminal");
        }
    }
    rt.needs_redraw = true;
}

fn drm_frame_interval(refresh_mhz: u32) -> Duration {
    let hz_milli = u64::from(refresh_mhz.max(1_000));
    Duration::from_micros((1_000_000_000 / hz_milli).max(1_000))
}

fn register_pending_syncobj_sources(rt: &mut DrmRuntime) {
    let sources = rt.state.take_pending_syncobj_sources();
    for (client, source) in sources {
        let handle = rt.loop_handle.clone();
        if let Err(err) = handle.insert_source(source, move |(), &mut (), rt| {
            let dh = rt.display_handle.clone();
            if let Some(client_state) = client.get_data::<ClientState>() {
                client_state
                    .compositor_state
                    .blocker_cleared(&mut rt.state, &dh);
            } else if let Some(xw_state) = client.get_data::<XWaylandClientData>() {
                xw_state
                    .compositor_state
                    .blocker_cleared(&mut rt.state, &dh);
            }
            register_pending_syncobj_sources(rt);
            Ok(())
        }) {
            warn!(error = %err, "failed to insert DRM syncobj blocker source into calloop");
        }
    }
}

fn defer_buffer_release(
    loop_handle: &LoopHandle<'static, DrmRuntime>,
    sync: &SyncPoint,
    mut buffers: Vec<SmithayBuffer>,
) {
    if buffers.is_empty() || sync.is_reached() {
        return;
    }
    if let Some(sync_fd) = sync.export() {
        let source = Generic::new(sync_fd, Interest::READ, TriggerMode::OneShot);
        if let Err(err) = loop_handle.insert_source(source, move |_, _, _rt| {
            buffers.clear();
            Ok(PostAction::Remove)
        }) {
            warn!(
                error = %err,
                "failed to register GPU sync fence for buffer release; waiting synchronously"
            );
            let _ = sync.wait();
            drop(err);
        }
    } else {
        let _ = sync.wait();
    }
}

fn render_drm_frame(rt: &mut DrmRuntime) {
    let elements = match build_scene_elements(
        &mut rt.renderer,
        &rt.state,
        &mut rt.scene,
        Some(&rt.cursor_buffer),
    ) {
        Ok(elems) => elems,
        Err(err) => {
            warn!(error = %err, "failed to build DRM scene elements");
            return;
        }
    };
    let client_buffers = collect_client_buffers(&mut rt.renderer, &elements);

    let clear_color = theme_clear_color(&rt.state);
    match rt.compositor.render_frame(
        &mut rt.renderer,
        &elements,
        clear_color,
        FrameFlags::empty(),
    ) {
        Ok(res) => {
            let swapchain_sync = match res.primary_element {
                PrimaryPlaneElement::Swapchain(ref elem) => Some(elem.sync.clone()),
                _ => None,
            };
            if res.needs_sync()
                && let Some(ref sync) = swapchain_sync
                && let Err(err) = sync.wait()
            {
                debug!(error = %err, "DRM swapchain fence wait returned error");
            }

            if !res.is_empty || rt.first_frame {
                if let Some(ref sync) = swapchain_sync {
                    defer_buffer_release(&rt.loop_handle, sync, client_buffers);
                }
                match rt.compositor.queue_frame(()) {
                    Ok(()) => {
                        rt.vblank_pending = true;
                        rt.first_frame = false;
                        rt.needs_redraw = false;
                    }
                    Err(err) => {
                        warn!(error = %err, "failed to queue DRM frame");
                        rt.needs_redraw = false;
                    }
                }
            } else {
                rt.needs_redraw = false;
            }
        }
        Err(err) => {
            warn!(error = %err, "failed to render DRM frame");
            rt.needs_redraw = false;
        }
    }
}

#[expect(
    unsafe_code,
    reason = "Smithay EGLDisplay::new and GlesRenderer::new require unsafe blocks for EGL ownership invariants"
)]
fn init_gles_renderer(gbm: GbmDevice<DrmDeviceFd>) -> anyhow::Result<GlesRenderer> {
    // SAFETY: `gbm` is a newly created live GBM device fd owned by this compositor and remains
    // valid for the lifetime of the returned `EGLDisplay`.
    let egl_display =
        unsafe { EGLDisplay::new(gbm) }.context("failed to create EGLDisplay from GBM device")?;
    let egl_context =
        EGLContext::new(&egl_display).context("failed to create EGLContext on DRM display")?;
    // SAFETY: `egl_context` was freshly created on this thread and is not active on any other
    // thread.
    let renderer =
        unsafe { GlesRenderer::new(egl_context) }.context("failed to initialize GlesRenderer")?;
    Ok(renderer)
}

fn discover_primary_gpu(seat: &str) -> anyhow::Result<PathBuf> {
    if let Ok(Some(path)) = udev::primary_gpu(seat) {
        return Ok(path);
    }

    let mut cards: Vec<PathBuf> = std::fs::read_dir(Path::new("/dev/dri"))
        .context("failed to inspect /dev/dri for DRM cards")?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.starts_with("card"))
        })
        .collect();
    cards.sort();
    cards
        .into_iter()
        .next()
        .context("no DRM card found under /dev/dri")
}

fn pick_primary_connector(drm: &DrmDevice) -> anyhow::Result<SelectedConnector> {
    let resources = drm
        .resource_handles()
        .context("failed to query DRM resource handles")?;

    for &conn_handle in resources.connectors() {
        let Ok(conn) = drm.get_connector(conn_handle, false) else {
            continue;
        };
        if conn.state() != connector::State::Connected || conn.modes().is_empty() {
            continue;
        }

        let Some(mode) = select_best_mode(conn.modes()) else {
            continue;
        };

        let Some(crtc_handle) = select_crtc_for_connector(drm, &resources, &conn) else {
            continue;
        };

        let name = format!("{}-{}", conn.interface().as_str(), conn.interface_id());
        let refresh_mhz = mode_refresh_mhz(&mode);
        let (physical_width_mm, physical_height_mm) = conn.size().unwrap_or((0, 0));
        return Ok(SelectedConnector {
            connector: conn_handle,
            crtc: crtc_handle,
            mode,
            available_modes: conn.modes().to_vec(),
            name,
            refresh_mhz,
            physical_width_mm,
            physical_height_mm,
        });
    }

    bail!("no connected DRM output with an available CRTC found")
}

fn select_best_mode(modes: &[Mode]) -> Option<Mode> {
    if let Some(preferred) = modes
        .iter()
        .find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED))
    {
        return Some(*preferred);
    }

    modes.iter().copied().max_by_key(|m| {
        let (w, h) = m.size();
        (u32::from(w) * u32::from(h), m.vrefresh())
    })
}

fn select_crtc_for_connector(
    drm: &DrmDevice,
    resources: &smithay::reexports::drm::control::ResourceHandles,
    conn: &connector::Info,
) -> Option<crtc::Handle> {
    if let Some(enc_handle) = conn.current_encoder()
        && let Ok(enc) = drm.get_encoder(enc_handle)
        && let Some(crtc_handle) = enc.crtc()
    {
        return Some(crtc_handle);
    }

    for &enc_handle in conn.encoders() {
        if let Ok(enc) = drm.get_encoder(enc_handle)
            && let Some(&crtc_handle) = resources.filter_crtcs(enc.possible_crtcs()).first()
        {
            return Some(crtc_handle);
        }
    }

    None
}

fn mode_refresh_mhz(mode: &Mode) -> i32 {
    let htotal = u64::from(mode.hsync().2);
    let vtotal = u64::from(mode.vsync().2);
    let clock_khz = u64::from(mode.clock());
    if htotal > 0 && vtotal > 0 && clock_khz > 0 {
        ((clock_khz * 1_000_000) / (htotal * vtotal)).clamp(1_000, i32::MAX as u64) as i32
    } else {
        i32::try_from(mode.vrefresh()).unwrap_or(60).max(1) * 1_000
    }
}

fn find_matching_drm_mode(
    modes: &[Mode],
    width: u32,
    height: u32,
    refresh_mhz: Option<u32>,
) -> Option<Mode> {
    let matching: Vec<Mode> = modes
        .iter()
        .copied()
        .filter(|m| {
            let (w, h) = m.size();
            u32::from(w) == width && u32::from(h) == height
        })
        .collect();
    if matching.is_empty() {
        return None;
    }
    if let Some(target_mhz) = refresh_mhz {
        let target = i64::from(target_mhz);
        matching
            .into_iter()
            .min_by_key(|m| (i64::from(mode_refresh_mhz(m)) - target).abs())
    } else {
        matching.into_iter().max_by_key(mode_refresh_mhz)
    }
}

fn apply_drm_output_change(rt: &mut DrmRuntime, change: &PendingOutputChange) {
    let target_mode = find_matching_drm_mode(
        &rt.available_modes,
        change.width,
        change.height,
        Some(change.refresh_mhz),
    );
    if let Some(new_mode) = target_mode
        && new_mode != rt.current_mode
    {
        match rt.compositor.use_mode(new_mode) {
            Ok(()) => {
                rt.current_mode = new_mode;
                let (w, h) = new_mode.size();
                let actual_refresh = u32::try_from(mode_refresh_mhz(&new_mode).max(1_000))
                    .unwrap_or(change.refresh_mhz);
                rt.state.output_info.width = u32::from(w);
                rt.state.output_info.height = u32::from(h);
                rt.state.output_info.refresh_mhz = actual_refresh;
            }
            Err(err) => {
                warn!(error = %err, "failed to switch DRM display mode");
            }
        }
    }

    let (phys_w, phys_h) = rt.current_mode.size();
    let scale = f64::from(change.scale_120.max(60)) / 120.0;
    let transform = transform_from_quarter_turns(change.transform);
    rt.compositor
        .set_output_mode_source(OutputModeSource::Static {
            size: (i32::from(phys_w), i32::from(phys_h)).into(),
            scale: Scale::from(scale),
            transform,
        });
    rt.compositor.reset_buffers();
    rt.state.pointer_location = rt.state.clamp_pointer(rt.state.pointer_location);
    rt.vblank_pending = false;
    rt.needs_redraw = true;
    rt.first_frame = true;
    info!(
        connector = %change.name,
        width = phys_w,
        height = phys_h,
        refresh_mhz = rt.state.output_info.refresh_mhz,
        scale,
        transform = change.transform,
        "applied live DRM monitor settings"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drm_frame_interval_matches_refresh_rate_and_clamps_floor() {
        let hz_60 = drm_frame_interval(60_000);
        assert_eq!(hz_60, Duration::from_micros(16_666));

        let hz_144 = drm_frame_interval(144_050);
        assert_eq!(hz_144, Duration::from_micros(6_942));

        // Zero or tiny refresh rate clamps cleanly to 1 Hz (never divides by zero).
        let clamped = drm_frame_interval(0);
        assert_eq!(clamped, Duration::from_secs(1));
    }
}
