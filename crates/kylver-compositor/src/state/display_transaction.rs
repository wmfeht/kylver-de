// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_core::OutputId;
use kylver_core::display_transaction::{
    DisplayAction, DisplayApply, DisplayEdit, DisplayEffect, DisplayMode, DisplayRejection,
    DisplayTopology, DisplayTransaction, HdrPersistence, HdrPopoverCoordinator, OutputDiff,
    OutputTopology, PersistedOutput,
};
use kylver_protocol::ipc::OutputSummary;
use tracing::warn;

use crate::monitors::{PendingOutputChange, SavedMonitorConfig, TearingPolicy, VrrMode};

use super::KylverState;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DisplayPolicy {
    pub vrr: VrrMode,
    pub tearing: TearingPolicy,
}

pub(super) type Topology = OutputTopology<DisplayPolicy>;

#[derive(Debug, Default)]
pub struct DisplayTransactionHost {
    pub(crate) transaction: DisplayTransaction<DisplayPolicy>,
    pub(crate) popover: HdrPopoverCoordinator,
    applying: bool,
}

#[derive(Default)]
pub(super) struct DisplayOutcome {
    pub(super) rolled_back: Vec<(OutputId, String)>,
    pub(super) rejected: Option<DisplayRejection>,
}

fn display_mode(info: &OutputSummary) -> DisplayMode {
    DisplayMode {
        width: info.width,
        height: info.height,
        refresh_mhz: info.refresh_mhz,
    }
}

pub(super) fn topology_from_summary(info: &OutputSummary) -> Topology {
    OutputTopology {
        name: info.name.clone(),
        user_enabled: info.enabled,
        mode: display_mode(info),
        scale_120: info.scale_120,
        transform: info.transform,
        x: info.x,
        y: info.y,
        mirror_of: info.mirror_of.clone(),
        hdr: info.hdr_enabled,
        policy: DisplayPolicy {
            vrr: info.vrr,
            tearing: info.tearing,
        },
    }
}

fn summary_with_topology(base: &OutputSummary, topology: &Topology) -> OutputSummary {
    let mut next = base.clone();
    next.width = topology.mode.width;
    next.height = topology.mode.height;
    next.refresh_mhz = topology.mode.refresh_mhz;
    next.scale_120 = topology.scale_120;
    next.transform = topology.transform;
    next.x = topology.x;
    next.y = topology.y;
    next.enabled = topology.user_enabled;
    next.mirror_of.clone_from(&topology.mirror_of);
    next.vrr = topology.policy.vrr;
    next.tearing = topology.policy.tearing;
    next.hdr_enabled = topology.hdr;
    if !next.hdr_enabled {
        next.hdr_active = false;
    }
    if !next.enabled || next.vrr == VrrMode::Off || !next.vrr_capable {
        next.vrr_active = false;
    }
    next
}

fn pending_change(topology: &Topology) -> PendingOutputChange {
    PendingOutputChange {
        name: topology.name.clone(),
        width: topology.mode.width,
        height: topology.mode.height,
        refresh_mhz: topology.mode.refresh_mhz,
        scale_120: topology.scale_120,
        transform: topology.transform,
        x: topology.x,
        y: topology.y,
        enabled: topology.user_enabled,
        mirror_of: topology.mirror_of.clone(),
        vrr: topology.policy.vrr,
        tearing: topology.policy.tearing,
        hdr: topology.hdr,
    }
}

pub(super) fn pending_change_from_summary(updated: &OutputSummary) -> PendingOutputChange {
    pending_change(&topology_from_summary(updated))
}

fn serial_of(info: &OutputSummary) -> Option<&str> {
    (!info.serial.trim().is_empty()).then_some(info.serial.as_str())
}

fn saved_config(topology: &Topology, serial: Option<&str>, hdr: bool) -> SavedMonitorConfig {
    SavedMonitorConfig {
        name: topology.name.clone(),
        id: None,
        width: Some(topology.mode.width),
        height: Some(topology.mode.height),
        refresh_mhz: Some(topology.mode.refresh_mhz),
        scale_120: Some(topology.scale_120),
        transform: Some(topology.transform),
        x: Some(topology.x),
        y: Some(topology.y),
        mirror_of: topology.mirror_of.clone(),
        enabled: Some(topology.user_enabled),
        serial: serial.map(str::to_owned),
        tearing: topology.policy.tearing,
        vrr: topology.policy.vrr,
        hdr,
    }
}

impl KylverState {
    #[must_use]
    pub fn display_transaction(&self) -> &DisplayTransaction<DisplayPolicy> {
        &self.display.transaction
    }

    pub(super) fn live_display_topology(&self) -> DisplayTopology<DisplayPolicy> {
        self.outputs
            .iter()
            .map(|out| (out.id, topology_from_summary(&out.info)))
            .collect()
    }

    pub(crate) fn with_display_batch<R>(&mut self, batch: impl FnOnce(&mut Self) -> R) -> R {
        let outer = std::mem::replace(&mut self.display.applying, true);
        let result = batch(self);
        self.display.applying = outer;
        result
    }

    pub(crate) fn observe_display_topology(&mut self) {
        if self.display.applying {
            return;
        }
        let live = self.live_display_topology();
        let _ = self.dispatch_display(DisplayAction::Observe(live));
    }

    pub(super) fn observe_staged_display_topology(&mut self) {
        if self.display.transaction.staged().is_some() {
            self.observe_display_topology();
        }
    }

    pub(super) fn submit_display_edits(&mut self, edits: Vec<DisplayEdit>) {
        let candidate = self.live_display_topology();
        let _ = self.dispatch_display(DisplayAction::Apply(DisplayApply {
            candidate,
            edits,
            now: Instant::now(),
        }));
    }

    pub(crate) fn rollback_display_for_hotplug(&mut self, disconnected: Vec<OutputId>) {
        let _ = self.dispatch_display(DisplayAction::Hotplug { disconnected });
    }

    pub(crate) fn report_display_apply_failure(&mut self, output: OutputId, message: &str) -> bool {
        let outcome = self.dispatch_display(DisplayAction::ApplyFailed {
            output,
            message: message.to_owned(),
        });
        !outcome.rolled_back.is_empty()
    }

    pub(crate) fn settle_display_backend(&mut self) {
        let _ = self.dispatch_display(DisplayAction::BackendSettled);
    }

    pub(crate) fn normalize_display_mode(
        &mut self,
        id: OutputId,
        info: OutputSummary,
    ) -> Result<OutputSummary, String> {
        let updated = self.with_display_batch(|state| state.reconfigure_output(id, info))?;
        let _ = self.dispatch_display(DisplayAction::NormalizeMode {
            output: id,
            mode: display_mode(&updated),
        });
        Ok(updated)
    }

    pub(crate) fn set_display_session_active(&mut self, active: bool, now: Instant) {
        let action = if active {
            DisplayAction::SessionResumed { now }
        } else {
            DisplayAction::SessionPaused { now }
        };
        let _ = self.dispatch_display(action);
    }

    pub(super) fn dispatch_display(
        &mut self,
        action: DisplayAction<DisplayPolicy>,
    ) -> DisplayOutcome {
        let effects = self.display.transaction.reduce(action);
        let rollback = effects.iter().any(|effect| {
            matches!(
                effect,
                DisplayEffect::Settled {
                    rollback: Some(_),
                    ..
                }
            )
        });
        // The coordinator must hold any rollback notice before the diff can disable its output.
        for effect in &effects {
            self.display.popover.observe(effect);
        }
        let mut outcome = DisplayOutcome::default();
        let mut announce = false;
        for effect in effects {
            match effect {
                DisplayEffect::ApplyToBackend(diff) => self.apply_display_diff(&diff, rollback),
                DisplayEffect::Persist(saved) => self.persist_display_outputs(saved, rollback),
                DisplayEffect::Countdown { .. } => announce = true,
                DisplayEffect::Settled { outputs, rollback } => {
                    announce = true;
                    if rollback.is_some() {
                        outcome.rolled_back = outputs;
                    }
                }
                DisplayEffect::Rejected(reason) => outcome.rejected = Some(reason),
            }
        }
        self.sync_display_prompt();
        if announce {
            self.push_shell_state_snapshot();
        }
        outcome
    }

    fn sync_display_prompt(&mut self) {
        if self.shell.is_connected() {
            self.display
                .popover
                .sync_prompt(&self.display.transaction, self.core.power());
        }
    }

    fn apply_display_diff(&mut self, diff: &[OutputDiff<DisplayPolicy>], rollback: bool) {
        self.with_display_batch(|state| {
            for change in diff {
                state.apply_display_change(change, rollback);
            }
        });
        if rollback {
            self.observe_display_topology();
        }
    }

    fn apply_display_change(&mut self, change: &OutputDiff<DisplayPolicy>, rollback: bool) {
        let Some(live) = self.outputs.get(change.id).map(|out| out.info.clone()) else {
            return;
        };
        let target = if topology_from_summary(&live) == change.to {
            change.to.clone()
        } else {
            self.restore_display_output(change.id, &live, &change.to)
        };
        if let Some(managed) = self.outputs.get_mut(change.id) {
            managed.pending_change = Some(pending_change(&target));
        }
        if rollback || change.from.hdr != target.hdr {
            self.set_output_hdr_active(change.id, target.hdr);
            self.notify_color_management_output_changed(change.id);
        }
    }

    // Rollback bypasses `OutputConfigValidator` so it still succeeds off-VT or after hotplug.
    fn restore_display_output(
        &mut self,
        id: OutputId,
        live: &OutputSummary,
        target: &Topology,
    ) -> Topology {
        let err = match self.reconfigure_output(id, summary_with_topology(live, target)) {
            Ok(updated) => return topology_from_summary(&updated),
            Err(err) => err,
        };
        warn!(
            output = %target.name,
            error = %err,
            "display rollback target invalid; falling back to enabled independent SDR"
        );
        let safe = summary_with_topology(live, &target.safe_fallback());
        match self.reconfigure_output(id, safe) {
            Ok(updated) => topology_from_summary(&updated),
            Err(err) => {
                warn!(output = %target.name, error = %err, "display rollback fallback failed");
                topology_from_summary(live)
            }
        }
    }

    pub(crate) fn persistable_display_summary(
        &self,
        id: OutputId,
        live: &OutputSummary,
        was_staged: bool,
    ) -> OutputSummary {
        let committed = self.display.transaction.committed().get(id);
        match committed.filter(|_| was_staged) {
            Some(topology) => summary_with_topology(live, topology),
            None => live.clone(),
        }
    }

    pub(super) fn persist_observed_display_output(
        &mut self,
        id: OutputId,
        live: &OutputSummary,
        hdr: HdrPersistence,
    ) {
        let was_staged = self.display.transaction.staged().is_some();
        let summary = self.persistable_display_summary(id, live, was_staged);
        self.persist_display_output(id, &topology_from_summary(&summary), hdr);
    }

    fn persist_display_outputs(
        &mut self,
        saved: Vec<PersistedOutput<DisplayPolicy>>,
        rollback: bool,
    ) {
        for entry in saved {
            let topology = self
                .display
                .transaction
                .committed()
                .get(entry.id)
                .filter(|_| rollback)
                .cloned()
                .unwrap_or(entry.topology);
            let hdr = match entry.hdr {
                HdrPersistence::Save(true) => HdrPersistence::Save(topology.hdr),
                other => other,
            };
            self.persist_display_output(entry.id, &topology, hdr);
        }
    }

    pub(super) fn persist_display_output(
        &mut self,
        id: OutputId,
        topology: &Topology,
        hdr: HdrPersistence,
    ) {
        let serial = self
            .outputs
            .get(id)
            .and_then(|out| serial_of(&out.info))
            .map(str::to_owned);
        let hdr = match hdr {
            HdrPersistence::Save(hdr) => hdr,
            HdrPersistence::KeepSaved => self
                .monitor_store
                .get_for_output(&topology.name, serial.as_deref())
                .is_some_and(|cfg| cfg.hdr),
        };
        let saved = saved_config(topology, serial.as_deref(), hdr);
        if let Err(err) = self.monitor_store.upsert_and_save(saved) {
            warn!(error = %err, "failed to persist monitors.toml");
        }
    }
}
