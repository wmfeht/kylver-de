// SPDX-License-Identifier: MIT

use super::{BlockerKindArg, ScanoutAction};
use tear_host::Choice;

pub(super) fn all() -> Vec<Choice<ScanoutAction>> {
    let mut out = outputs();
    candidates(&mut out);
    blockers(&mut out);
    overlays(&mut out);
    out.push(Choice::exact(ScanoutAction::EvaluateSingleAndRecord).weight(5));
    out.push(Choice::exact(ScanoutAction::EvaluateMultiAndRecord).weight(6));
    out.push(Choice::exact(ScanoutAction::RecordFallback).weight(3));
    out.push(Choice::exact(ScanoutAction::ResetStats));
    out.push(Choice::exact(ScanoutAction::CheckHardwareCursor {
        max_w: 64,
        max_h: 64,
        w: 24,
        h: 24,
        hx: 0,
        hy: 23,
        visible: true,
        argb: true,
    }));
    out.push(Choice::exact(ScanoutAction::CheckHardwareCursor {
        max_w: 64,
        max_h: 64,
        w: 24,
        h: 24,
        hx: -1,
        hy: 24,
        visible: true,
        argb: true,
    }));
    out
}

fn outputs() -> Vec<Choice<ScanoutAction>> {
    vec![
        Choice::exact(ScanoutAction::SetOutput {
            w: 1920,
            h: 1080,
            scale: Some(1.0),
            hw_cursor: true,
            ctm_override: false,
            explicit_sync: true,
            disallow_overlays_for_capture_tap: false,
        }),
        Choice::exact(ScanoutAction::SetOutput {
            w: 1920,
            h: 1080,
            scale: Some(1.0),
            hw_cursor: true,
            ctm_override: false,
            explicit_sync: true,
            disallow_overlays_for_capture_tap: true,
        }),
        Choice::exact(ScanoutAction::SetOutput {
            w: 1920,
            h: 1080,
            scale: Some(1.5),
            hw_cursor: false,
            ctm_override: false,
            explicit_sync: false,
            disallow_overlays_for_capture_tap: false,
        }),
        Choice::exact(ScanoutAction::SetOutput {
            w: 0,
            h: 0,
            scale: Some(1.0),
            hw_cursor: true,
            ctm_override: false,
            explicit_sync: true,
            disallow_overlays_for_capture_tap: false,
        }),
        Choice::exact(ScanoutAction::SetOutput {
            w: 1920,
            h: 1080,
            scale: None,
            hw_cursor: true,
            ctm_override: true,
            explicit_sync: true,
            disallow_overlays_for_capture_tap: true,
        }),
    ]
}

fn candidates(out: &mut Vec<Choice<ScanoutAction>>) {
    out.push(
        Choice::exact(ScanoutAction::PushCandidate {
            window_id: 1,
            fullscreen: true,
            opaque: true,
            opacity: Some(1.0),
            has_ssd: false,
            has_popup: false,
            animating: false,
            explicit_sync: false,
            supported_fmt: true,
            nan_rect: false,
        })
        .weight(5),
    );
    out.push(Choice::exact(ScanoutAction::PushCandidate {
        window_id: 2,
        fullscreen: true,
        opaque: true,
        opacity: Some(0.9995),
        has_ssd: false,
        has_popup: false,
        animating: false,
        explicit_sync: true,
        supported_fmt: true,
        nan_rect: false,
    }));
    out.push(Choice::exact(ScanoutAction::PushCandidate {
        window_id: 3,
        fullscreen: false,
        opaque: true,
        opacity: Some(1.0),
        has_ssd: true,
        has_popup: false,
        animating: false,
        explicit_sync: false,
        supported_fmt: true,
        nan_rect: false,
    }));
    out.push(Choice::exact(ScanoutAction::PushCandidate {
        window_id: 4,
        fullscreen: true,
        opaque: true,
        opacity: None,
        has_ssd: false,
        has_popup: false,
        animating: false,
        explicit_sync: false,
        supported_fmt: false,
        nan_rect: true,
    }));
    out.push(Choice::exact(ScanoutAction::ClearCandidates));
}

fn blockers(out: &mut Vec<Choice<ScanoutAction>>) {
    for kind in [
        BlockerKindArg::HudOrOsd,
        BlockerKindArg::NotificationToast,
        BlockerKindArg::ShellPanel,
        BlockerKindArg::SoftwareCursor,
        BlockerKindArg::CaptureInProgress,
        BlockerKindArg::ActiveDragOrCrossfade,
    ] {
        out.push(Choice::exact(ScanoutAction::AddBlocker {
            kind,
            visible: true,
            blur_px: 0,
            opacity_u8: 255,
            on_screen: true,
            zero_sized: false,
            nan_rect: false,
        }));
        out.push(Choice::exact(ScanoutAction::AddBlocker {
            kind,
            visible: true,
            blur_px: 12,
            opacity_u8: 0,
            on_screen: true,
            zero_sized: false,
            nan_rect: false,
        }));
    }
    out.push(Choice::exact(ScanoutAction::AddBlocker {
        kind: BlockerKindArg::ActiveDragOrCrossfade,
        visible: true,
        blur_px: 0,
        opacity_u8: 0,
        on_screen: false,
        zero_sized: true,
        nan_rect: false,
    }));
    out.push(Choice::exact(ScanoutAction::AddBlocker {
        kind: BlockerKindArg::HudOrOsd,
        visible: true,
        blur_px: 0,
        opacity_u8: 255,
        on_screen: true,
        zero_sized: false,
        nan_rect: true,
    }));
    out.push(Choice::exact(ScanoutAction::ClearBlockers).weight(2));
}

fn overlays(out: &mut Vec<Choice<ScanoutAction>>) {
    // Promotable overlays (including duplicate panel_id & heterogeneous formats!)
    for (pid, kind, fmt_idx, blur, op, dmabuf, in_b) in [
        (10, BlockerKindArg::HudOrOsd, 0, 0, 255, true, true),
        (11, BlockerKindArg::NotificationToast, 1, 0, 255, true, true),
        (10, BlockerKindArg::NotificationToast, 0, 0, 255, true, true), // dup panel_id!
        (12, BlockerKindArg::HudOrOsd, 0, 8, 255, true, true),          // blurred!
        (13, BlockerKindArg::HudOrOsd, 0, 0, 200, true, true),          // partial alpha!
        (14, BlockerKindArg::HudOrOsd, 0, 0, 255, false, true),         // no dmabuf!
        (15, BlockerKindArg::HudOrOsd, 0, 0, 255, true, false),         // out of bounds!
    ] {
        out.push(Choice::exact(ScanoutAction::AddPromotableOverlay {
            panel_id: pid,
            kind,
            blur_px: blur,
            opacity_u8: op,
            has_dmabuf: dmabuf,
            fmt_idx,
            in_bounds: in_b,
        }));
    }
    out.push(Choice::exact(ScanoutAction::ClearPromotable).weight(2));

    // Overlay plane configs
    out.push(Choice::exact(ScanoutAction::SetOverlayPlanes {
        count: 2,
        duplicate_index: false,
        supports_alpha: true,
        heterogeneous: true,
    }));
    out.push(Choice::exact(ScanoutAction::SetOverlayPlanes {
        count: 2,
        duplicate_index: true,
        supports_alpha: true,
        heterogeneous: false,
    }));
    out.push(Choice::exact(ScanoutAction::SetOverlayPlanes {
        count: 1,
        duplicate_index: false,
        supports_alpha: false,
        heterogeneous: false,
    }));
}
