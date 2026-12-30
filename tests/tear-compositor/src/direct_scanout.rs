// SPDX-License-Identifier: MIT

mod choices;
mod decisions;

use kylver_core::{Rect, Size, WindowId};
use kylver_gpu::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XRGB8888,
    DirectScanoutStats, HardwareCursorCandidate, HardwareCursorCaps, OutputScanoutCaps,
    OutputTransform, OverlayBlocker, OverlayBlockerKind, OverlayPlaneCaps,
    OverlayPromotionCandidate, ScanoutCandidateSurface, ScanoutFormatModifier,
    evaluate_hardware_cursor,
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
        disallow_overlays_for_capture_tap: bool,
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
                hdr_enabled: false,
                output_transfer: kylver_gpu::ScanoutTransfer::Sdr,
                output_primaries: kylver_gpu::ScanoutPrimaries::Rec709,
                has_output_hdr_shader_override: false,
                disallow_overlays_for_capture_tap: false,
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
                disallow_overlays_for_capture_tap,
            } => {
                app.caps.output_size = Size::new(w, h);
                app.caps.scale = scale.unwrap_or(f32::NAN);
                app.caps.has_hardware_cursor = hw_cursor;
                app.caps.has_ctm_color_override = ctm_override;
                app.caps.supports_explicit_sync = explicit_sync;
                app.caps.disallow_overlays_for_capture_tap = disallow_overlays_for_capture_tap;
            }
            ScanoutAction::PushCandidate { .. } => app.push_candidate(action),
            ScanoutAction::ClearCandidates => app.candidates.clear(),
            ScanoutAction::AddBlocker { .. } => app.add_blocker(action),
            ScanoutAction::ClearBlockers => app.blockers.clear(),
            ScanoutAction::AddPromotableOverlay { .. } => app.add_overlay(action),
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
                    let formats = plane_formats(i, heterogeneous);
                    app.overlay_planes.push(OverlayPlaneCaps {
                        plane_index,
                        formats,
                        supports_alpha,
                    });
                }
            }
            ScanoutAction::EvaluateSingleAndRecord => self.evaluate_single(app),
            ScanoutAction::EvaluateMultiAndRecord => self.evaluate_multi(app),
            ScanoutAction::RecordFallback => self.record_fallback(app),
            ScanoutAction::ResetStats => self.reset_stats(app),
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
                app.check_cursor(
                    cursor_caps(max_w, max_h),
                    cursor_candidate((w, h), (hx, hy), visible, argb),
                );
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

impl ScanoutApp {
    fn push_candidate(&mut self, action: ScanoutAction) {
        let ScanoutAction::PushCandidate {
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
        } = action
        else {
            unreachable!()
        };
        let rect = candidate_rect(&self.caps, fullscreen, nan_rect);
        let (fourcc, modifier) = if supported_fmt {
            (DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR)
        } else {
            (u32::from_le_bytes(*b"NV12"), 999)
        };
        if self.candidates.len() >= 4 {
            self.candidates.remove(0);
        }
        self.candidates.push(ScanoutCandidateSurface {
            window_id: WindowId(window_id),
            buffer_id: window_id * 10 + 1,
            rect,
            scale: 1.0,
            rotation: 0.0,
            has_non_uniform_or_3d_transform: false,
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
            surface_transfer: kylver_gpu::ScanoutTransfer::Sdr,
            surface_primaries: kylver_gpu::ScanoutPrimaries::Rec709,
            surface_range_limited: false,
            has_window_hdr_override: false,
        });
    }

    fn add_blocker(&mut self, action: ScanoutAction) {
        let ScanoutAction::AddBlocker {
            kind,
            visible,
            blur_px,
            opacity_u8,
            on_screen,
            zero_sized,
            nan_rect,
        } = action
        else {
            unreachable!()
        };
        let rect = if nan_rect {
            Rect::new(0.0, f32::NAN, 100.0, 40.0)
        } else if zero_sized {
            Rect::new(0.0, 0.0, 0.0, 0.0)
        } else if on_screen {
            Rect::new(20.0, 20.0, 240.0, 80.0)
        } else {
            Rect::new(5000.0, 5000.0, 200.0, 80.0)
        };
        if self.blockers.len() >= 5 {
            self.blockers.remove(0);
        }
        self.blockers.push(OverlayBlocker {
            kind: kind.to_kind(),
            rect,
            visible,
            blur_px,
            opacity_u8,
        });
    }

    fn add_overlay(&mut self, action: ScanoutAction) {
        let ScanoutAction::AddPromotableOverlay {
            panel_id,
            kind,
            blur_px,
            opacity_u8,
            has_dmabuf,
            fmt_idx,
            in_bounds,
        } = action
        else {
            unreachable!()
        };
        let rect = if in_bounds {
            Rect::new(20.0, 20.0, 240.0, 80.0)
        } else {
            Rect::new(-10.0, 20.0, 240.0, 80.0)
        };
        if self.promotable.len() >= 4 {
            self.promotable.remove(0);
        }
        self.promotable.push(OverlayPromotionCandidate {
            panel_id,
            kind: kind.to_kind(),
            rect,
            blur_px,
            opacity_u8,
            format: fmt_by_idx(fmt_idx),
            has_dmabuf,
        });
    }

    fn check_cursor(&mut self, caps: HardwareCursorCaps, cand: HardwareCursorCandidate) {
        let ok = evaluate_hardware_cursor(&caps, &cand);
        let expected = cand.visible
            && cand.is_argb8888
            && cursor_fits(&cand, &caps)
            && hotspot_in_bounds(&cand);
        if ok != expected {
            self.err = Some((
                "hw-cursor-spec".to_owned(),
                format!("evaluate_hardware_cursor({caps:?}, {cand:?}) = {ok}, expected {expected}"),
            ));
        }
    }
}

fn plane_formats(i: usize, heterogeneous: bool) -> Vec<ScanoutFormatModifier> {
    if heterogeneous && i == 0 {
        vec![fmt_by_idx(0), fmt_by_idx(1)]
    } else if heterogeneous && i == 1 {
        vec![fmt_by_idx(0)]
    } else {
        vec![fmt_by_idx(0), fmt_by_idx(1), fmt_by_idx(2)]
    }
}

fn cursor_fits(cand: &HardwareCursorCandidate, caps: &HardwareCursorCaps) -> bool {
    let (max_w, max_h) = (caps.max_width, caps.max_height);
    let (w, h) = (cand.width, cand.height);
    max_w > 0 && max_h > 0 && w >= 1 && w <= max_w && h >= 1 && h <= max_h
}

fn hotspot_in_bounds(cand: &HardwareCursorCandidate) -> bool {
    let (w, h) = (cand.width, cand.height);
    let (hx, hy) = (cand.hotspot_x, cand.hotspot_y);
    hx >= 0 && hy >= 0 && (hx as u64) < u64::from(w) && (hy as u64) < u64::from(h)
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
        choices::all()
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

fn cursor_caps(max_w: u32, max_h: u32) -> HardwareCursorCaps {
    HardwareCursorCaps {
        max_width: max_w,
        max_height: max_h,
        supports_argb8888: true,
    }
}

fn cursor_candidate(
    (w, h): (u32, u32),
    (hx, hy): (i32, i32),
    visible: bool,
    argb: bool,
) -> HardwareCursorCandidate {
    HardwareCursorCandidate {
        width: w,
        height: h,
        hotspot_x: hx,
        hotspot_y: hy,
        x: 100,
        y: 100,
        visible,
        is_argb8888: argb,
    }
}
