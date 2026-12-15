use std::collections::HashSet;

use kylver_core::{Rect, Size, WindowId};
use kylver_gpu::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XRGB8888,
    DirectScanoutDecision, DirectScanoutFallbackReason, DirectScanoutStats,
    HardwareCursorCandidate, HardwareCursorCaps, MultiPlaneScanoutDecision, OutputScanoutCaps,
    OutputTransform, OverlayBlocker, OverlayBlockerKind, OverlayPlaneCaps,
    OverlayPromotionCandidate, ScanoutCandidateSurface, ScanoutFormatModifier,
    evaluate_direct_scanout, evaluate_hardware_cursor, evaluate_multi_plane_scanout,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ScanoutAction {
    SetOutput {
        w: i32,
        h: i32,
        scale: Option<f32>,
        hw_cursor: bool,
        ctm_override: bool,
        explicit_sync: bool,
    },
    PushCandidate {
        window_id: u64,
        fullscreen: bool,
        opaque: bool,
        opacity: Option<f32>,
        has_ssd: bool,
        has_popup: bool,
        animating: bool,
        explicit_sync: bool,
        supported_fmt: bool,
        nan_rect: bool,
    },
    ClearCandidates,
    AddBlocker {
        kind: BlockerKindArg,
        visible: bool,
        blur_px: u32,
        opacity_u8: u8,
        on_screen: bool,
        zero_sized: bool,
        nan_rect: bool,
    },
    ClearBlockers,
    AddPromotableOverlay {
        panel_id: u64,
        kind: BlockerKindArg,
        blur_px: u32,
        opacity_u8: u8,
        has_dmabuf: bool,
        fmt_idx: u8,
        in_bounds: bool,
    },
    ClearPromotable,
    SetOverlayPlanes {
        count: u8,
        duplicate_index: bool,
        supports_alpha: bool,
        heterogeneous: bool,
    },
    EvaluateSingleAndRecord,
    EvaluateMultiAndRecord,
    RecordFallback,
    ResetStats,
    CheckHardwareCursor {
        max_w: u32,
        max_h: u32,
        w: u32,
        h: u32,
        hx: i32,
        hy: i32,
        visible: bool,
        argb: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlockerKindArg {
    ShellPanel,
    NotificationToast,
    HudOrOsd,
    CaptureOverlay,
    BackdropScrim,
    SoftwareCursor,
    CaptureInProgress,
    ActiveDragOrCrossfade,
}

impl BlockerKindArg {
    fn to_kind(self) -> OverlayBlockerKind {
        match self {
            Self::ShellPanel => OverlayBlockerKind::ShellPanel,
            Self::NotificationToast => OverlayBlockerKind::NotificationToast,
            Self::HudOrOsd => OverlayBlockerKind::HudOrOsd,
            Self::CaptureOverlay => OverlayBlockerKind::CaptureOverlay,
            Self::BackdropScrim => OverlayBlockerKind::BackdropScrim,
            Self::SoftwareCursor => OverlayBlockerKind::SoftwareCursor,
            Self::CaptureInProgress => OverlayBlockerKind::CaptureInProgress,
            Self::ActiveDragOrCrossfade => OverlayBlockerKind::ActiveDragOrCrossfade,
        }
    }
}

pub struct ScanoutApp {
    pub caps: OutputScanoutCaps,
    pub overlay_planes: Vec<OverlayPlaneCaps>,
    pub candidates: Vec<ScanoutCandidateSurface>,
    pub blockers: Vec<OverlayBlocker>,
    pub promotable: Vec<OverlayPromotionCandidate>,
    pub stats: DirectScanoutStats,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ScanoutSnap {
    pub total_frames: u64,
    pub scanout_frames: u64,
    pub multi_plane_frames: u64,
    pub composite_frames: u64,
    pub candidate_count: usize,
    pub blocker_count: usize,
    pub promotable_count: usize,
}

pub struct ScanoutHost;

fn candidate_rect(caps: &OutputScanoutCaps, fullscreen: bool, nan_rect: bool) -> Rect {
    if nan_rect {
        Rect::new(f32::NAN, 0.0, 1920.0, 1080.0)
    } else if fullscreen {
        caps.output_rect()
    } else {
        Rect::new(10.0, 10.0, 800.0, 600.0)
    }
}

fn fmt_by_idx(idx: u8) -> ScanoutFormatModifier {
    match idx % 3 {
        0 => ScanoutFormatModifier::new(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
        1 => ScanoutFormatModifier::new(DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR),
        _ => ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
    }
}

impl Host for ScanoutHost {
    type App = ScanoutApp;
    type Action = ScanoutAction;
    type Reply = ();
    type Snap = ScanoutSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<ScanoutApp, Failure> {
        Ok(ScanoutApp {
            caps: OutputScanoutCaps {
                output_size: Size::new(1920, 1080),
                scale: 1.0,
                transform: OutputTransform::Normal,
                primary_plane_formats: vec![
                    ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
                    ScanoutFormatModifier::new(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
                ],
                supports_explicit_sync: true,
                has_hardware_cursor: true,
                has_ctm_color_override: false,
                supports_async_flip: false,
                tearing_policy: kylver_gpu::TearingPolicy::Off,
            },
            overlay_planes: vec![
                OverlayPlaneCaps {
                    plane_index: 0,
                    formats: vec![fmt_by_idx(0), fmt_by_idx(1)],
                    supports_alpha: true,
                },
                OverlayPlaneCaps {
                    plane_index: 1,
                    formats: vec![fmt_by_idx(0)],
                    supports_alpha: true,
                },
            ],
            candidates: Vec::new(),
            blockers: Vec::new(),
            promotable: Vec::new(),
            stats: DirectScanoutStats::new(),
            err: None,
        })
    }

    fn act(
        &self,
        app: &mut ScanoutApp,
        action: ScanoutAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.err = None;
        match action {
            ScanoutAction::SetOutput {
                w,
                h,
                scale,
                hw_cursor,
                ctm_override,
                explicit_sync,
            } => {
                app.caps.output_size = Size::new(w, h);
                app.caps.scale = scale.unwrap_or(f32::NAN);
                app.caps.has_hardware_cursor = hw_cursor;
                app.caps.has_ctm_color_override = ctm_override;
                app.caps.supports_explicit_sync = explicit_sync;
            }
            ScanoutAction::PushCandidate {
                window_id,
                fullscreen,
                opaque,
                opacity,
                has_ssd,
                has_popup,
                animating,
                explicit_sync,
                supported_fmt,
                nan_rect,
            } => {
                let rect = candidate_rect(&app.caps, fullscreen, nan_rect);
                let (fourcc, modifier) = if supported_fmt {
                    (DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR)
                } else {
                    (u32::from_le_bytes(*b"NV12"), 999)
                };
                if app.candidates.len() >= 4 {
                    app.candidates.remove(0);
                }
                app.candidates.push(ScanoutCandidateSurface {
                    window_id: WindowId(window_id),
                    buffer_id: window_id * 10 + 1,
                    rect,
                    scale: 1.0,
                    rotation: 0.0,
                    opacity: opacity.unwrap_or(f32::NAN),
                    is_opaque: opaque,
                    fourcc,
                    modifier,
                    buffer_transform: OutputTransform::Normal,
                    has_ssd,
                    has_subsurfaces_or_popups: has_popup,
                    has_active_animation_or_crossfade: animating,
                    requires_explicit_sync: explicit_sync,
                    wants_async_flip: false,
                });
            }
            ScanoutAction::ClearCandidates => app.candidates.clear(),
            ScanoutAction::AddBlocker {
                kind,
                visible,
                blur_px,
                opacity_u8,
                on_screen,
                zero_sized,
                nan_rect,
            } => {
                let rect = if nan_rect {
                    Rect::new(0.0, f32::NAN, 100.0, 40.0)
                } else if zero_sized {
                    Rect::new(0.0, 0.0, 0.0, 0.0)
                } else if on_screen {
                    Rect::new(20.0, 20.0, 240.0, 80.0)
                } else {
                    Rect::new(5000.0, 5000.0, 200.0, 80.0)
                };
                if app.blockers.len() >= 5 {
                    app.blockers.remove(0);
                }
                app.blockers.push(OverlayBlocker {
                    kind: kind.to_kind(),
                    rect,
                    visible,
                    blur_px,
                    opacity_u8,
                });
            }
            ScanoutAction::ClearBlockers => app.blockers.clear(),
            ScanoutAction::AddPromotableOverlay {
                panel_id,
                kind,
                blur_px,
                opacity_u8,
                has_dmabuf,
                fmt_idx,
                in_bounds,
            } => {
                let rect = if in_bounds {
                    Rect::new(20.0, 20.0, 240.0, 80.0)
                } else {
                    Rect::new(-10.0, 20.0, 240.0, 80.0)
                };
                if app.promotable.len() >= 4 {
                    app.promotable.remove(0);
                }
                app.promotable.push(OverlayPromotionCandidate {
                    panel_id,
                    kind: kind.to_kind(),
                    rect,
                    blur_px,
                    opacity_u8,
                    format: fmt_by_idx(fmt_idx),
                    has_dmabuf,
                });
            }
            ScanoutAction::ClearPromotable => app.promotable.clear(),
            ScanoutAction::SetOverlayPlanes {
                count,
                duplicate_index,
                supports_alpha,
                heterogeneous,
            } => {
                app.overlay_planes.clear();
                for i in 0..usize::from(count) {
                    let plane_index = if duplicate_index { 0 } else { i };
                    let formats = if heterogeneous && i == 0 {
                        vec![fmt_by_idx(0), fmt_by_idx(1)]
                    } else if heterogeneous && i == 1 {
                        vec![fmt_by_idx(0)]
                    } else {
                        vec![fmt_by_idx(0), fmt_by_idx(1), fmt_by_idx(2)]
                    };
                    app.overlay_planes.push(OverlayPlaneCaps {
                        plane_index,
                        formats,
                        supports_alpha,
                    });
                }
            }
            ScanoutAction::EvaluateSingleAndRecord => {
                let decision = evaluate_direct_scanout(&app.caps, &app.candidates, &app.blockers);
                // Safety invariants when DirectScanout is chosen:
                if let DirectScanoutDecision::DirectScanout {
                    window_id, format, ..
                } = decision
                {
                    if app.caps.has_ctm_color_override {
                        app.err = Some((
                            "ctm-blocks-scanout".to_owned(),
                            "DirectScanout engaged despite has_ctm_color_override".to_owned(),
                        ));
                        return Ok(());
                    }
                    if app
                        .blockers
                        .iter()
                        .any(|b| b.visible && b.kind == OverlayBlockerKind::CaptureInProgress)
                    {
                        app.err = Some((
                            "capture-blocks-scanout".to_owned(),
                            "DirectScanout engaged despite visible CaptureInProgress".to_owned(),
                        ));
                        return Ok(());
                    }
                    if !app.caps.supports_format(format) {
                        app.err = Some((
                            "format-supported".to_owned(),
                            format!("DirectScanout chose unsupported format {format:?}"),
                        ));
                        return Ok(());
                    }
                    let Some(top) = app.candidates.last() else {
                        app.err = Some((
                            "top-exists".to_owned(),
                            "DirectScanout engaged with empty candidates".to_owned(),
                        ));
                        return Ok(());
                    };
                    if top.window_id != window_id
                        || top.has_ssd
                        || top.has_subsurfaces_or_popups
                        || top.has_active_animation_or_crossfade
                        || !top.is_opaque
                    {
                        app.err = Some((
                            "candidate-eligible".to_owned(),
                            format!("DirectScanout chose ineligible top candidate {top:?}"),
                        ));
                        return Ok(());
                    }
                }
                app.stats.record(decision);
                self.check_stats(app);
            }
            ScanoutAction::EvaluateMultiAndRecord => {
                let decision = evaluate_multi_plane_scanout(
                    &app.caps,
                    &app.overlay_planes,
                    &app.candidates,
                    &app.blockers,
                    &app.promotable,
                );
                if let MultiPlaneScanoutDecision::DirectScanout { ref overlays, .. } = decision {
                    let mut used_planes = HashSet::new();
                    let mut used_panels = HashSet::new();
                    for assign in overlays {
                        if !used_planes.insert(assign.plane_index) {
                            app.err = Some((
                                "distinct-overlay-planes".to_owned(),
                                format!(
                                    "duplicate plane_index {} in {overlays:?}",
                                    assign.plane_index
                                ),
                            ));
                            return Ok(());
                        }
                        if !used_panels.insert(assign.panel_id) {
                            app.err = Some((
                                "distinct-overlay-panels".to_owned(),
                                format!("duplicate panel_id {} in {overlays:?}", assign.panel_id),
                            ));
                            return Ok(());
                        }
                        let plane_ok = app.overlay_planes.iter().any(|p| {
                            p.plane_index == assign.plane_index
                                && p.supports_alpha
                                && p.supports_format(assign.format)
                        });
                        if !plane_ok {
                            app.err = Some((
                                "overlay-plane-compatible".to_owned(),
                                format!(
                                    "assignment {assign:?} incompatible with {:?}",
                                    app.overlay_planes
                                ),
                            ));
                            return Ok(());
                        }
                    }
                    // Also check: if single-plane would allow scanout and there are NO promotable overlays,
                    // multi-plane must NOT have any overlays assigned.
                    if app.promotable.is_empty() && !overlays.is_empty() {
                        app.err = Some((
                            "no-phantom-overlays".to_owned(),
                            format!("assigned overlays {overlays:?} when promotable list empty"),
                        ));
                        return Ok(());
                    }
                }
                app.stats.record_multi_plane(&decision);
                self.check_stats(app);
            }
            ScanoutAction::RecordFallback => {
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
                    return Ok(());
                }
                self.check_stats(app);
            }
            ScanoutAction::ResetStats => {
                app.stats.reset();
                self.check_stats(app);
            }
            ScanoutAction::CheckHardwareCursor {
                max_w,
                max_h,
                w,
                h,
                hx,
                hy,
                visible,
                argb,
            } => {
                let caps = HardwareCursorCaps {
                    max_width: max_w,
                    max_height: max_h,
                    supports_argb8888: true,
                };
                let cand = HardwareCursorCandidate {
                    width: w,
                    height: h,
                    hotspot_x: hx,
                    hotspot_y: hy,
                    x: 100,
                    y: 100,
                    visible,
                    is_argb8888: argb,
                };
                let ok = evaluate_hardware_cursor(&caps, &cand);
                let expected = visible
                    && argb
                    && max_w > 0
                    && max_h > 0
                    && w >= 1
                    && w <= max_w
                    && h >= 1
                    && h <= max_h
                    && hx >= 0
                    && hy >= 0
                    && (hx as u64) < u64::from(w)
                    && (hy as u64) < u64::from(h);
                if ok != expected {
                    app.err = Some((
                        "hw-cursor-spec".to_owned(),
                        format!(
                            "evaluate_hardware_cursor({caps:?}, {cand:?}) = {ok}, expected {expected}"
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    fn observe(&self, app: &ScanoutApp, _ctx: &HostCtx) -> Option<ScanoutSnap> {
        Some(ScanoutSnap {
            total_frames: app.stats.total_frames,
            scanout_frames: app.stats.scanout_frames,
            multi_plane_frames: app.stats.multi_plane_overlay_frames,
            composite_frames: app.stats.composite_frames,
            candidate_count: app.candidates.len(),
            blocker_count: app.blockers.len(),
            promotable_count: app.promotable.len(),
        })
    }
}

impl ScanoutHost {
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
        let ratio = s.scanout_ratio();
        if !ratio.is_finite() || !(0.0..=1.0).contains(&ratio) {
            app.err = Some((
                "stats-ratio-bounds".to_owned(),
                format!("scanout_ratio()={ratio} out of [0, 1]"),
            ));
        }
    }
}

pub struct DirectScanoutTest;

impl Test for DirectScanoutTest {
    type State = ();
    type Action = ScanoutAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "direct-scanout".to_owned(),
            description: Some(
                "Direct Scanout single-plane, multi-plane overlay bipartite promotion, hardware cursor, and stats"
                    .to_owned(),
            ),
            max_steps: Some(30),
            bug: None,
            services: None,
            hosts: vec!["scanout".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("scanout", ScanoutHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<ScanoutAction>> {
        let mut out = Vec::new();
        out.push(Choice::exact(ScanoutAction::SetOutput {
            w: 1920,
            h: 1080,
            scale: Some(1.0),
            hw_cursor: true,
            ctm_override: false,
            explicit_sync: true,
        }));
        out.push(Choice::exact(ScanoutAction::SetOutput {
            w: 1920,
            h: 1080,
            scale: Some(1.5),
            hw_cursor: false,
            ctm_override: false,
            explicit_sync: false,
        }));
        out.push(Choice::exact(ScanoutAction::SetOutput {
            w: 0,
            h: 0,
            scale: Some(1.0),
            hw_cursor: true,
            ctm_override: false,
            explicit_sync: true,
        }));
        out.push(Choice::exact(ScanoutAction::SetOutput {
            w: 1920,
            h: 1080,
            scale: None,
            hw_cursor: true,
            ctm_override: true,
            explicit_sync: true,
        }));

        // Candidates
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

        // Blockers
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

    fn act(&self, w: &mut World<'_, ()>, action: ScanoutAction) -> Result<(), Failure> {
        w.send("scanout", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<ScanoutApp>("scanout");
        if let Some((name, msg)) = &app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        Ok(())
    }
}
