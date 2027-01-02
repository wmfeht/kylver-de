// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use kylver_core::{MonitorIdentity, OutputId, guard_empty_edid};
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
    while !batch.is_empty() {
        apply_batch(target, &batch);
        batch = take_batch(target.state());
    }
    target.state().settle_display_backend();
}

fn apply_batch(target: &mut impl DisplayBatchTarget, batch: &[PendingOutputChange]) {
    let rollbacks = target.state().display_transaction().rollback_count();
    for change in batch {
        // A nested reconcile (overflow promotion) may have rolled the transaction back.
        if target.state().display_transaction().rollback_count() != rollbacks {
            return;
        }
        if is_superseded(target.state(), change) {
            continue;
        }
        let Err(failure) = target.apply(change) else {
            continue;
        };
        if report_failure(target.state(), &failure) {
            return;
        }
    }
}

fn is_superseded(state: &KylverState, change: &PendingOutputChange) -> bool {
    state
        .outputs
        .output_by_name(&change.name)
        .is_some_and(|out| out.pending_change.is_some())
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

fn detect_hotplug<K: Eq + Hash + Copy>(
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

// The core identity is renamed on multi-GPU collisions and is not refreshed for every probe,
// so swaps are judged against the last identity discovered on each physical connector.
#[derive(Debug)]
pub(super) struct ConnectorIdentities<G = DrmNode, K = connector::Handle> {
    by_gpu: HashMap<G, HashMap<K, MonitorIdentity>>,
}

impl<G: Eq + Hash, K: Eq + Hash + Copy> ConnectorIdentities<G, K> {
    fn new() -> Self {
        Self {
            by_gpu: HashMap::new(),
        }
    }

    fn forget(&mut self, gpu: G) {
        self.by_gpu.remove(&gpu);
    }

    fn refresh(&mut self, gpu: G, probed: &HashMap<K, MonitorIdentity>) -> bool {
        let previous = self.by_gpu.remove(&gpu).unwrap_or_default();
        let mut swapped = false;
        let mut next = HashMap::with_capacity(probed.len());
        for (&key, identity) in probed {
            let identity = edid_only(identity);
            let prev = previous.get(&key);
            let guarded = guard_empty_edid(prev, identity);
            swapped |= prev.is_some_and(|prev| prev.edid_valid && *prev != guarded);
            next.insert(key, guarded);
        }
        self.by_gpu.insert(gpu, next);
        swapped
    }

    fn observe(
        &mut self,
        gpu: G,
        known: &[(OutputId, K)],
        probed: &HashMap<K, MonitorIdentity>,
    ) -> HotplugDelta {
        let swapped = self.refresh(gpu, probed);
        let mut delta = detect_hotplug(known, &probed.keys().copied().collect());
        delta.changed |= swapped;
        delta
    }
}

fn edid_only(identity: &MonitorIdentity) -> MonitorIdentity {
    MonitorIdentity {
        mst_path: None,
        gpu_pci_slot: None,
        connector_name: String::new(),
        ..identity.clone()
    }
}

impl ConnectorIdentities {
    pub(super) fn seeded(discovered: &[(DrmNode, DiscoveredConnector)]) -> Self {
        let mut by_gpu: HashMap<DrmNode, HashMap<connector::Handle, MonitorIdentity>> =
            HashMap::new();
        for (gpu, disc) in discovered {
            by_gpu
                .entry(*gpu)
                .or_default()
                .insert(disc.connector, disc.monitor_identity.clone());
        }
        let mut identities = Self::new();
        for (gpu, probed) in by_gpu {
            identities.refresh(gpu, &probed);
        }
        identities
    }
}

// CRTC allocation reads live slot state, so the rollback must reach KMS before it runs.
// Overflow connectors are left to that allocation, which picks up their restored state.
pub(super) fn rollback_before_hotplug(
    rt: &mut DrmRuntime,
    gpu_node: DrmNode,
    connected: &HashMap<connector::Handle, &DiscoveredConnector>,
) {
    let known = known_connectors(rt, gpu_node);
    let probed = connected
        .iter()
        .map(|(&key, disc)| (key, disc.monitor_identity.clone()))
        .collect();
    let delta = rt.connector_identities.observe(gpu_node, &known, &probed);
    if !delta.changed || rt.state.display_transaction().staged().is_none() {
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
    rt.connector_identities.forget(gpu_node);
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
        nested: Option<fn(&mut KylverState)>,
    }

    impl DisplayBatchTarget for FakeKms {
        fn state(&mut self) -> &mut KylverState {
            &mut self.state
        }

        fn apply(&mut self, change: &PendingOutputChange) -> Result<(), DrmApplyFailure> {
            self.applied.push(change.clone());
            if let Some(nested) = self.nested.take() {
                nested(&mut self.state);
            }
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
            nested: None,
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

    #[test]
    fn only_a_nested_rollback_abandons_the_rest_of_a_batch() {
        let (_tmp, _display, mut kms, second) = fixture();
        apply_layout(&mut kms, true);
        kms.nested = Some(|state| {
            let first = state.primary_output().expect("primary").id;
            let managed = state.outputs.get_mut(first).expect("primary");
            managed.pending_change = Some(PendingOutputChange {
                name: "DP-1".to_owned(),
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
                scale_120: 180,
                transform: 0,
                x: 0,
                y: 0,
                enabled: true,
                mirror_of: None,
                vrr: managed.info.vrr,
                tearing: managed.info.tearing,
                hdr: true,
            });
        });
        drain_batches(&mut kms);
        let names: Vec<&str> = kms.applied.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["DP-1", "DP-2", "DP-1"]);

        kms.applied.clear();
        let _ = kms.state.revert_output_hdr("DP-1").expect("revert");
        drain_batches(&mut kms);
        kms.applied.clear();
        apply_layout(&mut kms, true);
        kms.nested = Some(|state| state.rollback_display_for_hotplug(Vec::new()));
        drain_batches(&mut kms);
        assert!(kms.applied[1..].iter().all(|c| c.scale_120 == 120));
        assert_eq!(
            kms.state
                .outputs
                .get(second)
                .expect("second")
                .info
                .scale_120,
            120
        );
    }

    fn monitor(connector: &str, serial: &str) -> MonitorIdentity {
        MonitorIdentity {
            pnp_id: "DEL".to_owned(),
            product_code: Some(0x1234),
            serial: serial.to_owned(),
            edid_hash: Some(serial.len() as u64),
            gpu_pci_slot: Some("0000:01:00.0".to_owned()),
            connector_name: connector.to_owned(),
            edid_valid: true,
            ..MonitorIdentity::default()
        }
    }

    fn probe(identity: MonitorIdentity) -> HashMap<u32, MonitorIdentity> {
        HashMap::from([(10, identity)])
    }

    fn reconcile(
        state: &mut KylverState,
        identities: &mut ConnectorIdentities<u8, u32>,
        gpu: u8,
        known: OutputId,
        identity: MonitorIdentity,
    ) {
        let delta = identities.observe(gpu, &[(known, 10)], &probe(identity));
        if delta.changed {
            state.rollback_display_for_hotplug(delta.disconnected);
        }
    }

    #[test]
    fn disambiguated_multi_gpu_names_are_not_swaps() {
        let (_tmp, _display, mut kms, second) = fixture();
        let first = kms.state.primary_output().expect("primary").id;
        let mut identities = ConnectorIdentities::new();
        let names = kylver_core::disambiguate_connector_names(&[
            ("HDMI-A-1", "/dev/dri/card0"),
            ("HDMI-A-1", "/dev/dri/card1"),
        ]);
        assert_ne!(names[0], "HDMI-A-1");
        for (gpu, (id, name)) in (0_u8..).zip([first, second].into_iter().zip(names)) {
            let _ = identities.refresh(gpu, &probe(monitor("HDMI-A-1", "A")));
            kms.state
                .dispatch(kylver_core::Action::SetOutputMonitorIdentity {
                    output: id,
                    identity: Box::new(monitor("HDMI-A-1", "A")),
                });
            let mut info = kms.state.outputs.get(id).expect("output").info.clone();
            info.name = name;
            let _ = kms.state.reconfigure_output(id, info).expect("rename");
        }
        let renamed = kms
            .state
            .outputs
            .get(first)
            .expect("first")
            .info
            .name
            .clone();
        let _ = kms
            .state
            .set_output_hdr_enabled(&renamed, true)
            .expect("stage");

        for gpu_and_id in [(0, first), (1, second)] {
            let (gpu, id) = gpu_and_id;
            reconcile(
                &mut kms.state,
                &mut identities,
                gpu,
                id,
                monitor("HDMI-A-1", "A"),
            );
            let empty = MonitorIdentity::connector_only("HDMI-A-1");
            reconcile(&mut kms.state, &mut identities, gpu, id, empty);
            reconcile(
                &mut kms.state,
                &mut identities,
                gpu,
                id,
                monitor(&renamed, "A"),
            );
        }
        assert!(kms.state.display_transaction().is_awaiting(first));

        reconcile(
            &mut kms.state,
            &mut identities,
            1,
            second,
            monitor("HDMI-A-1", "BB"),
        );
        assert!(kms.state.display_transaction().staged().is_none());
    }

    #[test]
    fn edid_change_before_a_transaction_is_absorbed() {
        let (_tmp, _display, mut kms, second) = fixture();
        kms.state
            .dispatch(kylver_core::Action::SetOutputMonitorIdentity {
                output: second,
                identity: Box::new(monitor("DP-2", "A")),
            });
        let mut identities = ConnectorIdentities::new();
        let _ = identities.refresh(0, &probe(monitor("DP-2", "A")));
        reconcile(
            &mut kms.state,
            &mut identities,
            0,
            second,
            monitor("DP-2", "BB"),
        );

        apply_layout(&mut kms, true);
        reconcile(
            &mut kms.state,
            &mut identities,
            0,
            second,
            monitor("DP-2", "BB"),
        );
        assert!(kms.state.display_transaction().staged().is_some());
    }

    #[test]
    fn genuine_swap_counts_as_hotplug_once() {
        let known = [(OutputId(1), 10)];
        let mut identities = ConnectorIdentities::new();
        let _ = identities.refresh(0, &probe(monitor("DP-1", "A")));
        let empty = probe(MonitorIdentity::connector_only("DP-1"));
        assert!(!identities.observe(0, &known, &empty).changed);

        let swapped = probe(monitor("DP-1", "BB"));
        let delta = identities.observe(0, &known, &swapped);
        assert!(delta.changed && delta.disconnected.is_empty());
        assert!(!identities.observe(0, &known, &swapped).changed);

        identities.forget(0);
        assert!(identities.observe(0, &[], &swapped).changed);
    }
}
