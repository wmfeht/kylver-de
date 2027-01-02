// SPDX-License-Identifier: MIT

use std::{cell::Cell, time::Instant};

use kylver_core::{Action, Rect, Size, WindowId, WindowSizeHints};
use smithay::{
    backend::renderer::utils::{
        CommitCounter, on_commit_buffer_handler, with_renderer_surface_state,
    },
    desktop::PopupKind,
    input::pointer::CursorImageStatus,
    reexports::wayland_server::{
        Resource,
        protocol::{wl_buffer, wl_output, wl_surface::WlSurface},
    },
    utils::{Logical, Point, Rectangle, Serial, Transform},
    wayland::{
        compositor::{
            self, BufferAssignment, SurfaceAttributes, SurfaceData, get_parent, with_states,
        },
        shell::xdg::{SurfaceCachedState, XdgPopupSurfaceData, XdgToplevelSurfaceData},
        single_pixel_buffer::get_single_pixel_buffer,
    },
};
use tracing::warn;

use crate::{
    rune_surface::RuneSurfaceRecord,
    syncobj::{clear_surface_sync_points, snapshot_surface_sync_points},
    xwayland::ManagedWindow,
};

use super::{
    CachedSurfaceBufferSize, KylverState, PendingBufferCommitKind, PendingCommitInfo,
    SurfaceContentCommitSeq, raw_managed_window_size_hints, resolve_committed_surface_size,
};

struct LastCaptureSurfaceCommit(Cell<Option<CommitCounter>>);

type OutputCommitDamage = (String, Option<Vec<kylver_gpu::PhysicalRect>>);

const fn smithay_transform_to_output(transform: Transform) -> kylver_gpu::OutputTransform {
    match transform {
        Transform::Normal => kylver_gpu::OutputTransform::Normal,
        Transform::_90 => kylver_gpu::OutputTransform::Rotate90,
        Transform::_180 => kylver_gpu::OutputTransform::Rotate180,
        Transform::_270 => kylver_gpu::OutputTransform::Rotate270,
        Transform::Flipped => kylver_gpu::OutputTransform::Flipped,
        Transform::Flipped90 => kylver_gpu::OutputTransform::Flipped90,
        Transform::Flipped180 => kylver_gpu::OutputTransform::Flipped180,
        Transform::Flipped270 => kylver_gpu::OutputTransform::Flipped270,
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
struct PopupGeometry {
    placement: Rectangle<i32, Logical>,
    window: Option<Rectangle<i32, Logical>>,
}

fn popup_geometry_changed(surface: &WlSurface) -> bool {
    with_states(surface, |states| {
        let Some(data) = states.data_map.get::<XdgPopupSurfaceData>() else {
            return false;
        };
        let placement = data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .current
            .geometry;
        let window = states
            .cached_state
            .get::<SurfaceCachedState>()
            .current()
            .geometry;
        let geometry = PopupGeometry { placement, window };
        let previous = states
            .data_map
            .get_or_insert(Cell::<PopupGeometry>::default);
        previous.replace(geometry) != geometry
    })
}

#[derive(Default)]
struct XdgBufferAttached(Cell<bool>);

pub(crate) fn awaiting_first_buffer(surface: &WlSurface) -> bool {
    with_states(surface, |states| {
        states.data_map.get::<XdgToplevelSurfaceData>().is_some()
            && states.data_map.get::<XdgBufferAttached>().is_none()
    })
}

fn xdg_mapping_changed(states: &SurfaceData, kind: PendingBufferCommitKind) -> bool {
    let attached = match kind {
        PendingBufferCommitKind::NewBuffer => true,
        PendingBufferCommitKind::Removed => false,
        PendingBufferCommitKind::None => return false,
    };
    if states.data_map.get::<XdgToplevelSurfaceData>().is_none()
        && states.data_map.get::<XdgPopupSurfaceData>().is_none()
    {
        return false;
    }
    let previous = states.data_map.get_or_insert(XdgBufferAttached::default);
    previous.0.replace(attached) != attached
}

struct SurfaceCommitSnapshot {
    xdg_mapping_changed: bool,
    fallback_size: Option<Size>,
    committed_buffer: Option<wl_buffer::WlBuffer>,
    commit_info: PendingCommitInfo,
    buffer_delta: Option<Point<i32, Logical>>,
}

struct FloatingSizeInputs {
    commit_kind: PendingBufferCommitKind,
    prev_committed: Option<Size>,
    committed_size: Option<Size>,
    has_pending_resize: bool,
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

fn take_pending_commit_info(states: &SurfaceData) -> PendingCommitInfo {
    std::mem::take(states.cached_state.get::<PendingCommitInfo>().current())
}

fn bump_content_commit_seq(states: &SurfaceData, info: PendingCommitInfo) {
    if !info.visual_dirty && info.kind == PendingBufferCommitKind::None {
        return;
    }
    states
        .data_map
        .insert_if_missing_threadsafe(SurfaceContentCommitSeq::default);
    if let Some(seq) = states.data_map.get::<SurfaceContentCommitSeq>() {
        seq.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

fn update_cached_surface_buffer_size(
    states: &SurfaceData,
    kind: PendingBufferCommitKind,
    size: Option<Size>,
) {
    states
        .data_map
        .insert_if_missing_threadsafe(CachedSurfaceBufferSize::default);
    let Some(cached_size) = states.data_map.get::<CachedSurfaceBufferSize>() else {
        return;
    };
    let Ok(mut slot) = cached_size.logical_buffer_size.lock() else {
        return;
    };
    match kind {
        PendingBufferCommitKind::Removed => *slot = None,
        PendingBufferCommitKind::NewBuffer => *slot = size,
        PendingBufferCommitKind::None => {
            if let Some(sz) = size {
                *slot = Some(sz);
            }
        }
    }
}

fn read_buffer_size_and_attachment(
    attrs: &SurfaceAttributes,
    kind: PendingBufferCommitKind,
) -> (Option<Size>, Option<wl_buffer::WlBuffer>) {
    let Some(BufferAssignment::NewBuffer(buf)) = attrs.buffer.as_ref() else {
        return (None, None);
    };
    let scale = attrs.buffer_scale.max(1);
    let swaps_axes = buffer_swaps_axes(attrs.buffer_transform);
    let size = buf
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
        });
    let newly_attached = (kind == PendingBufferCommitKind::NewBuffer).then(|| buf.clone());
    (size, newly_attached)
}

fn extract_surface_commit_snapshot(surface: &WlSurface) -> SurfaceCommitSnapshot {
    with_states(surface, |states| {
        let commit_info = take_pending_commit_info(states);
        let mut guard = states.cached_state.get::<SurfaceAttributes>();
        let attrs = guard.current();
        let (fallback_size, committed_buffer) =
            read_buffer_size_and_attachment(attrs, commit_info.kind);
        let buffer_delta = attrs.buffer_delta;
        drop(guard);
        bump_content_commit_seq(states, commit_info);
        update_cached_surface_buffer_size(states, commit_info.kind, fallback_size);
        SurfaceCommitSnapshot {
            xdg_mapping_changed: xdg_mapping_changed(states, commit_info.kind),
            fallback_size,
            committed_buffer,
            commit_info,
            buffer_delta,
        }
    })
}

fn toplevel_configure_serial_is_pending(surface: &WlSurface, req_serial: Serial) -> bool {
    with_states(surface, |states| {
        states
            .data_map
            .get::<XdgToplevelSurfaceData>()
            .and_then(|mutex| mutex.lock().ok())
            .is_some_and(|guard| {
                guard
                    .pending_configures()
                    .iter()
                    .any(|cfg| cfg.serial == req_serial)
            })
    })
}

impl KylverState {
    pub(super) fn handle_surface_commit(&mut self, surface: &WlSurface) {
        let snap = extract_surface_commit_snapshot(surface);
        if snap.xdg_mapping_changed {
            self.bump_structure();
        }
        self.handle_commit_damage_and_sync(surface, &snap);

        if self.session_lock.contains_surface(&surface.id()) {
            let has_valid = self.surface_has_live_buffer(surface, &snap);
            self.on_lock_surface_commit(surface, has_valid);
            return;
        }
        if let Some(was_mapped) = self
            .layer_shell
            .record_for_surface(&surface.id())
            .map(|record| record.mapped)
        {
            let has_buffer = match snap.commit_info.kind {
                PendingBufferCommitKind::Removed => false,
                PendingBufferCommitKind::NewBuffer => {
                    snap.committed_buffer
                        .as_ref()
                        .is_some_and(Resource::is_alive)
                        || snap.fallback_size.is_some()
                }
                PendingBufferCommitKind::None => {
                    was_mapped || self.surface_has_live_buffer(surface, &snap)
                }
            };
            self.handle_layer_surface_commit(
                surface,
                crate::layer_shell::LayerCommitParams {
                    has_buffer,
                    fallback_size: snap.fallback_size,
                    input_region_changed: snap.commit_info.input_region_changed,
                },
            );
            return;
        }

        self.handle_popup_and_subsurface_commit(surface, &snap);
        if self.handle_unmap_or_remap_toplevel_commit(surface, &snap) {
            return;
        }
        if let Some(&win_id) = self.surface_to_window.get(&surface.id()) {
            self.handle_managed_window_commit(win_id, surface, &snap);
        }
    }

    fn mark_commit_damage_for_capture(
        &mut self,
        surface: &WlSurface,
        owning_window: Option<WindowId>,
        surface_visible: bool,
    ) {
        if let Some(win_id) = owning_window {
            let (win_damage, out_target) = self.compute_capture_commit_damage(surface, win_id);
            match win_damage {
                crate::image_capture::SessionDamage::Full => {
                    self.image_capture.mark_window_dirty(win_id);
                    self.capture.mark_recording_window_dirty(win_id);
                }
                crate::image_capture::SessionDamage::Rects(ref rects) => {
                    self.image_capture.mark_window_damage_rects(win_id, rects);
                    if !rects.is_empty() {
                        self.capture.mark_recording_window_dirty(win_id);
                    }
                }
                crate::image_capture::SessionDamage::None => {}
            }
            if !surface_visible {
                return;
            }
            if let Some((out_name, out_rects)) = out_target {
                let target_oid = self
                    .outputs
                    .iter()
                    .find(|o| o.info.name == out_name)
                    .map(|o| o.id);
                match out_rects {
                    Some(rects) => {
                        self.image_capture
                            .mark_output_damage_rects(&out_name, &rects);
                        if let Some(oid) = target_oid {
                            self.capture.mark_recording_output_damage_rects(oid, &rects);
                        }
                    }
                    None => {
                        self.image_capture.mark_output_dirty(&out_name);
                        if let Some(oid) = target_oid {
                            self.capture.mark_recording_output_dirty(oid);
                        }
                    }
                }
            } else {
                self.image_capture.mark_all_outputs_dirty();
                self.capture.mark_recording_all_dirty();
            }
            return;
        }
        let is_cursor_surf =
            matches!(self.cursor_status, CursorImageStatus::Surface(ref cs) if cs == surface);
        if is_cursor_surf {
            self.image_capture.mark_cursor_dirty(true);
        } else if surface_visible {
            self.image_capture.mark_all_outputs_dirty();
        }
    }

    fn compute_capture_commit_damage(
        &self,
        surface: &WlSurface,
        win_id: WindowId,
    ) -> (
        crate::image_capture::SessionDamage,
        Option<OutputCommitDamage>,
    ) {
        use crate::image_capture::SessionDamage;

        let out_info = self
            .core
            .output_for_window(win_id)
            .and_then(|oid| self.outputs.get(oid))
            .map(|out| {
                let spec = crate::capture::output_render_target_spec(out);
                (
                    out.info.name.clone(),
                    spec.logical_rect,
                    spec.physical_size,
                    spec.effective_scale(),
                    spec.transform,
                )
            });

        // Headless mode disables renderer surface tracking; conservatively mark full damage.
        if !self.track_renderer_buffers {
            return (SessionDamage::Full, out_info.map(|(name, ..)| (name, None)));
        }

        let Some(win) = self.core.window(win_id) else {
            return (SessionDamage::Full, out_info.map(|(name, ..)| (name, None)));
        };
        let is_root = self.surface_to_window.get(&surface.id()) == Some(&win_id)
            && get_parent(surface).is_none();
        let has_pose_transform = !win.desired_pose.is_identity_transform();
        if !is_root || has_pose_transform {
            return (SessionDamage::Full, out_info.map(|(name, ..)| (name, None)));
        }

        let prev_commit = compositor::with_states(surface, |states| {
            states
                .data_map
                .get_or_insert(|| LastCaptureSurfaceCommit(std::cell::Cell::new(None)))
                .0
                .get()
        });
        let raw_damage = with_renderer_surface_state(surface, |rs| {
            let next_commit = rs.current_commit();
            let buf_size = rs
                .buffer_size()
                .map(|s| (s.w.max(0) as u32, s.h.max(0) as u32));
            let buf_transform = smithay_transform_to_output(rs.buffer_transform());
            let rects: Vec<(u32, u32, u32, u32)> = rs
                .damage_since(prev_commit)
                .into_iter()
                .filter_map(|r| {
                    let x = u32::try_from(r.loc.x.max(0)).ok()?;
                    let y = u32::try_from(r.loc.y.max(0)).ok()?;
                    let w = u32::try_from(r.size.w).ok()?;
                    let h = u32::try_from(r.size.h).ok()?;
                    (w > 0 && h > 0).then_some((x, y, w, h))
                })
                .collect();
            (next_commit, buf_size, buf_transform, rects)
        });
        let Some((next_commit, Some(buf_size), buf_transform, rects)) = raw_damage else {
            return (SessionDamage::Full, out_info.map(|(name, ..)| (name, None)));
        };
        compositor::with_states(surface, |states| {
            if let Some(cell) = states.data_map.get::<LastCaptureSurfaceCommit>() {
                cell.0.set(Some(next_commit));
            }
        });
        let Some(_prev_cc) = prev_commit else {
            return (SessionDamage::Full, out_info.map(|(name, ..)| (name, None)));
        };
        if rects.is_empty() || buf_size.0 == 0 || buf_size.1 == 0 {
            return (SessionDamage::Full, out_info.map(|(name, ..)| (name, None)));
        }

        let draw_rect = win.floating_rect.unwrap_or(win.desired_pose.rect);
        let uv_rect = kylver_core::Rect::new(0.0, 0.0, 1.0, 1.0);
        let Some((out_name, out_rect, out_phys, out_scale, out_transform)) = out_info else {
            return (SessionDamage::Full, None);
        };
        let projection = crate::backend::scene::DamageProjection {
            src_logical_size: [out_rect.width.max(1.0), out_rect.height.max(1.0)],
            scene_phys_size: (out_phys.0.max(1), out_phys.1.max(1)),
            scene_scale: out_scale.max(0.5),
            scene_transform: out_transform,
        };
        let mut win_phys_rects = Vec::with_capacity(rects.len());
        let mut out_phys_rects = Vec::with_capacity(rects.len());
        let local_draw = kylver_core::Rect::new(0.0, 0.0, draw_rect.width, draw_rect.height);
        let out_draw = kylver_core::Rect::new(
            draw_rect.x - out_rect.x,
            draw_rect.y - out_rect.y,
            draw_rect.width,
            draw_rect.height,
        );
        let win_proj = crate::backend::scene::DamageProjection {
            src_logical_size: [draw_rect.width.max(1.0), draw_rect.height.max(1.0)],
            scene_phys_size: (
                (draw_rect.width * out_scale.max(0.5)).round().max(1.0) as u32,
                (draw_rect.height * out_scale.max(0.5)).round().max(1.0) as u32,
            ),
            scene_scale: out_scale.max(0.5),
            scene_transform: kylver_gpu::OutputTransform::Normal,
        };
        for buf_rect in rects {
            let Some(logical_win) = crate::backend::damage::project_buffer_damage_to_logical(
                buf_rect,
                buf_size,
                uv_rect,
                buf_transform,
                local_draw,
            ) else {
                continue;
            };
            if let Some(p) = win_proj.project_rect(logical_win) {
                win_phys_rects.push(p);
            }
            let Some(logical_out) = crate::backend::damage::project_buffer_damage_to_logical(
                buf_rect,
                buf_size,
                uv_rect,
                buf_transform,
                out_draw,
            ) else {
                continue;
            };
            if let Some(p) = projection.project_rect(logical_out) {
                out_phys_rects.push(p);
            }
        }
        let win_damage = if win_phys_rects.is_empty() {
            SessionDamage::Full
        } else {
            SessionDamage::Rects(win_phys_rects)
        };
        let out_damage = if out_phys_rects.is_empty() {
            None
        } else {
            Some(out_phys_rects)
        };
        (win_damage, Some((out_name, out_damage)))
    }

    fn apply_dnd_icon_buffer_delta(
        &mut self,
        surface: &WlSurface,
        delta: Option<Point<i32, Logical>>,
    ) {
        let Some(delta) = delta else {
            return;
        };
        if let Some(ref mut dnd_icon) = self.dnd_icon
            && dnd_icon.surface == *surface
        {
            dnd_icon.offset += delta;
        }
    }

    fn track_commit_buffer_and_syncobj(
        &mut self,
        surface: &WlSurface,
        snap: &SurfaceCommitSnapshot,
    ) {
        match snap.commit_info.kind {
            PendingBufferCommitKind::NewBuffer => {
                if let Some(ref buf) = snap.committed_buffer
                    && get_single_pixel_buffer(buf).is_err()
                {
                    let _ = self.client_buffer_id(buf);
                }
                let _ = snapshot_surface_sync_points(surface, !self.track_renderer_buffers);
            }
            PendingBufferCommitKind::Removed => clear_surface_sync_points(surface),
            PendingBufferCommitKind::None => {}
        }
        self.apply_dnd_icon_buffer_delta(surface, snap.buffer_delta);
        if self.track_renderer_buffers {
            on_commit_buffer_handler::<Self>(surface);
        }
    }

    fn update_redraw_flag_for_commit(
        &mut self,
        surface_visible: bool,
        commit_info: PendingCommitInfo,
    ) {
        if surface_visible {
            if commit_info.visual_dirty {
                self.needs_redraw = true;
            }
        } else if commit_info.kind == PendingBufferCommitKind::NewBuffer {
            self.inactive_sync_commit = true;
        }
    }

    fn owning_layer_commit_visibility(
        &self,
        surface: &WlSurface,
    ) -> Option<(kylver_core::OutputId, bool)> {
        let root = self.resolve_surface_root(surface)?;
        let record = self.layer_shell.record_for_surface(&root.id())?;
        let visible = !self.core.is_locked()
            && record.is_visible(self.core.has_fullscreen_on_output(record.output_id));
        Some((record.output_id, visible))
    }

    fn handle_commit_damage_and_sync(&mut self, surface: &WlSurface, snap: &SurfaceCommitSnapshot) {
        let owning_window = self.window_id_for_surface(surface);
        let owning_layer = if owning_window.is_none() {
            self.owning_layer_commit_visibility(surface)
        } else {
            None
        };
        let surface_visible = match (owning_window, owning_layer) {
            (Some(id), _) => self.is_window_visible(id),
            (None, Some((_, visible))) => visible,
            (None, None) => true,
        };
        self.update_redraw_flag_for_commit(surface_visible, snap.commit_info);
        self.track_commit_buffer_and_syncobj(surface, snap);
        self.on_commit_applied_frame_pacing(
            surface,
            snap.commit_info.kind == PendingBufferCommitKind::Removed,
            surface_visible,
        );
        let track_capture = snap.commit_info.visual_dirty
            && !self.core.is_locked()
            && (self.image_capture.has_damage_tracking_sessions() || self.capture.is_recording());
        if track_capture {
            if let Some((layer_output_id, layer_visible)) = owning_layer {
                if layer_visible {
                    self.mark_layer_output_dirty_for_capture(layer_output_id);
                }
            } else {
                self.mark_commit_damage_for_capture(surface, owning_window, surface_visible);
            }
        }
    }

    fn surface_has_live_buffer(&self, surface: &WlSurface, snap: &SurfaceCommitSnapshot) -> bool {
        let has_new_wl_buf = snap.commit_info.kind == PendingBufferCommitKind::NewBuffer
            && snap
                .committed_buffer
                .as_ref()
                .is_some_and(Resource::is_alive);
        if has_new_wl_buf || snap.fallback_size.is_some() {
            return true;
        }
        self.track_renderer_buffers
            && with_renderer_surface_state(surface, |s| s.buffer().is_some()).unwrap_or(false)
    }

    fn sync_popup_initial_configure(&mut self, surface: &WlSurface) {
        let Some(PopupKind::Xdg(ref popup)) = self.popups.find_popup(surface) else {
            return;
        };
        if !popup.is_initial_configure_sent()
            && let Err(err) = popup.send_configure()
        {
            warn!(error = %err, "failed to send initial xdg_popup configure on commit");
        }
    }

    fn is_visible_shell_panel_surface(&self, surface: &WlSurface) -> bool {
        self.shell
            .panels()
            .any(|p| p.visible && p.surface == *surface)
    }

    fn sync_subsurface_and_idle_on_commit(
        &mut self,
        surface: &WlSurface,
        commit_kind: PendingBufferCommitKind,
    ) {
        let is_subsurface = get_parent(surface).is_some();
        if is_subsurface {
            if let Some(win_id) = self.window_id_for_surface(surface) {
                self.sync_window_output_membership(win_id);
            } else if let Some(layer_oid) = self
                .resolve_surface_root(surface)
                .and_then(|root| self.layer_shell.record_for_surface(&root.id()))
                .map(|record| record.output_id)
            {
                self.sync_surface_to_output(surface, layer_oid);
            } else if matches!(self.cursor_status, CursorImageStatus::Surface(_)) {
                self.sync_cursor_output_membership();
            }
        }
        let should_recompute_idle = is_subsurface
            || commit_kind == PendingBufferCommitKind::Removed
            || self.idle_tracker.is_inhibited();
        if self.idle_tracker.inhibitor_surface_count() > 0 && should_recompute_idle {
            self.recompute_idle_inhibition(Instant::now());
        }
        self.sync_committed_panel_output(surface);
    }

    fn handle_popup_and_subsurface_commit(
        &mut self,
        surface: &WlSurface,
        snap: &SurfaceCommitSnapshot,
    ) {
        self.popups.commit(surface);
        let _ = crate::ime::on_ime_popup_commit(self, surface, snap.fallback_size);
        let is_popup = self.popups.find_popup(surface).is_some();
        if is_popup && popup_geometry_changed(surface) {
            self.bump_structure();
        }
        self.sync_popup_initial_configure(surface);

        let needs_focus_sync = is_popup
            || snap.commit_info.kind == PendingBufferCommitKind::Removed
            || snap.commit_info.input_region_changed;
        if needs_focus_sync {
            self.sync_pointer_focus_if_changed(self.elapsed_ms());
        }
        if snap.commit_info.input_region_changed && self.is_visible_shell_panel_surface(surface) {
            self.refresh_overview_hover_from_pointer();
            self.needs_redraw = true;
        }
        self.sync_subsurface_and_idle_on_commit(surface, snap.commit_info.kind);
    }

    fn sync_committed_panel_output(&self, surface: &WlSurface) {
        let panel_target_id = self
            .shell
            .panels()
            .find(|panel| panel.surface == *surface)
            .and_then(|panel| {
                panel
                    .effective_output_id()
                    .and_then(|oid| self.outputs.get(oid))
                    .filter(|out| out.is_independent())
                    .or_else(|| self.focused_output())
                    .or_else(|| self.primary_output())
                    .map(|out| out.id)
            });
        if let Some(oid) = panel_target_id {
            self.sync_surface_outputs_exact(surface, &[oid]);
        }
    }

    fn handle_removed_buffer_toplevel_commit(&mut self, surface: &WlSurface) -> bool {
        let is_managed_wayland = self
            .surface_to_window
            .get(&surface.id())
            .is_some_and(|id| matches!(self.windows.get(id), Some(ManagedWindow::Wayland(_))));
        if is_managed_wayland {
            self.unmap_wayland_toplevel(surface);
            return true;
        }
        if let Some(unmapped) = self.unmapped_wayland_toplevels.get(&surface.id()) {
            if unmapped.awaiting_initial_commit {
                return false;
            }
            unmapped.surface.reset_initial_configure_sent();
            return true;
        }
        false
    }

    fn has_mapping_buffer(&self, surface: &WlSurface, snap: &SurfaceCommitSnapshot) -> bool {
        if snap.commit_info.kind == PendingBufferCommitKind::NewBuffer
            && self.surface_has_live_buffer(surface, snap)
        {
            return true;
        }
        self.rune_surfaces
            .surface(&surface.id())
            .and_then(RuneSurfaceRecord::logical_size)
            .is_some()
    }

    fn handle_unmap_or_remap_toplevel_commit(
        &mut self,
        surface: &WlSurface,
        snap: &SurfaceCommitSnapshot,
    ) -> bool {
        let is_removed = snap.commit_info.kind == PendingBufferCommitKind::Removed;
        if is_removed && self.handle_removed_buffer_toplevel_commit(surface) {
            return true;
        }
        let Some(awaiting_initial) = self
            .unmapped_wayland_toplevels
            .get(&surface.id())
            .map(|u| u.awaiting_initial_commit)
        else {
            return false;
        };
        if awaiting_initial || (!is_removed && self.has_mapping_buffer(surface, snap)) {
            if let Some(unmapped) = self.unmapped_wayland_toplevels.remove(&surface.id()) {
                let id = self.register_wayland_toplevel(
                    unmapped.surface,
                    unmapped.requested_maximized,
                    unmapped.requested_fullscreen,
                );
                if unmapped.requested_minimized {
                    self.dispatch(Action::SetMinimized {
                        id,
                        minimized: true,
                    });
                }
            }
            return false;
        }
        if let Some(unmapped) = self.unmapped_wayland_toplevels.get(&surface.id())
            && !unmapped.surface.is_initial_configure_sent()
        {
            self.configure_remapping_toplevel(&unmapped.surface, unmapped.requested_maximized);
        }
        true
    }

    fn reconcile_pending_resize_anchor(
        &mut self,
        win_id: WindowId,
        surface: &WlSurface,
        committed_size: Option<Size>,
    ) {
        if self.core.grabbed_window() == Some(win_id) {
            return;
        }
        let Some(anchor_entry) = self.pending_resize_anchors.get(&win_id).copied() else {
            return;
        };
        let serial_still_pending = anchor_entry
            .serial
            .is_some_and(|req| toplevel_configure_serial_is_pending(surface, req));
        let committed_matches_target = committed_size.is_some_and(|sz| {
            (sz.width - anchor_entry.target_content_size.width).abs() <= 1
                && (sz.height - anchor_entry.target_content_size.height).abs() <= 1
        });
        if !serial_still_pending || committed_matches_target {
            self.pending_resize_anchors.remove(&win_id);
        }
    }

    fn reconcile_pending_resize_state(
        &mut self,
        win_id: WindowId,
        surface: &WlSurface,
        committed_size: Option<Size>,
    ) -> bool {
        let has_pending_compositor_resize =
            if let Some(&req_serial) = self.pending_compositor_resize_serial.get(&win_id) {
                let still_pending = toplevel_configure_serial_is_pending(surface, req_serial);
                if !still_pending {
                    self.pending_compositor_resize_serial.remove(&win_id);
                }
                still_pending
            } else {
                false
            };
        self.reconcile_pending_resize_anchor(win_id, surface, committed_size);
        has_pending_compositor_resize
    }

    fn can_auto_resize_floating_wayland_window(&self, win_id: WindowId) -> bool {
        if !matches!(self.windows.get(&win_id), Some(ManagedWindow::Wayland(_))) {
            return false;
        }
        if self.core.grabbed_window() == Some(win_id) {
            return false;
        }
        let Some(win) = self.core.window(win_id) else {
            return false;
        };
        let blocked_state = win.fullscreen || win.maximized || win.is_hidden();
        if blocked_state {
            return false;
        }
        win.floating || self.core.is_workspace_floating_layout(win.workspace)
    }

    fn compute_floating_target_client_size(
        &self,
        win_id: WindowId,
        inputs: &FloatingSizeInputs,
    ) -> Option<(i32, i32)> {
        let clamped_raw_hints = self
            .windows
            .get(&win_id)
            .map(raw_managed_window_size_hints)
            .unwrap_or(WindowSizeHints::UNCONSTRAINED);
        if clamped_raw_hints.is_fixed_width() && clamped_raw_hints.is_fixed_height() {
            return Some((clamped_raw_hints.min_width, clamped_raw_hints.min_height));
        }
        let sz = inputs.committed_size?;
        if inputs.has_pending_resize {
            return None;
        }
        let size_changed = inputs.commit_kind == PendingBufferCommitKind::NewBuffer
            || inputs.prev_committed != Some(sz);
        size_changed.then_some((sz.width, sz.height))
    }

    fn compute_floating_frame_rect(
        &self,
        win_id: WindowId,
        cur_rect: Rect,
        target_outer: (f32, f32),
    ) -> Rect {
        let usable = self.usable_rect_for_window(win_id);
        let (target_outer_w, target_outer_h) = target_outer;
        let max_x = (usable.x + usable.width.max(1.0) - target_outer_w).max(usable.x);
        let max_y = (usable.y + usable.height.max(1.0) - target_outer_h).max(usable.y);
        let (raw_x, raw_y) = if self.modal_windows.contains(&win_id) {
            (
                (cur_rect.x + (cur_rect.width - target_outer_w) * 0.5).round(),
                (cur_rect.y + (cur_rect.height - target_outer_h) * 0.5).round(),
            )
        } else {
            (cur_rect.x, cur_rect.y)
        };
        Rect::new(
            raw_x.clamp(usable.x, max_x),
            raw_y.clamp(usable.y, max_y),
            target_outer_w,
            target_outer_h,
        )
    }

    fn dispatch_floating_rect_without_resize_serial(&mut self, win_id: WindowId, rect: Rect) {
        let prev_suppress = self.suppress_compositor_resize_serial_for;
        self.suppress_compositor_resize_serial_for = Some(win_id);
        self.dispatch(Action::UpdateFloatingRect { id: win_id, rect });
        self.suppress_compositor_resize_serial_for = prev_suppress;
    }

    fn sync_floating_wayland_frame_for_commit(
        &mut self,
        win_id: WindowId,
        client_size: (i32, i32),
    ) {
        let Some(win) = self.core.window(win_id) else {
            return;
        };
        let insets = crate::ssd_input::floating_commit_insets(self, win);
        let usable = self.usable_rect_for_window(win_id);
        let target_outer_w =
            (client_size.0 as f32 + insets.left + insets.right).min(usable.width.max(1.0));
        let target_outer_h =
            (client_size.1 as f32 + insets.top + insets.bottom).min(usable.height.max(1.0));
        let cur_rect = win.floating_rect.unwrap_or(win.desired_pose.rect);
        let unchanged = (cur_rect.width - target_outer_w).abs() <= 0.5
            && (cur_rect.height - target_outer_h).abs() <= 0.5;
        if unchanged {
            return;
        }
        let rect =
            self.compute_floating_frame_rect(win_id, cur_rect, (target_outer_w, target_outer_h));
        self.dispatch_floating_rect_without_resize_serial(win_id, rect);
    }

    fn resolve_window_committed_size(
        &self,
        surface: &WlSurface,
        snap: &SurfaceCommitSnapshot,
    ) -> Option<Size> {
        let rune_fallback_size = self
            .rune_surfaces
            .surface(&surface.id())
            .and_then(RuneSurfaceRecord::logical_size);
        resolve_committed_surface_size(
            surface,
            self.track_renderer_buffers,
            snap.fallback_size.or(rune_fallback_size),
        )
        .map(|sz| match self.xwayland_surface_scale(surface) {
            Some((sx, sy)) => Size::new(
                (f64::from(sz.width.max(1)) / sx).round().max(1.0) as i32,
                (f64::from(sz.height.max(1)) / sy).round().max(1.0) as i32,
            ),
            None => sz,
        })
    }

    fn ensure_initial_wayland_configure(&self, win_id: WindowId) {
        if let Some(ManagedWindow::Wayland(toplevel)) = self.windows.get(&win_id)
            && !toplevel.is_initial_configure_sent()
        {
            toplevel.send_configure();
        }
    }

    pub(crate) fn apply_committed_window_size(
        &mut self,
        win_id: WindowId,
        committed_size: Option<Size>,
        has_buffer: bool,
    ) {
        // Declared XDG geometry can have a positive size before map. Conversely, the
        // first live buffer can have exactly that size, so check it before deduplication.
        if has_buffer {
            self.pending_toplevel_placement.remove(&win_id);
        }
        let Some(size) = committed_size else {
            return;
        };
        if self
            .core
            .window(win_id)
            .is_none_or(|w| w.committed_size != size)
        {
            self.dispatch(Action::WindowCommittedSize { id: win_id, size });
        }
    }

    fn finish_pending_first_buffer(&mut self, win_id: WindowId) {
        self.pending_toplevel_placement.remove(&win_id);
        self.decorations_dirty = true;
        self.needs_redraw = true;
    }

    fn handle_managed_window_commit(
        &mut self,
        win_id: WindowId,
        surface: &WlSurface,
        snap: &SurfaceCommitSnapshot,
    ) {
        self.ensure_initial_wayland_configure(win_id);
        self.sync_window_metadata(win_id);
        self.sync_window_size_hints(win_id);
        if self.core.is_overview_active() && !self.recent_overview_close_requests.is_empty() {
            let _ = self.maybe_rescue_overview_close_modal_for_child(win_id);
        }

        let prev_committed = self
            .core
            .window(win_id)
            .map(|w| w.committed_size)
            .filter(|s| s.width > 0 && s.height > 0);
        let committed_size = self.resolve_window_committed_size(surface, snap);
        let is_pending = self.pending_toplevel_placement.contains_key(&win_id);
        let first_buffer = is_pending && self.has_mapping_buffer(surface, snap);
        if !is_pending || first_buffer {
            self.sync_toplevel_icon_on_commit(surface);
        }
        let is_dragged = self.toplevel_drag.is_dragged_window(win_id);
        self.apply_committed_window_size(win_id, committed_size, false);
        if is_pending && !is_dragged {
            let _ = self.apply_auto_float_placement(win_id, first_buffer);
        }

        let has_pending_resize =
            self.reconcile_pending_resize_state(win_id, surface, committed_size);
        let inputs = FloatingSizeInputs {
            commit_kind: snap.commit_info.kind,
            prev_committed,
            committed_size,
            has_pending_resize,
        };
        if self.can_auto_resize_floating_wayland_window(win_id)
            && let Some(client_size) = self.compute_floating_target_client_size(win_id, &inputs)
        {
            self.sync_floating_wayland_frame_for_commit(win_id, client_size);
        }
        if is_dragged {
            self.position_active_dragged_toplevel();
        }
        if first_buffer {
            self.finish_pending_first_buffer(win_id);
        }
    }
}
