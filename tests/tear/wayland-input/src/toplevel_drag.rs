// SPDX-License-Identifier: MIT

mod client;
mod engine;
mod probes;

use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use engine::ToplevelDragApp;
use kylver_tear_support::LocalBox;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DragOriginKind {
    Tiled,
    Floating,
    Maximized,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OffsetKind {
    Positive,
    Zero,
    Negative,
    Large,
}

impl OffsetKind {
    pub fn coords(self) -> (i32, i32) {
        match self {
            Self::Positive => (60, 24),
            Self::Zero => (0, 0),
            Self::Negative => (-18, -12),
            Self::Large => (220, 140),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MoveTarget {
    Output1Center,
    Output1LeftEdge,
    SeamStraddle,
    Output2Center,
    Output2FarCorner,
    OverDropTarget,
}

impl MoveTarget {
    pub fn coords(self) -> (f64, f64) {
        match self {
            Self::Output1Center => (420.0, 260.0),
            Self::Output1LeftEdge => (12.0, 18.0),
            Self::SeamStraddle => (1290.0, 240.0),
            Self::Output2Center => (1760.0, 310.0),
            Self::Output2FarCorner => (2548.0, 705.0),
            Self::OverDropTarget => (220.0, 220.0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProbeKind {
    GlobalAndManagerDestroy,
    InvalidSourceAllFour,
    InvalidSourceAfterManagerDestroy,
    ToplevelAttachedAllCases,
    OngoingDragAndPendingDestroy,
    SourceDestroyMidDrag,
    DisconnectSourceFirstAndDragFirst,
    PopupSeamAndHitExclusion,
    PortalInputCaptureExclusion,
    DataControlCoexistence,
    TouchCancelDuringDrag,
    MaximizedAndTagRuleRestore,
    OverlappingStartDrag,
    TouchDragCancelOverAcceptingTarget,
    TouchOriginDestroyMidDrag,
    StashedAndFullscreenGuarded,
    CrossOutputFocusValid,
    MaximizedFloatingPreRectRestore,
    HotkeyMidDragExcludesDraggedWindow,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DragAction {
    StartPreAttachedMapped {
        origin: DragOriginKind,
        offset: OffsetKind,
        csd_geom: bool,
        with_popup: bool,
    },
    StartPreAttachedUnmapped {
        offset: OffsetKind,
        csd_geom: bool,
    },
    StartEmptyThenTearOff {
        offset: OffsetKind,
        csd_geom: bool,
    },
    StartTouchDrag {
        origin: DragOriginKind,
        offset: OffsetKind,
    },
    MapPendingTearOff {
        resize: bool,
    },
    ResizeAttachedWindow,
    MoveActiveDrag {
        target: MoveTarget,
    },
    AttachNewSurfaceMidDrag {
        offset: OffsetKind,
    },
    UnmapAttachedSurface,
    DestroyAttachedToplevel,
    ReleaseDrop {
        target_accepts: bool,
        target_absorbs: bool,
    },
    CancelViaApi,
    CancelViaEscape,
    TouchCancelActive,
    ToggleOverview,
    ExtLock,
    ExtUnlock,
    SessionPauseReset,
    ApplyTagRuleToLastDropped {
        centered: bool,
    },
    DestroyDataSourceMidDrag,
    SetClipboardViaWlrDuringDrag,
    SandboxedDragRoundtrip,
    RunProbe {
        kind: ProbeKind,
    },
}

#[derive(Clone, Debug, Serialize)]
pub struct ToplevelDragSnap {
    pub dnd_active: bool,
    pub has_active_drag: bool,
    pub active_dragged_window: Option<u64>,
    pub pointer_grabbed: bool,
    pub touch_grabbed: bool,
    pub overview_active: bool,
    pub locked: bool,
    pub user_override_count: usize,
    pub window_count: usize,
}

pub struct ToplevelDragHost;

impl Host for ToplevelDragHost {
    type App = LocalBox<ToplevelDragApp>;
    type Action = DragAction;
    type Reply = ();
    type Snap = ToplevelDragSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<Self::App, Failure> {
        LocalBox::new(ToplevelDragApp::open)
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

pub struct ToplevelDragTest;

impl Test for ToplevelDragTest {
    type State = ();
    type Action = DragAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "wayland-toplevel-drag".to_owned(),
            description: Some(
                "Real Wayland wire clients (regular + wp_security_context_v1 sandboxed) exercising xdg-toplevel-drag-v1 lifecycle, geometry offsets, multi-monitor seam straddling, popup hit exclusion, tag rule UserOverride, cancel/lock/overview/input-capture/data-control interactions, touch drags, disconnect cleanup, and all protocol errors"
                    .to_owned(),
            ),
            max_steps: Some(48),
            bug: None,
            services: None,
            hosts: vec!["drag".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("drag", ToplevelDragHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<DragAction>> {
        let mut out = Vec::new();
        for origin in [
            DragOriginKind::Tiled,
            DragOriginKind::Floating,
            DragOriginKind::Maximized,
        ] {
            for offset in [OffsetKind::Positive, OffsetKind::Zero, OffsetKind::Negative] {
                out.push(
                    Choice::exact(DragAction::StartPreAttachedMapped {
                        origin,
                        offset,
                        csd_geom: origin != DragOriginKind::Maximized,
                        with_popup: origin == DragOriginKind::Floating
                            && offset == OffsetKind::Positive,
                    })
                    .weight(2),
                );
            }
        }
        out.push(
            Choice::exact(DragAction::StartPreAttachedUnmapped {
                offset: OffsetKind::Positive,
                csd_geom: true,
            })
            .weight(2),
        );
        for offset in [
            OffsetKind::Positive,
            OffsetKind::Negative,
            OffsetKind::Large,
        ] {
            out.push(
                Choice::exact(DragAction::StartEmptyThenTearOff {
                    offset,
                    csd_geom: true,
                })
                .weight(3),
            );
        }
        out.push(
            Choice::exact(DragAction::StartTouchDrag {
                origin: DragOriginKind::Tiled,
                offset: OffsetKind::Positive,
            })
            .weight(3),
        );
        out.push(
            Choice::exact(DragAction::StartTouchDrag {
                origin: DragOriginKind::Floating,
                offset: OffsetKind::Negative,
            })
            .weight(2),
        );
        out.push(Choice::exact(DragAction::MapPendingTearOff { resize: false }).weight(4));
        out.push(Choice::exact(DragAction::MapPendingTearOff { resize: true }).weight(4));
        out.push(Choice::exact(DragAction::ResizeAttachedWindow).weight(3));
        for target in [
            MoveTarget::Output1Center,
            MoveTarget::Output1LeftEdge,
            MoveTarget::SeamStraddle,
            MoveTarget::Output2Center,
            MoveTarget::Output2FarCorner,
            MoveTarget::OverDropTarget,
        ] {
            out.push(Choice::exact(DragAction::MoveActiveDrag { target }).weight(4));
        }
        out.push(
            Choice::exact(DragAction::AttachNewSurfaceMidDrag {
                offset: OffsetKind::Positive,
            })
            .weight(3),
        );
        out.push(Choice::exact(DragAction::UnmapAttachedSurface).weight(3));
        out.push(Choice::exact(DragAction::DestroyAttachedToplevel).weight(3));
        out.push(
            Choice::exact(DragAction::ReleaseDrop {
                target_accepts: false,
                target_absorbs: false,
            })
            .weight(4),
        );
        out.push(
            Choice::exact(DragAction::ReleaseDrop {
                target_accepts: true,
                target_absorbs: true,
            })
            .weight(3),
        );
        out.push(
            Choice::exact(DragAction::ReleaseDrop {
                target_accepts: true,
                target_absorbs: false,
            })
            .weight(2),
        );
        out.push(Choice::exact(DragAction::CancelViaApi).weight(3));
        out.push(Choice::exact(DragAction::CancelViaEscape).weight(3));
        out.push(Choice::exact(DragAction::TouchCancelActive).weight(3));
        out.push(Choice::exact(DragAction::ToggleOverview).weight(2));
        out.push(Choice::exact(DragAction::ExtLock).weight(2));
        out.push(Choice::exact(DragAction::ExtUnlock).weight(2));
        out.push(Choice::exact(DragAction::SessionPauseReset).weight(2));
        out.push(
            Choice::exact(DragAction::ApplyTagRuleToLastDropped { centered: false }).weight(3),
        );
        out.push(Choice::exact(DragAction::ApplyTagRuleToLastDropped { centered: true }).weight(2));
        out.push(Choice::exact(DragAction::DestroyDataSourceMidDrag).weight(2));
        out.push(Choice::exact(DragAction::SetClipboardViaWlrDuringDrag).weight(2));
        out.push(Choice::exact(DragAction::SandboxedDragRoundtrip).weight(2));
        for kind in [
            ProbeKind::GlobalAndManagerDestroy,
            ProbeKind::InvalidSourceAllFour,
            ProbeKind::InvalidSourceAfterManagerDestroy,
            ProbeKind::ToplevelAttachedAllCases,
            ProbeKind::OngoingDragAndPendingDestroy,
            ProbeKind::SourceDestroyMidDrag,
            ProbeKind::DisconnectSourceFirstAndDragFirst,
            ProbeKind::PopupSeamAndHitExclusion,
            ProbeKind::PortalInputCaptureExclusion,
            ProbeKind::DataControlCoexistence,
            ProbeKind::TouchCancelDuringDrag,
            ProbeKind::MaximizedAndTagRuleRestore,
            ProbeKind::OverlappingStartDrag,
            ProbeKind::TouchDragCancelOverAcceptingTarget,
            ProbeKind::TouchOriginDestroyMidDrag,
            ProbeKind::StashedAndFullscreenGuarded,
            ProbeKind::CrossOutputFocusValid,
            ProbeKind::MaximizedFloatingPreRectRestore,
            ProbeKind::HotkeyMidDragExcludesDraggedWindow,
        ] {
            out.push(Choice::exact(DragAction::RunProbe { kind }).weight(1));
        }
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: DragAction) -> Result<(), Failure> {
        w.send("drag", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w
            .app::<LocalBox<ToplevelDragApp>>("drag")
            .exec(|inner| inner.err.clone());
        if let Some(failure) = err {
            return Err(failure);
        }
        Ok(())
    }
}
