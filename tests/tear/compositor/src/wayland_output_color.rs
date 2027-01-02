// SPDX-License-Identifier: MIT

mod choices;
mod color;
mod gamma;
mod output_mgmt;
pub(crate) mod wire;

use kylver_compositor::state::KylverState;
use kylver_core::OutputId;
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_server::Display;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use crate::local_box::LocalBox;

use color::{ColorHarness, FrogPreset, IccKind, ParametricKind};
use gamma::GammaHarness;
use output_mgmt::{OutputMgmtHarness, WlrConfigScenario};
use wire::{OutputRef, WireServer};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputTarget {
    Dp1,
    Hdmi1,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum OutputColorAction {
    WlrConfig(WlrConfigScenario),
    ToggleHotplugDp2,
    GammaAcquire { peer: usize, target: OutputTarget },
    GammaUploadValid { peer: usize, target: OutputTarget },
    GammaProbeInvalidSize { target: OutputTarget },
    GammaRelease { peer: usize, target: OutputTarget },
    GammaDisconnectPeer { peer: usize },
    SetNightLight { enabled: bool, kelvin: u32 },
    SetOutputHdr { target: OutputTarget, enabled: bool },
    ColorParametric(ParametricKind),
    ColorIcc(IccKind),
    ColorQueryOutput { target: OutputTarget },
    ColorFrog(FrogPreset),
    ColorDestroySurface,
    ColorReconnectClient,
}

pub struct OutputColorApp {
    display: Display<KylverState>,
    state: KylverState,
    dp1_id: OutputId,
    hdmi_id: OutputId,
    mgmt: OutputMgmtHarness,
    gamma: GammaHarness,
    color: ColorHarness,
    err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct OutputColorSnap {
    wlr_serial: u32,
    wlr_live_heads: usize,
    dp1_gamma_owned: bool,
    hdmi_gamma_owned: bool,
    color_ready_count: usize,
    frog_events: usize,
}

impl OutputColorApp {
    fn open() -> Result<Self, Failure> {
        let (mut display, mut state, dp1_id, hdmi_id) =
            wire::create_compositor().map_err(|e| Failure::assert("open-compositor", e))?;
        let (mgmt, gamma, color) = {
            let mut srv = WireServer {
                display: &mut display,
                state: &mut state,
            };
            let mgmt = OutputMgmtHarness::connect(&mut srv)
                .map_err(|e| Failure::assert("open-wlr-mgmt", e))?;
            let gamma =
                GammaHarness::connect(&mut srv).map_err(|e| Failure::assert("open-gamma", e))?;
            let color =
                ColorHarness::connect(&mut srv).map_err(|e| Failure::assert("open-color", e))?;
            (mgmt, gamma, color)
        };
        Ok(Self {
            display,
            state,
            dp1_id,
            hdmi_id,
            mgmt,
            gamma,
            color,
            err: None,
        })
    }

    fn resolve(&self, target: OutputTarget) -> OutputRef {
        match target {
            OutputTarget::Dp1 => OutputRef {
                id: self.dp1_id,
                name: "DP-1",
            },
            OutputTarget::Hdmi1 => OutputRef {
                id: self.hdmi_id,
                name: "HDMI-A-1",
            },
        }
    }

    fn step(&mut self, action: OutputColorAction) {
        self.err = None;
        let res = match action {
            OutputColorAction::WlrConfig(_) | OutputColorAction::ToggleHotplugDp2 => {
                self.step_wlr(action)
            }
            OutputColorAction::ColorParametric(_)
            | OutputColorAction::ColorIcc(_)
            | OutputColorAction::ColorQueryOutput { .. }
            | OutputColorAction::ColorFrog(_)
            | OutputColorAction::ColorDestroySurface
            | OutputColorAction::ColorReconnectClient => self.step_color(action),
            _ => self.step_gamma(action),
        };
        if let Err(err) = res {
            self.err = Some(err);
        }
    }

    fn step_wlr(&mut self, action: OutputColorAction) -> Result<(), (String, String)> {
        let mut srv = WireServer {
            display: &mut self.display,
            state: &mut self.state,
        };
        let res = match action {
            OutputColorAction::WlrConfig(sc) => self.mgmt.run_scenario(&mut srv, sc),
            OutputColorAction::ToggleHotplugDp2 => self.mgmt.toggle_hotplug_dp2(&mut srv),
            _ => unreachable!(),
        };
        self.gamma.pump_all(&mut srv);
        self.color.pump(&mut srv);
        res
    }

    fn step_gamma(&mut self, action: OutputColorAction) -> Result<(), (String, String)> {
        let dp1 = self.dp1_id;
        let hdmi = self.hdmi_id;
        let resolve = |t| match t {
            OutputTarget::Dp1 => OutputRef {
                id: dp1,
                name: "DP-1",
            },
            OutputTarget::Hdmi1 => OutputRef {
                id: hdmi,
                name: "HDMI-A-1",
            },
        };
        let mut srv = WireServer {
            display: &mut self.display,
            state: &mut self.state,
        };
        match action {
            OutputColorAction::GammaAcquire { peer, target } => {
                self.gamma.acquire(&mut srv, peer, resolve(target))
            }
            OutputColorAction::GammaUploadValid { peer, target } => {
                self.gamma
                    .upload_valid_lut(&mut srv, peer, resolve(target).id)
            }
            OutputColorAction::GammaProbeInvalidSize { target } => {
                self.gamma.probe_mismatched_lut(&mut srv, resolve(target))
            }
            OutputColorAction::GammaRelease { peer, target } => {
                self.gamma.release(&mut srv, peer, resolve(target).id)
            }
            OutputColorAction::GammaDisconnectPeer { peer } => {
                self.gamma.disconnect_and_reconnect(&mut srv, peer)
            }
            OutputColorAction::SetNightLight { enabled, kelvin } => {
                self.gamma
                    .set_night_light(srv.state, (enabled, kelvin), [dp1, hdmi])
            }
            OutputColorAction::SetOutputHdr { target, enabled } => {
                let res = self
                    .gamma
                    .set_output_hdr(&mut srv, resolve(target).id, enabled);
                self.color.pump(&mut srv);
                res
            }
            _ => unreachable!(),
        }
    }

    fn step_color(&mut self, action: OutputColorAction) -> Result<(), (String, String)> {
        let out_ref = match &action {
            OutputColorAction::ColorQueryOutput { target } => Some(self.resolve(*target)),
            _ => None,
        };
        let mut srv = WireServer {
            display: &mut self.display,
            state: &mut self.state,
        };
        match action {
            OutputColorAction::ColorParametric(kind) => self.color.apply_parametric(&mut srv, kind),
            OutputColorAction::ColorIcc(kind) => self.color.apply_icc(&mut srv, kind),
            OutputColorAction::ColorQueryOutput { .. } => self
                .color
                .query_output_and_preferred(&mut srv, out_ref.expect("out_ref")),
            OutputColorAction::ColorFrog(preset) => self.color.apply_frog(&mut srv, preset),
            OutputColorAction::ColorDestroySurface => self.color.destroy_surface(&mut srv),
            OutputColorAction::ColorReconnectClient => self.color.reconnect_client(&mut srv),
            _ => unreachable!(),
        }
    }

    fn snap(&self) -> OutputColorSnap {
        OutputColorSnap {
            wlr_serial: self.mgmt.last_serial(),
            wlr_live_heads: self.mgmt.live_head_count(),
            dp1_gamma_owned: self.state.gamma_control.has_owner(self.dp1_id),
            hdmi_gamma_owned: self.state.gamma_control.has_owner(self.hdmi_id),
            color_ready_count: self.color.ready_count(),
            frog_events: self.color.frog_events(),
        }
    }
}

pub struct OutputColorHost;

impl Host for OutputColorHost {
    type App = LocalBox<OutputColorApp>;
    type Action = OutputColorAction;
    type Reply = ();
    type Snap = OutputColorSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<LocalBox<OutputColorApp>, Failure> {
        LocalBox::new(OutputColorApp::open)
    }

    fn act(
        &self,
        app: &mut LocalBox<OutputColorApp>,
        action: OutputColorAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| inner.step(action));
        Ok(())
    }

    fn observe(&self, app: &LocalBox<OutputColorApp>, _ctx: &HostCtx) -> Option<OutputColorSnap> {
        Some(app.exec(|inner| inner.snap()))
    }
}

pub struct WaylandOutputColorTest;

impl Test for WaylandOutputColorTest {
    type State = ();
    type Action = OutputColorAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "wayland-output-color".to_owned(),
            description: Some(
                "Wayland wire zwlr_output_manager_v1, zwlr_gamma_control_manager_v1 + Night Light/HDR arbitration, wp_color_manager_v1, and frog_color_management_factory_v1"
                    .to_owned(),
            ),
            max_steps: Some(30),
            bug: None,
            services: None,
            hosts: vec!["output-color".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("output-color", OutputColorHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<OutputColorAction>> {
        choices::all()
    }

    fn act(&self, w: &mut World<'_, ()>, action: OutputColorAction) -> Result<(), Failure> {
        w.send("output-color", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w
            .app::<LocalBox<OutputColorApp>>("output-color")
            .exec(|app| app.err.clone());
        if let Some((name, msg)) = err {
            return Err(Failure::assert(name, msg));
        }
        Ok(())
    }
}
