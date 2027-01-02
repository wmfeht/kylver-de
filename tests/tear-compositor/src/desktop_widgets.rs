// SPDX-License-Identifier: MIT

mod capture_probe;
mod pool_and_stack;

use kylver_core::{Size, WindowId};
use kylver_gpu::{
    DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XRGB8888, DirectScanoutDecision, OutputScanoutCaps,
    OutputTransform, RetainedDesktopPlane, ScanoutCandidateSurface, ScanoutFormatModifier,
    ScanoutPrimaries, ScanoutTransfer, TearingPolicy, VulkanHostContext, evaluate_direct_scanout,
    union_wire_rect,
};
use kylver_protocol::desktop_widgets::{
    DesktopMeshRecord, DesktopSceneHeader, DesktopSceneRevision, DesktopTrackRecord,
    DesktopWidgetRecord, MeshPointWire, TrackEasingWire, TrackKindWire, TrackPropertyKind,
    WIDGET_FLAG_PRIVATE, WIDGET_FLAG_VISIBLE, WireRect,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DesktopCompAction {
    SampleEmpty,
    SampleStationary,
    SampleHidden,
    SampleFiniteTween { now_ms: u64, reduced_motion: bool },
    SampleHiddenThenReveal,
    SwapDamageMovedBox { dx: f32, dy: f32 },
    SwapDamageMovedMeshPoint { warp: f32 },
    SwapDamageIdentical,
    SwapDamageAddRemoveWidget,
    CheckDirectScanoutBottomLayer,
    CheckPoolBudgetAndScissor,
    CheckPoolGpuLifecycle,
    CheckGroupSkipStack { pushes: Vec<bool>, emit_inner: bool },
    CheckCaptureSkipsPrivateWithoutPoisoning,
}

pub struct DesktopCompApp {
    pub gpu: Option<VulkanHostContext>,
    pub err: Option<(String, String)>,
    pub tween_plane: RetainedDesktopPlane,
    pub tween_last_now_ms: u64,
    pub tween_settled: bool,
    pub tween_completed_once: bool,
    pub pool_reused_ok: bool,
    pub scanout_ok: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct DesktopCompSnap {
    pub has_gpu: bool,
    pub tween_completed_once: bool,
    pub tween_settled: bool,
    pub pool_reused_ok: bool,
    pub scanout_ok: bool,
}

pub struct DesktopCompHost;

fn pt(pos: [f32; 2], rgb: [f32; 3]) -> MeshPointWire {
    MeshPointWire {
        x: pos[0],
        y: pos[1],
        r: rgb[0],
        g: rgb[1],
        b: rgb[2],
        a: 1.0,
    }
}

pub(super) struct MeshSpec {
    slot: u16,
    rect: WireRect,
    mid: [f32; 2],
}

pub(super) struct WidgetSpec {
    slot: u16,
    rect: WireRect,
    private: bool,
}

pub(super) struct TweenSpec {
    slot: u16,
    start_ms: u64,
    duration_ms: u64,
}

pub(super) fn make_mesh(spec: MeshSpec) -> DesktopMeshRecord {
    let MeshSpec { slot, rect, mid } = spec;
    DesktopMeshRecord {
        widget_slot: slot,
        mesh_index: 0,
        rows: 3,
        cols: 3,
        bounds: rect,
        clip_rect: rect,
        clip_radius: 0.0,
        opacity: 1.0,
        points: vec![
            pt([0.0, 0.0], [0.1, 0.2, 0.8]),
            pt([0.5, 0.0], [0.3, 0.2, 0.8]),
            pt([1.0, 0.0], [0.8, 0.2, 0.8]),
            pt([0.0, 0.5], [0.1, 0.5, 0.7]),
            pt(mid, [0.5, 0.6, 0.9]),
            pt([1.0, 0.5], [0.8, 0.5, 0.7]),
            pt([0.0, 1.0], [0.1, 0.9, 0.5]),
            pt([0.5, 1.0], [0.5, 0.9, 0.3]),
            pt([1.0, 1.0], [0.9, 0.7, 0.2]),
        ],
    }
}

pub(super) fn make_widget(spec: WidgetSpec) -> DesktopWidgetRecord {
    let flags = WIDGET_FLAG_VISIBLE | if spec.private { WIDGET_FLAG_PRIVATE } else { 0 };
    DesktopWidgetRecord {
        placement_slot: spec.slot,
        placement_id_hash: u64::from(spec.slot) + 1,
        bounds: spec.rect,
        z_order: 0,
        opacity: 1.0,
        flags,
        draw_range_start: 0,
        draw_range_len: 0,
        clip_depth: 0,
    }
}

pub(super) fn make_tween(spec: TweenSpec) -> DesktopTrackRecord {
    DesktopTrackRecord {
        widget_slot: spec.slot,
        node_key_hash: 11,
        property_kind: TrackPropertyKind::Opacity,
        track_kind: TrackKindWire::Tween,
        start_ms: spec.start_ms,
        duration_ms: spec.duration_ms,
        easing: TrackEasingWire::Linear,
        flags: 0,
        rest_value: 1.0,
        from_value: 0.0,
        target_value: 1.0,
        keyframes: Vec::new(),
    }
}

pub(super) fn make_revision(
    scene_seq: u64,
    widgets: Vec<DesktopWidgetRecord>,
    meshes: Vec<DesktopMeshRecord>,
    tracks: Vec<DesktopTrackRecord>,
) -> DesktopSceneRevision {
    DesktopSceneRevision {
        header: DesktopSceneHeader {
            scene_seq,
            generation: 1,
            resource_epoch: 1,
            widget_count: widgets.len() as u32,
            mesh_count: meshes.len() as u32,
            track_count: tracks.len() as u32,
            draw_range_count: 0,
        },
        widgets,
        meshes,
        tracks,
        draw_ranges: Vec::new(),
    }
}

pub(super) fn default_widget_rev(
    scene_seq: u64,
    rect: WireRect,
    private: bool,
) -> DesktopSceneRevision {
    make_revision(
        scene_seq,
        vec![make_widget(WidgetSpec {
            slot: 0,
            rect,
            private,
        })],
        vec![make_mesh(MeshSpec {
            slot: 0,
            rect,
            mid: [0.5, 0.5],
        })],
        vec![make_tween(TweenSpec {
            slot: 0,
            start_ms: 100,
            duration_ms: 1000,
        })],
    )
}

fn default_tween_plane() -> RetainedDesktopPlane {
    let rect = WireRect::new(20.0, 20.0, 120.0, 120.0);
    RetainedDesktopPlane::from_revision(default_widget_rev(1, rect, false))
        .expect("valid tween plane")
}

impl Host for DesktopCompHost {
    type App = DesktopCompApp;
    type Action = DesktopCompAction;
    type Reply = ();
    type Snap = DesktopCompSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<DesktopCompApp, Failure> {
        Ok(DesktopCompApp {
            gpu: VulkanHostContext::new_headless_fallback().ok(),
            err: None,
            tween_plane: default_tween_plane(),
            tween_last_now_ms: 0,
            tween_settled: false,
            tween_completed_once: false,
            pool_reused_ok: false,
            scanout_ok: false,
        })
    }

    fn act(
        &self,
        app: &mut DesktopCompApp,
        action: DesktopCompAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.err = dispatch_action(app, action).err();
        Ok(())
    }

    fn observe(&self, app: &DesktopCompApp, _ctx: &HostCtx) -> Option<DesktopCompSnap> {
        Some(DesktopCompSnap {
            has_gpu: app.gpu.is_some(),
            tween_completed_once: app.tween_completed_once,
            tween_settled: app.tween_settled,
            pool_reused_ok: app.pool_reused_ok,
            scanout_ok: app.scanout_ok,
        })
    }
}

fn dispatch_action(
    app: &mut DesktopCompApp,
    action: DesktopCompAction,
) -> Result<(), (String, String)> {
    match action {
        DesktopCompAction::SampleEmpty => check_sample_empty(),
        DesktopCompAction::SampleStationary => check_sample_stationary(),
        DesktopCompAction::SampleHidden => check_sample_hidden(),
        DesktopCompAction::SampleFiniteTween {
            now_ms,
            reduced_motion,
        } => check_sample_finite_tween(app, now_ms, reduced_motion),
        DesktopCompAction::SampleHiddenThenReveal => check_hidden_completion_then_reveal(),
        DesktopCompAction::SwapDamageMovedBox { dx, dy } => check_swap_moved_box(dx, dy),
        DesktopCompAction::SwapDamageMovedMeshPoint { warp } => check_swap_moved_mesh(warp),
        DesktopCompAction::SwapDamageIdentical => check_swap_identical(),
        DesktopCompAction::SwapDamageAddRemoveWidget => check_swap_add_remove(),
        DesktopCompAction::CheckDirectScanoutBottomLayer => {
            check_direct_scanout_bottom_layer()?;
            app.scanout_ok = true;
            Ok(())
        }
        DesktopCompAction::CheckPoolBudgetAndScissor => {
            pool_and_stack::check_pool_budget_and_scissor()
        }
        DesktopCompAction::CheckPoolGpuLifecycle => {
            pool_and_stack::check_pool_gpu_lifecycle(app.gpu.as_ref())?;
            app.pool_reused_ok = true;
            Ok(())
        }
        DesktopCompAction::CheckGroupSkipStack { pushes, emit_inner } => {
            pool_and_stack::check_group_skip_stack(&pushes, emit_inner)
        }
        DesktopCompAction::CheckCaptureSkipsPrivateWithoutPoisoning => {
            capture_probe::check_capture_skips_private()
        }
    }
}

fn is_idle_outcome(out: &kylver_gpu::DesktopTrackSampleOutcome) -> bool {
    !out.has_active_tracks && out.damage_rects.is_empty()
}

fn check_sample_empty() -> Result<(), (String, String)> {
    let rev = make_revision(1, Vec::new(), Vec::new(), Vec::new());
    let mut plane =
        RetainedDesktopPlane::from_revision(rev).map_err(|e| ("empty-plane".to_owned(), e.1))?;
    let out = plane.sample_tracks(500, u64::MAX, false);
    if is_idle_outcome(&out) && out.completed_tracks_mask == 0 {
        return Ok(());
    }
    Err((
        "empty-plane-zero-redraw".to_owned(),
        format!("empty plane requested redraw: {out:?}"),
    ))
}

fn check_sample_stationary() -> Result<(), (String, String)> {
    let rect = WireRect::new(0.0, 0.0, 100.0, 100.0);
    let rev = make_revision(
        1,
        vec![make_widget(WidgetSpec {
            slot: 0,
            rect,
            private: false,
        })],
        vec![make_mesh(MeshSpec {
            slot: 0,
            rect,
            mid: [0.5, 0.5],
        })],
        Vec::new(),
    );
    let mut plane = RetainedDesktopPlane::from_revision(rev)
        .map_err(|e| ("stationary-plane".to_owned(), e.1))?;
    let out = plane.sample_tracks(500, 0b1, false);
    if is_idle_outcome(&out) {
        return Ok(());
    }
    Err((
        "stationary-plane-zero-redraw".to_owned(),
        format!("stationary plane requested redraw: {out:?}"),
    ))
}

fn check_sample_hidden() -> Result<(), (String, String)> {
    let mut plane = default_tween_plane();
    let out = plane.sample_tracks(500, 0, false);
    if is_idle_outcome(&out) {
        return Ok(());
    }
    Err((
        "hidden-plane-zero-redraw".to_owned(),
        format!("hidden plane requested redraw: {out:?}"),
    ))
}

fn check_finished_tween(
    app: &mut DesktopCompApp,
    out: &kylver_gpu::DesktopTrackSampleOutcome,
    now_ms: u64,
) -> Result<(), (String, String)> {
    if out.has_active_tracks {
        return Err((
            "completed-tween-not-active".to_owned(),
            format!("tween still active at now_ms={now_ms}"),
        ));
    }
    if (out.completed_tracks_mask & 1) == 0 {
        return Err((
            "completed-tween-sets-bit".to_owned(),
            format!("completion bit missing at now_ms={now_ms}"),
        ));
    }
    if !app.tween_completed_once {
        app.tween_completed_once = true;
        return (!out.damage_rects.is_empty()).then_some(()).ok_or_else(|| {
            (
                "completion-emits-damage-once".to_owned(),
                "missing damage".to_owned(),
            )
        });
    }
    app.tween_settled = true;
    out.damage_rects.is_empty().then_some(()).ok_or_else(|| {
        (
            "settled-tween-no-redirty".to_owned(),
            format!("settled tween re-dirtied at now_ms={now_ms}: {out:?}"),
        )
    })
}

fn check_sample_finite_tween(
    app: &mut DesktopCompApp,
    now_ms: u64,
    reduced_motion: bool,
) -> Result<(), (String, String)> {
    let mono_ms = now_ms.max(app.tween_last_now_ms);
    app.tween_last_now_ms = mono_ms;
    let out = app.tween_plane.sample_tracks(mono_ms, 0b1, reduced_motion);
    if mono_ms >= 1100 || reduced_motion {
        return check_finished_tween(app, &out, mono_ms);
    }
    // Turning reduced_motion back off mid-tween moves the sampled value away from target.
    app.tween_completed_once = false;
    if out.has_active_tracks && !out.damage_rects.is_empty() {
        return Ok(());
    }
    Err((
        "active-tween-needs-redraw".to_owned(),
        format!("active tween missing redraw at now_ms={mono_ms}: {out:?}"),
    ))
}

fn check_hidden_completion_then_reveal() -> Result<(), (String, String)> {
    let mut plane = default_tween_plane();
    let hidden_mid = plane.sample_tracks(500, 0, false);
    let hidden_done = plane.sample_tracks(1200, 0, false);
    if !is_idle_outcome(&hidden_mid) || !is_idle_outcome(&hidden_done) {
        return Err((
            "hidden-zero-redraw".to_owned(),
            format!("hidden sample requested redraw: mid={hidden_mid:?} done={hidden_done:?}"),
        ));
    }
    let reveal = plane.sample_tracks(1300, 0b1, false);
    if (reveal.completed_tracks_mask & 1) == 0 || reveal.damage_rects.is_empty() {
        return Err((
            "reveal-after-hidden-completion-needs-damage".to_owned(),
            format!("reveal missed completion bit or damage: {reveal:?}"),
        ));
    }
    Ok(())
}

fn check_swap_moved_box(dx: f32, dy: f32) -> Result<(), (String, String)> {
    let old_r = WireRect::new(20.0, 30.0, 100.0, 80.0);
    let new_r = WireRect::new(20.0 + dx, 30.0 + dy, 100.0, 80.0);
    let mut plane = RetainedDesktopPlane::from_revision(make_revision(
        1,
        vec![make_widget(WidgetSpec {
            slot: 0,
            rect: old_r,
            private: false,
        })],
        vec![make_mesh(MeshSpec {
            slot: 0,
            rect: old_r,
            mid: [0.5, 0.5],
        })],
        Vec::new(),
    ))
    .map_err(|e| ("swap-init".to_owned(), e.1))?;
    let damage = plane
        .apply_revision(make_revision(
            2,
            vec![make_widget(WidgetSpec {
                slot: 0,
                rect: new_r,
                private: false,
            })],
            vec![make_mesh(MeshSpec {
                slot: 0,
                rect: new_r,
                mid: [0.5, 0.5],
            })],
            Vec::new(),
        ))
        .map_err(|e| ("swap-apply".to_owned(), e.1))?;
    let expected = union_wire_rect(old_r, new_r);
    (damage == [expected]).then_some(()).ok_or_else(|| {
        (
            "swap-union-damage".to_owned(),
            format!("expected [{expected:?}], got {damage:?}"),
        )
    })
}

fn check_swap_moved_mesh(warp: f32) -> Result<(), (String, String)> {
    let rect = WireRect::new(20.0, 30.0, 100.0, 80.0);
    let mut plane = RetainedDesktopPlane::from_revision(make_revision(
        1,
        vec![make_widget(WidgetSpec {
            slot: 0,
            rect,
            private: false,
        })],
        vec![make_mesh(MeshSpec {
            slot: 0,
            rect,
            mid: [0.5, 0.5],
        })],
        Vec::new(),
    ))
    .map_err(|e| ("mesh-init".to_owned(), e.1))?;
    let damage = plane
        .apply_revision(make_revision(
            2,
            vec![make_widget(WidgetSpec {
                slot: 0,
                rect,
                private: false,
            })],
            vec![make_mesh(MeshSpec {
                slot: 0,
                rect,
                mid: [0.5 + warp, 0.5 - warp],
            })],
            Vec::new(),
        ))
        .map_err(|e| ("mesh-apply".to_owned(), e.1))?;
    (damage == [rect]).then_some(()).ok_or_else(|| {
        (
            "unchanged-box-moving-mesh-damage".to_owned(),
            format!("expected [{rect:?}], got {damage:?}"),
        )
    })
}

fn check_swap_identical() -> Result<(), (String, String)> {
    let rect = WireRect::new(20.0, 30.0, 100.0, 80.0);
    let rev = make_revision(
        1,
        vec![make_widget(WidgetSpec {
            slot: 0,
            rect,
            private: false,
        })],
        vec![make_mesh(MeshSpec {
            slot: 0,
            rect,
            mid: [0.5, 0.5],
        })],
        Vec::new(),
    );
    let mut plane = RetainedDesktopPlane::from_revision(rev.clone())
        .map_err(|e| ("id-init".to_owned(), e.1))?;
    let damage = plane
        .apply_revision(rev)
        .map_err(|e| ("id-apply".to_owned(), e.1))?;
    damage.is_empty().then_some(()).ok_or_else(|| {
        (
            "identical-swap-no-damage".to_owned(),
            format!("identical revision produced damage: {damage:?}"),
        )
    })
}

fn check_swap_add_remove() -> Result<(), (String, String)> {
    let r0 = WireRect::new(10.0, 10.0, 60.0, 60.0);
    let r1 = WireRect::new(200.0, 200.0, 80.0, 80.0);
    let w0 = make_widget(WidgetSpec {
        slot: 0,
        rect: r0,
        private: false,
    });
    let m0 = make_mesh(MeshSpec {
        slot: 0,
        rect: r0,
        mid: [0.5, 0.5],
    });
    let w1 = make_widget(WidgetSpec {
        slot: 1,
        rect: r1,
        private: false,
    });
    let m1 = make_mesh(MeshSpec {
        slot: 1,
        rect: r1,
        mid: [0.5, 0.5],
    });
    let mut plane = RetainedDesktopPlane::from_revision(make_revision(
        1,
        vec![w0],
        vec![m0.clone()],
        Vec::new(),
    ))
    .map_err(|e| ("add-init".to_owned(), e.1))?;
    let added = plane
        .apply_revision(make_revision(
            2,
            vec![w0, w1],
            vec![m0.clone(), m1],
            Vec::new(),
        ))
        .map_err(|e| ("add-apply".to_owned(), e.1))?;
    if added != [r1] {
        return Err(("add-widget-damage".to_owned(), format!("got {added:?}")));
    }
    let removed = plane
        .apply_revision(make_revision(3, vec![w0], vec![m0], Vec::new()))
        .map_err(|e| ("remove-apply".to_owned(), e.1))?;
    (removed == [r1]).then_some(()).ok_or_else(|| {
        (
            "remove-widget-damage".to_owned(),
            format!("got {removed:?}"),
        )
    })
}

fn check_direct_scanout_bottom_layer() -> Result<(), (String, String)> {
    let caps = OutputScanoutCaps {
        output_size: Size::new(1920, 1080),
        scale: 1.0,
        transform: OutputTransform::Normal,
        primary_plane_formats: vec![ScanoutFormatModifier::new(
            DRM_FORMAT_XRGB8888,
            DRM_FORMAT_MOD_LINEAR,
        )],
        supports_explicit_sync: true,
        has_hardware_cursor: true,
        has_ctm_color_override: false,
        supports_async_flip: false,
        tearing_policy: TearingPolicy::Off,
        hdr_enabled: false,
        output_transfer: ScanoutTransfer::Sdr,
        output_primaries: ScanoutPrimaries::Rec709,
        has_output_hdr_shader_override: false,
        disallow_overlays_for_capture_tap: false,
    };
    let candidate = ScanoutCandidateSurface {
        window_id: WindowId(1),
        buffer_id: 1,
        rect: caps.output_rect(),
        scale: 1.0,
        rotation: 0.0,
        has_non_uniform_or_3d_transform: false,
        opacity: 1.0,
        is_opaque: true,
        fourcc: DRM_FORMAT_XRGB8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
        buffer_transform: OutputTransform::Normal,
        has_ssd: false,
        has_subsurfaces_or_popups: false,
        has_active_animation_or_crossfade: false,
        requires_explicit_sync: false,
        wants_async_flip: false,
        surface_transfer: ScanoutTransfer::Sdr,
        surface_primaries: ScanoutPrimaries::Rec709,
        surface_range_limited: false,
        has_window_hdr_override: false,
    };
    let decision = evaluate_direct_scanout(&caps, &[candidate], &[]);
    matches!(decision, DirectScanoutDecision::DirectScanout { .. })
        .then_some(())
        .ok_or_else(|| {
            (
                "desktop-preserves-direct-scanout".to_owned(),
                format!("expected DirectScanout, got {decision:?}"),
            )
        })
}

pub struct DesktopWidgetsTest;

impl Test for DesktopWidgetsTest {
    type State = ();
    type Action = DesktopCompAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "desktop-widgets".to_owned(),
            description: Some(
                "RetainedDesktopPlane track pacing, swap damage, direct scanout Bottom layer, IsolatedGroupTargetPool, and GroupDispatchState skip depth"
                    .to_owned(),
            ),
            max_steps: Some(24),
            bug: None,
            services: None,
            hosts: vec!["desktop-comp".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("desktop-comp", DesktopCompHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<DesktopCompAction>> {
        vec![
            Choice::exact(DesktopCompAction::SampleEmpty).weight(2),
            Choice::exact(DesktopCompAction::SampleStationary).weight(2),
            Choice::exact(DesktopCompAction::SampleHidden).weight(2),
            Choice::exact(DesktopCompAction::SampleFiniteTween {
                now_ms: 500,
                reduced_motion: false,
            })
            .weight(3),
            Choice::exact(DesktopCompAction::SampleFiniteTween {
                now_ms: 1200,
                reduced_motion: false,
            })
            .weight(3),
            Choice::exact(DesktopCompAction::SampleFiniteTween {
                now_ms: 1300,
                reduced_motion: false,
            })
            .weight(3),
            Choice::exact(DesktopCompAction::SampleFiniteTween {
                now_ms: 200,
                reduced_motion: true,
            }),
            Choice::exact(DesktopCompAction::SampleHiddenThenReveal).weight(2),
            Choice::exact(DesktopCompAction::SwapDamageMovedBox { dx: 40.0, dy: 20.0 }).weight(2),
            Choice::exact(DesktopCompAction::SwapDamageMovedMeshPoint { warp: 0.15 }).weight(2),
            Choice::exact(DesktopCompAction::SwapDamageIdentical).weight(2),
            Choice::exact(DesktopCompAction::SwapDamageAddRemoveWidget).weight(2),
            Choice::exact(DesktopCompAction::CheckDirectScanoutBottomLayer).weight(2),
            Choice::exact(DesktopCompAction::CheckPoolBudgetAndScissor).weight(2),
            Choice::exact(DesktopCompAction::CheckPoolGpuLifecycle).weight(2),
            Choice::exact(DesktopCompAction::CheckGroupSkipStack {
                pushes: vec![false, true, false],
                emit_inner: true,
            })
            .weight(2),
            Choice::exact(DesktopCompAction::CheckGroupSkipStack {
                pushes: vec![true, false, true],
                emit_inner: true,
            }),
            Choice::exact(DesktopCompAction::CheckCaptureSkipsPrivateWithoutPoisoning),
        ]
    }

    fn act(&self, w: &mut World<'_, ()>, action: DesktopCompAction) -> Result<(), Failure> {
        w.send("desktop-comp", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<DesktopCompApp>("desktop-comp");
        if let Some((name, msg)) = &app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        Ok(())
    }
}
