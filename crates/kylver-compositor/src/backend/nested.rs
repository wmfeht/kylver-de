//! Nested windowed dev backend (`winit` + Smithay `GlesRenderer`).
//!
//! Runs `kylver` inside an existing host Wayland/X11 desktop session for rapid local iteration
//! without switching TTYs. Will later be joined by the DRM/KMS + `kylver-gpu` (`ash`/`wgpu`)
//! production backend.

use std::{os::unix::fs::MetadataExt, sync::Arc, time::Duration};

use anyhow::Context;
use kylver_core::{Action, Size};
use kylver_gpu::{MemfdPanelHost, RunePanelRenderer, VulkanHostContext};
use kylver_kit::top_bar::{BAR_HEIGHT, TopBarState};
use smithay::{
    backend::{
        allocator::Fourcc,
        egl::EGLDevice,
        input::{
            AbsolutePositionEvent, Axis, ButtonState, InputEvent, PointerAxisEvent,
            PointerButtonEvent,
        },
        renderer::{
            Frame, ImportDma, Renderer, element::memory::MemoryRenderBuffer, gles::GlesRenderer,
            utils::draw_render_elements,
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
    CompositorConfig,
    backend::{
        launcher::LauncherOverlay,
        render::{
            BG_COLOR, SceneRenderState, build_scene_elements, sync_memfd_panels, sync_top_bar,
        },
    },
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

    let mut state = KylverState::new(
        display_handle,
        socket_name.clone(),
        initial_size,
        true,
        config.layouts_dir.as_deref(),
        config.workflows_dir.as_deref(),
        config.active_layout.as_deref(),
    )?;

    let bar_height_px = BAR_HEIGHT.round() as i32;
    state.default_top_inset = bar_height_px;
    state.dispatch(Action::SetTopInset(bar_height_px));

    let control_socket_path =
        resolve_control_socket_path(config.control_socket.as_deref(), &socket_name);
    let mut ipc_server = match IpcServer::bind(control_socket_path) {
        Ok(srv) => Some(srv),
        Err(err) => {
            warn!(error = %err, "failed to bind control IPC socket; continuing without kylverctl IPC");
            None
        }
    };

    let mut panel_host = match VulkanHostContext::new() {
        Ok(ctx) => {
            info!(
                dmabuf_export = ctx.supports_dmabuf_export(),
                "initialized Stage A MemfdPanelHost for nested backend"
            );
            Some(MemfdPanelHost::new(ctx))
        }
        Err(err) => {
            warn!(
                error = %err,
                "failed to initialize VulkanHostContext; out-of-process shell panel rendering disabled"
            );
            None
        }
    };

    let mut bar_renderer = RunePanelRenderer::new(
        TopBarState::default(),
        kylver_kit::top_bar::view,
        initial_size.width.max(1) as u32,
        bar_height_px.max(1) as u32,
    );
    let mut bar_buffer = MemoryRenderBuffer::new(
        Fourcc::Abgr8888,
        (initial_size.width.max(1), bar_height_px.max(1)),
        1,
        Transform::Normal,
        None,
    );
    let mut bar_hovered = false;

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

    if let Some(path) = config.ready_file.as_deref() {
        write_ready_file(path, &socket_name)?;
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
                    "failed to spawn trusted kylver-shell; continuing with fallback chrome"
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

    let mut clients = Vec::new();
    let mut scene = SceneRenderState::new();
    let mut launcher = LauncherOverlay::new(initial_size);
    let mut needs_redraw = true;

    while !state.should_quit {
        let status = winit.dispatch_new_events(|event| match event {
            WinitEvent::Resized { size, .. } => {
                let new_size = Size::new(size.w, size.h);
                state.resize_output(new_size);
                let w = size.w.max(1);
                bar_renderer.resize(w as u32, bar_height_px.max(1) as u32);
                bar_buffer.render().resize((w, bar_height_px.max(1)));
                launcher.resize_output(new_size);
                needs_redraw = true;
            }
            WinitEvent::Input(input) => {
                needs_redraw = true;
                let use_external_shell = state.shell.has_mounted_panels();
                if use_external_shell {
                    if launcher.is_open() {
                        launcher.close();
                    }
                    if bar_hovered {
                        bar_renderer.pointer_leave();
                        bar_hovered = false;
                    }
                    state.handle_input_event::<WinitInput>(input);
                    return;
                }
                match input {
                    InputEvent::Keyboard { event } if launcher.is_open() => {
                        state.handle_launcher_key::<WinitInput>(event, |mods, raw, modified| {
                            launcher.handle_key_pressed(mods, raw, modified);
                        });
                        if let Some(app) = launcher.take_launch() {
                            state.spawn_desktop_app(&app);
                        }
                    }
                    InputEvent::PointerMotionAbsolute { event } => {
                        let out_size = state.core.output_size();
                        let pos =
                            event.position_transformed((out_size.width, out_size.height).into());
                        if launcher.is_open() {
                            state.pointer_location = pos;
                            launcher.handle_pointer_motion(pos);
                        } else if !state.core.has_active_fullscreen()
                            && state.core.active_grab().is_none()
                            && !state.has_popup_grab()
                            && (pos.y < f64::from(BAR_HEIGHT) || bar_renderer.is_pressing())
                        {
                            state.pointer_location = pos;
                            bar_hovered = true;
                            bar_renderer.pointer_move(pos.x as f32, pos.y as f32);
                        } else {
                            if bar_hovered {
                                bar_renderer.pointer_leave();
                                bar_hovered = false;
                            }
                            state.handle_input_event::<WinitInput>(
                                InputEvent::PointerMotionAbsolute { event },
                            );
                        }
                    }
                    InputEvent::PointerButton { event } => {
                        if launcher.is_open() {
                            launcher.handle_pointer_button(
                                state.pointer_location,
                                event.button_code(),
                                event.state(),
                            );
                            if let Some(app) = launcher.take_launch() {
                                state.spawn_desktop_app(&app);
                            }
                            return;
                        }
                        const BTN_LEFT: u32 = 0x110;
                        if !state.core.has_active_fullscreen()
                            && state.core.active_grab().is_none()
                            && !state.has_popup_grab()
                            && (state.pointer_location.y < f64::from(BAR_HEIGHT)
                                || bar_renderer.is_pressing())
                        {
                            if event.button_code() == BTN_LEFT {
                                let px = state.pointer_location.x as f32;
                                let py = state.pointer_location.y as f32;
                                match event.state() {
                                    ButtonState::Pressed => bar_renderer.pointer_down(px, py),
                                    ButtonState::Released => bar_renderer.pointer_up(px, py),
                                }
                                if let Some(ws_id) =
                                    bar_renderer.inspect_state(TopBarState::take_workspace_switch)
                                {
                                    state.dispatch(Action::SwitchWorkspace(ws_id));
                                }
                                if bar_renderer.inspect_state(TopBarState::take_launcher_toggle) {
                                    launcher.toggle();
                                }
                            }
                        } else {
                            state.handle_input_event::<WinitInput>(InputEvent::PointerButton {
                                event,
                            });
                        }
                    }
                    InputEvent::PointerAxis { event } if launcher.is_open() => {
                        let vertical = event
                            .amount(Axis::Vertical)
                            .or_else(|| event.amount_v120(Axis::Vertical).map(|v| v * 15.0 / 120.0))
                            .unwrap_or(0.0);
                        launcher.handle_pointer_axis(vertical);
                    }
                    other => {
                        state.handle_input_event(other);
                        if state.take_launcher_toggle() {
                            launcher.toggle();
                        }
                    }
                }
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

        let panels_updated = if let Some(ref mut host) = panel_host {
            sync_memfd_panels(&mut state, host, &mut scene, backend.renderer())
        } else {
            state.ack_headless_shell_frames();
            false
        };

        let use_external_shell = state.shell.has_mounted_panels();
        if use_external_shell {
            if launcher.is_open() {
                launcher.close();
            }
            if bar_hovered {
                bar_renderer.pointer_leave();
                bar_hovered = false;
            }
            let _ = state.take_launcher_toggle();
        } else if state.take_launcher_toggle() {
            launcher.toggle();
            needs_redraw = true;
        }
        if state.take_needs_redraw() {
            needs_redraw = true;
        }

        let animating = state.tick_animations();
        let bar_updated =
            if !use_external_shell && (needs_redraw || animating || bar_renderer.needs_render()) {
                sync_top_bar(&mut state, &mut bar_renderer, &mut bar_buffer)
            } else {
                false
            };
        if !use_external_shell && state.take_launcher_toggle() {
            launcher.toggle();
            needs_redraw = true;
        }
        let launcher_updated = if use_external_shell {
            false
        } else {
            launcher.render_if_needed()
        };
        if !use_external_shell && let Some(app) = launcher.take_launch() {
            state.spawn_desktop_app(&app);
            needs_redraw = true;
        }
        if state.take_needs_redraw() {
            needs_redraw = true;
        }

        let should_render = needs_redraw
            || animating
            || panels_updated
            || bar_updated
            || launcher_updated
            || (!use_external_shell && (bar_renderer.needs_render() || launcher.needs_render()))
            || scene.has_active_crossfades();

        if should_render {
            let size = backend.window_size();
            let damage = Rectangle::from_size(size);

            {
                let (renderer, mut framebuffer) = backend
                    .bind()
                    .map_err(|err| anyhow::anyhow!("failed to bind winit framebuffer: {err}"))?;

                // `build_scene_elements` returns front-to-back order (for DrmCompositor); reverse
                // to back-to-front painter's order for direct `draw_render_elements`.
                let legacy_bar = (!use_external_shell).then_some(&bar_buffer);
                let legacy_launcher = (!use_external_shell)
                    .then(|| launcher.render_ref())
                    .flatten();
                let mut elements = build_scene_elements(
                    renderer,
                    &state,
                    &mut scene,
                    legacy_bar,
                    None,
                    legacy_launcher,
                )?;
                elements.reverse();

                let mut frame = renderer
                    .render(&mut framebuffer, size, Transform::Flipped180)
                    .map_err(|err| anyhow::anyhow!("failed to start frame: {err}"))?;
                frame
                    .clear(BG_COLOR, &[damage])
                    .map_err(|err| anyhow::anyhow!("failed to clear frame: {err}"))?;
                draw_render_elements::<GlesRenderer, _, _>(&mut frame, 1.0, &elements, &[damage])
                    .map_err(|err| anyhow::anyhow!("failed to draw scene elements: {err}"))?;
                let _ = frame
                    .finish()
                    .map_err(|err| anyhow::anyhow!("failed to finish frame: {err}"))?;
            }

            state.send_frame_callbacks();
            if let Err(err) = backend.submit(Some(&[damage])) {
                warn!(error = %err, "winit buffer submit failed");
            }
            needs_redraw = false;
        }

        display
            .flush_clients()
            .context("Wayland client flush failed")?;

        let sleep_ms = if animating
            || panels_updated
            || state.shell.any_wants_next_frame()
            || ipc_server
                .as_ref()
                .is_some_and(IpcServer::has_pending_replies)
            || (!use_external_shell && (bar_renderer.needs_render() || launcher.needs_render()))
            || scene.has_active_crossfades()
            || should_render
        {
            4
        } else {
            16
        };
        std::thread::sleep(Duration::from_millis(sleep_ms));
    }

    info!(wayland_display = %socket_name, "kylver nested dev compositor exited");
    Ok(())
}
