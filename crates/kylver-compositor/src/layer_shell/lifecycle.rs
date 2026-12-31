// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_core::{
    LayerArrangeInput, LayerArrangeOutput, LayerLevel, LayerPlacement, LayerSurfaceId, OutputId,
    OutputInsets, Size, arrange_output_layers,
};
use smithay::{
    desktop::PopupManager,
    reexports::{
        wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_surface_v1,
        wayland_server::{Resource, protocol::wl_surface::WlSurface},
    },
    utils::SERIAL_COUNTER,
};

use crate::{output_registry::ManagedOutput, state::KylverState};

use super::validate_exclusive_edge;

pub(crate) struct LayerCommitParams {
    pub(crate) has_buffer: bool,
    pub(crate) fallback_size: Option<Size>,
    pub(crate) input_region_changed: bool,
}

fn send_configure_for_record(record: &mut super::LayerSurfaceRecord, size: Size) {
    if record.inert || !record.shell_surface.is_alive() {
        return;
    }
    let width = u32::try_from(size.width.max(1)).unwrap_or(1);
    let height = u32::try_from(size.height.max(1)).unwrap_or(1);
    let serial = SERIAL_COUNTER.next_serial();
    record.pending_configures.push_back((serial, size));
    record.last_configured_size = Some(size);
    record.shell_surface.configure(serial.into(), width, height);
}

impl KylverState {
    pub(crate) fn fail_layer_surface(
        &mut self,
        id: LayerSurfaceId,
        error: zwlr_layer_surface_v1::Error,
        message: &str,
    ) {
        if let Some(record) = self.layer_shell.record(id)
            && record.shell_surface.is_alive()
        {
            record.shell_surface.post_error(error, message);
        }
        self.mark_layer_surface_inert(id);
    }

    pub(crate) fn mark_layer_surface_inert(&mut self, id: LayerSurfaceId) {
        let Some((was_mapped, wl_surface, surface_id, output_id)) =
            self.layer_shell.record_mut(id).map(|record| {
                let was_mapped = record.mapped;
                record.inert = true;
                record.mapped = false;
                record.initial_configure_sent = false;
                record.acked = false;
                record.pending_configures.clear();
                record.last_configured_size = None;
                record.committed_size = None;
                (
                    was_mapped,
                    record.wl_surface.clone(),
                    record.surface_id.clone(),
                    record.output_id,
                )
            })
        else {
            return;
        };
        if !was_mapped {
            return;
        }
        self.dismiss_layer_popups(&wl_surface);
        self.popups.cleanup();
        self.prune_layer_surface_tree_touch_points(&surface_id);
        self.bump_structure();
        self.sync_output_exclusive_insets();
        self.sync_overlay_keyboard_focus();
        self.sync_pointer_focus_if_changed(self.elapsed_ms());
        self.recompute_idle_inhibition(Instant::now());
        if !self.core.is_locked() {
            self.needs_redraw = true;
            self.mark_layer_output_dirty_for_capture(output_id);
        }
    }

    pub(crate) fn mark_layer_output_dirty_for_capture(&mut self, output_id: OutputId) {
        if let Some(name) = self.outputs.get(output_id).map(|o| o.info.name.clone()) {
            self.image_capture.mark_output_dirty(&name);
        }
        self.capture.mark_recording_output_dirty(output_id);
    }

    pub(crate) fn arrange_layer_surfaces_for_output(
        &mut self,
        output_id: OutputId,
        base_insets: OutputInsets,
    ) -> LayerArrangeOutput {
        let output_size = self
            .outputs
            .get(output_id)
            .map(ManagedOutput::logical_size)
            .or_else(|| {
                self.core.output(output_id).map(|out| {
                    Size::new(
                        (out.logical_rect.width.round() as i32).max(1),
                        (out.logical_rect.height.round() as i32).max(1),
                    )
                })
            })
            .unwrap_or_else(|| self.core.output_size());
        let inputs: Vec<LayerArrangeInput> = self
            .layer_shell
            .all_surfaces_for_output(output_id)
            .filter(|r| !r.inert)
            .map(super::LayerSurfaceRecord::to_arrange_input)
            .collect();
        let arranged = arrange_output_layers(output_size, base_insets, &inputs);
        for placement in &arranged.placements {
            if let Some(record) = self.layer_shell.record_mut(placement.id) {
                record.geometry = placement.geometry;
            }
        }
        arranged
    }

    pub(crate) fn notify_layer_configures_from_placements(
        &mut self,
        placements: &[LayerPlacement],
    ) {
        for placement in placements {
            if let Some(record) = self.layer_shell.record_mut(placement.id)
                && !record.inert
                && record.initial_configure_sent
                && record.last_configured_size != Some(placement.configure_size)
            {
                send_configure_for_record(record, placement.configure_size);
            }
        }
    }

    fn reset_unmapped_layer_surface(&mut self, id: LayerSurfaceId) {
        let Some((wl_surface, surface_id, output_id, was_layer)) =
            self.layer_shell.record_mut(id).map(|record| {
                record.mapped = false;
                record.initial_configure_sent = false;
                record.acked = false;
                record.pending_configures.clear();
                record.last_configured_size = None;
                record.committed_size = None;
                (
                    record.wl_surface.clone(),
                    record.surface_id.clone(),
                    record.output_id,
                    record.current.layer,
                )
            })
        else {
            return;
        };
        self.dismiss_layer_popups(&wl_surface);
        self.popups.cleanup();
        self.prune_layer_surface_tree_touch_points(&surface_id);
        self.bump_structure();
        self.sync_output_exclusive_insets();
        self.sync_overlay_keyboard_focus();
        self.sync_pointer_focus_if_changed(self.elapsed_ms());
        self.recompute_idle_inhibition(Instant::now());
        let visible =
            was_layer == LayerLevel::Overlay || !self.core.has_fullscreen_on_output(output_id);
        if visible && !self.core.is_locked() {
            self.needs_redraw = true;
            self.mark_layer_output_dirty_for_capture(output_id);
        }
    }

    fn send_initial_layer_configure(&mut self, id: LayerSurfaceId, output_id: OutputId) {
        let shell_insets = self.shell_insets_for_output(output_id, self.core.focused_output());
        let arranged = self.arrange_layer_surfaces_for_output(output_id, shell_insets);
        let Some(cfg_size) = arranged
            .placements
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.configure_size)
        else {
            return;
        };
        if let Some(record) = self.layer_shell.record_mut(id) {
            record.initial_configure_sent = true;
            send_configure_for_record(record, cfg_size);
        }
    }
}

struct LayerCommitSnapshot {
    id: LayerSurfaceId,
    output_id: OutputId,
    pending: super::PendingLayerState,
    prev_current: super::PendingLayerState,
    prev_geom: kylver_core::LogicalRectI32,
    prev_committed: Option<Size>,
    was_mapped: bool,
    initial_sent: bool,
    acked: bool,
}

impl KylverState {
    fn snapshot_layer_commit(&self, surface: &WlSurface) -> Option<LayerCommitSnapshot> {
        let r = self.layer_shell.record_for_surface(&surface.id())?;
        if r.inert {
            return None;
        }
        Some(LayerCommitSnapshot {
            id: r.id,
            output_id: r.output_id,
            pending: r.pending,
            prev_current: r.current,
            prev_geom: r.geometry,
            prev_committed: r.committed_size,
            was_mapped: r.mapped,
            initial_sent: r.initial_configure_sent,
            acked: r.acked,
        })
    }

    fn validate_layer_commit(
        &mut self,
        snap: &LayerCommitSnapshot,
        has_buffer: bool,
    ) -> Option<Option<kylver_core::LayerExclusiveEdge>> {
        let pending = snap.pending;
        if pending.desired_size.width == 0 && !(pending.anchor.left && pending.anchor.right) {
            self.fail_layer_surface(
                snap.id,
                zwlr_layer_surface_v1::Error::InvalidSize,
                "width 0 requires left and right anchors",
            );
            return None;
        }
        if pending.desired_size.height == 0 && !(pending.anchor.top && pending.anchor.bottom) {
            self.fail_layer_surface(
                snap.id,
                zwlr_layer_surface_v1::Error::InvalidSize,
                "height 0 requires top and bottom anchors",
            );
            return None;
        }
        let exclusive_edge =
            match validate_exclusive_edge(pending.raw_exclusive_edge, pending.anchor) {
                Ok(edge) => edge,
                Err(msg) => {
                    self.fail_layer_surface(
                        snap.id,
                        zwlr_layer_surface_v1::Error::InvalidExclusiveEdge,
                        msg,
                    );
                    return None;
                }
            };
        if has_buffer && (!snap.initial_sent || !snap.acked) {
            self.fail_layer_surface(
                snap.id,
                zwlr_layer_surface_v1::Error::InvalidSurfaceState,
                "buffer attached before configure was acknowledged",
            );
            return None;
        }
        Some(exclusive_edge)
    }

    pub(crate) fn handle_layer_surface_commit(
        &mut self,
        surface: &WlSurface,
        params: LayerCommitParams,
    ) {
        let Some(snap) = self.snapshot_layer_commit(surface) else {
            return;
        };
        let Some(exclusive_edge) = self.validate_layer_commit(&snap, params.has_buffer) else {
            return;
        };

        if let Some(record) = self.layer_shell.record_mut(snap.id) {
            record.current = snap.pending;
            record.exclusive_edge = exclusive_edge;
        }
        if !snap.initial_sent {
            self.send_initial_layer_configure(snap.id, snap.output_id);
            return;
        }
        if !params.has_buffer && snap.was_mapped {
            self.reset_unmapped_layer_surface(snap.id);
            return;
        }

        let mut now_mapped = snap.was_mapped;
        let mut next_committed = snap.prev_committed;
        if params.has_buffer && snap.acked {
            next_committed = params.fallback_size.or(snap.prev_committed);
            let mapped_order = (!snap.was_mapped).then(|| self.layer_shell.next_mapped_order());
            if let Some(record) = self.layer_shell.record_mut(snap.id) {
                record.committed_size = next_committed;
                if let Some(order) = mapped_order {
                    record.mapped = true;
                    record.mapped_order = order;
                    now_mapped = true;
                }
            }
        }

        self.finish_layer_surface_commit(
            &snap,
            now_mapped,
            next_committed,
            params.input_region_changed,
        );
    }

    fn finish_layer_surface_commit(
        &mut self,
        snap: &LayerCommitSnapshot,
        now_mapped: bool,
        next_committed: Option<Size>,
        input_region_changed: bool,
    ) {
        let needs_arrange = snap.pending.affects_layout(&snap.prev_current)
            || next_committed != snap.prev_committed
            || now_mapped != snap.was_mapped;
        if needs_arrange {
            self.sync_output_exclusive_insets();
        }
        let next_geom = self
            .layer_shell
            .record(snap.id)
            .map_or(snap.prev_geom, |r| r.geometry);
        let mapped_changed = now_mapped != snap.was_mapped;
        let geom_changed = next_geom != snap.prev_geom;
        let layer_changed = snap.pending.layer != snap.prev_current.layer;
        if mapped_changed || geom_changed || layer_changed {
            self.bump_structure();
        }
        if mapped_changed || geom_changed || layer_changed || input_region_changed {
            self.sync_pointer_focus_if_changed(self.elapsed_ms());
        }
        self.sync_overlay_keyboard_focus();
        self.recompute_idle_inhibition(Instant::now());
        let visible = snap.pending.layer == LayerLevel::Overlay
            || !self.core.has_fullscreen_on_output(snap.output_id);
        if now_mapped
            && visible
            && !self.core.is_locked()
            && (mapped_changed || geom_changed || layer_changed || input_region_changed)
        {
            self.needs_redraw = true;
            self.mark_layer_output_dirty_for_capture(snap.output_id);
        }
    }

    pub(crate) fn dismiss_layer_popups(&mut self, root: &WlSurface) {
        let popups: Vec<_> = PopupManager::popups_for_surface(root)
            .map(|(popup, _)| popup)
            .collect();
        for popup in popups {
            let _ = PopupManager::dismiss_popup(root, &popup);
        }
    }

    pub(crate) fn dismiss_all_layer_popups(&mut self) {
        let roots: Vec<WlSurface> = self
            .layer_shell
            .all_surfaces()
            .map(|r| r.wl_surface.clone())
            .collect();
        for root in &roots {
            self.dismiss_layer_popups(root);
        }
    }

    pub fn remove_layer_surface(&mut self, id: LayerSurfaceId) {
        let Some(removed) = self.layer_shell.remove(id) else {
            return;
        };
        self.dismiss_layer_popups(&removed.wl_surface);
        self.popups.cleanup();
        self.prune_layer_surface_tree_touch_points(&removed.surface_id);
        self.bump_structure();
        self.sync_output_exclusive_insets();
        self.sync_overlay_keyboard_focus();
        self.refresh_pointer_focus(self.elapsed_ms());
        self.recompute_idle_inhibition(Instant::now());
        if removed.mapped && !self.core.is_locked() {
            self.needs_redraw = true;
            self.mark_layer_output_dirty_for_capture(removed.output_id);
        }
    }

    pub(crate) fn close_layer_surfaces_for_output(&mut self, output_id: OutputId) -> bool {
        let ids: Vec<LayerSurfaceId> = self
            .layer_shell
            .all_surfaces_for_output(output_id)
            .map(|r| r.id)
            .collect();
        if ids.is_empty() {
            return false;
        }
        for id in ids {
            if let Some(removed) = self.layer_shell.remove(id) {
                if !removed.inert && removed.shell_surface.is_alive() {
                    removed.shell_surface.closed();
                }
                self.dismiss_layer_popups(&removed.wl_surface);
                self.prune_layer_surface_tree_touch_points(&removed.surface_id);
            }
        }
        self.popups.cleanup();
        self.bump_structure();
        true
    }
}
