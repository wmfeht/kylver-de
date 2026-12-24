// SPDX-License-Identifier: MIT

use std::time::Duration;

use kylver_core::{OutputId, WindowId};
use kylver_gpu::PanelId;
use kylver_protocol::automation::{ErrorCode, OutcomeStrength};

use crate::{
    capture::{
        is_headless_placeholder_rgba, reject_headless_placeholder_evidence,
        synthetic_capture_origin, synthetic_rgba_frame,
    },
    presentation::{
        CorrelationError, DrmVBlankSample, EvidenceTarget, FrameContents,
        MAX_OUTPUT_EVIDENCE_HISTORY, OutcomeStrengthRejection, OutputPresentationEvidence,
        PixelEvidenceOrigin, PresentationEvidenceTracker, drm_vblank_seq_after,
        drm_vblank_seq_at_least, validate_outcome_strength, validate_pixel_evidence,
    },
};

fn sample_contents(panel: (u64, u32), window: (u64, u64)) -> FrameContents {
    let mut contents = FrameContents::default();
    contents.record_panel_seq(PanelId(panel.0), panel.1);
    contents.record_window_commit(WindowId(window.0), window.1);
    contents
}

fn hw_sample(seq: u64, ms: u64) -> DrmVBlankSample {
    DrmVBlankSample::hardware(seq, Duration::from_millis(ms))
}

fn unsupported(
    requested: OutcomeStrength,
    max_outcome_strength: OutcomeStrength,
) -> OutcomeStrengthRejection {
    OutcomeStrengthRejection {
        code: ErrorCode::Unsupported,
        requested,
        max_outcome_strength,
    }
}

#[test]
fn frame_contents_deduplicates_and_matches_panels_and_windows() {
    let mut contents = FrameContents::default();
    assert!(contents.is_empty());

    contents.record_panel_seq(PanelId(7), 10);
    contents.record_panel_seq(PanelId(7), 10);
    contents.record_panel_seq(PanelId(7), 11);
    contents.record_window_commit(WindowId(3), 42);
    contents.record_window_commit(WindowId(3), 42);
    contents.record_window_commit(WindowId(4), 9);

    assert_eq!(
        (
            contents.is_empty(),
            contents.panels.as_slice(),
            contents.windows.as_slice(),
        ),
        (
            false,
            &[(PanelId(7), 10), (PanelId(7), 11)][..],
            &[(WindowId(3), 42), (WindowId(4), 9)][..],
        )
    );
    assert_eq!(
        (
            contents.contains_panel(PanelId(7), 10),
            contents.contains_panel(PanelId(7), 12),
            contents.contains_window(WindowId(3), 42),
            contents.contains_window(WindowId(3), 41),
        ),
        (true, false, true, false)
    );
}

#[test]
fn drm_vblank_seq_wraparound_ordering() {
    let max_u32 = u64::from(u32::MAX);
    assert_eq!(
        (
            drm_vblank_seq_after(max_u32, 0),
            drm_vblank_seq_after(max_u32 - 1, 2),
            drm_vblank_seq_after(10, 11),
            drm_vblank_seq_after(0, max_u32),
            drm_vblank_seq_after(10, 10),
            drm_vblank_seq_after(10, 9),
        ),
        (true, true, true, false, false, false)
    );
    assert_eq!(
        (
            drm_vblank_seq_after(0, 0x7fff_ffff),
            drm_vblank_seq_after(0, 0x8000_0000),
            drm_vblank_seq_after(0x8000_0000, 0),
            drm_vblank_seq_after(0x8000_0001, 0),
            drm_vblank_seq_after(max_u32, max_u32 + 1),
            drm_vblank_seq_after(max_u32 + 1, max_u32),
            drm_vblank_seq_after(max_u32 + 1, max_u32 + 2),
            drm_vblank_seq_after(max_u32 + 1, 0),
        ),
        (true, false, false, true, true, false, true, false)
    );
    assert_eq!(
        (
            drm_vblank_seq_at_least(max_u32, max_u32),
            drm_vblank_seq_at_least(0, max_u32),
            drm_vblank_seq_at_least(max_u32, 0),
        ),
        (true, true, false)
    );
}

fn setup_two_output_drm_tracker() -> (PresentationEvidenceTracker, OutputId, OutputId, u64) {
    let mut tracker = PresentationEvidenceTracker::new();
    let out_a = OutputId(1);
    let out_b = OutputId(2);
    let max_u32 = u64::from(u32::MAX);

    let first_a = tracker
        .record_drm_vblank(
            out_a,
            hw_sample(max_u32, 16),
            sample_contents((10, 1), (100, 5)),
        )
        .expect("record first out_a vblank");
    assert_eq!(
        (
            first_a.strength,
            first_a.vblank_seq(),
            first_a.vblank_ts(),
            first_a.composited_frame_id(),
        ),
        (
            OutcomeStrength::Presented,
            Some(max_u32),
            Some(Duration::from_millis(16)),
            None,
        )
    );
    tracker
        .record_drm_vblank(out_b, hw_sample(40, 20), sample_contents((20, 7), (200, 9)))
        .expect("record out_b vblank");
    tracker
        .record_drm_vblank(out_a, hw_sample(0, 32), sample_contents((10, 2), (100, 6)))
        .expect("record wrapped out_a vblank");
    (tracker, out_a, out_b, max_u32)
}

#[test]
fn multi_output_drm_vblank_matches_wrapped_and_independent_outputs() {
    let (mut tracker, out_a, out_b, max_u32) = setup_two_output_drm_tracker();
    let ceiling = Some(OutcomeStrength::Presented);

    let stale = tracker.record_drm_vblank(
        out_a,
        hw_sample(max_u32, 15),
        sample_contents((10, 99), (100, 99)),
    );
    let panel_ok = tracker
        .correlate_since_vblank(
            ceiling,
            max_u32,
            EvidenceTarget::panel(out_a, PanelId(10), 2),
        )
        .is_ok();
    let window_ok = tracker
        .correlate_since_vblank(
            ceiling,
            max_u32,
            EvidenceTarget::window(out_a, WindowId(100), 6),
        )
        .is_ok();
    let other_ok = tracker
        .correlate_latest(
            ceiling,
            OutcomeStrength::Presented,
            EvidenceTarget::panel(out_b, PanelId(20), 7),
        )
        .is_ok();
    assert_eq!(
        (
            stale,
            tracker.latest(out_a).and_then(|e| e.vblank_seq()),
            panel_ok,
            window_ok,
            other_ok
        ),
        (None, Some(0), true, true, true)
    );
}

#[test]
fn multi_output_drm_vblank_rejects_unadvanced_and_mismatched_frames() {
    let (tracker, out_a, out_b, _max_u32) = setup_two_output_drm_tracker();
    let ceiling = Some(OutcomeStrength::Presented);

    assert_eq!(
        tracker.correlate_since_vblank(ceiling, 0, EvidenceTarget::panel(out_a, PanelId(10), 2)),
        Err(CorrelationError::FrameNotAdvanced {
            observed_seq: 0,
            since_seq: 0,
        })
    );
    assert_eq!(
        tracker.correlate_latest(
            ceiling,
            OutcomeStrength::Presented,
            EvidenceTarget::panel(out_a, PanelId(10), 1),
        ),
        Err(CorrelationError::MissingPanel {
            panel_id: PanelId(10),
            frame_seq: 1,
        })
    );
    assert_eq!(
        tracker.correlate_latest(
            ceiling,
            OutcomeStrength::Presented,
            EvidenceTarget::window(out_b, WindowId(100), 6),
        ),
        Err(CorrelationError::MissingWindow {
            window_id: WindowId(100),
            surface_commit: 6,
        })
    );
}

#[test]
fn drm_fallback_without_hw_metadata_still_records_each_flip() {
    let mut tracker = PresentationEvidenceTracker::new();
    let out = OutputId(3);
    let fallback = |ms| DrmVBlankSample {
        vblank_seq: 0,
        vblank_ts: Duration::from_millis(ms),
        has_hw_metadata: false,
    };

    let first = tracker
        .record_drm_vblank(out, fallback(10), sample_contents((1, 1), (2, 1)))
        .expect("first fallback flip");
    let second = tracker
        .record_drm_vblank(out, fallback(26), sample_contents((1, 2), (2, 2)))
        .expect("second fallback flip");

    assert_eq!(
        (first.has_hw_metadata(), second.has_hw_metadata()),
        (false, false)
    );
    assert!(
        tracker
            .latest(out)
            .is_some_and(|e| e.includes_panel(PanelId(1), 2) && e.includes_window(WindowId(2), 2))
    );
    assert_eq!(
        tracker.correlate_since_vblank(
            Some(OutcomeStrength::Presented),
            0,
            EvidenceTarget::panel(out, PanelId(1), 2),
        ),
        Err(CorrelationError::MissingHwMetadata)
    );
}

#[test]
fn stale_hw_vblank_is_rejected_after_interleaved_fallback_entry() {
    let mut tracker = PresentationEvidenceTracker::new();
    let out = OutputId(4);
    let fallback = DrmVBlankSample {
        vblank_seq: 0,
        vblank_ts: Duration::from_millis(20),
        has_hw_metadata: false,
    };

    assert!(
        tracker
            .record_drm_vblank(out, hw_sample(100, 16), sample_contents((1, 1), (2, 1)))
            .is_some()
    );
    assert!(
        tracker
            .record_drm_vblank(out, fallback, sample_contents((1, 2), (2, 2)))
            .is_some()
    );
    let stale = tracker.record_drm_vblank(out, hw_sample(99, 15), sample_contents((1, 3), (2, 3)));
    let fresh = tracker.record_drm_vblank(out, hw_sample(101, 32), sample_contents((1, 4), (2, 4)));
    assert_eq!(
        (
            stale.is_none(),
            fresh.and_then(|e| e.vblank_seq()),
            tracker.latest(out).and_then(|e| e.vblank_seq()),
        ),
        (true, Some(101), Some(101))
    );
}

#[test]
fn nested_composited_frame_id_correlates_panels_and_windows() {
    let mut tracker = PresentationEvidenceTracker::new();
    let out = OutputId(1);
    let ceiling = Some(OutcomeStrength::Composited);

    let f1 = tracker.record_nested_composited(out, sample_contents((5, 1), (50, 10)));
    let f2 = tracker.record_nested_composited(out, sample_contents((5, 2), (50, 11)));

    assert_eq!(
        (
            f1.composited_frame_id(),
            f2.composited_frame_id(),
            f1.strength,
            f2.vblank_seq(),
        ),
        (Some(1), Some(2), OutcomeStrength::Composited, None)
    );
    let r1 = tracker.correlate_nested_frame(ceiling, 1, EvidenceTarget::panel(out, PanelId(5), 1));
    let r2 =
        tracker.correlate_nested_frame(ceiling, 2, EvidenceTarget::window(out, WindowId(50), 11));
    let miss =
        tracker.correlate_nested_frame(ceiling, 2, EvidenceTarget::panel(out, PanelId(5), 1));
    assert_eq!(
        (r1, r2, miss),
        (
            Ok(&f1),
            Ok(&f2),
            Err(CorrelationError::MissingPanel {
                panel_id: PanelId(5),
                frame_seq: 1,
            }),
        )
    );
}

#[test]
fn nested_evidence_rejects_presented_strength() {
    let mut tracker = PresentationEvidenceTracker::new();
    let out = OutputId(1);
    let _ = tracker.record_nested_composited(out, sample_contents((5, 2), (50, 11)));
    let expected = Err(CorrelationError::StrengthUnsupported(unsupported(
        OutcomeStrength::Presented,
        OutcomeStrength::Composited,
    )));
    let target = EvidenceTarget::panel(out, PanelId(5), 2);

    assert_eq!(
        tracker.correlate_latest(
            Some(OutcomeStrength::Composited),
            OutcomeStrength::Presented,
            target,
        ),
        expected
    );
    assert_eq!(
        tracker.correlate_latest(
            Some(OutcomeStrength::Presented),
            OutcomeStrength::Presented,
            target,
        ),
        expected
    );
}

#[test]
fn headless_ceiling_allows_committed_and_rejects_stronger_requests() {
    let headless_ceiling = Some(OutcomeStrength::Committed);
    let allowed = (
        validate_outcome_strength(headless_ceiling, OutcomeStrength::Accepted),
        validate_outcome_strength(headless_ceiling, OutcomeStrength::Applied),
        validate_outcome_strength(headless_ceiling, OutcomeStrength::Committed),
    );
    let rejected = (
        validate_outcome_strength(headless_ceiling, OutcomeStrength::Composited),
        validate_outcome_strength(headless_ceiling, OutcomeStrength::Presented),
        validate_outcome_strength(None, OutcomeStrength::Committed),
    );
    assert_eq!(
        (allowed, rejected),
        (
            (Ok(()), Ok(()), Ok(())),
            (
                Err(unsupported(
                    OutcomeStrength::Composited,
                    OutcomeStrength::Committed
                )),
                Err(unsupported(
                    OutcomeStrength::Presented,
                    OutcomeStrength::Committed
                )),
                Err(unsupported(
                    OutcomeStrength::Committed,
                    OutcomeStrength::Accepted
                )),
            ),
        )
    );
}

#[test]
fn headless_placeholder_pixels_are_refused_for_evidence() {
    let placeholder = synthetic_rgba_frame(4, 4);
    let mut real_frame = placeholder.clone();
    real_frame[0] = 200;

    let origin_check = (
        is_headless_placeholder_rgba(&placeholder),
        is_headless_placeholder_rgba(&real_frame),
        synthetic_capture_origin(),
    );
    let placeholder_rejected = (
        reject_headless_placeholder_evidence(
            Some(OutcomeStrength::Presented),
            OutcomeStrength::Composited,
        ),
        validate_pixel_evidence(
            PixelEvidenceOrigin::HeadlessPlaceholder,
            Some(OutcomeStrength::Committed),
            OutcomeStrength::Committed,
        ),
    );
    let composited_check = (
        validate_pixel_evidence(
            PixelEvidenceOrigin::CompositedFrame,
            Some(OutcomeStrength::Composited),
            OutcomeStrength::Composited,
        ),
        validate_pixel_evidence(
            PixelEvidenceOrigin::CompositedFrame,
            Some(OutcomeStrength::Composited),
            OutcomeStrength::Presented,
        ),
        validate_pixel_evidence(
            PixelEvidenceOrigin::CompositedFrame,
            Some(OutcomeStrength::Presented),
            OutcomeStrength::Presented,
        ),
    );
    assert_eq!(
        (origin_check, placeholder_rejected, composited_check),
        (
            (true, false, PixelEvidenceOrigin::HeadlessPlaceholder),
            (
                Err(unsupported(
                    OutcomeStrength::Composited,
                    OutcomeStrength::Presented
                )),
                Err(unsupported(
                    OutcomeStrength::Committed,
                    OutcomeStrength::Committed
                )),
            ),
            (
                Ok(()),
                Err(unsupported(
                    OutcomeStrength::Presented,
                    OutcomeStrength::Composited
                )),
                Err(unsupported(
                    OutcomeStrength::Presented,
                    OutcomeStrength::Composited
                )),
            ),
        )
    );
}

#[test]
fn history_is_bounded_and_clear_output_removes_only_target_output() {
    let mut tracker = PresentationEvidenceTracker::new();
    let out_a = OutputId(1);
    let out_b = OutputId(2);
    for seq in 1..=(MAX_OUTPUT_EVIDENCE_HISTORY as u64 + 5) {
        let _ = tracker.record_drm_vblank(
            out_a,
            hw_sample(seq, seq * 16),
            sample_contents((1, seq as u32), (10, seq)),
        );
    }
    assert_eq!(
        (
            tracker.history(out_a).map(std::collections::VecDeque::len),
            tracker.find_drm_vblank(out_a, 1).is_some(),
            tracker.find_drm_vblank(out_a, 6).is_some(),
        ),
        (Some(MAX_OUTPUT_EVIDENCE_HISTORY), false, true)
    );

    let ev_b = OutputPresentationEvidence::drm_vblank(
        out_b,
        hw_sample(9, 90),
        sample_contents((2, 3), (20, 4)),
    );
    assert!(tracker.record(ev_b));
    tracker.clear_output(out_a);
    assert_eq!(
        (
            tracker.latest(out_a).is_none(),
            tracker.latest(out_b).and_then(|e| e.vblank_seq()),
        ),
        (true, Some(9))
    );
}
