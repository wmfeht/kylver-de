// SPDX-License-Identifier: MIT

use std::{
    collections::{HashMap, HashSet},
    hash::{Hash, Hasher},
};

use kylver_core::{
    DmabufFormatPair, OutputId, SurfaceFeedbackInput, SurfaceOverlayState,
    plan_surface_dmabuf_feedback,
};
use kylver_gpu::ScanoutFormatModifier;
use kylver_protocol::wayland::server::kylver_shell_manager_v1::PanelRole;
use smithay::{
    backend::drm::DrmNode,
    reexports::wayland_server::{Resource, backend::ObjectId},
    wayland::dmabuf::DmabufFeedback,
};

use super::{
    gpu_state::DrmGpuMetadata,
    runtime::{DrmOutputSlot, DrmRuntime},
    scanout_eval::panel_belongs_to_output_drm,
};
use crate::{
    state::KylverState,
    syncobj::{
        apply_surface_feedback_plan, is_output_captured_for_feedback,
        revoke_surface_dmabuf_feedback, scanout_formats_to_pairs,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SurfaceFeedbackCacheKey {
    pub(super) output_id: OutputId,
    pub(super) gpu_node: DrmNode,
    pub(super) output_device: u64,
    pub(super) is_fullscreen: bool,
    pub(super) has_shader_override: bool,
    pub(super) has_active_capture: bool,
    pub(super) capture_tap_supported: bool,
    pub(super) in_structural_transition: bool,
    pub(super) overlay_state: SurfaceOverlayState,
    pub(super) modifiers_gen: u64,
    pub(super) plane_formats_hash: u64,
}

pub(super) const fn logical_output_for_slot(
    output_id: OutputId,
    mirror_of: Option<OutputId>,
) -> OutputId {
    match mirror_of {
        Some(source) => source,
        None => output_id,
    }
}

pub(super) const fn resolve_feedback_output_device_ids(
    render_device: u64,
    primary_dev: u64,
    render_dev: u64,
    gpu_is_active: bool,
) -> u64 {
    // Dumb-only secondary cards (evdi/udl/vkms) set render_node == primary_node;
    // never advertise a card node as Tranche 0.
    if !gpu_is_active || render_dev == primary_dev {
        return render_device;
    }
    render_dev
}

pub(super) fn resolve_feedback_output_device(
    render_device: u64,
    gpu_meta: Option<&DrmGpuMetadata>,
    gpu_is_active: bool,
) -> u64 {
    let Some(meta) = gpu_meta else {
        return render_device;
    };
    resolve_feedback_output_device_ids(
        render_device,
        meta.primary_node.dev_id(),
        meta.render_node.dev_id(),
        gpu_is_active,
    )
}

pub(super) fn hash_scanout_formats(formats: &[ScanoutFormatModifier]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for fmt in formats {
        fmt.fourcc.hash(&mut hasher);
        fmt.modifier.hash(&mut hasher);
    }
    hasher.finish()
}

fn classify_panel_overlay(role: PanelRole, opacity_u8: u8) -> (bool, bool) {
    let is_sustained_modal = role == PanelRole::Modal && opacity_u8 >= 200;
    let is_transient = matches!(role, PanelRole::Hud | PanelRole::Notification);
    (is_sustained_modal, is_transient)
}

pub(super) fn classify_output_overlay_state(
    state: &KylverState,
    output_id: OutputId,
    has_promoted_overlays: bool,
) -> SurfaceOverlayState {
    let mut has_transient = false;
    let panels = state
        .shell
        .visible_panels_front_to_back()
        .into_iter()
        .filter(|p| p.visible && panel_belongs_to_output_drm(p, state, output_id));
    for panel in panels {
        let (is_modal, is_transient) =
            classify_panel_overlay(panel.role, panel.last_glass.opacity_u8);
        if is_modal {
            return SurfaceOverlayState::SustainedOpaqueModal;
        }
        has_transient |= is_transient;
    }
    let has_layer_overlay = state.layer_shell.has_mapped_overlay_on_output(output_id);
    if has_layer_overlay {
        SurfaceOverlayState::TransientUnpromoted
    } else if !has_transient {
        SurfaceOverlayState::None
    } else if has_promoted_overlays {
        SurfaceOverlayState::PromotedToHardwarePlane
    } else {
        SurfaceOverlayState::TransientUnpromoted
    }
}

fn append_unique_formats(
    dst: &mut Vec<ScanoutFormatModifier>,
    seen: &mut HashSet<ScanoutFormatModifier>,
    formats: &[ScanoutFormatModifier],
) {
    for &fmt in formats {
        if seen.insert(fmt) {
            dst.push(fmt);
        }
    }
}

pub(super) fn sync_allowed_secondary_scanout_formats(rt: &mut DrmRuntime) {
    let primary_node = rt.primary_node;
    let mut allowed = Vec::new();
    let mut seen = HashSet::new();
    let active_secondary_slots = rt
        .outputs
        .values()
        .filter(|s| s.gpu_node != primary_node && rt.gpu_active(s.gpu_node).is_some());
    for slot in active_secondary_slots {
        append_unique_formats(&mut allowed, &mut seen, &slot.primary_plane_formats);
    }
    rt.state.set_allowed_secondary_scanout_formats(allowed);
}

fn is_structural_transition(rt: &DrmRuntime) -> bool {
    rt.state.core.is_locked()
        || rt.state.core.is_overview_active()
        || rt.state.reconciler.is_workspace_sliding()
        || rt.state.core.active_grab().is_some()
        || rt.scene.has_active_crossfades()
}

struct SlotFeedbackContext {
    logical_output: OutputId,
    render_device: u64,
    output_device: u64,
    has_shader_override: bool,
    has_active_capture: bool,
    capture_tap_supported: bool,
    in_structural_transition: bool,
    overlay_state: SurfaceOverlayState,
    modifiers_gen: u64,
    plane_formats_hash: u64,
}

impl SlotFeedbackContext {
    fn from_slot(rt: &DrmRuntime, slot: &DrmOutputSlot) -> Self {
        let render_device = rt.render_node.dev_id();
        let output_device = resolve_feedback_output_device(
            render_device,
            rt.gpu_meta(slot.gpu_node),
            rt.gpu_active(slot.gpu_node).is_some(),
        );
        let logical_output = logical_output_for_slot(slot.output_id, slot.mirror_of);
        let has_shader_override = (!slot.hdr_enabled && slot.has_ctm_color_override)
            || slot.output_hdr_shader_override_active(&rt.state);
        let has_active_capture = is_output_captured_for_feedback(&rt.state, logical_output);
        let capture_tap_supported =
            super::direct_scanout_tap::slot_supports_capture_tap_feedback(rt, slot, logical_output);
        let overlay_state = classify_output_overlay_state(
            &rt.state,
            logical_output,
            !slot.active_overlay_planes.is_empty(),
        );
        Self {
            logical_output,
            render_device,
            output_device,
            has_shader_override,
            has_active_capture,
            capture_tap_supported,
            in_structural_transition: is_structural_transition(rt),
            overlay_state,
            modifiers_gen: rt.state.dmabuf_formats_gen(),
            plane_formats_hash: hash_scanout_formats(&slot.primary_plane_formats),
        }
    }

    const fn cache_key(&self, gpu_node: DrmNode, is_fullscreen: bool) -> SurfaceFeedbackCacheKey {
        SurfaceFeedbackCacheKey {
            output_id: self.logical_output,
            gpu_node,
            output_device: self.output_device,
            is_fullscreen,
            has_shader_override: self.has_shader_override,
            has_active_capture: self.has_active_capture,
            capture_tap_supported: self.capture_tap_supported,
            in_structural_transition: self.in_structural_transition,
            overlay_state: self.overlay_state,
            modifiers_gen: self.modifiers_gen,
            plane_formats_hash: self.plane_formats_hash,
        }
    }
}

struct FeedbackSyncState<'a> {
    default_fourccs: &'a [u32],
    cache: &'a mut HashMap<ObjectId, SurfaceFeedbackCacheKey>,
    seen_surfaces: &'a mut HashSet<ObjectId>,
}

fn sync_surface_feedback_for_slot(
    rt: &DrmRuntime,
    slot: &DrmOutputSlot,
    sync: &mut FeedbackSyncState<'_>,
) {
    let ctx = SlotFeedbackContext::from_slot(rt, slot);
    let output_primary_pairs: Vec<DmabufFormatPair> =
        scanout_formats_to_pairs(&slot.primary_plane_formats);
    let render_sampleable = rt.state.render_sampleable_formats();

    for win in rt
        .state
        .core
        .windows_back_to_front_on_output(ctx.logical_output)
    {
        let Some(wl_surface) = rt.state.windows.get(&win.id).and_then(|w| w.wl_surface()) else {
            continue;
        };
        let surf_id = wl_surface.id();
        sync.seen_surfaces.insert(surf_id.clone());
        let key = ctx.cache_key(slot.gpu_node, win.fullscreen);
        if sync.cache.get(&surf_id) == Some(&key) {
            continue;
        }
        let plan = plan_surface_dmabuf_feedback(&SurfaceFeedbackInput {
            render_device: ctx.render_device,
            output_device: ctx.output_device,
            is_fullscreen: win.fullscreen,
            has_shader_override: ctx.has_shader_override,
            has_active_capture_or_recording: ctx.has_active_capture,
            capture_tap_supported: ctx.capture_tap_supported,
            in_structural_transition: ctx.in_structural_transition,
            overlay_state: ctx.overlay_state,
            render_sampleable_formats: render_sampleable,
            output_primary_plane_formats: &output_primary_pairs,
            default_feedback_fourccs: sync.default_fourccs,
        });
        if apply_surface_feedback_plan(&wl_surface, &plan) {
            sync.cache.insert(surf_id, key);
        }
    }
}

pub(super) fn sync_all_per_surface_dmabuf_feedback(rt: &mut DrmRuntime) {
    if rt.state.render_sampleable_formats().is_empty() {
        return;
    }
    let default_fourccs: Vec<u32> = rt.state.default_dmabuf_fourccs().iter().copied().collect();
    let mut cache = std::mem::take(&mut rt.surface_feedback_cache);
    let mut seen_surfaces = HashSet::new();
    let mut sync = FeedbackSyncState {
        default_fourccs: &default_fourccs,
        cache: &mut cache,
        seen_surfaces: &mut seen_surfaces,
    };
    for slot in rt
        .outputs
        .values()
        .filter(|s| s.is_active() && s.mirror_of.is_none())
    {
        sync_surface_feedback_for_slot(rt, slot, &mut sync);
    }
    cache.retain(|id, _| seen_surfaces.contains(id));
    rt.surface_feedback_cache = cache;
}

fn revoke_output_surfaces(
    rt: &DrmRuntime,
    output_id: OutputId,
    default_feedback: &DmabufFeedback,
    cache: &mut HashMap<ObjectId, SurfaceFeedbackCacheKey>,
) {
    let surfaces = rt
        .state
        .core
        .windows_back_to_front_on_output(output_id)
        .into_iter()
        .filter_map(|win| rt.state.windows.get(&win.id).and_then(|w| w.wl_surface()));
    for wl_surface in surfaces {
        cache.remove(&wl_surface.id());
        revoke_surface_dmabuf_feedback(&wl_surface, Some(default_feedback));
    }
}

pub(super) fn revoke_all_surface_feedback_for_gpu(rt: &mut DrmRuntime, gpu_node: DrmNode) {
    let Some(default_feedback) = rt.state.default_dmabuf_feedback() else {
        return;
    };
    let mut cache = std::mem::take(&mut rt.surface_feedback_cache);
    for slot in rt.outputs.values().filter(|s| s.gpu_node == gpu_node) {
        let logical_output = logical_output_for_slot(slot.output_id, slot.mirror_of);
        revoke_output_surfaces(rt, logical_output, default_feedback, &mut cache);
    }
    rt.surface_feedback_cache = cache;
}

#[cfg(test)]
mod layer_shell_tests {
    use super::*;
    use crate::backend::scene::layer_surfaces::test_helpers::{TestLayerClient, make_state};
    use kylver_core::Size;

    #[test]
    fn classify_output_overlay_state_marks_mapped_layer_overlay_transient_unpromoted() {
        let (mut display, mut state) = make_state(Size::new(1280, 720));
        let out_id = state.core.focused_output();
        assert_eq!(
            classify_output_overlay_state(&state, out_id, true),
            SurfaceOverlayState::None
        );

        let mut client = TestLayerClient::connect(&mut display, &mut state);
        let _ = client.create_mapped_layer(&mut display, &mut state, 2, "fb-top", (200, 32), 0);
        assert_eq!(
            classify_output_overlay_state(&state, out_id, true),
            SurfaceOverlayState::None
        );

        let _ = client.create_mapped_layer(&mut display, &mut state, 3, "fb-ov", (200, 32), 0);
        assert_eq!(
            classify_output_overlay_state(&state, out_id, true),
            SurfaceOverlayState::TransientUnpromoted
        );
        assert_eq!(
            classify_output_overlay_state(&state, OutputId(99), true),
            SurfaceOverlayState::None
        );
    }
}
