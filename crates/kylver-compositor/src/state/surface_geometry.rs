// SPDX-License-Identifier: MIT

//! Pure surface geometry, bounding box, `xdg_surface::set_window_geometry` clamping, window
//! metadata, and size-hints helpers.

use kylver_core::{Size, WindowSizeHints};
use smithay::{
    backend::renderer::utils::RendererSurfaceStateUserData,
    reexports::wayland_server::{
        Resource,
        protocol::{wl_output, wl_surface::WlSurface},
    },
    utils::{Logical, Point, Rectangle, Size as SmithaySize},
    wayland::{
        compositor::{
            BufferAssignment, SubsurfaceCachedState, SurfaceAttributes, SurfaceData,
            TraversalAction, with_states, with_surface_tree_downward,
        },
        shell::xdg::{SurfaceCachedState, XdgToplevelSurfaceData},
        viewporter::ViewportCachedState,
    },
};

use crate::xwayland::ManagedWindow;

use super::CachedSurfaceBufferSize;

fn positive_fallback_size(is_root: bool, root_fallback_size: Option<Size>) -> Option<Size> {
    is_root
        .then_some(root_fallback_size)
        .flatten()
        .filter(|sz| sz.width > 0 && sz.height > 0)
}

fn read_cached_surface_buffer_size(states: &SurfaceData) -> Option<Size> {
    states
        .data_map
        .get::<CachedSurfaceBufferSize>()
        .and_then(|c| c.logical_buffer_size.lock().ok().and_then(|g| *g))
}

fn buffer_swaps_axes(transform: wl_output::Transform) -> bool {
    matches!(
        transform,
        wl_output::Transform::_90
            | wl_output::Transform::_270
            | wl_output::Transform::Flipped90
            | wl_output::Transform::Flipped270
    )
}

fn attributes_buffer_logical_size(states: &SurfaceData) -> (bool, Option<Size>) {
    let mut guard = states.cached_state.get::<SurfaceAttributes>();
    let attrs = guard.current();
    let scale = attrs.buffer_scale.max(1);
    let swaps_axes = buffer_swaps_axes(attrs.buffer_transform);
    match attrs.buffer.as_ref() {
        Some(BufferAssignment::NewBuffer(buf)) => {
            let sz = buf
                .is_alive()
                .then(|| smithay::backend::renderer::buffer_dimensions(buf))
                .flatten()
                .map(|dims| {
                    let (bw, bh) = if swaps_axes {
                        (dims.h, dims.w)
                    } else {
                        (dims.w, dims.h)
                    };
                    Size::new((bw / scale).max(1), (bh / scale).max(1))
                })
                .or_else(|| read_cached_surface_buffer_size(states));
            (true, sz)
        }
        Some(BufferAssignment::Removed) => (false, None),
        None => {
            let cached = read_cached_surface_buffer_size(states);
            (cached.is_some(), cached)
        }
    }
}

fn renderer_surface_logical_size(
    states: &SurfaceData,
    fallback_sz: Option<Size>,
) -> Option<Option<SmithaySize<i32, Logical>>> {
    let rs_data = states.data_map.get::<RendererSurfaceStateUserData>()?;
    let guard = rs_data
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(sz) = guard.surface_size().filter(|sz| sz.w > 0 && sz.h > 0) {
        return Some(Some(sz));
    }
    Some(fallback_sz.map(|sz| (sz.width, sz.height).into()))
}

fn surface_local_logical_size(
    states: &SurfaceData,
    is_root: bool,
    root_fallback_size: Option<Size>,
) -> Option<SmithaySize<i32, Logical>> {
    let fallback_sz = positive_fallback_size(is_root, root_fallback_size);
    if let Some(resolved) = renderer_surface_logical_size(states, fallback_sz) {
        return resolved;
    }

    let (has_live_buffer, attr_buf_size) = attributes_buffer_logical_size(states);
    if !has_live_buffer && fallback_sz.is_none() {
        return None;
    }

    let viewport_dst = states
        .cached_state
        .get::<ViewportCachedState>()
        .current()
        .size()
        .filter(|sz| sz.w > 0 && sz.h > 0);
    viewport_dst.or_else(|| {
        attr_buf_size
            .or(fallback_sz)
            .filter(|sz| sz.width > 0 && sz.height > 0)
            .map(|sz| (sz.width, sz.height).into())
    })
}

/// Computes the logical bounding box of `root` and all mapped descendant subsurfaces in `root`'s
/// surface-local coordinate space (`(0, 0)` = root surface top-left).
///
/// Returns `None` when neither the root surface nor any mapped subsurface has a known positive
/// logical size.
#[must_use]
pub fn surface_tree_bounding_box(
    root: &WlSurface,
    root_fallback_size: Option<Size>,
) -> Option<Rectangle<i32, Logical>> {
    let root_id = root.id();
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;
    let mut found_any = false;

    with_surface_tree_downward(
        root,
        Point::<i32, Logical>::from((0, 0)),
        |surf, states, &parent_loc| {
            let is_root = surf.id() == root_id;
            let Some(sz) = surface_local_logical_size(states, is_root, root_fallback_size) else {
                return TraversalAction::SkipChildren;
            };
            let offset = if is_root {
                Point::from((0, 0))
            } else {
                states
                    .cached_state
                    .get::<SubsurfaceCachedState>()
                    .current()
                    .location
            };
            let loc = parent_loc + offset;
            min_x = min_x.min(loc.x);
            min_y = min_y.min(loc.y);
            max_x = max_x.max(loc.x.saturating_add(sz.w));
            max_y = max_y.max(loc.y.saturating_add(sz.h));
            found_any = true;
            TraversalAction::DoChildren(loc)
        },
        |_, _, _| {},
        |_, _, _| true,
    );

    let has_positive_area = max_x > min_x && max_y > min_y;
    if found_any && has_positive_area {
        Some(Rectangle::new(
            Point::from((min_x, min_y)),
            (max_x - min_x, max_y - min_y).into(),
        ))
    } else {
        None
    }
}

fn intersect_geometry_with_bbox(
    geo: Rectangle<i32, Logical>,
    bb: Rectangle<i32, Logical>,
) -> Rectangle<i32, Logical> {
    let x0 = geo.loc.x.max(bb.loc.x);
    let y0 = geo.loc.y.max(bb.loc.y);
    let x1 = geo
        .loc
        .x
        .saturating_add(geo.size.w)
        .min(bb.loc.x.saturating_add(bb.size.w));
    let y1 = geo
        .loc
        .y
        .saturating_add(geo.size.h)
        .min(bb.loc.y.saturating_add(bb.size.h));
    if x1 > x0 && y1 > y0 {
        Rectangle::new(Point::from((x0, y0)), (x1 - x0, y1 - y0).into())
    } else {
        bb
    }
}

/// Computes the effective `xdg-shell` window geometry for `surface` in surface-local logical
/// coordinates by clamping/intersecting any positive `xdg_surface::set_window_geometry` with the
/// bounding box of `surface` and its mapped subsurfaces.
///
/// Per `xdg-shell`:
/// - When `set_window_geometry` is unset, defaults to the surface-tree bounding box.
/// - When `set_window_geometry` is set and the surface tree has a known bounding box, clamps the
///   geometry to their intersection (falling back to the bounding box if disjoint).
/// - Before any buffer is attached (`bbox == None`), returns the positive declared geometry if any.
#[must_use]
pub fn effective_window_geometry(
    surface: &WlSurface,
    root_fallback_size: Option<Size>,
) -> Option<Rectangle<i32, Logical>> {
    let declared_geo = with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceCachedState>()
            .current()
            .geometry
            .filter(|geo| geo.size.w > 0 && geo.size.h > 0)
    });
    let bbox = surface_tree_bounding_box(surface, root_fallback_size);

    match (declared_geo, bbox) {
        (Some(geo), Some(bb)) => Some(intersect_geometry_with_bbox(geo, bb)),
        (None, Some(bb)) => Some(bb),
        (Some(geo), None) => Some(geo),
        (None, None) => None,
    }
}

/// Resolves a committed surface's logical size, preferring `xdg_surface::set_window_geometry`
/// clamped to the surface-tree bounding box (per `xdg-shell`), then `wp_viewporter`-adjusted
/// `RendererSurfaceState::surface_size` (or `ViewportCachedState::size` in headless mode), and
/// finally raw buffer dimensions divided by `buffer_scale`.
#[must_use]
pub fn resolve_committed_surface_size(
    surface: &WlSurface,
    _track_renderer_buffers: bool,
    fallback_buffer_size: Option<Size>,
) -> Option<Size> {
    effective_window_geometry(surface, fallback_buffer_size)
        .map(|geo| Size::new(geo.size.w, geo.size.h))
}

/// Returns the effective `xdg_surface::set_window_geometry` top-left offset clamped to the
/// bounding box of `surface` and its mapped subsurfaces (used to align CSD-shadowed clients like
/// Chromium/GTK4 flush against compositor borders and popups while preventing out-of-bounds
/// negative geometry offsets from creating empty bands).
#[must_use]
pub fn window_geometry_offset(surface: &WlSurface) -> Point<i32, Logical> {
    effective_window_geometry(surface, None)
        .map(|geo| geo.loc)
        .unwrap_or_default()
}

pub(super) fn wayland_toplevel_metadata(surface: &WlSurface) -> (String, String) {
    with_states(surface, |states| {
        let data = states
            .data_map
            .get::<XdgToplevelSurfaceData>()
            .and_then(|mutex| mutex.lock().ok());
        (
            data.as_ref()
                .and_then(|d| d.app_id.clone())
                .unwrap_or_default(),
            data.as_ref()
                .and_then(|d| d.title.clone())
                .unwrap_or_default(),
        )
    })
}

pub(crate) fn managed_window_metadata(window: &ManagedWindow) -> (String, String) {
    match window {
        ManagedWindow::Wayland(toplevel) => wayland_toplevel_metadata(toplevel.wl_surface()),
        ManagedWindow::X11(x11) => (x11.class(), x11.title()),
    }
}

struct AxisHintClamp {
    clamped_from_geo: bool,
    was_fixed: bool,
    eff_dim: i32,
    bbox_dim: i32,
}

fn clamp_axis_hint(min_dim: &mut i32, max_dim: &mut i32, clamp: AxisHintClamp) {
    if !(clamp.clamped_from_geo || clamp.was_fixed) {
        return;
    }
    if *min_dim <= clamp.eff_dim || clamp.eff_dim > clamp.bbox_dim {
        return;
    }
    *min_dim = clamp.eff_dim;
    if clamp.was_fixed && *max_dim > clamp.eff_dim {
        *max_dim = clamp.eff_dim;
    }
}

pub(super) fn raw_wayland_size_hints(surface: &WlSurface) -> WindowSizeHints {
    let (raw_hints, declared_geo) = with_states(surface, |states| {
        let mut guard = states.cached_state.get::<SurfaceCachedState>();
        let cur = guard.current();
        (
            WindowSizeHints {
                min_width: cur.min_size.w.max(0),
                min_height: cur.min_size.h.max(0),
                max_width: cur.max_size.w.max(0),
                max_height: cur.max_size.h.max(0),
            }
            .normalized(),
            cur.geometry.filter(|geo| geo.size.w > 0 && geo.size.h > 0),
        )
    });
    let Some(bbox) = surface_tree_bounding_box(surface, None) else {
        return raw_hints;
    };
    let Some(eff_geo) = effective_window_geometry(surface, None) else {
        return raw_hints;
    };
    let clamped_w = declared_geo.is_some_and(|geo| geo.size.w > eff_geo.size.w);
    let clamped_h = declared_geo.is_some_and(|geo| geo.size.h > eff_geo.size.h);

    let mut hints = raw_hints;
    clamp_axis_hint(
        &mut hints.min_width,
        &mut hints.max_width,
        AxisHintClamp {
            clamped_from_geo: clamped_w,
            was_fixed: raw_hints.is_fixed_width(),
            eff_dim: eff_geo.size.w,
            bbox_dim: bbox.size.w,
        },
    );
    clamp_axis_hint(
        &mut hints.min_height,
        &mut hints.max_height,
        AxisHintClamp {
            clamped_from_geo: clamped_h,
            was_fixed: raw_hints.is_fixed_height(),
            eff_dim: eff_geo.size.h,
            bbox_dim: bbox.size.h,
        },
    );
    hints.normalized()
}

pub(crate) fn raw_managed_window_size_hints(window: &ManagedWindow) -> WindowSizeHints {
    match window {
        ManagedWindow::Wayland(toplevel) => raw_wayland_size_hints(toplevel.wl_surface()),
        ManagedWindow::X11(x11) => {
            let min = x11.min_size().unwrap_or_default();
            let max = x11.max_size().unwrap_or_default();
            WindowSizeHints {
                min_width: min.w.max(0),
                min_height: min.h.max(0),
                max_width: max.w.max(0),
                max_height: max.h.max(0),
            }
            .normalized()
        }
    }
}

fn expand_positive_hint(dim: i32, extra: i32) -> i32 {
    if dim > 0 {
        dim.saturating_add(extra)
    } else {
        0
    }
}

pub(crate) fn expand_size_hints_with_insets(
    raw: WindowSizeHints,
    insets: kylver_ssd::SsdInsets,
) -> WindowSizeHints {
    let raw = raw.normalized();
    let extra_w = (insets.left + insets.right).round().max(0.0) as i32;
    let extra_h = (insets.top + insets.bottom).round().max(0.0) as i32;
    WindowSizeHints {
        min_width: expand_positive_hint(raw.min_width, extra_w),
        min_height: expand_positive_hint(raw.min_height, extra_h),
        max_width: expand_positive_hint(raw.max_width, extra_w),
        max_height: expand_positive_hint(raw.max_height, extra_h),
    }
    .normalized()
}
