//! Shared scene element construction, top bar buffer synchronization, and software cursor
//! sprite generation used by both the nested (`winit`) and bare-metal TTY (`drm`) backends.

use std::collections::HashMap;

use kylver_core::{Action, WindowId};
use kylver_gpu::RunePanelRenderer;
use kylver_kit::top_bar::{MIN_WORKSPACE_SLOTS, TopBarState};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            Color32F, ImportAll, ImportMem,
            element::{
                Id, Kind,
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                solid::SolidColorRenderElement,
                surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
                utils::RescaleRenderElement,
            },
            gles::GlesRenderer,
            utils::CommitCounter,
        },
    },
    render_elements,
    utils::{Buffer as BufferCoord, Physical, Rectangle, Scale, Transform},
};

use crate::state::KylverState;

/// Compositor background clear color (dark slate matching `kylver-tokens`).
pub const BG_COLOR: Color32F = Color32F::new(0.06, 0.07, 0.10, 1.0);

const FOCUSED_BORDER: Color32F = Color32F::new(0.45, 0.67, 1.0, 1.0);
const UNFOCUSED_BORDER: Color32F = Color32F::new(0.22, 0.26, 0.34, 1.0);
const GRABBED_BORDER: Color32F = Color32F::new(0.98, 0.78, 0.36, 1.0);
const DROP_TARGET_BORDER: Color32F = Color32F::new(0.38, 0.88, 0.62, 1.0);
const BORDER_WIDTH_PX: i32 = 2;

/// Software pointer cursor sprite width in pixels.
pub const CURSOR_WIDTH: i32 = 16;
/// Software pointer cursor sprite height in pixels.
pub const CURSOR_HEIGHT: i32 = 22;

render_elements! {
    /// Unified front-to-back render element enum consumed by `DrmCompositor` and nested drawing.
    pub KylverRenderElement<R> where R: ImportAll + ImportMem;
    /// Software cursor overlay or Rune-rendered top status bar.
    Memory = MemoryRenderBufferRenderElement<R>,
    /// Crisp 4-edge window border strips.
    Border = SolidColorRenderElement,
    /// Wayland client window surface (scaled smoothly during spring animations).
    Surface = RescaleRenderElement<WaylandSurfaceRenderElement<R>>,
}

/// Synchronizes compositor workspace/layout snapshot into Rune, re-renders the top bar only when
/// dirty or animating, uploads new RGBA8 pixels into `bar_buffer`, and drains any deferred bar
/// workspace switch action.
pub fn sync_top_bar(
    state: &mut KylverState,
    bar_renderer: &mut RunePanelRenderer<TopBarState>,
    bar_buffer: &mut MemoryRenderBuffer,
) -> bool {
    let workspaces = state.core.workspace_summaries(MIN_WORKSPACE_SLOTS);
    let active_layout = state.layout_registry.active_id().to_owned();
    let focused_floating = state
        .core
        .focused_window()
        .and_then(|id| state.core.window(id))
        .is_some_and(|w| w.floating);
    bar_renderer.update_state(|s| s.sync_snapshot(workspaces, &active_layout, focused_floating));

    let bw = bar_renderer.width() as i32;
    let bh = bar_renderer.height() as i32;
    let mut updated = false;
    if let Some(rgba) = bar_renderer.render_if_needed() {
        let mut ctx = bar_buffer.render();
        let _ = ctx.draw(
            |dst| -> Result<Vec<Rectangle<i32, BufferCoord>>, std::convert::Infallible> {
                let len = dst.len().min(rgba.len());
                dst[..len].copy_from_slice(&rgba[..len]);
                Ok(vec![Rectangle::from_size((bw, bh).into())])
            },
        );
        updated = true;
    }

    if let Some(ws_id) = bar_renderer.inspect_state(TopBarState::take_workspace_switch) {
        state.dispatch(Action::SwitchWorkspace(ws_id));
    }

    updated
}

/// Builds the complete scene element list in **front-to-back** order (required by Smithay's
/// `DrmCompositor` and damage tracker): optional software cursor, Rune top bar, then windows
/// ordered front-to-back with crisp non-overlapping border edge strips.
///
/// # Errors
/// Returns an error if Smithay fails to upload the bar or cursor memory render buffer.
pub fn build_scene_elements(
    renderer: &mut GlesRenderer,
    state: &KylverState,
    border_ids: &mut HashMap<WindowId, [Id; 4]>,
    bar_buffer: &MemoryRenderBuffer,
    cursor_buffer: Option<&MemoryRenderBuffer>,
) -> anyhow::Result<Vec<KylverRenderElement<GlesRenderer>>> {
    let mut elements = Vec::new();

    // 1. Software cursor sprite (topmost on bare-metal TTY outputs).
    if let Some(cursor) = cursor_buffer {
        let cursor_elem = MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            (state.pointer_location.x, state.pointer_location.y),
            cursor,
            None,
            None,
            None,
            Kind::Cursor,
        )
        .map_err(|err| anyhow::anyhow!("failed to prepare cursor render element: {err}"))?;
        elements.push(KylverRenderElement::Memory(cursor_elem));
    }

    // 2. Top status bar anchored at (0, 0).
    let bar_elem = MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        (0.0, 0.0),
        bar_buffer,
        None,
        None,
        None,
        Kind::Unspecified,
    )
    .map_err(|err| anyhow::anyhow!("failed to prepare top bar render element: {err}"))?;
    elements.push(KylverRenderElement::Memory(bar_elem));

    // 3. Managed windows in front-to-back order (reversing back-to-front ordering).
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
    ordered.sort_by_key(|(_, pose, _)| pose.z_index);
    ordered.reverse();

    for (win_id, pose, committed_size) in ordered {
        let vis_w = (pose.rect.width * pose.scale).round().max(1.0) as i32;
        let vis_h = (pose.rect.height * pose.scale).round().max(1.0) as i32;
        let x = pose.rect.x.round() as i32;
        let y = pose.rect.y.round() as i32;

        let border_color = if grabbed_id == Some(win_id) {
            GRABBED_BORDER
        } else if drop_target_id == Some(win_id) {
            DROP_TARGET_BORDER
        } else if focused_id == Some(win_id) {
            FOCUSED_BORDER
        } else {
            UNFOCUSED_BORDER
        };

        let edge_ids = border_ids
            .entry(win_id)
            .or_insert_with(|| [Id::new(), Id::new(), Id::new(), Id::new()]);
        let b = BORDER_WIDTH_PX;
        let outer_w = vis_w + b * 2;

        let (sx, sy) = if committed_size.width > 0 && committed_size.height > 0 {
            (
                (f64::from(vis_w) / f64::from(committed_size.width)).clamp(0.05, 8.0),
                (f64::from(vis_h) / f64::from(committed_size.height)).clamp(0.05, 8.0),
            )
        } else {
            (f64::from(pose.scale), f64::from(pose.scale))
        };
        let surface_scale = Scale::from((sx, sy));

        if let Some(toplevel) = state.windows.get(&win_id) {
            let surfaces =
                render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<GlesRenderer>>(
                    renderer,
                    toplevel.wl_surface(),
                    (x, y),
                    1.0,
                    pose.opacity,
                    Kind::Unspecified,
                );
            for elem in surfaces {
                elements.push(KylverRenderElement::Surface(
                    RescaleRenderElement::from_element(elem, (x, y).into(), surface_scale),
                ));
            }
        }

        let border_rects = [
            Rectangle::<i32, Physical>::new((x - b, y - b).into(), (outer_w, b).into()),
            Rectangle::<i32, Physical>::new((x - b, y + vis_h).into(), (outer_w, b).into()),
            Rectangle::<i32, Physical>::new((x - b, y).into(), (b, vis_h).into()),
            Rectangle::<i32, Physical>::new((x + vis_w, y).into(), (b, vis_h).into()),
        ];
        for (edge_id, rect) in edge_ids.iter().zip(border_rects) {
            elements.push(KylverRenderElement::Border(SolidColorRenderElement::new(
                edge_id.clone(),
                rect,
                CommitCounter::default(),
                border_color,
                Kind::Unspecified,
            )));
        }
    }

    Ok(elements)
}

/// Generates a crisp 16×22 RGBA8 pointer arrow sprite (`hotspot = (0, 0)`) for bare-metal TTY
/// compositing without external cursor theme dependencies.
#[must_use]
pub fn create_cursor_buffer() -> MemoryRenderBuffer {
    const PATTERN: [&str; CURSOR_HEIGHT as usize] = [
        "X...............",
        "XX..............",
        "X.X.............",
        "X..X............",
        "X...X...........",
        "X....X..........",
        "X.....X.........",
        "X......X........",
        "X.......X.......",
        "X........X......",
        "X.........X.....",
        "X..........X....",
        "X......XXXXX....",
        "X...X..X........",
        "X..X.X..X.......",
        "X.X..X..X.......",
        "XX....X..X......",
        "X.....X..X......",
        ".......X..X.....",
        ".......X..X.....",
        "........XX......",
        "................",
    ];

    let rgba = rasterize_cursor_rgba(&PATTERN);
    let mut buffer = MemoryRenderBuffer::new(
        Fourcc::Abgr8888,
        (CURSOR_WIDTH, CURSOR_HEIGHT),
        1,
        Transform::Normal,
        None,
    );
    {
        let mut ctx = buffer.render();
        let _ = ctx.draw(
            |dst| -> Result<Vec<Rectangle<i32, BufferCoord>>, std::convert::Infallible> {
                let len = dst.len().min(rgba.len());
                dst[..len].copy_from_slice(&rgba[..len]);
                Ok(vec![Rectangle::from_size(
                    (CURSOR_WIDTH, CURSOR_HEIGHT).into(),
                )])
            },
        );
    }
    buffer
}

/// Converts the ASCII outline pattern into RGBA8 bytes with dark outline and bright white interior.
#[must_use]
pub fn rasterize_cursor_rgba(pattern: &[&str]) -> Vec<u8> {
    let mut out = vec![0u8; (CURSOR_WIDTH * CURSOR_HEIGHT * 4) as usize];
    for (y, row) in pattern.iter().enumerate() {
        let bytes = row.as_bytes();
        // Find interior span between first and last 'X' for rows that enclose the arrow body.
        let first_x = bytes.iter().position(|&b| b == b'X');
        let last_x = bytes.iter().rposition(|&b| b == b'X');
        for (x, &ch) in bytes.iter().enumerate() {
            let idx = (y * (CURSOR_WIDTH as usize) + x) * 4;
            if ch == b'X' {
                // Dark border outline
                out[idx] = 11;
                out[idx + 1] = 14;
                out[idx + 2] = 20;
                out[idx + 3] = 255;
            } else if let (Some(lo), Some(hi)) = (first_x, last_x)
                && x > lo
                && x < hi
                && y < 20
            {
                // Crisp light interior fill (skip the gap between the bottom-left wing and stem).
                let left_walls = bytes[..x].iter().filter(|&&b| b == b'X').count();
                let is_gap = (13..=17).contains(&y) && left_walls == 2;
                let is_single_stem_row = y == 17 && left_walls == 1;
                if !is_gap && !is_single_stem_row {
                    out[idx] = 244;
                    out[idx + 1] = 247;
                    out[idx + 2] = 252;
                    out[idx + 3] = 255;
                }
            }
        }
    }
    out
}
