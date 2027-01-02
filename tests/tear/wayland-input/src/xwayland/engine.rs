// SPDX-License-Identifier: MIT

use std::time::Duration;

use kylver_compositor::xwayland::{
    XWaylandOutputSpace, XWaylandRestartPolicy, XWaylandScaleMode, XWaylandSupervisorStatus,
};
use kylver_core::{Action, OutputId, Rect, Size};
use kylver_protocol::ipc::OutputSummary;
use smithay::wayland::selection::SelectionTarget;
use tear_host::Failure;

use super::selection_oracle::SelectionBridgeOracle;
use super::space_oracle::{
    OutputLayoutArgs, build_topology_specs, check_cursor_and_visibility_helpers,
    check_output_space_invariants, check_scale_and_dpi_math,
};
use super::supervisor_oracle::SupervisorOracle;
use super::{ScaleModeChoice, TargetChoice, XWaylandAction, XWaylandSnap};
use kylver_tear_support::wire::IsolatedCompositor;

pub struct XWaylandBridgeApp {
    pub comp: IsolatedCompositor,
    extra_outputs: Vec<OutputId>,
    next_output_serial: u32,
    selection: SelectionBridgeOracle,
    supervisor: SupervisorOracle,
    pub err: Option<Failure>,
}

impl XWaylandBridgeApp {
    pub fn open() -> Result<Self, Failure> {
        let mut comp =
            IsolatedCompositor::new("kylver-tear-xwayland", Size::new(1920, 1080), None)?;
        comp.state.sync_xwayland_scale();
        let policy = XWaylandRestartPolicy {
            initial_backoff: Duration::from_millis(500),
            max_backoff: Duration::from_secs(4),
            healthy_reset_window: Duration::from_secs(10),
            max_restarts_in_window: 3,
            crash_window: Duration::from_secs(30),
        };
        Ok(Self {
            comp,
            extra_outputs: Vec::new(),
            next_output_serial: 1,
            selection: SelectionBridgeOracle::default(),
            supervisor: SupervisorOracle::new(policy),
            err: None,
        })
    }

    pub fn step(&mut self, action: XWaylandAction) {
        self.err = None;
        let res = match action {
            XWaylandAction::AddOutput {
                x,
                y,
                width,
                height,
                scale_120,
                transform,
            } => self.add_output(OutputLayoutArgs {
                x,
                y,
                width,
                height,
                scale_120,
                transform,
            }),
            XWaylandAction::RemoveExtraOutput => self.remove_extra_output(),
            XWaylandAction::ReconfigurePrimary {
                width,
                height,
                scale_120,
                transform,
            } => self.reconfigure_primary(OutputLayoutArgs {
                x: 0,
                y: 0,
                width,
                height,
                scale_120,
                transform,
            }),
            XWaylandAction::SetScaleMode(mode) => self.set_scale_mode(mode),
            XWaylandAction::CheckLiveSelectionBridge => self.check_live_selection_bridge(),
            XWaylandAction::CheckTopologySpecs { preset } => self.check_topology(preset),
            XWaylandAction::CheckScaleMath { scale_120 } => check_scale_and_dpi_math(scale_120),
            XWaylandAction::CheckHelpers => check_cursor_and_visibility_helpers(),
            XWaylandAction::SelectionRecordWayland {
                target,
                empty,
                advertised,
            } => self.sel_record_wayland(target, empty, advertised),
            XWaylandAction::SelectionRecordX11 { target } => {
                self.selection.record_x11(to_target(target))
            }
            XWaylandAction::SelectionClear { target } => self.selection.clear(to_target(target)),
            XWaylandAction::SelectionClearAll => self.selection.clear_all(),
            XWaylandAction::SelectionDisconnectXWayland => self.selection.disconnect_xwayland(),
            XWaylandAction::SelectionMarkAdvertised { target } => {
                self.selection.mark_advertised(to_target(target))
            }
            XWaylandAction::SupervisorReady => self.supervisor.note_ready(),
            XWaylandAction::SupervisorHealthyTick => self.supervisor.note_healthy_tick(),
            XWaylandAction::SupervisorCrash => self.supervisor.record_failure(),
            XWaylandAction::SupervisorAdvanceMs { ms } => self.supervisor.advance_ms(ms),
            XWaylandAction::SupervisorRespawnIfDue => self.supervisor.respawn_if_due(),
            XWaylandAction::SupervisorShutdown => self.supervisor.shutdown(),
            XWaylandAction::SupervisorReset { max_restarts } => self.reset_supervisor(max_restarts),
        };
        if let Err(failure) = res {
            self.err = Some(failure);
            return;
        }
        if let Err(failure) = self.check_live_compositor_space() {
            self.err = Some(failure);
        }
    }

    pub fn snapshot(&self) -> XWaylandSnap {
        let sup_code = match self.supervisor.real.status() {
            XWaylandSupervisorStatus::Starting => "starting",
            XWaylandSupervisorStatus::Running => "running",
            XWaylandSupervisorStatus::BackoffPending { .. } => "backoff",
            XWaylandSupervisorStatus::CircuitOpen { .. } => "circuit_open",
            XWaylandSupervisorStatus::Shutdown => "shutdown",
        };
        XWaylandSnap {
            output_count: self.comp.state.xwayland_output_space().entries().len(),
            native_mode: self.comp.state.xwayland_uses_per_output_native_space(),
            has_clip_tracked: self
                .selection
                .real
                .tracked_mimes(SelectionTarget::Clipboard)
                .is_some(),
            has_primary_tracked: self
                .selection
                .real
                .tracked_mimes(SelectionTarget::Primary)
                .is_some(),
            supervisor_status: sup_code.to_owned(),
            supervisor_restarts: self.supervisor.real.restart_count(),
        }
    }

    fn add_output(&mut self, args: OutputLayoutArgs) -> Result<(), Failure> {
        if self.extra_outputs.len() >= 3 {
            return Ok(());
        }
        let serial = self.next_output_serial;
        self.next_output_serial += 1;
        let oid = self.comp.state.add_output(OutputSummary {
            name: format!("DP-{serial}"),
            x: args.x,
            y: args.y,
            width: args.width,
            height: args.height,
            refresh_mhz: 60_000,
            scale_120: args.scale_120,
            transform: args.transform,
            enabled: true,
            active_workspace: serial + 1,
            make: "Tear".to_owned(),
            model: format!("Sim-{serial}"),
            serial: serial.to_string(),
            ..OutputSummary::default()
        });
        self.extra_outputs.push(oid);
        self.comp.state.sync_xwayland_scale();
        Ok(())
    }

    fn remove_extra_output(&mut self) -> Result<(), Failure> {
        if let Some(oid) = self.extra_outputs.pop() {
            let _ = self.comp.state.remove_output(oid);
            self.comp.state.sync_xwayland_scale();
        }
        Ok(())
    }

    fn reconfigure_primary(&mut self, args: OutputLayoutArgs) -> Result<(), Failure> {
        let name = self
            .comp
            .state
            .primary_output()
            .map(|o| o.info.name.clone())
            .ok_or_else(|| Failure::assert("primary-output-missing", "no primary output"))?;
        let _ = self.comp.state.apply_monitor_set(
            &name,
            Some(args.width),
            Some(args.height),
            Some(60_000),
            Some(args.scale_120),
            Some(args.transform),
            Some(args.x),
            Some(args.y),
            None,
            None,
            None,
            None,
        );
        self.comp.state.sync_xwayland_scale();
        Ok(())
    }

    fn check_live_selection_bridge(&mut self) -> Result<(), Failure> {
        let ok = self
            .comp
            .state
            .publish_compositor_clipboard(vec![("text/plain".to_owned(), b"xw-bridge".to_vec())]);
        if !ok {
            return Err(Failure::assert(
                "xwayland-live-publish",
                "publish_compositor_clipboard failed on unlocked state",
            ));
        }
        if self.comp.state.clipboard_persistence.cached_mimes() != ["text/plain"] {
            return Err(Failure::assert(
                "xwayland-live-publish-cached",
                format!(
                    "expected cached [text/plain], got {:?}",
                    self.comp.state.clipboard_persistence.cached_mimes()
                ),
            ));
        }
        self.comp.state.dispatch(Action::LockSession);
        self.comp.state.sync_xwayland_scale();
        self.comp.state.dispatch(Action::SessionUnlocked);
        let _ = self.comp.state.poll_clipboard_persistence();
        if self.comp.state.clipboard_persistence.cached_mimes() != ["text/plain"] {
            return Err(Failure::assert(
                "xwayland-live-restored-on-unlock",
                "persisted clipboard did not survive lock/unlock cycle",
            ));
        }
        Ok(())
    }

    fn set_scale_mode(&mut self, mode: ScaleModeChoice) -> Result<(), Failure> {
        self.comp.state.xwayland_scale_mode = match mode {
            ScaleModeChoice::Native => XWaylandScaleMode::Native,
            ScaleModeChoice::Auto => XWaylandScaleMode::Auto,
            ScaleModeChoice::Unscaled => XWaylandScaleMode::Unscaled,
        };
        self.comp.state.sync_xwayland_scale();
        Ok(())
    }

    fn check_topology(&self, preset: u8) -> Result<(), Failure> {
        let specs = build_topology_specs(preset);
        let space = XWaylandOutputSpace::from_specs(&specs);
        if space.entries().len() != specs.len() {
            return Err(Failure::assert(
                "xwayland-topology-count",
                format!(
                    "expected {} entries, got {}",
                    specs.len(),
                    space.entries().len()
                ),
            ));
        }
        check_output_space_invariants(&space)
    }

    fn sel_record_wayland(
        &mut self,
        target: TargetChoice,
        empty: bool,
        advertised: bool,
    ) -> Result<(), Failure> {
        let mimes = if empty {
            Some(Vec::new())
        } else {
            Some(vec![
                "text/plain;charset=utf-8".to_owned(),
                "UTF8_STRING".to_owned(),
            ])
        };
        self.selection
            .record_wayland(to_target(target), mimes, advertised)
    }

    fn reset_supervisor(&mut self, max_restarts: usize) -> Result<(), Failure> {
        let policy = XWaylandRestartPolicy {
            initial_backoff: Duration::from_millis(250),
            max_backoff: Duration::from_secs(2),
            healthy_reset_window: Duration::from_secs(5),
            max_restarts_in_window: max_restarts,
            crash_window: Duration::from_secs(20),
        };
        self.supervisor = SupervisorOracle::new(policy);
        Ok(())
    }

    fn check_live_compositor_space(&self) -> Result<(), Failure> {
        let space = self.comp.state.xwayland_output_space();
        check_output_space_invariants(space)?;
        let primary_id = self
            .comp
            .state
            .primary_output()
            .map(|o| o.id)
            .ok_or_else(|| Failure::assert("primary-output-exists", "missing primary output"))?;
        if !self.comp.state.xwayland_uses_per_output_native_space() {
            self.check_non_native_space(primary_id)?;
        }
        Ok(())
    }

    fn check_non_native_space(&self, primary_id: OutputId) -> Result<(), Failure> {
        let scale = self.comp.state.xwayland_scale_for_output(primary_id);
        if (scale.0 - 1.0).abs() > f64::EPSILON || (scale.1 - 1.0).abs() > f64::EPSILON {
            return Err(Failure::assert(
                "xwayland-non-native-unit-scale",
                format!("expected (1.0, 1.0) in non-Native mode, got {scale:?}"),
            ));
        }
        let probe = Rect::new(50.0, 60.0, 400.0, 300.0);
        let x11 = self.comp.state.logical_rect_to_x11(probe, Some(primary_id));
        let back = self.comp.state.x11_rect_to_logical(x11, Some(primary_id));
        if (back.x - 50.0).abs() > 0.5 || (back.width - 400.0).abs() > 0.5 {
            return Err(Failure::assert(
                "xwayland-non-native-unscaled-roundtrip",
                format!("non-Native roundtrip mismatch: {probe:?} -> {x11:?} -> {back:?}"),
            ));
        }
        Ok(())
    }
}

fn to_target(target: TargetChoice) -> SelectionTarget {
    match target {
        TargetChoice::Clipboard => SelectionTarget::Clipboard,
        TargetChoice::Primary => SelectionTarget::Primary,
    }
}
