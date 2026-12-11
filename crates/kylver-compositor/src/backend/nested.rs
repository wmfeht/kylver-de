//! Nested windowed dev backend (`winit` + Smithay `GlesRenderer`).
//!
//! Runs `kylver` inside an existing host Wayland/X11 desktop session for rapid local iteration
//! without switching TTYs. Will later be joined by the DRM/KMS + `kylver-gpu` (`ash`/`wgpu`)
//! production backend.

use std::{
    os::unix::fs::MetadataExt,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Context;
use kylver_core::Size;
use kylver_gpu::{DecorationRenderHost, MemfdPanelHost, VulkanHostContext};
use smithay::{
    backend::{
        egl::EGLDevice,
        renderer::{
            Frame, ImportDma, Renderer,
            gles::GlesRenderer,
            sync::SyncPoint,
            utils::{Buffer as SmithayBuffer, draw_render_elements},
        },
        winit::{self, WinitEvent, WinitInput},
    },
    reexports::{
        wayland_server::Display,
        winit::{dpi::LogicalSize, platform::pump_events::PumpStatus, window::WindowAttributes},
    },
    utils::{Rectangle, Transform},
    wayland::dmabuf::DmabufFeedbackBuilder,
};
use tracing::{info, warn};

use crate::{
    CompositorConfig, SdNotifyGuard,
    backend::render::{
        SceneRenderState, build_scene_elements, collect_client_buffers, sync_memfd_panels,
        sync_window_decorations, theme_clear_color,
    },
    dbus::DbusBridge,
    ipc::{IpcServer, resolve_control_socket_path},
    shell_protocol::spawn_trusted_shell,
    state::{ClientState, KylverState},
    write_ready_file,
    xwayland::XWaylandHost,
};

/// Runs the nested winit development compositor on the current thread.
///
/// # Errors
/// Returns an error if the winit window, GLES renderer, or Wayland socket cannot be initialized.
pub fn run(config: CompositorConfig) -> anyhow::Result<()> {
    let mut display: Display<KylverState> =
        Display::new().context("failed to create Wayland display")?;
    let display_handle = display.handle();

    let (listener, socket_name, _) =
        crate::backend::headless::bind_socket(config.socket_name.as_deref())?;

    let window_attrs = WindowAttributes::default()
        .with_title(format!("kylver (nested dev — {socket_name})"))
        .with_inner_size(LogicalSize::new(
            f64::from(config.initial_size.width.max(320)),
            f64::from(config.initial_size.height.max(240)),
        ));

    let (mut backend, mut winit) = winit::init_from_attributes::<GlesRenderer>(window_attrs)
        .map_err(|err| anyhow::anyhow!("failed to initialize nested winit backend: {err}"))?;

    let initial_phys = backend.window_size();
    let initial_size = Size::new(initial_phys.w, initial_phys.h);

    let theme_store = match config.user_theme_path.clone() {
        Some(path) => kylver_tokens::ThemeStore::load_from_paths(None, Some(path)),
        None => kylver_tokens::ThemeStore::load_default(),
    };
    let mut state = KylverState::new_with_config_paths(
        display_handle,
        socket_name.clone(),
        initial_size,
        true,
        config.layouts_dir.as_deref(),
        config.workflows_dir.as_deref(),
        config.active_layout.as_deref(),
        theme_store,
        config.keybinds_path.clone(),
        config.settings_socket_path.clone(),
    )?;

    let control_socket_path =
        resolve_control_socket_path(config.control_socket.as_deref(), &socket_name);
    let mut ipc_server = match IpcServer::bind(control_socket_path) {
        Ok(srv) => Some(srv),
        Err(err) => {
            warn!(error = %err, "failed to bind control IPC socket; continuing without kylverctl IPC");
            None
        }
    };

    let (mut panel_host, mut decoration_host) = match VulkanHostContext::new() {
        Ok(ctx) => {
            info!(
                dmabuf_export = ctx.supports_dmabuf_export(),
                "initialized Stage A MemfdPanelHost & DecorationRenderHost for nested backend"
            );
            let deco_host = match DecorationRenderHost::new(&ctx) {
                Ok(h) => Some(h),
                Err(err) => {
                    warn!(error = %err, "failed to initialize DecorationRenderHost on nested; using fallback borders");
                    None
                }
            };
            (Some(MemfdPanelHost::new(ctx)), deco_host)
        }
        Err(err) => {
            warn!(
                error = %err,
                "failed to initialize VulkanHostContext; out-of-process shell & Rune SSD rendering disabled"
            );
            (None, None)
        }
    };

    // Advertise zwp_linux_dmabuf_v1 (with default DRM render-node feedback when available) so
    // hardware-accelerated Wayland clients (Ghostty, Kitty, Strata, browsers) render cleanly.
    let dmabuf_formats = backend.renderer().dmabuf_formats();
    let default_feedback =
        EGLDevice::device_for_display(backend.renderer().egl_context().display())
            .ok()
            .and_then(|dev| {
                dev.render_device_path()
                    .ok()
                    .or_else(|| dev.drm_device_path().ok())
            })
            .and_then(|path| std::fs::metadata(path).ok())
            .and_then(|meta| {
                DmabufFeedbackBuilder::new(meta.rdev(), dmabuf_formats.clone())
                    .build()
                    .ok()
            });
    state.init_dmabuf(dmabuf_formats, default_feedback.as_ref());

    let mut xwayland = match XWaylandHost::start(&mut state) {
        Ok(xw) => Some(xw),
        Err(err) => {
            warn!(error = %err, "XWayland disabled; continuing with native Wayland only");
            None
        }
    };

    let mut dbus_bridge = DbusBridge::try_start(&state);

    if let Some(path) = config.ready_file.as_deref() {
        write_ready_file(path, &socket_name)?;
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
                    "failed to spawn trusted kylver-shell; continuing without shell chrome"
                );
            }
        }
    }

    info!(
        wayland_display = %socket_name,
        control_socket = ?ipc_server.as_ref().map(IpcServer::socket_path),
        width = initial_size.width,
        height = initial_size.height,
        dmabuf_feedback = default_feedback.is_some(),
        active_layout = %state.layout_registry.active_id(),
        luau_layout_loaded = state.layout_registry.is_plugin_loaded(),
        workflows = ?state.workflow_registry.loaded_ids(),
        "kylver nested dev compositor started (Mod+Return: terminal, Mod+W: close, Mod+Arrows/Mod+Shift+HJKL: resize, Mod+LeftDrag: move/swap, Mod+RightDrag: resize, Mod+F: float, Mod+Tab: focus, Mod+Shift+E: quit)"
    );
    crate::spawn_initial_command(&config.spawn_command, &socket_name);
    let _sd_notify = SdNotifyGuard::notify_ready(&format!(
        "kylver nested compositor listening on {socket_name}"
    ));

    let mut clients = Vec::new();
    let mut scene = SceneRenderState::new();
    let mut pending_frame_buffers: Vec<(SyncPoint, Vec<SmithayBuffer>)> = Vec::new();
    let mut needs_redraw = true;

    const NESTED_FRAME_INTERVAL: Duration = Duration::from_millis(16);

    while !state.should_quit {
        let loop_start = Instant::now();
        pending_frame_buffers.retain(|(sync, _)| !sync.is_reached());
        let status = winit.dispatch_new_events(|event| match event {
            WinitEvent::Resized { size, .. } => {
                let new_size = Size::new(size.w, size.h);
                state.resize_output(new_size);
                needs_redraw = true;
            }
            WinitEvent::Input(input) => {
                needs_redraw = true;
                state.handle_input_event::<WinitInput>(input);
            }
            WinitEvent::CloseRequested => {
                state.should_quit = true;
            }
            WinitEvent::Redraw => {
                needs_redraw = true;
            }
            WinitEvent::Focus(_) => {}
        });

        if matches!(status, PumpStatus::Exit(_)) || state.should_quit {
            break;
        }

        state.poll_plugin_reloads();
        let _ = state.poll_capture_completions();
        if state.take_pending_output_change().is_some() {
            needs_redraw = true;
        }

        // Accept any pending Wayland client connections.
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
            .dispatch_clients(&mut state)
            .context("Wayland client dispatch failed")?;

        if let Some(ref mut xw) = xwayland {
            xw.dispatch(&mut state);
        }

        if let Some(ref mut srv) = ipc_server
            && srv.poll(&mut state)
        {
            needs_redraw = true;
        }

        if dbus_bridge.poll(&mut state) {
            needs_redraw = true;
        }

        let panels_updated = if let Some(ref mut host) = panel_host {
            sync_memfd_panels(&mut state, host, &mut scene, backend.renderer())
        } else {
            state.ack_headless_shell_frames();
            false
        };

        if state.take_needs_redraw() {
            needs_redraw = true;
        }

        let animating = state.tick_animations();
        if state.take_needs_redraw() {
            needs_redraw = true;
        }

        let deco_updated = if let (Some(host), Some(deco_host)) =
            (panel_host.as_ref(), decoration_host.as_mut())
        {
            sync_window_decorations(&mut state, host, deco_host, &mut scene, backend.renderer())
        } else {
            false
        };

        let wallpaper_updated = scene.sync_wallpaper(&state);

        let should_render = needs_redraw
            || animating
            || panels_updated
            || deco_updated
            || wallpaper_updated
            || state.shell.has_pending_commits()
            || state.rune_surfaces.has_pending_commits()
            || scene.has_active_crossfades();

        if should_render {
            let size = backend.window_size();
            let damage = Rectangle::from_size(size);

            let (frame_sync, client_buffers) = {
                let (renderer, mut framebuffer) = backend
                    .bind()
                    .map_err(|err| anyhow::anyhow!("failed to bind winit framebuffer: {err}"))?;

                // `build_scene_elements` returns front-to-back order, which is what Smithay's
                // `draw_render_elements` expects (it culls against front opaque regions and
                // reverses into back-to-front painter's order internally).
                let elements = build_scene_elements(renderer, &state, &mut scene, None)?;
                let client_buffers = collect_client_buffers(renderer, &elements);

                let mut frame = renderer
                    .render(&mut framebuffer, size, Transform::Flipped180)
                    .map_err(|err| anyhow::anyhow!("failed to start frame: {err}"))?;
                let clear_color = theme_clear_color(&state);
                frame
                    .clear(clear_color, &[damage])
                    .map_err(|err| anyhow::anyhow!("failed to clear frame: {err}"))?;
                draw_render_elements::<GlesRenderer, _, _>(&mut frame, 1.0, &elements, &[damage])
                    .map_err(|err| anyhow::anyhow!("failed to draw scene elements: {err}"))?;
                let sync = frame
                    .finish()
                    .map_err(|err| anyhow::anyhow!("failed to finish frame: {err}"))?;
                (sync, client_buffers)
            };
            if !client_buffers.is_empty() && !frame_sync.is_reached() {
                pending_frame_buffers.push((frame_sync, client_buffers));
            }

            state.record_presented_frame();
            state.send_frame_callbacks();
            if let Err(err) = backend.submit(Some(&[damage])) {
                warn!(error = %err, "winit buffer submit failed");
            }
            state.shell.flush_frame_dones();
            state.rune_surfaces.flush_frame_dones();
            needs_redraw = false;
        } else {
            state.shell.flush_frame_dones();
            state.rune_surfaces.flush_frame_dones();
        }

        if state.capture.has_work_due() {
            state.process_gpu_captures(backend.renderer(), &mut scene, None);
        }

        if let Some(child) = shell_child.as_mut() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    warn!(
                        ?status,
                        "trusted kylver-shell process exited in nested mode"
                    );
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

        let base_interval = if ipc_server.as_ref().is_some_and(IpcServer::has_active_io) {
            Duration::from_millis(4)
        } else {
            NESTED_FRAME_INTERVAL
        };
        let target_interval = match state.capture.next_recording_wait() {
            Some(rec_wait) => base_interval.min(rec_wait),
            None => base_interval,
        };
        if let Some(remaining) = target_interval.checked_sub(loop_start.elapsed()) {
            std::thread::sleep(remaining);
        }
    }

    info!(wayland_display = %socket_name, "kylver nested dev compositor exited");
    Ok(())
}
