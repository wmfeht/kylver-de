//! Bare-metal Linux TTY backend using Smithay DRM/KMS, GBM, EGL/GLES, `libseat`, `udev`, and
//! `libinput`.
//!
//! Launches directly from a Linux virtual terminal (`Ctrl+Alt+F2`), supports native monitor modes
//! and refresh rates, renders a software pointer cursor and Rune top bar, advertises
//! `zwp_linux_dmabuf_v1`, and cleanly handles `Ctrl+Alt+F1..F12` VT switching and session
//! pause/resume.

use std::{
    os::fd::AsFd,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, bail};
use kylver_core::{Action, Size};
use kylver_gpu::{MemfdPanelHost, RunePanelRenderer, VulkanHostContext};
use kylver_kit::top_bar::{BAR_HEIGHT, TopBarState, view as top_bar_view};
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
        input::{
            AbsolutePositionEvent, Axis, ButtonState, Event, InputEvent, PointerAxisEvent,
            PointerButtonEvent, PointerMotionEvent,
        },
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{ImportDma, element::memory::MemoryRenderBuffer, gles::GlesRenderer},
        session::{Event as SessionEvent, Session, libseat::LibSeatSession},
        udev,
    },
    output::OutputModeSource,
    reexports::{
        calloop::{EventLoop, Interest, Mode as TriggerMode, PostAction, generic::Generic},
        drm::control::{Device as ControlDevice, Mode, ModeTypeFlags, connector, crtc},
        input::Libinput,
        rustix::fs::OFlags,
        wayland_server::{Display, ListeningSocket},
    },
    utils::{DeviceFd, Scale, Transform},
    wayland::dmabuf::DmabufFeedbackBuilder,
};
use tracing::{debug, info, warn};

use crate::{
    CompositorConfig,
    backend::{
        launcher::LauncherOverlay,
        render::{
            BG_COLOR, SceneRenderState, build_scene_elements, create_cursor_buffer,
            sync_memfd_panels, sync_top_bar,
        },
    },
    ipc::{IpcServer, resolve_control_socket_path},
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
    name: String,
    refresh_mhz: i32,
}

struct DrmRuntime {
    state: KylverState,
    session: LibSeatSession,
    libinput_context: Libinput,
    drm: DrmDevice,
    compositor: GbmDrmCompositor,
    renderer: GlesRenderer,
    crtc: crtc::Handle,
    bar_renderer: RunePanelRenderer<TopBarState>,
    bar_buffer: MemoryRenderBuffer,
    launcher: LauncherOverlay,
    cursor_buffer: MemoryRenderBuffer,
    scene: SceneRenderState,
    panel_host: Option<MemfdPanelHost>,
    ipc_server: Option<IpcServer>,
    bar_hovered: bool,
    session_active: bool,
    vblank_pending: bool,
    needs_redraw: bool,
    first_frame: bool,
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

    let selected = pick_primary_connector(&drm)?;
    let (mode_w, mode_h) = selected.mode.size();
    let output_size = Size::new(i32::from(mode_w), i32::from(mode_h));
    info!(
        connector = %selected.name,
        width = output_size.width,
        height = output_size.height,
        refresh_hz = f64::from(selected.refresh_mhz) / 1000.0,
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
            scale: Scale::from(1.0),
            transform: Transform::Normal,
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

    let mut state = KylverState::new(
        display.handle(),
        socket_name.clone(),
        output_size,
        true,
        config.layouts_dir.as_deref(),
        config.workflows_dir.as_deref(),
        config.active_layout.as_deref(),
    )?;
    state.resize_output_with_refresh(output_size, selected.refresh_mhz);
    state.pointer_location = (
        f64::from(output_size.width) * 0.5,
        f64::from(output_size.height) * 0.5,
    )
        .into();

    let bar_height_px = BAR_HEIGHT.round() as i32;
    state.default_top_inset = bar_height_px;
    state.dispatch(Action::SetTopInset(bar_height_px));

    let control_socket_path =
        resolve_control_socket_path(config.control_socket.as_deref(), &socket_name);
    let ipc_server = match IpcServer::bind(control_socket_path) {
        Ok(srv) => Some(srv),
        Err(err) => {
            warn!(error = %err, "failed to bind DRM control IPC socket; continuing without kylverctl IPC");
            None
        }
    };

    let panel_host = match VulkanHostContext::new() {
        Ok(ctx) => {
            info!(
                dmabuf_export = ctx.supports_dmabuf_export(),
                "initialized Stage A MemfdPanelHost for DRM backend"
            );
            Some(MemfdPanelHost::new(ctx))
        }
        Err(err) => {
            warn!(
                error = %err,
                "failed to initialize VulkanHostContext on DRM; out-of-process shell GPU rendering disabled"
            );
            None
        }
    };

    // Advertise zwp_linux_dmabuf_v1 with render-node feedback so GPU clients work seamlessly.
    let dmabuf_formats = renderer.dmabuf_formats();
    let default_feedback = DmabufFeedbackBuilder::new(render_node.dev_id(), dmabuf_formats.clone())
        .build()
        .ok();
    state.init_dmabuf(dmabuf_formats, default_feedback.as_ref());

    let mut xwayland = match XWaylandHost::start(&mut state) {
        Ok(xw) => Some(xw),
        Err(err) => {
            warn!(error = %err, "XWayland disabled; continuing with native Wayland only");
            None
        }
    };

    let bar_renderer = RunePanelRenderer::new(
        TopBarState::default(),
        top_bar_view,
        output_size.width.max(1) as u32,
        bar_height_px.max(1) as u32,
    );
    let bar_buffer = MemoryRenderBuffer::new(
        Fourcc::Abgr8888,
        (output_size.width.max(1), bar_height_px.max(1)),
        1,
        Transform::Normal,
        None,
    );
    let cursor_buffer = create_cursor_buffer();
    let launcher = LauncherOverlay::new(output_size);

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
                rt.state.send_frame_callbacks();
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

    if let Some(path) = config.ready_file.as_deref() {
        crate::write_ready_file(path, &socket_name)?;
    }

    let mut _shell_child = None;
    if config.spawn_shell {
        match spawn_trusted_shell(&display.handle(), None, &socket_name) {
            Ok((_client, child)) => {
                _shell_child = Some(child);
            }
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to spawn trusted kylver-shell on DRM; continuing with fallback chrome"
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
        active_layout = %state.layout_registry.active_id(),
        luau_layout_loaded = state.layout_registry.is_plugin_loaded(),
        workflows = ?state.workflow_registry.loaded_ids(),
        "kylver TTY DRM compositor started (Ctrl+Alt+F1..F12: switch VT, Mod+Return: terminal, Mod+1..5: workspaces, Mod+W: close, Mod+Shift+E: quit)"
    );
    crate::spawn_initial_command(&config.spawn_command, &socket_name);

    let mut rt = DrmRuntime {
        state,
        session,
        libinput_context,
        drm,
        compositor,
        renderer,
        crtc: selected.crtc,
        bar_renderer,
        bar_buffer,
        launcher,
        cursor_buffer,
        scene: SceneRenderState::new(),
        panel_host,
        ipc_server,
        bar_hovered: false,
        session_active: true,
        vblank_pending: false,
        needs_redraw: true,
        first_frame: true,
    };

    let mut clients = Vec::new();
    let mut animating = false;

    while !rt.state.should_quit {
        let use_external_shell = rt.state.shell.has_mounted_panels();
        let has_render_work = rt.needs_redraw
            || animating
            || (!use_external_shell
                && (rt.bar_renderer.needs_render() || rt.launcher.needs_render()))
            || rt.scene.has_active_crossfades()
            || rt.first_frame;
        let has_async_wait = rt.state.shell.any_wants_next_frame()
            || rt.ipc_server.as_ref().is_some_and(IpcServer::has_active_io);
        let wait_timeout = if !rt.session_active {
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

        if let Some(ref mut xw) = xwayland {
            xw.dispatch(&mut rt.state);
        }

        if let Some(ref mut srv) = rt.ipc_server
            && srv.poll(&mut rt.state)
        {
            rt.needs_redraw = true;
        }

        rt.state.poll_plugin_reloads();

        let panels_updated = if let Some(ref mut host) = rt.panel_host {
            sync_memfd_panels(&mut rt.state, host, &mut rt.scene, &mut rt.renderer)
        } else {
            rt.state.ack_headless_shell_frames();
            false
        };
        if panels_updated {
            rt.needs_redraw = true;
        }

        let use_external_shell = rt.state.shell.has_mounted_panels();
        if use_external_shell {
            if rt.launcher.is_open() {
                rt.launcher.close();
            }
            if rt.bar_hovered {
                rt.bar_renderer.pointer_leave();
                rt.bar_hovered = false;
            }
            let _ = rt.state.take_launcher_toggle();
        } else {
            if rt.state.take_launcher_toggle() {
                rt.launcher.toggle();
                if rt.launcher.is_open() {
                    rt.state.deactivate_pointer_constraint();
                }
                rt.needs_redraw = true;
            }
            if let Some(app) = rt.launcher.take_launch() {
                rt.state.spawn_desktop_app(&app);
                rt.needs_redraw = true;
            }
        }
        if rt.state.take_needs_redraw() {
            rt.needs_redraw = true;
        }

        // Only advance animations and re-sync the top bar when we can actually submit a frame
        // (coalesces 1000 Hz mouse events while waiting for VBlank).
        if rt.session_active && !rt.vblank_pending {
            animating = rt.state.tick_animations();
            let bar_updated = if !use_external_shell
                && (rt.needs_redraw
                    || animating
                    || rt.bar_renderer.needs_render()
                    || rt.first_frame)
            {
                sync_top_bar(&mut rt.state, &mut rt.bar_renderer, &mut rt.bar_buffer)
            } else {
                false
            };
            if !use_external_shell && rt.state.take_launcher_toggle() {
                rt.launcher.toggle();
                if rt.launcher.is_open() {
                    rt.state.deactivate_pointer_constraint();
                }
                rt.needs_redraw = true;
            }
            let launcher_updated = if use_external_shell {
                false
            } else {
                rt.launcher.render_if_needed()
            };
            if !use_external_shell && let Some(app) = rt.launcher.take_launch() {
                rt.state.spawn_desktop_app(&app);
                rt.needs_redraw = true;
            }
            if rt.state.take_needs_redraw() {
                rt.needs_redraw = true;
            }

            let should_render = rt.needs_redraw
                || animating
                || panels_updated
                || bar_updated
                || launcher_updated
                || (!use_external_shell
                    && (rt.bar_renderer.needs_render() || rt.launcher.needs_render()))
                || rt.scene.has_active_crossfades()
                || rt.first_frame;

            if should_render {
                render_drm_frame(&mut rt);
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
    if rt.state.shell.has_mounted_panels() {
        if rt.launcher.is_open() {
            rt.launcher.close();
        }
        if rt.bar_hovered {
            rt.bar_renderer.pointer_leave();
            rt.bar_hovered = false;
        }
        rt.state.handle_input_event::<LibinputInputBackend>(event);
        if let Some(vt) = rt.state.take_pending_vt_switch() {
            info!(vt, "switching virtual terminal via libseat");
            if let Err(err) = rt.session.change_vt(vt) {
                warn!(vt, error = %err, "failed to switch virtual terminal");
            }
        }
        rt.needs_redraw = true;
        return;
    }

    match event {
        InputEvent::Keyboard { event } if rt.launcher.is_open() => {
            let launcher = &mut rt.launcher;
            rt.state
                .handle_launcher_key::<LibinputInputBackend>(event, |mods, raw, modified| {
                    launcher.handle_key_pressed(mods, raw, modified);
                });
            if let Some(vt) = rt.state.take_pending_vt_switch() {
                info!(vt, "switching virtual terminal via libseat");
                if let Err(err) = rt.session.change_vt(vt) {
                    warn!(vt, error = %err, "failed to switch virtual terminal");
                }
            }
            if let Some(app) = rt.launcher.take_launch() {
                rt.state.spawn_desktop_app(&app);
            }
            rt.needs_redraw = true;
        }
        InputEvent::PointerMotion { event } => {
            if rt.launcher.is_open() {
                let next = rt
                    .state
                    .clamp_pointer(rt.state.pointer_location + event.delta());
                rt.state.pointer_location = next;
                rt.launcher.handle_pointer_motion(next);
                rt.needs_redraw = true;
            } else if rt.state.has_active_pointer_constraint()
                || rt.state.core.active_grab().is_some()
                || rt.state.has_popup_grab()
            {
                if rt.bar_hovered {
                    rt.bar_renderer.pointer_leave();
                    rt.bar_hovered = false;
                }
                if rt.state.apply_relative_pointer_motion(
                    event.delta(),
                    event.delta_unaccel(),
                    event.time_msec(),
                    event.time(),
                ) {
                    rt.needs_redraw = true;
                }
            } else {
                let next = rt
                    .state
                    .clamp_pointer(rt.state.pointer_location + event.delta());
                let bar_visible = !rt.state.core.has_active_fullscreen();
                if bar_visible && (next.y < f64::from(BAR_HEIGHT) || rt.bar_renderer.is_pressing())
                {
                    rt.state.pointer_location = next;
                    rt.bar_hovered = true;
                    rt.bar_renderer.pointer_move(next.x as f32, next.y as f32);
                    rt.needs_redraw = true;
                } else {
                    if rt.bar_hovered {
                        rt.bar_renderer.pointer_leave();
                        rt.bar_hovered = false;
                    }
                    if rt.state.apply_relative_pointer_motion(
                        event.delta(),
                        event.delta_unaccel(),
                        event.time_msec(),
                        event.time(),
                    ) {
                        rt.needs_redraw = true;
                    }
                }
            }
        }
        InputEvent::PointerMotionAbsolute { event } => {
            let out_size = rt.state.core.output_size();
            let pos = event.position_transformed((out_size.width, out_size.height).into());
            let next = rt.state.clamp_pointer(pos);
            if rt.launcher.is_open() {
                rt.state.pointer_location = next;
                rt.launcher.handle_pointer_motion(next);
            } else {
                route_pointer_motion(rt, next, event.time_msec());
            }
            rt.needs_redraw = true;
        }
        InputEvent::PointerButton { event } => {
            if rt.launcher.is_open() {
                rt.launcher.handle_pointer_button(
                    rt.state.pointer_location,
                    event.button_code(),
                    event.state(),
                );
                if let Some(app) = rt.launcher.take_launch() {
                    rt.state.spawn_desktop_app(&app);
                }
                rt.needs_redraw = true;
                return;
            }
            const BTN_LEFT: u32 = 0x110;
            let bar_visible = !rt.state.core.has_active_fullscreen();
            if bar_visible
                && rt.state.core.active_grab().is_none()
                && !rt.state.has_popup_grab()
                && !rt.state.has_active_pointer_constraint()
                && (rt.state.pointer_location.y < f64::from(BAR_HEIGHT)
                    || rt.bar_renderer.is_pressing())
            {
                if event.button_code() == BTN_LEFT {
                    let px = rt.state.pointer_location.x as f32;
                    let py = rt.state.pointer_location.y as f32;
                    match event.state() {
                        ButtonState::Pressed => rt.bar_renderer.pointer_down(px, py),
                        ButtonState::Released => rt.bar_renderer.pointer_up(px, py),
                    }
                    if let Some(ws_id) = rt
                        .bar_renderer
                        .inspect_state(TopBarState::take_workspace_switch)
                    {
                        rt.state.dispatch(Action::SwitchWorkspace(ws_id));
                    }
                    if rt
                        .bar_renderer
                        .inspect_state(TopBarState::take_launcher_toggle)
                    {
                        rt.launcher.toggle();
                    }
                }
            } else {
                rt.state
                    .handle_input_event::<LibinputInputBackend>(InputEvent::PointerButton {
                        event,
                    });
            }
            rt.needs_redraw = true;
        }
        InputEvent::PointerAxis { event } if rt.launcher.is_open() => {
            let vertical = event
                .amount(Axis::Vertical)
                .or_else(|| event.amount_v120(Axis::Vertical).map(|v| v * 15.0 / 120.0))
                .unwrap_or(0.0);
            rt.launcher.handle_pointer_axis(vertical);
            rt.needs_redraw = true;
        }
        other => {
            rt.state.handle_input_event::<LibinputInputBackend>(other);
            if let Some(vt) = rt.state.take_pending_vt_switch() {
                info!(vt, "switching virtual terminal via libseat");
                if let Err(err) = rt.session.change_vt(vt) {
                    warn!(vt, error = %err, "failed to switch virtual terminal");
                }
            }
            if rt.state.take_launcher_toggle() {
                rt.launcher.toggle();
                if rt.launcher.is_open() {
                    rt.state.deactivate_pointer_constraint();
                }
            }
            rt.needs_redraw = true;
        }
    }
}

fn route_pointer_motion(
    rt: &mut DrmRuntime,
    pos: smithay::utils::Point<f64, smithay::utils::Logical>,
    time_msec: u32,
) {
    let bar_visible = !rt.state.core.has_active_fullscreen();
    if bar_visible
        && rt.state.core.active_grab().is_none()
        && !rt.state.has_popup_grab()
        && !rt.state.has_active_pointer_constraint()
        && (pos.y < f64::from(BAR_HEIGHT) || rt.bar_renderer.is_pressing())
    {
        rt.state.pointer_location = pos;
        rt.bar_hovered = true;
        rt.bar_renderer.pointer_move(pos.x as f32, pos.y as f32);
    } else {
        if rt.bar_hovered {
            rt.bar_renderer.pointer_leave();
            rt.bar_hovered = false;
        }
        rt.state.apply_pointer_motion(pos, time_msec);
    }
}

fn render_drm_frame(rt: &mut DrmRuntime) {
    let use_external_shell = rt.state.shell.has_mounted_panels();
    let legacy_bar = (!use_external_shell).then_some(&rt.bar_buffer);
    let legacy_launcher = (!use_external_shell)
        .then(|| rt.launcher.render_ref())
        .flatten();
    let elements = match build_scene_elements(
        &mut rt.renderer,
        &rt.state,
        &mut rt.scene,
        legacy_bar,
        Some(&rt.cursor_buffer),
        legacy_launcher,
    ) {
        Ok(elems) => elems,
        Err(err) => {
            warn!(error = %err, "failed to build DRM scene elements");
            return;
        }
    };

    match rt
        .compositor
        .render_frame(&mut rt.renderer, &elements, BG_COLOR, FrameFlags::empty())
    {
        Ok(res) => {
            if res.needs_sync()
                && let PrimaryPlaneElement::Swapchain(ref elem) = res.primary_element
                && let Err(err) = elem.sync.wait()
            {
                debug!(error = %err, "DRM swapchain fence wait returned error");
            }

            if !res.is_empty || rt.first_frame {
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
        return Ok(SelectedConnector {
            connector: conn_handle,
            crtc: crtc_handle,
            mode,
            name,
            refresh_mhz,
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
