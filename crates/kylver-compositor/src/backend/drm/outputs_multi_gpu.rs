// SPDX-License-Identifier: MIT

use kylver_core::{OutputId, disambiguate_connector_names};
use smithay::backend::drm::DrmNode;
use tracing::info;

use super::{
    frame_callbacks::flush_overlay_frame_dones,
    runtime::{DrmOutputSlot, DrmRuntime, PresentedFrame},
};
use crate::dpms::OutputPowerState;

#[cfg(test)]
pub(super) fn clear_frames_and_discard<T>(
    pending_frame: &mut Option<T>,
    current_frame: &mut Option<T>,
    discard: impl FnOnce(&mut T) -> usize,
) -> usize {
    let discarded = pending_frame.as_mut().map_or(0, discard);
    *pending_frame = None;
    *current_frame = None;
    discarded
}

pub(super) fn clear_slot_frames_and_discard_feedbacks<D: 'static>(
    pending_frame: &mut Option<PresentedFrame>,
    current_frame: &mut Option<PresentedFrame>,
    loop_handle: &smithay::reexports::calloop::LoopHandle<'static, D>,
    pending_release_syncs: &mut crate::syncobj::PendingReleaseSyncQueue,
) -> usize {
    let discarded = pending_frame
        .as_mut()
        .map_or(0, |frame| frame.feedbacks.discard_in_place());
    if let Some(frame) = pending_frame.take() {
        super::runtime::retire_presented_frame(frame, loop_handle, pending_release_syncs);
    }
    if let Some(frame) = current_frame.take() {
        super::runtime::retire_presented_frame(frame, loop_handle, pending_release_syncs);
    }
    discarded
}

fn teardown_single_removed_slot(rt: &mut DrmRuntime, gpu_node: DrmNode, mut slot: DrmOutputSlot) {
    let output_id = slot.output_id;
    info!(
        ?output_id,
        ?gpu_node,
        connector = %slot.name,
        crtc = ?slot.crtc,
        "tearing down output slot after secondary DRM GPU removal"
    );
    let overlay_dones = std::mem::take(&mut slot.pending_overlay_frame_dones);
    let _ = clear_slot_frames_and_discard_feedbacks(
        &mut slot.pending_frame,
        &mut slot.current_frame,
        &rt.loop_handle,
        &mut rt.pending_release_syncs,
    );
    slot.hw_cursor.release();
    if let Some(gpu) = rt.gpu_active(gpu_node) {
        slot.hdr.destroy_active_blob(&gpu.drm);
    }
    rt.dpms.unregister_output(&slot.name);
    rt.crtc_to_output.remove(&(gpu_node, slot.crtc));
    rt.scene.evict_output_backdrops(output_id.0);
    rt.scene.clear_hdr_scene_ring(&mut slot.hdr_scene_target);
    rt.scene.evict_output_hdr_lut(output_id.0);
    drop(slot);
    flush_overlay_frame_dones(&rt.state, overlay_dones);
    rt.state.clear_output_vblank(output_id);
    let _ = rt.state.remove_output(output_id);
}

fn remove_overflow_connectors_for_gpu(rt: &mut DrmRuntime, gpu_node: DrmNode) {
    let overflow_ids: Vec<OutputId> = rt
        .overflow_connectors
        .iter()
        .filter(|(_, (owner, _))| *owner == gpu_node)
        .map(|(&id, _)| id)
        .collect();
    for output_id in overflow_ids {
        let Some((_, disc)) = rt.overflow_connectors.remove(&output_id) else {
            continue;
        };
        info!(
            ?output_id,
            ?gpu_node,
            connector = %disc.name,
            "removed overflow connector after secondary DRM GPU removal"
        );
        let _ = rt.state.remove_output(output_id);
    }
}

pub(super) fn teardown_gpu_outputs_for_removal(rt: &mut DrmRuntime, gpu_node: DrmNode) {
    super::display_batch::rollback_before_gpu_removal(rt, gpu_node);
    let slot_ids: Vec<OutputId> = rt
        .outputs
        .iter()
        .filter(|(_, slot)| slot.gpu_node == gpu_node)
        .map(|(&id, _)| id)
        .collect();
    for output_id in slot_ids {
        if let Some(slot) = rt.outputs.remove(&output_id) {
            teardown_single_removed_slot(rt, gpu_node, slot);
        }
    }
    remove_overflow_connectors_for_gpu(rt, gpu_node);
    disambiguate_all_connected_output_names(rt);
    rt.state.pointer_location = rt.state.clamp_pointer(rt.state.pointer_location);
    rt.state.sync_cursor_output_membership();
    rt.state.sync_output_management();
    rt.state.sync_xwayland_scale();
    rt.state.push_shell_state_snapshot();
}

struct OutputNameEntry {
    output_id: OutputId,
    is_slot: bool,
    raw_name: String,
    card_path: String,
}

fn gpu_card_path(rt: &DrmRuntime, gpu_node: DrmNode) -> String {
    rt.gpu_meta(gpu_node)
        .map(|m| m.card_path.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn collect_output_name_entries(rt: &DrmRuntime) -> Vec<OutputNameEntry> {
    let slots = rt.outputs.iter().map(|(&output_id, slot)| OutputNameEntry {
        output_id,
        is_slot: true,
        raw_name: slot.raw_connector_name.clone(),
        card_path: gpu_card_path(rt, slot.gpu_node),
    });
    let overflows = rt
        .overflow_connectors
        .iter()
        .map(|(&output_id, (owner, disc))| OutputNameEntry {
            output_id,
            is_slot: false,
            raw_name: disc.name.clone(),
            card_path: gpu_card_path(rt, *owner),
        });
    slots.chain(overflows).collect()
}

fn apply_resolved_slot_name(rt: &mut DrmRuntime, output_id: OutputId, resolved_name: &str) {
    let Some(slot) = rt.outputs.get_mut(&output_id) else {
        return;
    };
    if slot.name == resolved_name {
        return;
    }
    let old_name = std::mem::replace(&mut slot.name, resolved_name.to_owned());
    if !slot.enabled {
        return;
    }
    let power_state = if slot.dpms_off {
        OutputPowerState::Off
    } else {
        OutputPowerState::On
    };
    rt.dpms.unregister_output(&old_name);
    rt.dpms.register_output(resolved_name, power_state);
}

fn apply_resolved_output_name(rt: &mut DrmRuntime, entry: &OutputNameEntry, resolved_name: String) {
    if entry.is_slot {
        apply_resolved_slot_name(rt, entry.output_id, &resolved_name);
    }
    if let Some(mut summary) = rt
        .state
        .outputs
        .get(entry.output_id)
        .map(|m| m.info.clone())
        && summary.name != resolved_name
    {
        summary.name = resolved_name;
        let _ = rt.state.reconfigure_output(entry.output_id, summary);
    }
}

pub(super) fn disambiguate_all_connected_output_names(rt: &mut DrmRuntime) {
    let entries = collect_output_name_entries(rt);
    let pairs: Vec<(&str, &str)> = entries
        .iter()
        .map(|entry| (entry.raw_name.as_str(), entry.card_path.as_str()))
        .collect();
    let resolved_names = disambiguate_connector_names(&pairs);
    for (entry, resolved_name) in entries.iter().zip(resolved_names) {
        apply_resolved_output_name(rt, entry, resolved_name);
    }
}
