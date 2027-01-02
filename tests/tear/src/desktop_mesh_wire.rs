// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;

mod anim_placement;
mod mesh_oracle;
mod placement;
mod rng;
mod wire_codec;
mod wire_raw;

use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DesktopMeshWireAction {
    MeshValidGrid { dim: u8, seed: u64 },
    MeshMutateReject { kind: u8, dim: u8, seed: u64 },
    OracleSmoothAndAlpha { dim: u8, seed: u64, dither: bool },
    OracleGroupAndInverse { seed: u64 },
    AnimTransitionSafety { dim: u8, seed: u64, crossfade: bool },
    AnimAngleAndRetarget { seed: u64, reduced_motion: bool },
    PlacementInvariants { seed: u64, alt_held: bool },
    WireRoundTrip { seed: u64, variant: u8 },
    WireFuzzMutate { seed: u64, mode: u8 },
    WireRejectInvalid { kind: u8, seed: u64 },
}

pub struct DesktopMeshWireApp {
    pub checks_run: u64,
    pub modes_seen: BTreeSet<String>,
    pub check_err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DesktopMeshWireSnap {
    pub checks_run: u64,
    pub modes_seen: usize,
}

pub struct DesktopMeshWireHost;

impl DesktopMeshWireApp {
    fn run_action(&mut self, action: DesktopMeshWireAction) -> Result<(), (String, String)> {
        self.mark(&action_tag(&action));
        match action {
            DesktopMeshWireAction::MeshValidGrid { dim, seed } => {
                let jitter_scale = 0.20;
                let spec = mesh_oracle::GridSpec {
                    dim: dim as usize,
                    seed,
                    jitter_scale,
                };
                mesh_oracle::check_valid_grid(spec)
            }
            DesktopMeshWireAction::MeshMutateReject { kind, dim, seed } => {
                let spec = mesh_oracle::MutSpec {
                    kind,
                    dim: dim as usize,
                    seed,
                };
                mesh_oracle::check_invalid_mutation(spec)
            }
            DesktopMeshWireAction::OracleSmoothAndAlpha { dim, seed, dither } => {
                let spec = mesh_oracle::OracleSpec {
                    dim: dim as usize,
                    seed,
                    dither,
                };
                mesh_oracle::check_oracle_smooth_and_alpha(spec)
            }
            DesktopMeshWireAction::OracleGroupAndInverse { seed } => {
                mesh_oracle::check_group_alpha_and_inverse(seed)
            }
            other => run_anim_placement_or_wire(other),
        }
    }

    fn mark(&mut self, tag: &str) {
        self.modes_seen.insert(tag.to_owned());
    }
}

fn action_tag(action: &DesktopMeshWireAction) -> String {
    match action {
        DesktopMeshWireAction::MeshValidGrid { .. } => "mesh-valid".to_owned(),
        DesktopMeshWireAction::MeshMutateReject { kind, .. } => format!("mesh-reject-{kind}"),
        DesktopMeshWireAction::OracleSmoothAndAlpha { .. } => "oracle-smooth-alpha".to_owned(),
        DesktopMeshWireAction::OracleGroupAndInverse { .. } => "oracle-group-inv".to_owned(),
        DesktopMeshWireAction::AnimTransitionSafety { .. } => "anim-transition".to_owned(),
        DesktopMeshWireAction::AnimAngleAndRetarget { .. } => "anim-angle-retarget".to_owned(),
        DesktopMeshWireAction::PlacementInvariants { .. } => "placement".to_owned(),
        DesktopMeshWireAction::WireRoundTrip { variant, .. } => format!("wire-rt-{variant}"),
        DesktopMeshWireAction::WireFuzzMutate { mode, .. } => format!("wire-fuzz-{mode}"),
        DesktopMeshWireAction::WireRejectInvalid { kind, .. } => format!("wire-reject-{kind}"),
    }
}

fn run_anim_placement_or_wire(action: DesktopMeshWireAction) -> Result<(), (String, String)> {
    match action {
        DesktopMeshWireAction::AnimTransitionSafety {
            dim,
            seed,
            crossfade,
        } => anim_placement::check_transition_safety(anim_placement::TransitionSpec {
            dim: dim as usize,
            seed,
            crossfade,
        }),
        DesktopMeshWireAction::AnimAngleAndRetarget {
            seed,
            reduced_motion,
        } => anim_placement::check_angle_and_retarget(anim_placement::AngleSpec {
            seed,
            reduced_motion,
        }),
        DesktopMeshWireAction::PlacementInvariants { seed, alt_held } => {
            placement::check_placement_invariants(placement::PlacementSpec { seed, alt_held })
        }
        DesktopMeshWireAction::WireRoundTrip { seed, variant } => {
            wire_codec::check_roundtrip(wire_codec::RoundTripSpec { seed, variant })
        }
        DesktopMeshWireAction::WireFuzzMutate { seed, mode } => {
            wire_codec::check_fuzz_mutation(wire_codec::FuzzSpec { seed, mode })
        }
        DesktopMeshWireAction::WireRejectInvalid { kind, seed } => {
            wire_codec::check_invalid_wire(wire_codec::InvalidWireSpec { kind, seed })
        }
        _ => Ok(()),
    }
}

impl Host for DesktopMeshWireHost {
    type App = DesktopMeshWireApp;
    type Action = DesktopMeshWireAction;
    type Reply = ();
    type Snap = DesktopMeshWireSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<DesktopMeshWireApp, Failure> {
        Ok(DesktopMeshWireApp {
            checks_run: 0,
            modes_seen: BTreeSet::new(),
            check_err: None,
        })
    }

    fn act(
        &self,
        app: &mut DesktopMeshWireApp,
        action: DesktopMeshWireAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.check_err = None;
        app.checks_run += 1;
        if let Err(err) = app.run_action(action) {
            app.check_err = Some(err);
        }
        Ok(())
    }

    fn observe(&self, app: &DesktopMeshWireApp, _ctx: &HostCtx) -> Option<DesktopMeshWireSnap> {
        Some(DesktopMeshWireSnap {
            checks_run: app.checks_run,
            modes_seen: app.modes_seen.len(),
        })
    }
}

pub struct DesktopMeshWireTest;

fn seed_for(step: u64, salt: u64) -> u64 {
    rng::mix_seed(step.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ salt)
}

fn push_mesh_choices(out: &mut Vec<Choice<DesktopMeshWireAction>>, step: u64) {
    let dims = [2u8, 3, 8];
    let dim = dims[(step as usize) % dims.len()];
    out.push(Choice::exact(DesktopMeshWireAction::MeshValidGrid {
        dim,
        seed: seed_for(step, 1),
    }));
    for kind in 0..8u8 {
        out.push(Choice::exact(DesktopMeshWireAction::MeshMutateReject {
            kind,
            dim: if kind == 5 || kind == 6 { 3 } else { dim },
            seed: seed_for(step, 10 + u64::from(kind)),
        }));
    }
    out.push(Choice::exact(DesktopMeshWireAction::OracleSmoothAndAlpha {
        dim,
        seed: seed_for(step, 30),
        dither: (step & 1) == 1,
    }));
    out.push(Choice::exact(
        DesktopMeshWireAction::OracleGroupAndInverse {
            seed: seed_for(step, 31),
        },
    ));
}

fn push_anim_placement_choices(out: &mut Vec<Choice<DesktopMeshWireAction>>, step: u64) {
    let dims = [2u8, 3, 8];
    let dim = dims[(step as usize) % dims.len()];
    out.push(
        Choice::exact(DesktopMeshWireAction::AnimTransitionSafety {
            dim,
            seed: seed_for(step, 40),
            crossfade: (step & 1) == 0,
        })
        .weight(2),
    );
    out.push(Choice::exact(DesktopMeshWireAction::AnimAngleAndRetarget {
        seed: seed_for(step, 41),
        reduced_motion: step.is_multiple_of(3),
    }));
    out.push(Choice::exact(DesktopMeshWireAction::PlacementInvariants {
        seed: seed_for(step, 50),
        alt_held: (step & 1) == 1,
    }));
}

fn push_wire_choices(out: &mut Vec<Choice<DesktopMeshWireAction>>, step: u64) {
    for variant in 0..4u8 {
        out.push(Choice::exact(DesktopMeshWireAction::WireRoundTrip {
            seed: seed_for(step, 60 + u64::from(variant)),
            variant,
        }));
    }
    for mode in 0..6u8 {
        out.push(Choice::exact(DesktopMeshWireAction::WireFuzzMutate {
            seed: seed_for(step, 70 + u64::from(mode)),
            mode,
        }));
    }
    for kind in 0..15u8 {
        out.push(Choice::exact(DesktopMeshWireAction::WireRejectInvalid {
            kind,
            seed: seed_for(step, 90 + u64::from(kind)),
        }));
    }
}

impl Test for DesktopMeshWireTest {
    type State = ();
    type Action = DesktopMeshWireAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "desktop-mesh-wire".to_owned(),
            description: Some(
                "Desktop widget mesh topology, color/alpha oracle, quadratic animation safety, placement, and wire codec invariants"
                    .to_owned(),
            ),
            max_steps: Some(40),
            bug: None,
            services: None,
            hosts: vec!["dw".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("dw", DesktopMeshWireHost)
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<DesktopMeshWireAction>> {
        let step = w.app::<DesktopMeshWireApp>("dw").checks_run;
        let mut out = Vec::new();
        push_mesh_choices(&mut out, step);
        push_anim_placement_choices(&mut out, step);
        push_wire_choices(&mut out, step);
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: DesktopMeshWireAction) -> Result<(), Failure> {
        w.send("dw", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<DesktopMeshWireApp>("dw");
        if let Some((ref name, ref msg)) = app.check_err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        Ok(())
    }
}
