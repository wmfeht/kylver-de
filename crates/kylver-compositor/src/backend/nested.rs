//! Nested windowed dev backend (`winit` + Smithay `GlesRenderer`).
//!
//! Runs `kylver` inside an existing host Wayland/X11 desktop session for rapid local iteration
//! without switching TTYs. Will later be joined by the DRM/KMS + `kylver-gpu` (`ash`/`wgpu`)
//! production backend.

use std::{collections::HashMap, os::unix::fs::MetadataExt, sync::Arc, time::Duration};

use anyhow::Context;
use kylver_core::{Action, Size, WindowId};
use kylver_gpu::RunePanelRenderer;
use kylver_kit::top_bar::{BAR_HEIGHT, MIN_WORKSPACE_SLOTS, TopBarState};
use smithay::{
    backend::{
        allocator::Fourcc,
        egl::EGLDevice,
        input::{AbsolutePositionEvent, ButtonState, InputEvent, PointerButtonEvent},
        renderer::{
            Color32F, Frame, ImportDma, Renderer,
            element::{
                Id, Kind,
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                solid::SolidColorRenderElement,
                surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
                utils::RescaleRenderElement,
            },
            gles::GlesRenderer,
            utils::{CommitCounter, draw_render_elements},
        },
        winit::{self, WinitEvent, WinitInput},
    },
    reexports::{
        wayland_server::Display,
        winit::{dpi::LogicalSize, platform::pump_events::PumpStatus, window::WindowAttributes},
    },
    utils::{Buffer as BufferCoord, Physical, Rectangle, Scale, Transform},
    wayland::dmabuf::DmabufFeedbackBuilder,
};
use tracing::{info, warn};

use crate::{
    CompositorConfig,
    state::{ClientState, KylverState},
    write_ready_file,
};

const BG_COLOR: Color32F = Color32F::new(0.067, 0.075, 0.094, 1.0);
const FOCUSED_BORDER_COLOR: Color32F = Color32F::new(0.369, 0.612, 1.0, 1.0);
const GRABBED_BORDER_COLOR: Color32F = Color32F::new(0.55, 0.76, 1.0, 1.0);
const DROP_TARGET_BORDER_COLOR: Color32F = Color32F::new(0.24, 0.84, 0.55, 1.0);
const UNFOCUSED_BORDER_COLOR: Color32F = Color32F::new(0.18, 0.21, 0.27, 1.0);
const BORDER_PX: i32 = 2;
const ACTIVE_BORDER_PX: i32 = 3;

type ScaledSurface = RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>;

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
    state.dispatch(Action::SetTopInset(bar_height_px));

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

    if let Some(path) = config.ready_file.as_deref() {
        write_ready_file(path, &socket_name)?;
    }

    info!(
        wayland_display = %socket_name,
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
    let mut border_ids: HashMap<WindowId, [Id; 4]> = HashMap::new();

    while !state.should_quit {
        let status = winit.dispatch_new_events(|event| match event {
            WinitEvent::Resized { size, .. } => {
                state.resize_output(Size::new(size.w, size.h));
                let w = size.w.max(1);
                bar_renderer.resize(w as u32, bar_height_px.max(1) as u32);
                bar_buffer.render().resize((w, bar_height_px.max(1)));
            }
            WinitEvent::Input(input) => match input {
                InputEvent::PointerMotionAbsolute { event } => {
                    let out_size = state.core.output_size();
                    let pos = event.position_transformed((out_size.width, out_size.height).into());
                    if state.core.active_grab().is_none()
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
                        state.handle_input_event::<WinitInput>(InputEvent::PointerMotionAbsolute {
                            event,
                        });
                    }
                }
                InputEvent::PointerButton { event } => {
                    const BTN_LEFT: u32 = 0x110;
                    if state.core.active_grab().is_none()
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
                        }
                    } else {
                        state.handle_input_event::<WinitInput>(InputEvent::PointerButton { event });
                    }
                }
                other => state.handle_input_event(other),
            },
            WinitEvent::CloseRequested => {
                state.should_quit = true;
            }
            WinitEvent::Focus(_) | WinitEvent::Redraw => {}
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

        let _animating = state.tick_animations();

        // Sync top bar workspace & layout state into Rune and re-render only when dirty/animating.
        let workspaces = state.core.workspace_summaries(MIN_WORKSPACE_SLOTS);
        let active_layout = state.layout_registry.active_id().to_owned();
        let focused_floating = state
            .core
            .focused_window()
            .and_then(|id| state.core.window(id))
            .is_some_and(|w| w.floating);
        bar_renderer
            .update_state(|s| s.sync_snapshot(workspaces, &active_layout, focused_floating));
        let bw = bar_renderer.width() as i32;
        let bh = bar_renderer.height() as i32;
        if let Some(rgba) = bar_renderer.render_if_needed() {
            let mut ctx = bar_buffer.render();
            let _ = ctx.draw(
                |dst| -> Result<Vec<Rectangle<i32, BufferCoord>>, std::convert::Infallible> {
                    let len = dst.len().min(rgba.len());
                    dst[..len].copy_from_slice(&rgba[..len]);
                    Ok(vec![Rectangle::from_size((bw, bh).into())])
                },
            );
        }
        // Drain any deferred bar action triggered during Rune's frame step (defense-in-depth).
        if let Some(ws_id) = bar_renderer.inspect_state(TopBarState::take_workspace_switch) {
            state.dispatch(Action::SwitchWorkspace(ws_id));
        }

        let size = backend.window_size();
        let damage = Rectangle::from_size(size);

        {
            let (renderer, mut framebuffer) = backend
                .bind()
                .map_err(|err| anyhow::anyhow!("failed to bind winit framebuffer: {err}"))?;

            let focused_id = state.core.focused_window();
            let grabbed_id = state.core.grabbed_window();
            let drop_target_id = state.core.active_drop_target();

            let mut ordered: Vec<(WindowId, kylver_core::WindowPose, kylver_core::Size)> = state
                .core
                .windows_back_to_front()
                .into_iter()
                .map(|win| {
                    let pose = state.visual_pose(win.id).unwrap_or(win.desired_pose);
                    (win.id, pose, win.committed_size)
                })
                .collect();
            ordered.sort_by_key(|(id, pose, _)| (pose.z_index, *id));

            let mut per_window: Vec<([SolidColorRenderElement; 4], Vec<ScaledSurface>)> =
                Vec::with_capacity(ordered.len());

            // Build window draw batches in back-to-front order so floating/dragged windows
            // cleanly draw both their border and surface above tiled neighbors.
            for &(win_id, pose, committed_size) in &ordered {
                let vis_w = (pose.rect.width * pose.scale).max(1.0);
                let vis_h = (pose.rect.height * pose.scale).max(1.0);
                let vis_x = pose.rect.x + (pose.rect.width - vis_w) * pose.anchor.x;
                let vis_y = pose.rect.y + (pose.rect.height - vis_h) * pose.anchor.y;

                let x = vis_x.round() as i32;
                let y = vis_y.round() as i32;
                let w = (vis_w.round() as i32).max(1);
                let h = (vis_h.round() as i32).max(1);

                let (border_color, border_px) = if grabbed_id == Some(win_id) {
                    (GRABBED_BORDER_COLOR, ACTIVE_BORDER_PX)
                } else if drop_target_id == Some(win_id) {
                    (DROP_TARGET_BORDER_COLOR, ACTIVE_BORDER_PX)
                } else if focused_id == Some(win_id) {
                    (FOCUSED_BORDER_COLOR, BORDER_PX)
                } else {
                    (UNFOCUSED_BORDER_COLOR, BORDER_PX)
                };

                let edge_ids = border_ids
                    .entry(win_id)
                    .or_insert_with(|| [Id::new(), Id::new(), Id::new(), Id::new()])
                    .clone();
                let outer_w = w + border_px * 2;
                let border_edges = [
                    // Top edge
                    SolidColorRenderElement::new(
                        edge_ids[0].clone(),
                        Rectangle::<i32, Physical>::new(
                            (x - border_px, y - border_px).into(),
                            (outer_w, border_px).into(),
                        ),
                        CommitCounter::default(),
                        border_color,
                        Kind::Unspecified,
                    ),
                    // Bottom edge
                    SolidColorRenderElement::new(
                        edge_ids[1].clone(),
                        Rectangle::<i32, Physical>::new(
                            (x - border_px, y + h).into(),
                            (outer_w, border_px).into(),
                        ),
                        CommitCounter::default(),
                        border_color,
                        Kind::Unspecified,
                    ),
                    // Left edge
                    SolidColorRenderElement::new(
                        edge_ids[2].clone(),
                        Rectangle::<i32, Physical>::new(
                            (x - border_px, y).into(),
                            (border_px, h).into(),
                        ),
                        CommitCounter::default(),
                        border_color,
                        Kind::Unspecified,
                    ),
                    // Right edge
                    SolidColorRenderElement::new(
                        edge_ids[3].clone(),
                        Rectangle::<i32, Physical>::new((x + w, y).into(), (border_px, h).into()),
                        CommitCounter::default(),
                        border_color,
                        Kind::Unspecified,
                    ),
                ];

                let (sx, sy) = if committed_size.width > 0 && committed_size.height > 0 {
                    (
                        (f64::from(vis_w) / f64::from(committed_size.width)).clamp(0.05, 8.0),
                        (f64::from(vis_h) / f64::from(committed_size.height)).clamp(0.05, 8.0),
                    )
                } else {
                    (f64::from(pose.scale), f64::from(pose.scale))
                };
                let surface_scale = Scale::from((sx, sy));

                let surfaces = state
                    .windows
                    .get(&win_id)
                    .map(|toplevel| {
                        render_elements_from_surface_tree::<
                            _,
                            WaylandSurfaceRenderElement<GlesRenderer>,
                        >(
                            renderer,
                            toplevel.wl_surface(),
                            (x, y),
                            1.0,
                            pose.opacity,
                            Kind::Unspecified,
                        )
                        .into_iter()
                        .map(|elem| {
                            RescaleRenderElement::from_element(elem, (x, y).into(), surface_scale)
                        })
                        .collect()
                    })
                    .unwrap_or_default();

                per_window.push((border_edges, surfaces));
            }

            let bar_elem = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                (0.0, 0.0),
                &bar_buffer,
                None,
                None,
                None,
                Kind::Unspecified,
            )
            .map_err(|err| anyhow::anyhow!("failed to prepare top bar render element: {err}"))?;

            let mut frame = renderer
                .render(&mut framebuffer, size, Transform::Flipped180)
                .map_err(|err| anyhow::anyhow!("failed to start frame: {err}"))?;
            frame
                .clear(BG_COLOR, &[damage])
                .map_err(|err| anyhow::anyhow!("failed to clear frame: {err}"))?;
            for (border_edges, surfaces) in &per_window {
                draw_render_elements::<GlesRenderer, _, _>(&mut frame, 1.0, surfaces, &[damage])
                    .map_err(|err| anyhow::anyhow!("failed to draw surface: {err}"))?;
                draw_render_elements::<GlesRenderer, _, _>(
                    &mut frame,
                    1.0,
                    border_edges,
                    &[damage],
                )
                .map_err(|err| anyhow::anyhow!("failed to draw border: {err}"))?;
            }
            draw_render_elements::<GlesRenderer, _, _>(
                &mut frame,
                1.0,
                std::slice::from_ref(&bar_elem),
                &[damage],
            )
            .map_err(|err| anyhow::anyhow!("failed to draw Rune top bar: {err}"))?;
            let _ = frame
                .finish()
                .map_err(|err| anyhow::anyhow!("failed to finish frame: {err}"))?;
        }

        state.send_frame_callbacks();
        display
            .flush_clients()
            .context("Wayland client flush failed")?;

        if let Err(err) = backend.submit(Some(&[damage])) {
            warn!(error = %err, "winit buffer submit failed");
        }

        std::thread::sleep(Duration::from_millis(4));
    }

    info!(wayland_display = %socket_name, "kylver nested dev compositor exited");
    Ok(())
}
