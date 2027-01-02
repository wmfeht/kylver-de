// SPDX-License-Identifier: MIT

mod client;
mod engine;
mod probes;

use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use engine::PointerWarpApp;
use kylver_tear_support::LocalBox;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientKind {
    A,
    B,
    Sandbox,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SurfaceTarget {
    WinA,
    SubA,
    PopupA,
    SiblingA,
    WinB,
    SandboxWin,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CoordKind {
    Inside,
    Zero,
    MaxFixed,
    Negative,
    AtWidth,
    OutsideInputRegion,
    OccludedByB,
    OverSubA,
    OutputEdge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SerialKind {
    Enter,
    Zero,
    Wrong,
    Button,
    Keyboard,
    Stale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FocusTargetKind {
    WinA,
    SubA,
    PopupA,
    WinB,
    SandboxWin,
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WarpProbeKind {
    GlobalAndManagerDestroy,
    SerialValidation,
    OwnershipAndFocus,
    BoundsFixedInputRegionAndUnmapped,
    OccludedPoints,
    PopupsAndLayerSurfaces,
    MultiMonitorScaledTransformedAndPose,
    PointerConstraints,
    InputOwnerGatingAndSideEffects,
    DisconnectCleanupAndRapidWarps,
    PoseCornerPrecisionF64,
    ConfinedFloatingSsdInsets,
    InputRegionRoundingAndNullBufferRoot,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum WarpAction {
    Focus {
        target: FocusTargetKind,
    },
    Warp {
        caller: ClientKind,
        surface: SurfaceTarget,
        coord: CoordKind,
        serial: SerialKind,
    },
    TogglePopupA,
    ToggleOverlapB,
    ToggleInputRegionA,
    ToggleEdgePositionA,
    ToggleMultiMonitorSeamA,
    ToggleLockA,
    ToggleConfineA {
        with_region: bool,
    },
    ToggleImplicitGrab,
    ToggleShortcutInhibit,
    ToggleOverview,
    ToggleCompositorGrab,
    ToggleDndGrab,
    ToggleSessionLock,
    TogglePortalInputCapture,
    ArmIdleCheck,
    PressKeyForSerial,
    PressButtonForSerial,
    RunProbe {
        kind: WarpProbeKind,
    },
}

#[derive(Clone, Debug, Serialize)]
pub struct PointerWarpSnap {
    pub pointer_x: i32,
    pub pointer_y: i32,
    pub has_focus: bool,
    pub pointer_grabbed: bool,
    pub locked_constraint: bool,
    pub confined_constraint: bool,
    pub overlap_b: bool,
    pub edge_a: bool,
    pub seam_a: bool,
    pub overview_active: bool,
    pub session_locked: bool,
    pub dnd_active: bool,
    pub compositor_grab: bool,
    pub input_capture_active: bool,
    pub shortcut_inhibited: bool,
}

pub struct PointerWarpHost;

impl Host for PointerWarpHost {
    type App = LocalBox<PointerWarpApp>;
    type Action = WarpAction;
    type Reply = ();
    type Snap = PointerWarpSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<Self::App, Failure> {
        LocalBox::new(PointerWarpApp::open)
    }

    fn act(
        &self,
        app: &mut Self::App,
        action: Self::Action,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| inner.step(action));
        Ok(())
    }

    fn observe(&self, app: &Self::App, _ctx: &HostCtx) -> Option<Self::Snap> {
        Some(app.exec(|inner| inner.snapshot()))
    }
}

pub struct PointerWarpTest;

impl Test for PointerWarpTest {
    type State = ();
    type Action = WarpAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "wayland-pointer-warp".to_owned(),
            description: Some(
                "Real Wayland wire clients (regular + wp_security_context_v1 sandboxed) exercising wp_pointer_warp_v1 serial validation, focus/ownership checks, subsurface/popup/layer geometry, occlusion safety, multi-monitor scaled/transformed clamping, pointer constraints, input-owner gating, side-effect invariants, and disconnect cleanup"
                    .to_owned(),
            ),
            max_steps: Some(48),
            bug: None,
            services: None,
            hosts: vec!["warp".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("warp", PointerWarpHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<WarpAction>> {
        let mut out = Vec::new();
        for target in [
            FocusTargetKind::WinA,
            FocusTargetKind::SubA,
            FocusTargetKind::PopupA,
            FocusTargetKind::WinB,
            FocusTargetKind::SandboxWin,
            FocusTargetKind::Empty,
        ] {
            out.push(Choice::exact(WarpAction::Focus { target }).weight(3));
        }
        for (surface, coord, serial, caller) in [
            (
                SurfaceTarget::WinA,
                CoordKind::Inside,
                SerialKind::Enter,
                ClientKind::A,
            ),
            (
                SurfaceTarget::WinA,
                CoordKind::Zero,
                SerialKind::Enter,
                ClientKind::A,
            ),
            (
                SurfaceTarget::WinA,
                CoordKind::MaxFixed,
                SerialKind::Enter,
                ClientKind::A,
            ),
            (
                SurfaceTarget::WinA,
                CoordKind::Negative,
                SerialKind::Enter,
                ClientKind::A,
            ),
            (
                SurfaceTarget::WinA,
                CoordKind::AtWidth,
                SerialKind::Enter,
                ClientKind::A,
            ),
            (
                SurfaceTarget::WinA,
                CoordKind::OutsideInputRegion,
                SerialKind::Enter,
                ClientKind::A,
            ),
            (
                SurfaceTarget::WinA,
                CoordKind::OccludedByB,
                SerialKind::Enter,
                ClientKind::A,
            ),
            (
                SurfaceTarget::WinA,
                CoordKind::OverSubA,
                SerialKind::Enter,
                ClientKind::A,
            ),
            (
                SurfaceTarget::WinA,
                CoordKind::OutputEdge,
                SerialKind::Enter,
                ClientKind::A,
            ),
            (
                SurfaceTarget::SubA,
                CoordKind::Inside,
                SerialKind::Enter,
                ClientKind::A,
            ),
            (
                SurfaceTarget::SubA,
                CoordKind::Zero,
                SerialKind::Enter,
                ClientKind::A,
            ),
            (
                SurfaceTarget::SubA,
                CoordKind::AtWidth,
                SerialKind::Enter,
                ClientKind::A,
            ),
            (
                SurfaceTarget::PopupA,
                CoordKind::Inside,
                SerialKind::Enter,
                ClientKind::A,
            ),
            (
                SurfaceTarget::SiblingA,
                CoordKind::Inside,
                SerialKind::Enter,
                ClientKind::A,
            ),
            (
                SurfaceTarget::WinA,
                CoordKind::Inside,
                SerialKind::Zero,
                ClientKind::A,
            ),
            (
                SurfaceTarget::WinA,
                CoordKind::Inside,
                SerialKind::Wrong,
                ClientKind::A,
            ),
            (
                SurfaceTarget::WinA,
                CoordKind::Inside,
                SerialKind::Button,
                ClientKind::A,
            ),
            (
                SurfaceTarget::WinA,
                CoordKind::Inside,
                SerialKind::Keyboard,
                ClientKind::A,
            ),
            (
                SurfaceTarget::WinA,
                CoordKind::Inside,
                SerialKind::Stale,
                ClientKind::A,
            ),
            (
                SurfaceTarget::WinB,
                CoordKind::Inside,
                SerialKind::Enter,
                ClientKind::B,
            ),
            (
                SurfaceTarget::WinA,
                CoordKind::Inside,
                SerialKind::Enter,
                ClientKind::B,
            ),
            (
                SurfaceTarget::SandboxWin,
                CoordKind::Inside,
                SerialKind::Enter,
                ClientKind::Sandbox,
            ),
            (
                SurfaceTarget::WinA,
                CoordKind::Inside,
                SerialKind::Enter,
                ClientKind::Sandbox,
            ),
        ] {
            out.push(
                Choice::exact(WarpAction::Warp {
                    caller,
                    surface,
                    coord,
                    serial,
                })
                .weight(4),
            );
        }
        out.push(Choice::exact(WarpAction::TogglePopupA).weight(2));
        out.push(Choice::exact(WarpAction::ToggleOverlapB).weight(3));
        out.push(Choice::exact(WarpAction::ToggleInputRegionA).weight(2));
        out.push(Choice::exact(WarpAction::ToggleEdgePositionA).weight(3));
        out.push(Choice::exact(WarpAction::ToggleMultiMonitorSeamA).weight(2));
        out.push(Choice::exact(WarpAction::ToggleLockA).weight(2));
        out.push(Choice::exact(WarpAction::ToggleConfineA { with_region: true }).weight(2));
        out.push(Choice::exact(WarpAction::ToggleConfineA { with_region: false }).weight(2));
        out.push(Choice::exact(WarpAction::ToggleImplicitGrab).weight(2));
        out.push(Choice::exact(WarpAction::ToggleShortcutInhibit).weight(2));
        out.push(Choice::exact(WarpAction::ToggleOverview).weight(2));
        out.push(Choice::exact(WarpAction::ToggleCompositorGrab).weight(2));
        out.push(Choice::exact(WarpAction::ToggleDndGrab).weight(2));
        out.push(Choice::exact(WarpAction::ToggleSessionLock).weight(2));
        out.push(Choice::exact(WarpAction::TogglePortalInputCapture).weight(2));
        out.push(Choice::exact(WarpAction::ArmIdleCheck).weight(1));
        out.push(Choice::exact(WarpAction::PressKeyForSerial).weight(2));
        out.push(Choice::exact(WarpAction::PressButtonForSerial).weight(2));
        for kind in [
            WarpProbeKind::GlobalAndManagerDestroy,
            WarpProbeKind::SerialValidation,
            WarpProbeKind::OwnershipAndFocus,
            WarpProbeKind::BoundsFixedInputRegionAndUnmapped,
            WarpProbeKind::OccludedPoints,
            WarpProbeKind::PopupsAndLayerSurfaces,
            WarpProbeKind::MultiMonitorScaledTransformedAndPose,
            WarpProbeKind::PointerConstraints,
            WarpProbeKind::InputOwnerGatingAndSideEffects,
            WarpProbeKind::DisconnectCleanupAndRapidWarps,
            WarpProbeKind::PoseCornerPrecisionF64,
            WarpProbeKind::ConfinedFloatingSsdInsets,
            WarpProbeKind::InputRegionRoundingAndNullBufferRoot,
        ] {
            out.push(Choice::exact(WarpAction::RunProbe { kind }).weight(1));
        }
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: WarpAction) -> Result<(), Failure> {
        w.send("warp", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w
            .app::<LocalBox<PointerWarpApp>>("warp")
            .exec(|inner| inner.err.clone());
        if let Some(failure) = err {
            return Err(failure);
        }
        Ok(())
    }
}
