// SPDX-License-Identifier: MIT

//! Candidate popup placement, surface geometry and Wayland lifecycle.
use super::{
    IME_POPUP_CARET_GAP_PX, ImeState, KylverState, MAX_IME_POPUPS, MAX_SURFACE_PARENT_DEPTH,
    clear_ime_popups,
};
use crate::state::{resolve_committed_surface_size, window_geometry_offset};
use kylver_core::OutputId;
use smithay::{
    desktop::{PopupKind, PopupManager, find_popup_root_surface},
    reexports::wayland_server::{Resource, backend::ObjectId, protocol::wl_surface::WlSurface},
    utils::{Logical, Point, Rectangle, Size},
    wayland::{
        compositor::{SubsurfaceCachedState, get_parent, with_states},
        input_method::{InputMethodHandler, PopupSurface},
    },
};
use tracing::debug;

/// Active `zwp_input_popup_surface_v2` candidate window tracked for compositing and layout.
#[derive(Debug, Clone)]
pub struct ImePopupEntry {
    /// Underlying Smithay IME popup surface handle.
    pub surface: PopupSurface,
    /// Computed output-local logical top-left origin clamped within the target output bounds.
    pub origin: Point<i32, Logical>,
    /// Compositor output on which the popup's parent surface resides.
    pub output_id: OutputId,
}

/// Computes the clamped output-local logical top-left origin for an IME candidate popup.
///
/// Anchors below the caret at
/// `(parent_rect.loc.x + cursor_rect.loc.x, parent_rect.loc.y + cursor_rect.loc.y + cursor_rect.size.h + 4)`.
/// If placing the popup below the caret would overflow the bottom edge of `output_size`, flips
/// above the caret to `(parent_rect.loc.y + cursor_rect.loc.y - popup_size.h - 4).max(0)`.
/// Clamps `x` to `[0, (output_size.w - popup_size.w).max(0)]` and `y` to
/// `[0, (output_size.h - popup_size.h).max(0)]`.
#[must_use]
pub fn compute_ime_popup_position(
    parent_rect: Rectangle<i32, Logical>,
    cursor_rect: Rectangle<i32, Logical>,
    popup_size: Size<i32, Logical>,
    output_size: Size<i32, Logical>,
) -> Point<i32, Logical> {
    let popup_w = popup_size.w.max(0);
    let popup_h = popup_size.h.max(0);
    let out_w = output_size.w.max(0);
    let out_h = output_size.h.max(0);

    let caret_x = parent_rect.loc.x.saturating_add(cursor_rect.loc.x);
    let caret_y = parent_rect.loc.y.saturating_add(cursor_rect.loc.y);
    let caret_h = cursor_rect.size.h.max(0);

    let below_y = caret_y
        .saturating_add(caret_h)
        .saturating_add(IME_POPUP_CARET_GAP_PX);
    let raw_y = if below_y.saturating_add(popup_h) > out_h {
        caret_y
            .saturating_sub(popup_h)
            .saturating_sub(IME_POPUP_CARET_GAP_PX)
            .max(0)
    } else {
        below_y
    };

    let max_x = out_w.saturating_sub(popup_w).max(0);
    let max_y = out_h.saturating_sub(popup_h).max(0);
    let clamped_x = caret_x.clamp(0, max_x);
    let clamped_y = raw_y.clamp(0, max_y);

    Point::from((clamped_x, clamped_y))
}

/// Recomputes clamped placement for a tracked `zwp_input_popup_surface_v2` when its `wl_surface`
/// commits a new buffer size. Returns `true` if `surface` was a tracked IME popup.
pub fn on_ime_popup_commit(
    state: &mut KylverState,
    surface: &WlSurface,
    fallback_size: Option<kylver_core::Size>,
) -> bool {
    if state.core.is_locked() {
        clear_ime_popups(state);
        return false;
    }

    let target_id = surface.id();
    let existing_popup = state
        .ime
        .popups
        .iter()
        .find(|entry| entry.surface.wl_surface().id() == target_id)
        .map(|entry| entry.surface.clone());

    let Some(mut popup) = existing_popup else {
        return false;
    };

    position_and_track_ime_popup(state, &mut popup, fallback_size);
    state.needs_redraw = true;
    true
}

/// Resolves the output-local logical geometry and owning [`OutputId`] for any IME parent surface
/// across all Kylver surface families:
/// 1. Managed Wayland `xdg_toplevel` windows (accounting for SSD [`kylver_ssd::SsdInsets`] and
///    client `xdg_surface::set_window_geometry` offsets).
/// 2. `kylver_shell_panel_v1` panels (Launcher, Wi-Fi popover, Search, Bar, etc.).
/// 3. `kylver_rune_surface_v1` windows (`kylver-settings`) and `xdg_popup`s.
///
/// Subsurface parent chains are traversed up to [`MAX_SURFACE_PARENT_DEPTH`] while accumulating
/// subsurface logical offsets.
#[must_use]
pub fn resolve_parent_geometry(
    state: &KylverState,
    surface: &WlSurface,
) -> (Rectangle<i32, Logical>, OutputId) {
    let mut root = surface.clone();
    let mut sub_offset = Point::<i32, Logical>::from((0, 0));
    let mut visited: Vec<ObjectId> = Vec::with_capacity(4);
    visited.push(root.id());

    for _ in 0..MAX_SURFACE_PARENT_DEPTH {
        let Some(parent) = get_parent(&root) else {
            break;
        };
        let parent_id = parent.id();
        if visited.contains(&parent_id) {
            break;
        }
        let loc = with_states(&root, |states| {
            states
                .cached_state
                .get::<SubsurfaceCachedState>()
                .current()
                .location
        });
        sub_offset.x = sub_offset.x.saturating_add(loc.x);
        sub_offset.y = sub_offset.y.saturating_add(loc.y);
        visited.push(parent_id);
        root = parent;
    }

    // Check `xdg_popup` surfaces first so popups anchored to toplevels resolve their exact
    // popup-relative offset on top of the parent toplevel's SSD-insetted content rect.
    if let Some(PopupKind::Xdg(xdg_popup)) = state.popups.find_popup(&root) {
        let popup_kind = PopupKind::Xdg(xdg_popup);
        let popup_geo = popup_kind.geometry();
        if let Ok(popup_root) = find_popup_root_surface(&popup_kind) {
            let (root_content_rect, output_id) =
                resolve_non_popup_root_geometry(state, &popup_root, false);
            let popup_loc = PopupManager::popups_for_surface(&popup_root)
                .find(|(p, _)| p.wl_surface().id() == root.id())
                .map_or_else(|| popup_geo.loc, |(_, loc)| loc);
            let x = root_content_rect
                .loc
                .x
                .saturating_add(popup_loc.x)
                .saturating_sub(popup_geo.loc.x)
                .saturating_add(sub_offset.x);
            let y = root_content_rect
                .loc
                .y
                .saturating_add(popup_loc.y)
                .saturating_sub(popup_geo.loc.y)
                .saturating_add(sub_offset.y);
            return (
                Rectangle::new(
                    (x, y).into(),
                    (popup_geo.size.w.max(0), popup_geo.size.h.max(0)).into(),
                ),
                output_id,
            );
        }
    }

    let (mut rect, output_id) = resolve_non_popup_root_geometry(state, &root, true);
    rect.loc.x = rect.loc.x.saturating_add(sub_offset.x);
    rect.loc.y = rect.loc.y.saturating_add(sub_offset.y);
    (rect, output_id)
}

fn resolve_non_popup_root_geometry(
    state: &KylverState,
    root: &WlSurface,
    apply_window_geo_offset: bool,
) -> (Rectangle<i32, Logical>, OutputId) {
    let root_id = root.id();

    // 1. Managed Wayland `xdg_toplevel` (also covers `kylver_rune_surface_v1` windows like
    //    `kylver-settings` attached to an `xdg_toplevel`).
    if let Some(&win_id) = state.surface_to_window.get(&root_id)
        && let Some(pose) = state.visual_pose(win_id)
    {
        let insets = crate::ssd_input::window_content_insets(
            state,
            win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let content_rect = insets.content_rect(pose.rect);
        let (anchor_dx, anchor_dy) = state.resize_anchor_offset_for_window(win_id, content_rect);
        let output_id = state
            .core
            .output_for_window(win_id)
            .unwrap_or_else(|| state.core.focused_output());
        let (out_x, out_y) = output_global_origin(state, output_id);
        let geo_offset = if apply_window_geo_offset {
            window_geometry_offset(root)
        } else {
            Point::from((0, 0))
        };
        let x = (content_rect.x + anchor_dx - out_x)
            .round()
            .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i32;
        let y = (content_rect.y + anchor_dy - out_y)
            .round()
            .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i32;
        let w = (content_rect.width.round().max(0.0) as i32).max(0);
        let h = (content_rect.height.round().max(0.0) as i32).max(0);
        return (
            Rectangle::new(
                (
                    x.saturating_sub(geo_offset.x),
                    y.saturating_sub(geo_offset.y),
                )
                    .into(),
                (w, h).into(),
            ),
            output_id,
        );
    }

    // 2. Privileged `kylver_shell_panel_v1` panels (StartMenu Launcher, Wi-Fi password popover,
    //    Search, Bar, Modals — `panel.geometry` is already output-local logical coordinates).
    if let Some(panel) = state.shell.panels().find(|p| p.surface.id() == root_id) {
        let output_id = panel
            .effective_output_id()
            .unwrap_or_else(|| state.core.focused_output());
        let w = i32::try_from(panel.geometry.width).unwrap_or(i32::MAX);
        let h = i32::try_from(panel.geometry.height).unwrap_or(i32::MAX);
        return (
            Rectangle::new((panel.geometry.x, panel.geometry.y).into(), (w, h).into()),
            output_id,
        );
    }

    // 3. Standalone `kylver_rune_surface_v1` attachment not yet mapped as an `xdg_toplevel`.
    if let Some(rune_record) = state.rune_surfaces.surface(&root_id) {
        let size = rune_record.logical_size().map_or_else(
            || Size::from((0, 0)),
            |sz| Size::from((sz.width, sz.height)),
        );
        return (
            Rectangle::new((0, 0).into(), size),
            state.core.focused_output(),
        );
    }

    (Rectangle::default(), state.core.focused_output())
}

fn output_global_origin(state: &KylverState, output_id: OutputId) -> (f32, f32) {
    state
        .core
        .output(output_id)
        .map_or((0.0, 0.0), |out| (out.logical_rect.x, out.logical_rect.y))
}

fn output_logical_size(state: &KylverState, output_id: OutputId) -> Size<i32, Logical> {
    if let Some(out) = state.core.output(output_id) {
        let w = (out.logical_rect.width.round() as i32).max(1);
        let h = (out.logical_rect.height.round() as i32).max(1);
        return Size::from((w, h));
    }
    let fallback = state.core.output_size();
    Size::from((fallback.width.max(1), fallback.height.max(1)))
}

fn position_and_track_ime_popup(
    state: &mut KylverState,
    surface: &mut PopupSurface,
    fallback_size: Option<kylver_core::Size>,
) {
    let (parent_rect, output_id) = match surface.get_parent() {
        Some(parent) => resolve_parent_geometry(state, &parent.surface),
        None => (Rectangle::default(), state.core.focused_output()),
    };

    let raw_cursor_rect = surface.text_input_rectangle();
    let cursor_rect = if raw_cursor_rect == Rectangle::default() {
        state.ime.last_cursor_rectangle().unwrap_or(raw_cursor_rect)
    } else {
        state.ime.set_last_cursor_rectangle(Some(raw_cursor_rect));
        raw_cursor_rect
    };

    let popup_size = resolve_committed_surface_size(
        surface.wl_surface(),
        state.track_renderer_buffers,
        fallback_size,
    )
    .map_or_else(
        || Size::<i32, Logical>::from((0, 0)),
        |sz| Size::from((sz.width.max(0), sz.height.max(0))),
    );

    let output_size = output_logical_size(state, output_id);
    let origin = compute_ime_popup_position(parent_rect, cursor_rect, popup_size, output_size);

    // Update Smithay's parent-relative location without overwriting `text_input_rectangle`.
    surface.set_location(Point::from((
        origin.x.saturating_sub(parent_rect.loc.x),
        origin.y.saturating_sub(parent_rect.loc.y),
    )));

    // Emit `zwp_input_popup_surface_v2::text_input_rectangle` relative to the popup surface origin.
    let rel_x = parent_rect
        .loc
        .x
        .saturating_add(cursor_rect.loc.x)
        .saturating_sub(origin.x);
    let rel_y = parent_rect
        .loc
        .y
        .saturating_add(cursor_rect.loc.y)
        .saturating_sub(origin.y);
    surface.surface_role.text_input_rectangle(
        rel_x,
        rel_y,
        cursor_rect.size.w.max(0),
        cursor_rect.size.h.max(0),
    );

    state.ime.upsert_popup(surface.clone(), origin, output_id);
}

impl InputMethodHandler for KylverState {
    fn new_popup(&mut self, mut surface: PopupSurface) {
        if self.core.is_locked() {
            debug!("suppressing zwp_input_popup_surface_v2 while session is locked");
            return;
        }
        position_and_track_ime_popup(self, &mut surface, None);
        self.needs_redraw = true;
    }

    fn dismiss_popup(&mut self, surface: PopupSurface) {
        if self.ime.remove_popup(&surface) {
            self.needs_redraw = true;
        }
    }

    fn popup_repositioned(&mut self, mut surface: PopupSurface) {
        if self.core.is_locked() {
            clear_ime_popups(self);
            return;
        }
        position_and_track_ime_popup(self, &mut surface, None);
        self.needs_redraw = true;
    }

    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
        resolve_parent_geometry(self, parent).0
    }
}

impl ImeState {
    /// Returns all tracked IME popup entries (including any not yet pruned).
    #[must_use]
    pub fn popups(&self) -> &[ImePopupEntry] {
        &self.popups
    }

    /// Returns all currently alive IME popup entries ready for scene compositing.
    #[must_use]
    pub fn visible_popups(&self) -> Vec<&ImePopupEntry> {
        self.popups
            .iter()
            .filter(|entry| entry.surface.alive())
            .collect()
    }

    /// Returns all currently alive IME popup entries anchored on `output_id`.
    #[must_use]
    pub fn visible_popups_for_output(&self, output_id: OutputId) -> Vec<&ImePopupEntry> {
        self.popups
            .iter()
            .filter(|entry| entry.output_id == output_id && entry.surface.alive())
            .collect()
    }

    /// Returns `true` when at least one alive IME popup surface is currently visible.
    #[must_use]
    pub fn has_visible_popups(&self) -> bool {
        self.popups.iter().any(|entry| entry.surface.alive())
    }

    /// Returns `true` if `surface` belongs to a currently tracked IME popup.
    #[must_use]
    pub fn is_ime_popup_surface(&self, surface: &WlSurface) -> bool {
        let target_id = surface.id();
        self.popups
            .iter()
            .any(|entry| entry.surface.wl_surface().id() == target_id)
    }

    /// Returns the most recently committed `zwp_text_input_v3` cursor rectangle, if any.
    #[must_use]
    pub const fn last_cursor_rectangle(&self) -> Option<Rectangle<i32, Logical>> {
        self.last_cursor_rectangle
    }

    /// Updates the cached committed cursor rectangle.
    pub fn set_last_cursor_rectangle(&mut self, rect: Option<Rectangle<i32, Logical>>) {
        self.last_cursor_rectangle = rect;
    }

    /// Inserts or updates a tracked IME popup entry, deduplicating by surface ID and bounding the
    /// popup list to [`MAX_IME_POPUPS`].
    pub fn upsert_popup(
        &mut self,
        surface: PopupSurface,
        origin: Point<i32, Logical>,
        output_id: OutputId,
    ) {
        self.prune_dead_popups();
        let surface_id = surface.wl_surface().id();
        if let Some(existing) = self
            .popups
            .iter_mut()
            .find(|entry| entry.surface.wl_surface().id() == surface_id)
        {
            existing.surface = surface;
            existing.origin = origin;
            existing.output_id = output_id;
            return;
        }
        while self.popups.len() >= MAX_IME_POPUPS {
            self.popups.remove(0);
        }
        self.popups.push(ImePopupEntry {
            surface,
            origin,
            output_id,
        });
    }

    /// Removes a tracked IME popup matching `surface`, returning `true` if an entry was removed.
    pub fn remove_popup(&mut self, surface: &PopupSurface) -> bool {
        let before = self.popups.len();
        let target_id = surface.wl_surface().id();
        self.popups.retain(|entry| {
            entry.surface != *surface && entry.surface.wl_surface().id() != target_id
        });
        self.popups.len() != before
    }

    /// Drops any tracked IME popups whose underlying Wayland resources are no longer alive.
    /// Returns `true` if at least one dead popup was removed.
    pub fn prune_dead_popups(&mut self) -> bool {
        let before = self.popups.len();
        self.popups.retain(|entry| entry.surface.alive());
        self.popups.len() != before
    }

    /// Clears all tracked IME popups, returning `true` if the list was previously non-empty.
    pub fn clear_popups(&mut self) -> bool {
        if self.popups.is_empty() {
            return false;
        }
        self.popups.clear();
        true
    }
}
