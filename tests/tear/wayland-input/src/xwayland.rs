// SPDX-License-Identifier: MIT

mod engine;
mod selection_oracle;
mod space_oracle;
mod supervisor_oracle;

use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use engine::XWaylandBridgeApp;
use kylver_tear_support::LocalBox;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScaleModeChoice {
    Native,
    Auto,
    Unscaled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TargetChoice {
    Clipboard,
    Primary,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum XWaylandAction {
    AddOutput {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        scale_120: u32,
        transform: u8,
    },
    RemoveExtraOutput,
    ReconfigurePrimary {
        width: u32,
        height: u32,
        scale_120: u32,
        transform: u8,
    },
    SetScaleMode(ScaleModeChoice),
    CheckLiveSelectionBridge,
    CheckTopologySpecs {
        preset: u8,
    },
    CheckScaleMath {
        scale_120: u32,
    },
    CheckHelpers,
    SelectionRecordWayland {
        target: TargetChoice,
        empty: bool,
        advertised: bool,
    },
    SelectionRecordX11 {
        target: TargetChoice,
    },
    SelectionClear {
        target: TargetChoice,
    },
    SelectionClearAll,
    SelectionDisconnectXWayland,
    SelectionMarkAdvertised {
        target: TargetChoice,
    },
    SupervisorReady,
    SupervisorHealthyTick,
    SupervisorCrash,
    SupervisorAdvanceMs {
        ms: u64,
    },
    SupervisorRespawnIfDue,
    SupervisorShutdown,
    SupervisorReset {
        max_restarts: usize,
    },
}

#[derive(Clone, Debug, Serialize)]
pub struct XWaylandSnap {
    pub output_count: usize,
    pub native_mode: bool,
    pub has_clip_tracked: bool,
    pub has_primary_tracked: bool,
    pub supervisor_status: String,
    pub supervisor_restarts: u32,
}

pub struct XWaylandBridgeHost;

impl Host for XWaylandBridgeHost {
    type App = LocalBox<XWaylandBridgeApp>;
    type Action = XWaylandAction;
    type Reply = ();
    type Snap = XWaylandSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<Self::App, Failure> {
        LocalBox::new(XWaylandBridgeApp::open)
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

pub struct XWaylandBridgeTest;

impl Test for XWaylandBridgeTest {
    type State = ();
    type Action = XWaylandAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "xwayland-bridge".to_owned(),
            description: Some(
                "XWaylandOutputSpace fractional-scale coordinates, XWaylandSelectionBridge anti-loop, and XWaylandSupervisor backoff/circuit-breaker"
                    .to_owned(),
            ),
            max_steps: Some(40),
            bug: None,
            services: None,
            hosts: vec!["xw".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("xw", XWaylandBridgeHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<XWaylandAction>> {
        let mut out = Vec::new();
        append_output_choices(&mut out);
        append_selection_choices(&mut out);
        append_supervisor_choices(&mut out);
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: XWaylandAction) -> Result<(), Failure> {
        w.send("xw", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w
            .app::<LocalBox<XWaylandBridgeApp>>("xw")
            .exec(|inner| inner.err.clone());
        if let Some(failure) = err {
            return Err(failure);
        }
        Ok(())
    }
}

fn append_output_choices(out: &mut Vec<Choice<XWaylandAction>>) {
    for (x, y, w, h, s, t) in [
        (1920, 0, 3840, 2160, 180, 0),
        (-1920, -200, 2560, 1440, 150, 0),
        (0, -1080, 1920, 1080, 120, 1),
        (1920, 1080, 3840, 2160, 240, 3),
        (-1000, 500, 2560, 1600, 210, 2),
    ] {
        out.push(
            Choice::exact(XWaylandAction::AddOutput {
                x,
                y,
                width: w,
                height: h,
                scale_120: s,
                transform: t,
            })
            .weight(2),
        );
    }
    out.push(Choice::exact(XWaylandAction::RemoveExtraOutput).weight(2));
    for (w, h, s, t) in [
        (2560, 1440, 150, 0),
        (3840, 2160, 210, 1),
        (1920, 1080, 120, 0),
        (1920, 1200, 180, 3),
    ] {
        out.push(Choice::exact(XWaylandAction::ReconfigurePrimary {
            width: w,
            height: h,
            scale_120: s,
            transform: t,
        }));
    }
    for mode in [
        ScaleModeChoice::Native,
        ScaleModeChoice::Auto,
        ScaleModeChoice::Unscaled,
    ] {
        out.push(Choice::exact(XWaylandAction::SetScaleMode(mode)).weight(2));
    }
    out.push(Choice::exact(XWaylandAction::CheckLiveSelectionBridge).weight(2));
    for preset in 0..=4 {
        out.push(Choice::exact(XWaylandAction::CheckTopologySpecs { preset }).weight(2));
    }
    for scale_120 in [0, 60, 120, 150, 180, 210, 240, 360, 480, 600] {
        out.push(Choice::exact(XWaylandAction::CheckScaleMath { scale_120 }));
    }
    out.push(Choice::exact(XWaylandAction::CheckHelpers));
}

fn append_selection_choices(out: &mut Vec<Choice<XWaylandAction>>) {
    for target in [TargetChoice::Clipboard, TargetChoice::Primary] {
        for empty in [false, true] {
            for advertised in [false, true] {
                out.push(Choice::exact(XWaylandAction::SelectionRecordWayland {
                    target,
                    empty,
                    advertised,
                }));
            }
        }
        out.push(Choice::exact(XWaylandAction::SelectionRecordX11 { target }).weight(2));
        out.push(Choice::exact(XWaylandAction::SelectionClear { target }));
        out.push(Choice::exact(XWaylandAction::SelectionMarkAdvertised {
            target,
        }));
    }
    out.push(Choice::exact(XWaylandAction::SelectionClearAll));
    out.push(Choice::exact(XWaylandAction::SelectionDisconnectXWayland).weight(2));
}

fn append_supervisor_choices(out: &mut Vec<Choice<XWaylandAction>>) {
    out.push(Choice::exact(XWaylandAction::SupervisorReady).weight(3));
    out.push(Choice::exact(XWaylandAction::SupervisorHealthyTick).weight(2));
    out.push(Choice::exact(XWaylandAction::SupervisorCrash).weight(4));
    for ms in [200, 600, 2500, 11_000, 31_000] {
        out.push(Choice::exact(XWaylandAction::SupervisorAdvanceMs { ms }).weight(2));
    }
    out.push(Choice::exact(XWaylandAction::SupervisorRespawnIfDue).weight(3));
    out.push(Choice::exact(XWaylandAction::SupervisorShutdown));
    out.push(Choice::exact(XWaylandAction::SupervisorReset { max_restarts: 3 }).weight(2));
    out.push(Choice::exact(XWaylandAction::SupervisorReset {
        max_restarts: 0,
    }));
}
