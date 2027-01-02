// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};

use kylver_core::OutputId;
use smithay::{backend::drm::DrmNode, reexports::drm::control::connector};

use super::{
    connectors::DiscoveredConnector,
    output_changes::{DrmApplyFailure, apply_drm_output_change, order_pending_output_changes},
    runtime::DrmRuntime,
};
use crate::{monitors::PendingOutputChange, state::KylverState};

trait DisplayBatchTarget {
    fn state(&mut self) -> &mut KylverState;
    fn apply(&mut self, change: &PendingOutputChange) -> Result<(), DrmApplyFailure>;
}

struct KmsTarget<'a> {
    rt: &'a mut DrmRuntime,
    slots_only: bool,
}

impl DisplayBatchTarget for KmsTarget<'_> {
    fn state(&mut self) -> &mut KylverState {
        &mut self.rt.state
    }

    fn apply(&mut self, change: &PendingOutputChange) -> Result<(), DrmApplyFailure> {
        let has_slot = self
            .rt
            .state
            .outputs
            .output_by_name(&change.name)
            .is_some_and(|out| self.rt.outputs.contains_key(&out.id));
        if self.slots_only && !has_slot {
            return Ok(());
        }
        apply_drm_output_change(self.rt, change)
    }
}

pub(super) fn drain_display_changes(rt: &mut DrmRuntime) {
    drain_batches(&mut KmsTarget {
        rt,
        slots_only: false,
    });
}

fn take_batch(state: &mut KylverState) -> Vec<PendingOutputChange> {
    let mut batch = Vec::new();
    while let Some(change) = state.take_pending_output_change() {
        batch.push(change);
    }
    order_pending_output_changes(&mut batch);
    batch
}

fn drain_batches(target: &mut impl DisplayBatchTarget) {
    let mut batch = take_batch(target.state());
    if batch.is_empty() {
        return;
    }
    while !batch.is_empty() {
        apply_batch(target, &batch);
        batch = take_batch(target.state());
    }
    target.state().settle_display_backend();
}

fn apply_batch(target: &mut impl DisplayBatchTarget, batch: &[PendingOutputChange]) {
    for change in batch {
        // A nested reconcile (overflow promotion) may have rolled the transaction back.
        if has_superseding_change(target.state()) {
            return;
        }
        let Err(failure) = target.apply(change) else {
            continue;
        };
        if report_failure(target.state(), &failure) {
            return;
        }
    }
}

fn has_superseding_change(state: &KylverState) -> bool {
    state.outputs.iter().any(|out| out.pending_change.is_some())
}

fn report_failure(state: &mut KylverState, failure: &DrmApplyFailure) -> bool {
    let awaiting = state.display_transaction().is_awaiting(failure.output);
    if failure.hdr_only && !awaiting {
        return false;
    }
    let rolled_back = state.report_display_apply_failure(failure.output, &failure.message);
    if !rolled_back && failure.disable_output {
        disable_in_registry(state, failure.output);
    }
    rolled_back
}

fn disable_in_registry(state: &mut KylverState, output: OutputId) {
    if let Some(mut summary) = state.outputs.get(output).map(|m| m.info.clone())
        && summary.enabled
    {
        summary.enabled = false;
        let _ = state.reconfigure_output(output, summary);
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct HotplugDelta {
    disconnected: Vec<OutputId>,
    changed: bool,
}

fn detect_hotplug<K: Eq + std::hash::Hash + Copy>(
    known: &[(OutputId, K)],
    connected: &HashSet<K>,
) -> HotplugDelta {
    let disconnected: Vec<OutputId> = known
        .iter()
        .filter(|(_, key)| !connected.contains(key))
        .map(|(id, _)| *id)
        .collect();
    let known_keys: HashSet<K> = known.iter().map(|(_, key)| *key).collect();
    let changed = !disconnected.is_empty() || connected.iter().any(|k| !known_keys.contains(k));
    HotplugDelta {
        disconnected,
        changed,
    }
}

fn known_connectors(rt: &DrmRuntime, gpu_node: DrmNode) -> Vec<(OutputId, connector::Handle)> {
    let slots = rt
        .outputs
        .iter()
        .filter(|(_, slot)| slot.gpu_node == gpu_node)
        .map(|(&id, slot)| (id, slot.connector));
    let overflow = rt
        .overflow_connectors
        .iter()
        .filter(|(_, (owner, _))| *owner == gpu_node)
        .map(|(&id, (_, disc))| (id, disc.connector));
    slots.chain(overflow).collect()
}

fn identity_swapped(state: &KylverState, id: OutputId, disc: &DiscoveredConnector) -> bool {
    state.core.output_identity(id).is_some_and(|prev| {
        prev.edid_valid
            && *prev != kylver_core::guard_empty_edid(Some(prev), disc.monitor_identity.clone())
    })
}

// CRTC allocation reads live slot state, so the rollback must reach KMS before it runs.
// Overflow connectors are left to that allocation, which picks up their restored state.
pub(super) fn rollback_before_hotplug(
    rt: &mut DrmRuntime,
    gpu_node: DrmNode,
    connected: &HashMap<connector::Handle, &DiscoveredConnector>,
) {
    if rt.state.display_transaction().staged().is_none() {
        return;
    }
    let known = known_connectors(rt, gpu_node);
    let delta = detect_hotplug(&known, &connected.keys().copied().collect());
    let swapped = known.iter().any(|(id, key)| {
        connected
            .get(key)
            .is_some_and(|disc| identity_swapped(&rt.state, *id, disc))
    });
    if !delta.changed && !swapped {
        return;
    }
    rt.state.rollback_display_for_hotplug(delta.disconnected);
    if rt.session_active {
        drain_batches(&mut KmsTarget {
            rt,
            slots_only: true,
        });
    }
}

pub(super) fn rollback_before_gpu_removal(rt: &mut DrmRuntime, gpu_node: DrmNode) {
    let removed: Vec<OutputId> = known_connectors(rt, gpu_node)
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    if !removed.is_empty() {
        rt.state.rollback_display_for_hotplug(removed);
    }
}

#[cfg(test)]
mod tests {
    use kylver_core::Size;
    use kylver_protocol::ipc::{MonitorLayoutEntry, OutputSummary};
    use smithay::reexports::wayland_server::Display;

    use super::*;

    struct FakeKms {
        state: KylverState,
        applied: Vec<PendingOutputChange>,
        fail: Option<(&'static str, DrmApplyFailure)>,
    }

    impl DisplayBatchTarget for FakeKms {
        fn state(&mut self) -> &mut KylverState {
            &mut self.state
        }

        fn apply(&mut self, change: &PendingOutputChange) -> Result<(), DrmApplyFailure> {
            self.applied.push(change.clone());
            match self.fail.take_if(|(name, _)| *name == change.name) {
                Some((_, failure)) => Err(failure),
                None => Ok(()),
            }
        }
    }

    fn fixture() -> (tempfile::TempDir, Display<KylverState>, FakeKms, OutputId) {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let display = Display::<KylverState>::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-display-batch".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("state");
        state.monitor_store =
            crate::monitors::MonitorConfigStore::load_from_path(tmp.path().join("monitors.toml"));
        state.hdr_store =
            crate::hdr_store::HdrConfigStore::load_from_path(tmp.path().join("hdr.toml"));
        let primary = state.primary_output().expect("primary").id;
        let info = &mut state.outputs.get_mut(primary).expect("primary").info;
        info.name = "DP-1".to_owned();
        info.hdr_capable = true;
        let second = state.add_output(OutputSummary {
            name: "DP-2".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: 1920,
            enabled: true,
            ..OutputSummary::default()
        });
        let kms = FakeKms {
            state,
            applied: Vec::new(),
            fail: None,
        };
        (tmp, display, kms, second)
    }

    fn apply_layout(kms: &mut FakeKms, hdr: bool) {
        let entries = [
            MonitorLayoutEntry {
                name: "DP-1".to_owned(),
                hdr: Some(hdr),
                scale_120: Some(180),
                ..MonitorLayoutEntry::default()
            },
            MonitorLayoutEntry {
                name: "DP-2".to_owned(),
                scale_120: Some(240),
                ..MonitorLayoutEntry::default()
            },
        ];
        let _ = kms.state.apply_monitor_layout(&entries).expect("layout");
    }

    fn failure(output: OutputId) -> DrmApplyFailure {
        DrmApplyFailure {
            output,
            message: "modeset failed".to_owned(),
            hdr_only: false,
            disable_output: false,
        }
    }

    #[test]
    fn partial_kms_failure_reapplies_committed_topology() {
        for hdr in [true, false] {
            let (_tmp, _display, mut kms, second) = fixture();
            kms.fail = Some(("DP-2", failure(second)));
            apply_layout(&mut kms, hdr);
            drain_batches(&mut kms);

            assert_eq!(kms.applied.len(), 4);
            assert!(
                kms.applied[2..]
                    .iter()
                    .all(|c| c.scale_120 == 120 && !c.hdr)
            );
            assert!(kms.state.display_transaction().staged().is_none());
            let saved = kms.state.monitor_store.get("DP-2").expect("saved");
            assert_eq!(saved.scale_120, Some(120));
        }
    }

    #[test]
    fn failure_outside_a_batch_keeps_per_output_fallback() {
        let (_tmp, _display, mut kms, second) = fixture();
        apply_layout(&mut kms, false);
        drain_batches(&mut kms);
        let _ = kms
            .state
            .apply_monitor_layout(&[MonitorLayoutEntry {
                name: "DP-2".to_owned(),
                scale_120: Some(180),
                ..MonitorLayoutEntry::default()
            }])
            .expect("single");
        kms.fail = Some((
            "DP-2",
            DrmApplyFailure {
                disable_output: true,
                ..failure(second)
            },
        ));
        drain_batches(&mut kms);
        assert!(!kms.state.outputs.get(second).expect("second").info.enabled);
    }

    #[test]
    fn only_real_connector_changes_count_as_hotplug() {
        let known = [(OutputId(1), 10), (OutputId(2), 20)];
        assert!(!detect_hotplug(&known, &HashSet::from([10, 20])).changed);
        let added = detect_hotplug(&known, &HashSet::from([10, 20, 30]));
        assert!(added.changed && added.disconnected.is_empty());
        let removed = detect_hotplug(&known, &HashSet::from([10]));
        assert_eq!(removed.disconnected, vec![OutputId(2)]);
    }
}
