// SPDX-License-Identifier: MIT

use super::{ScanoutApp, ScanoutHost};
use kylver_core::WindowId;
use kylver_gpu::{
    DirectScanoutDecision, DirectScanoutFallbackReason, MultiPlaneScanoutDecision,
    OverlayBlockerKind, OverlayPlaneAssignment, OverlayPlaneCaps, ScanoutCandidateSurface,
    ScanoutFormatModifier, evaluate_direct_scanout, evaluate_multi_plane_scanout,
};
use std::collections::HashSet;

fn ineligible(top: &ScanoutCandidateSurface, window_id: WindowId) -> bool {
    top.window_id != window_id
        || top.has_ssd
        || top.has_subsurfaces_or_popups
        || top.has_active_animation_or_crossfade
        || !top.is_opaque
}

fn check_single(
    app: &ScanoutApp,
    window_id: WindowId,
    format: ScanoutFormatModifier,
) -> Result<(), (String, String)> {
    check_output(app, format)?;
    let Some(top) = app.candidates.last() else {
        return Err((
            "top-exists".to_owned(),
            "DirectScanout engaged with empty candidates".to_owned(),
        ));
    };
    if ineligible(top, window_id) {
        return Err((
            "candidate-eligible".to_owned(),
            format!("DirectScanout chose ineligible top candidate {top:?}"),
        ));
    }
    Ok(())
}

fn check_output(app: &ScanoutApp, format: ScanoutFormatModifier) -> Result<(), (String, String)> {
    if app.caps.has_ctm_color_override {
        return Err((
            "ctm-blocks-scanout".to_owned(),
            "DirectScanout engaged despite has_ctm_color_override".to_owned(),
        ));
    }
    if app
        .blockers
        .iter()
        .any(|b| b.visible && b.kind == OverlayBlockerKind::CaptureInProgress)
    {
        return Err((
            "capture-blocks-scanout".to_owned(),
            "DirectScanout engaged despite visible CaptureInProgress".to_owned(),
        ));
    }
    if !app.caps.supports_format(format) {
        return Err((
            "format-supported".to_owned(),
            format!("DirectScanout chose unsupported format {format:?}"),
        ));
    }
    Ok(())
}

fn compatible(planes: &[OverlayPlaneCaps], assign: &OverlayPlaneAssignment) -> bool {
    planes.iter().any(|p| {
        p.plane_index == assign.plane_index && p.supports_alpha && p.supports_format(assign.format)
    })
}

fn check_overlays(
    app: &ScanoutApp,
    overlays: &[OverlayPlaneAssignment],
) -> Result<(), (String, String)> {
    check_assignments(app, overlays)?;
    if app.caps.disallow_overlays_for_capture_tap && !overlays.is_empty() {
        return Err((
            "capture-tap-disallows-overlays".to_owned(),
            format!("assigned overlays {overlays:?} despite disallow_overlays_for_capture_tap"),
        ));
    }
    if app.promotable.is_empty() && !overlays.is_empty() {
        return Err((
            "no-phantom-overlays".to_owned(),
            format!("assigned overlays {overlays:?} when promotable list empty"),
        ));
    }
    Ok(())
}

fn check_assignments(
    app: &ScanoutApp,
    overlays: &[OverlayPlaneAssignment],
) -> Result<(), (String, String)> {
    let mut used_planes = HashSet::new();
    let mut used_panels = HashSet::new();
    for assign in overlays {
        if !used_planes.insert(assign.plane_index) {
            return Err((
                "distinct-overlay-planes".to_owned(),
                format!(
                    "duplicate plane_index {} in {overlays:?}",
                    assign.plane_index
                ),
            ));
        }
        if !used_panels.insert(assign.panel_id) {
            return Err((
                "distinct-overlay-panels".to_owned(),
                format!("duplicate panel_id {} in {overlays:?}", assign.panel_id),
            ));
        }
        if !compatible(&app.overlay_planes, assign) {
            return Err((
                "overlay-plane-compatible".to_owned(),
                format!(
                    "assignment {assign:?} incompatible with {:?}",
                    app.overlay_planes
                ),
            ));
        }
    }
    Ok(())
}

impl ScanoutHost {
    pub(super) fn evaluate_single(&self, app: &mut ScanoutApp) {
        let decision = evaluate_direct_scanout(&app.caps, &app.candidates, &app.blockers);
        // Safety invariants when DirectScanout is chosen:
        if let DirectScanoutDecision::DirectScanout {
            window_id, format, ..
        } = decision
            && let Err(err) = check_single(app, window_id, format)
        {
            app.err = Some(err);
            return;
        }
        app.stats.record(decision);
        self.check_stats(app);
    }

    pub(super) fn evaluate_multi(&self, app: &mut ScanoutApp) {
        let decision = evaluate_multi_plane_scanout(
            &app.caps,
            &app.overlay_planes,
            &app.candidates,
            &app.blockers,
            &app.promotable,
        );
        if let MultiPlaneScanoutDecision::DirectScanout { ref overlays, .. } = decision
            && let Err(err) = check_overlays(app, overlays)
        {
            app.err = Some(err);
            return;
        }
        app.stats.record_multi_plane(&decision);
        self.check_stats(app);
    }

    pub(super) fn record_fallback(&self, app: &mut ScanoutApp) {
        let was_scanning = app.stats.is_currently_scanning_out();
        let prev_total = app.stats.total_frames;
        app.stats
            .record_fallback(DirectScanoutFallbackReason::UnsupportedFormatOrModifier);
        if was_scanning && app.stats.total_frames != prev_total {
            app.err = Some((
                "fallback-reclassifies-inplace".to_owned(),
                format!(
                    "record_fallback changed total_frames from {prev_total} to {} when previously scanning out",
                    app.stats.total_frames
                ),
            ));
            return;
        }
        self.check_stats(app);
    }

    pub(super) fn reset_stats(&self, app: &mut ScanoutApp) {
        app.stats.reset();
        self.check_stats(app);
    }

    fn check_stats(&self, app: &mut ScanoutApp) {
        let s = app.stats;
        if s.total_frames != s.scanout_frames + s.composite_frames {
            app.err = Some((
                "stats-sum".to_owned(),
                format!(
                    "total={} != scanout={} + composite={}",
                    s.total_frames, s.scanout_frames, s.composite_frames
                ),
            ));
            return;
        }
        if s.multi_plane_overlay_frames > s.scanout_frames {
            app.err = Some((
                "stats-multi-le-scanout".to_owned(),
                format!(
                    "multi_plane={} > scanout={}",
                    s.multi_plane_overlay_frames, s.scanout_frames
                ),
            ));
            return;
        }
        self.check_ratio(app, s.scanout_ratio());
    }

    fn check_ratio(&self, app: &mut ScanoutApp, ratio: f64) {
        if !ratio.is_finite() || !(0.0..=1.0).contains(&ratio) {
            app.err = Some((
                "stats-ratio-bounds".to_owned(),
                format!("scanout_ratio()={ratio} out of [0, 1]"),
            ));
        }
    }
}
