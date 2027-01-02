// SPDX-License-Identifier: MIT

use kylver_core::Rect;
use kylver_gpu::{DesktopTrackSampleOutcome, PanelId, RetainedDesktopPlane};
use kylver_protocol::{
    desktop_widgets::{
        DesktopCapabilities, DesktopSceneRevision, FEATURE_KNOWN_MASK, MAX_DESKTOP_PAYLOAD_BYTES,
        MAX_MESHES_PER_PLANE, MAX_TRACKS_PER_PLANE, MAX_WIDGETS_PER_OUTPUT, WireRect,
        decode_scene_revision,
    },
    shm_ring::DesktopCommitMeta,
    wayland::server::{
        kylver_shell_manager_v1::{KylverShellManagerV1, PanelRole},
        kylver_shell_panel_v1::KylverShellPanelV1,
    },
};
use smithay::reexports::wayland_server::Resource;
use tracing::warn;

use super::{ShellPanelRecord, ShellProtocolState};
use crate::state::KylverState;

pub const DESKTOP_MANAGER_VERSION: u32 = 22;
pub const DESKTOP_PANEL_VERSION: u32 = 9;
pub const MAX_DESKTOP_FRAME_SAMPLE_HZ: u32 = 60;
pub const DEFAULT_DESKTOP_FRAME_SAMPLE_CAP_HZ: u32 = 30;
const MAX_REJECT_REASON_BYTES: usize = 256;

#[must_use]
pub const fn default_desktop_capabilities() -> DesktopCapabilities {
    DesktopCapabilities {
        feature_bits: FEATURE_KNOWN_MASK,
        max_widgets: MAX_WIDGETS_PER_OUTPUT as u32,
        max_meshes: MAX_MESHES_PER_PLANE as u32,
        max_tracks: MAX_TRACKS_PER_PLANE as u32,
        max_payload_bytes: MAX_DESKTOP_PAYLOAD_BYTES as u32,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesktopFrameSubscription {
    pub enabled: bool,
    pub max_hz: u32,
    pub last_sample_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesktopVisibilityReport<'a> {
    pub panel_id: PanelId,
    pub output_name: &'a str,
    pub generation: u64,
    pub visible_mask: u64,
    pub fully_occluded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesktopSampleRequest<'a> {
    pub output_name: &'a str,
    pub now_ms: u64,
    pub suppressed: bool,
    pub reduced_motion: bool,
}

#[derive(Debug, Clone, Default)]
pub struct DesktopPanelState {
    pub retained: Option<RetainedDesktopPlane>,
    pub frame_subscription: Option<DesktopFrameSubscription>,
    pub last_visibility_key: Option<(u64, u32, u32, bool)>,
    pub last_presented_scene_seq: Option<u64>,
    pub last_emitted_completed_mask: u64,
    pub last_damage_rects: Vec<WireRect>,
    pub atlas_resync_pending: bool,
    pub needs_render: bool,
    pub clear_backing_pending: bool,
    pub suppressed_by_lock: bool,
}

impl DesktopPanelState {
    #[must_use]
    pub fn has_private_widgets(&self) -> bool {
        self.retained
            .as_ref()
            .is_some_and(RetainedDesktopPlane::has_private_widgets)
    }

    #[must_use]
    pub fn sample_revision(&self) -> u64 {
        self.retained
            .as_ref()
            .map_or(0, RetainedDesktopPlane::sample_revision)
    }

    #[must_use]
    pub fn damage_rects(&self) -> Vec<Rect> {
        self.last_damage_rects
            .iter()
            .map(|r| Rect::new(r.x, r.y, r.width, r.height))
            .collect()
    }

    fn clear_for_lock(&mut self) {
        if let Some(ref mut plane) = self.retained {
            plane.clear_sensitive_for_lock();
        }
        self.frame_subscription = None;
        self.last_damage_rects.clear();
        self.last_presented_scene_seq = None;
        self.last_emitted_completed_mask = 0;
        self.last_visibility_key = None;
        self.needs_render = false;
        self.clear_backing_pending = true;
        self.suppressed_by_lock = true;
    }

    fn apply_swap(&mut self, rev: DesktopSceneRevision) -> Result<Vec<WireRect>, (u32, String)> {
        match self.retained {
            Some(ref mut existing) => existing.apply_revision(rev),
            None => {
                let plane = RetainedDesktopPlane::from_revision(rev)?;
                let rects = plane.widgets().iter().map(|w| w.bounds).collect();
                self.retained = Some(plane);
                Ok(rects)
            }
        }
    }

    fn rebuild_after_gpu_reset(&mut self, panel_id: PanelId) {
        self.atlas_resync_pending = true;
        self.needs_render = true;
        if let Some(ref mut plane) = self.retained
            && let Err((_, reason)) = plane.notify_gpu_reset()
        {
            warn!(panel = %panel_id, reason = %reason, "failed to rebuild retained desktop mesh on GPU reset");
        }
    }

    fn presented_ids(&self, meta: &DesktopCommitMeta) -> (u64, u64) {
        self.retained.as_ref().map_or(
            (u64::from(meta.scene_seq), u64::from(meta.generation)),
            |p| (p.header().scene_seq, p.header().generation),
        )
    }
}

#[derive(Debug, Clone, Default)]
pub struct DesktopSampleSummary {
    pub needs_redraw: bool,
    pub damage_rects: Vec<Rect>,
}

struct RejectNotice<'a> {
    scene_seq: u32,
    generation: u32,
    record_index: u32,
    reason: &'a str,
}

struct FrameSampleCtx<'a> {
    output_name: &'a str,
    generation: u64,
    now_ms: u64,
}

pub(super) fn emit_capabilities(manager: &KylverShellManagerV1) {
    if manager.version() < DESKTOP_MANAGER_VERSION || !manager.is_alive() {
        return;
    }
    let caps = default_desktop_capabilities();
    manager.desktop_capabilities(
        caps.feature_bits,
        caps.max_widgets,
        caps.max_meshes,
        caps.max_tracks,
        caps.max_payload_bytes,
    );
}

fn resource_supports_desktop(resource: &KylverShellPanelV1) -> bool {
    resource.version() >= DESKTOP_PANEL_VERSION && resource.is_alive()
}

fn clip_utf8_reason(reason: &str) -> String {
    let mut clipped = reason.to_owned();
    if clipped.len() > MAX_REJECT_REASON_BYTES {
        let mut end = MAX_REJECT_REASON_BYTES;
        while end > 0 && !clipped.is_char_boundary(end) {
            end -= 1;
        }
        clipped.truncate(end);
    }
    clipped
}

fn emit_rejected(resource: &KylverShellPanelV1, notice: RejectNotice<'_>) {
    if !resource_supports_desktop(resource) {
        return;
    }
    resource.desktop_rejected(
        notice.scene_seq,
        notice.generation,
        notice.record_index,
        clip_utf8_reason(notice.reason),
    );
}

fn release_slot_now(
    panel: &mut ShellPanelRecord,
    resource: &KylverShellPanelV1,
    meta: &DesktopCommitMeta,
) {
    panel.last_frame_seq = Some(meta.frame_seq);
    if resource.is_alive() {
        resource.frame_done(meta.slot_idx, meta.frame_seq);
    }
}

fn reject_and_release(
    panel: &mut ShellPanelRecord,
    resource: &KylverShellPanelV1,
    meta: &DesktopCommitMeta,
    detail: (u32, &str),
) {
    emit_rejected(
        resource,
        RejectNotice {
            scene_seq: meta.scene_seq,
            generation: meta.generation,
            record_index: detail.0,
            reason: detail.1,
        },
    );
    release_slot_now(panel, resource, meta);
}

fn header_matches_meta(rev: &DesktopSceneRevision, meta: &DesktopCommitMeta) -> bool {
    let seq_ok = (rev.header.scene_seq as u32) == meta.scene_seq;
    let gen_ok = (rev.header.generation as u32) == meta.generation;
    let epoch_ok = (rev.header.resource_epoch as u32) == meta.resource_epoch;
    seq_ok && gen_ok && epoch_ok
}

fn decode_and_validate_payload(
    panel: &ShellPanelRecord,
    meta: &DesktopCommitMeta,
) -> Result<DesktopSceneRevision, (u32, String)> {
    let Some(ref layout) = panel.ring_layout else {
        return Err((0, "no memfd ring attached".to_owned()));
    };
    layout
        .validate_desktop_commit(meta)
        .map_err(|err| (0, err.to_string()))?;

    let reader = panel
        .reopen_ring_reader()
        .ok_or_else(|| (0, "failed to reopen ring reader".to_owned()))?;
    let mut payload = Vec::new();
    reader
        .read_slot_desktop_payload(
            kylver_protocol::shm_ring::DesktopPayloadRange {
                slot_idx: meta.slot_idx as usize,
                offset: meta.payload_offset as usize,
                len: meta.payload_bytes as usize,
            },
            &mut payload,
        )
        .map_err(|err| (0, err.to_string()))?;
    let rev = decode_scene_revision(&payload).map_err(|err| (0, err.to_string()))?;
    if !header_matches_meta(&rev, meta) {
        return Err((
            0,
            "desktop scene header mismatch against commit metadata".to_owned(),
        ));
    }
    Ok(rev)
}

fn emit_headless_presentation(
    desktop: &mut DesktopPanelState,
    resource: &KylverShellPanelV1,
    meta: &DesktopCommitMeta,
) {
    let (presented_seq, generation) = desktop.presented_ids(meta);
    if desktop.last_presented_scene_seq != Some(presented_seq)
        && resource_supports_desktop(resource)
    {
        desktop.last_presented_scene_seq = Some(presented_seq);
        resource.desktop_presented(presented_seq as u32, generation as u32, 0, 0);
    }
}

fn queue_tracked_commit(
    panel: &mut ShellPanelRecord,
    resource: &KylverShellPanelV1,
    meta: &DesktopCommitMeta,
) {
    let evicted = crate::rune_surface::coalesce_pending_commit(
        &mut panel.pending_commit,
        &mut panel.superseded_atlas_commits,
        meta.as_frame_meta(),
        panel.ring_layout.is_some(),
    );
    if resource.is_alive() {
        for old in evicted {
            resource.frame_done(old.slot_idx, old.frame_seq);
        }
    }
}

fn finalize_valid_swap(
    panel: &mut ShellPanelRecord,
    resource: &KylverShellPanelV1,
    meta: &DesktopCommitMeta,
    headless_ack: bool,
) {
    panel.freshness.mark_commit(headless_ack);
    if headless_ack {
        if let Some(ref mut desktop) = panel.desktop {
            emit_headless_presentation(desktop, resource, meta);
        }
        release_slot_now(panel, resource, meta);
    } else {
        queue_tracked_commit(panel, resource, meta);
    }
}

pub(super) fn commit_scene(
    state: &mut KylverState,
    panel_id: PanelId,
    resource: &KylverShellPanelV1,
    meta: DesktopCommitMeta,
) {
    let headless_ack = !state.track_renderer_buffers;
    let locked = state.core.is_locked();
    let Some(panel) = state.shell.panel_mut(panel_id) else {
        return;
    };
    if panel.role != PanelRole::Desktop {
        reject_and_release(
            panel,
            resource,
            &meta,
            (0, "commit_desktop_scene requires PanelRole::Desktop"),
        );
        return;
    }
    if locked {
        reject_and_release(
            panel,
            resource,
            &meta,
            (0, "desktop scene rejected while session is locked"),
        );
        return;
    }
    let rev = match decode_and_validate_payload(panel, &meta) {
        Ok(rev) => rev,
        Err((idx, reason)) => {
            warn!(panel = %panel_id, scene_seq = meta.scene_seq, reason = %reason, "rejected desktop scene");
            reject_and_release(panel, resource, &meta, (idx, &reason));
            return;
        }
    };
    let desktop = panel.desktop.get_or_insert_with(DesktopPanelState::default);
    let rects = match desktop.apply_swap(rev) {
        Ok(rects) => rects,
        Err((idx, reason)) => {
            warn!(panel = %panel_id, scene_seq = meta.scene_seq, reason = %reason, "rejected desktop mesh scene");
            reject_and_release(panel, resource, &meta, (idx, &reason));
            return;
        }
    };
    desktop.last_damage_rects = rects;
    desktop.needs_render = true;
    desktop.suppressed_by_lock = locked;
    finalize_valid_swap(panel, resource, &meta, headless_ack);
    state.needs_redraw = true;
}

pub(super) fn set_frame_subscription(
    state: &mut KylverState,
    panel_id: PanelId,
    enabled: bool,
    max_hz: u32,
) {
    let locked = state.core.is_locked();
    let Some(panel) = state.shell.panel_mut(panel_id) else {
        return;
    };
    if panel.role != PanelRole::Desktop {
        return;
    }
    let desktop = panel.desktop.get_or_insert_with(DesktopPanelState::default);
    if !enabled {
        desktop.frame_subscription = None;
        return;
    }
    if locked || desktop.suppressed_by_lock {
        return;
    }
    let effective_hz = max_hz.clamp(1, DEFAULT_DESKTOP_FRAME_SAMPLE_CAP_HZ);
    desktop.frame_subscription = Some(DesktopFrameSubscription {
        enabled: true,
        max_hz: effective_hz,
        last_sample_ms: None,
    });
}

fn panel_matches_output(panel: &ShellPanelRecord, output_name: &str) -> bool {
    let is_visible_desktop = panel.role == PanelRole::Desktop && panel.visible;
    is_visible_desktop && panel.output_name.as_deref() == Some(output_name)
}

fn record_sample_damage(
    desktop: &mut DesktopPanelState,
    outcome: &DesktopTrackSampleOutcome,
    summary: &mut DesktopSampleSummary,
) {
    summary.needs_redraw |= outcome.has_active_tracks || !outcome.damage_rects.is_empty();
    if outcome.damage_rects.is_empty() {
        return;
    }
    desktop.needs_render = true;
    desktop.last_damage_rects = outcome.damage_rects.clone();
    for r in &outcome.damage_rects {
        summary
            .damage_rects
            .push(Rect::new(r.x, r.y, r.width, r.height));
    }
}

fn maybe_emit_presented(
    desktop: &mut DesktopPanelState,
    resource: &KylverShellPanelV1,
    header: (u64, u64),
    completed_mask: u64,
) {
    let (scene_seq, generation) = header;
    let changed = desktop.last_presented_scene_seq != Some(scene_seq)
        || completed_mask != desktop.last_emitted_completed_mask;
    if !changed || !resource_supports_desktop(resource) {
        return;
    }
    desktop.last_presented_scene_seq = Some(scene_seq);
    desktop.last_emitted_completed_mask = completed_mask;
    resource.desktop_presented(
        scene_seq as u32,
        generation as u32,
        completed_mask as u32,
        (completed_mask >> 32) as u32,
    );
}

fn sample_single_panel(
    panel: &mut ShellPanelRecord,
    req: DesktopSampleRequest<'_>,
    summary: &mut DesktopSampleSummary,
) {
    let Some(ref mut desktop) = panel.desktop else {
        return;
    };
    if req.suppressed || desktop.suppressed_by_lock {
        if let Some(ref mut sub) = desktop.frame_subscription {
            sub.last_sample_ms = None;
        }
        return;
    }
    let Some(ref mut plane) = desktop.retained else {
        return;
    };
    let visible_mask = plane.visible_widget_mask();
    let outcome = plane.sample_tracks(req.now_ms, visible_mask, req.reduced_motion);
    let header = plane.header();
    record_sample_damage(desktop, &outcome, summary);
    maybe_emit_presented(
        desktop,
        &panel.resource,
        (header.scene_seq, header.generation),
        outcome.completed_tracks_mask,
    );
    maybe_emit_frame_sample(
        &panel.resource,
        FrameSampleCtx {
            output_name: req.output_name,
            generation: header.generation,
            now_ms: req.now_ms,
        },
        &mut desktop.frame_subscription,
    );
}

fn maybe_emit_frame_sample(
    resource: &KylverShellPanelV1,
    ctx: FrameSampleCtx<'_>,
    sub_opt: &mut Option<DesktopFrameSubscription>,
) {
    let Some(sub) = sub_opt.as_mut() else {
        return;
    };
    if !sub.enabled || !resource_supports_desktop(resource) {
        return;
    }
    let min_interval_ms = 1000_u64 / u64::from(sub.max_hz.max(1));
    let dt_ms = match sub.last_sample_ms {
        None => 0_u64,
        Some(prev) => {
            let elapsed = ctx.now_ms.saturating_sub(prev);
            if elapsed < min_interval_ms {
                return;
            }
            elapsed.min(50)
        }
    };
    sub.last_sample_ms = Some(ctx.now_ms);
    resource.desktop_frame_sample(
        ctx.output_name.to_owned(),
        ctx.generation as u32,
        ctx.now_ms as u32,
        dt_ms as u32,
    );
}

impl ShellProtocolState {
    pub fn mark_desktop_atlas_resync(&mut self, panel_id: PanelId) {
        if let Some(panel) = self.panels.get_mut(&panel_id)
            && panel.role == PanelRole::Desktop
        {
            panel
                .desktop
                .get_or_insert_with(DesktopPanelState::default)
                .atlas_resync_pending = true;
        }
    }

    pub fn emit_desktop_visibility(&mut self, report: DesktopVisibilityReport<'_>) {
        let Some(panel) = self.panels.get_mut(&report.panel_id) else {
            return;
        };
        if panel.role != PanelRole::Desktop || !resource_supports_desktop(&panel.resource) {
            return;
        }
        let lo = report.visible_mask as u32;
        let hi = (report.visible_mask >> 32) as u32;
        let key = (report.generation, lo, hi, report.fully_occluded);
        let desktop = panel.desktop.get_or_insert_with(DesktopPanelState::default);
        if desktop.last_visibility_key == Some(key) {
            return;
        }
        desktop.last_visibility_key = Some(key);
        panel.resource.desktop_visibility(
            report.output_name.to_owned(),
            report.generation as u32,
            lo,
            hi,
            u32::from(report.fully_occluded),
        );
    }

    pub fn sample_desktop_tracks_for_output(
        &mut self,
        req: DesktopSampleRequest<'_>,
    ) -> DesktopSampleSummary {
        let mut summary = DesktopSampleSummary::default();
        for panel in self.panels.values_mut() {
            if panel_matches_output(panel, req.output_name) {
                sample_single_panel(panel, req, &mut summary);
            }
        }
        summary
    }

    pub fn clear_sensitive_desktop_buffers_for_lock(&mut self) {
        for panel in self.panels.values_mut() {
            if panel.role == PanelRole::Desktop {
                let resource = panel.resource.clone();
                super::frames::ack_superseded_and_pending(panel, &resource);
                panel.wants_next_frame = false;
                if let Some(ref mut desktop) = panel.desktop {
                    desktop.clear_for_lock();
                }
            }
        }
    }

    pub fn notify_desktop_unlocked(&mut self) {
        for panel in self.panels.values_mut() {
            if panel.role == PanelRole::Desktop
                && let Some(ref mut desktop) = panel.desktop
            {
                desktop.suppressed_by_lock = false;
            }
        }
    }

    pub fn notify_desktop_gpu_reset(&mut self) {
        for panel in self.panels.values_mut() {
            if panel.role == PanelRole::Desktop
                && let Some(ref mut desktop) = panel.desktop
            {
                desktop.rebuild_after_gpu_reset(panel.id);
            }
        }
    }

    pub fn desktop_sample_revs(&self) -> Vec<(PanelId, u64)> {
        self.panels
            .values()
            .filter_map(|panel| {
                if panel.role != PanelRole::Desktop {
                    return None;
                }
                let rev = panel
                    .desktop
                    .as_ref()
                    .map_or(0, DesktopPanelState::sample_revision);
                Some((panel.id, rev))
            })
            .collect()
    }
}
