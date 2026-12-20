// SPDX-License-Identifier: MIT

//! Advertise heads and reconcile their mode resources with registry snapshots.
use super::{
    AdaptiveSyncState, Arc, AtomicBool, BTreeMap, BoundHead, BoundMode, Client, DisplayHandle,
    HeadIdentity, KylverState, ModeSpec, Ordering, OutputHeadData, OutputHeadSnapshot, OutputId,
    OutputManagerId, OutputModeData, OutputRegistry, OutputSummary, Resource, ZwlrOutputHeadV1,
    ZwlrOutputManagerV1, ZwlrOutputModeV1, quarter_turns_to_wl_transform,
};
use std::collections::BTreeSet;

impl OutputHeadSnapshot {
    fn from_summary(info: &OutputSummary) -> Self {
        let current_mode = ModeSpec {
            width: info.width.max(1),
            height: info.height.max(1),
            refresh_mhz: info.refresh_mhz.max(1_000),
        };
        let modes = effective_modes(info, current_mode);
        let description = if info.description.trim().is_empty() {
            info.name.clone()
        } else {
            info.description.clone()
        };
        let adaptive_sync = if info.vrr_capable && info.vrr != crate::monitors::VrrMode::Off {
            AdaptiveSyncState::Enabled
        } else {
            AdaptiveSyncState::Disabled
        };
        Self {
            identity: HeadIdentity {
                name: info.name.clone(),
                description,
                physical_width_mm: info.physical_width_mm,
                physical_height_mm: info.physical_height_mm,
                make: info.make.clone(),
                model: info.model.clone(),
                serial: info.serial.clone(),
            },
            modes,
            enabled: info.enabled,
            current_mode,
            x: info.x,
            y: info.y,
            transform: info.transform % 4,
            scale_120: info.scale_120.clamp(60, 480),
            adaptive_sync,
        }
    }
}

pub(super) fn effective_modes(info: &OutputSummary, current_mode: ModeSpec) -> Vec<ModeSpec> {
    let mut modes = Vec::with_capacity(info.available_modes.len() + 1);
    for m in &info.available_modes {
        let spec = ModeSpec {
            width: m.width.max(1),
            height: m.height.max(1),
            refresh_mhz: m.refresh_mhz.max(1_000),
        };
        if !modes.contains(&spec) {
            modes.push(spec);
        }
    }
    if !modes.contains(&current_mode) {
        modes.push(current_mode);
    }
    modes
}

pub(super) fn snapshot_registry(
    outputs: &OutputRegistry,
) -> BTreeMap<OutputId, OutputHeadSnapshot> {
    outputs
        .iter()
        .map(|managed| (managed.id, OutputHeadSnapshot::from_summary(&managed.info)))
        .collect()
}

pub(super) struct ManagerClient<'a> {
    pub(super) manager: &'a ZwlrOutputManagerV1,
    pub(super) manager_id: OutputManagerId,
    pub(super) display: &'a DisplayHandle,
    pub(super) client: &'a Client,
}

impl ManagerClient<'_> {
    pub(super) fn sync(
        &self,
        heads: &mut BTreeMap<OutputId, BoundHead>,
        current: &BTreeMap<OutputId, OutputHeadSnapshot>,
        next_head_gen: &mut u64,
    ) -> bool {
        let mut changed = Self::finish_obsolete(heads, current);
        for (&id, snap) in current {
            if self.sync_head(heads.entry(id), snap, next_head_gen) {
                changed = true;
            }
        }
        changed
    }

    fn sync_head(
        &self,
        entry: std::collections::btree_map::Entry<'_, OutputId, BoundHead>,
        snap: &OutputHeadSnapshot,
        next_head_gen: &mut u64,
    ) -> bool {
        use std::collections::btree_map::Entry;
        let id = *entry.key();
        match entry {
            Entry::Occupied(mut slot) => slot.get_mut().update(self, id, snap),
            Entry::Vacant(slot) => {
                let generation = *next_head_gen;
                *next_head_gen = next_head_gen.wrapping_add(1).max(1);
                let Some(head) = self.create_head(id, generation, snap) else {
                    return false;
                };
                slot.insert(head);
                true
            }
        }
    }

    fn finish_obsolete(
        heads: &mut BTreeMap<OutputId, BoundHead>,
        current: &BTreeMap<OutputId, OutputHeadSnapshot>,
    ) -> bool {
        let mut changed = false;

        // Finish heads that disappeared or whose immutable identity changed.
        let to_remove: Vec<OutputId> = heads
            .iter()
            .filter(|(out_id, existing)| {
                current
                    .get(out_id)
                    .is_none_or(|snap| snap.identity != existing.last_sent.identity)
            })
            .map(|(&out_id, _)| out_id)
            .collect();

        for out_id in to_remove {
            if let Some(existing) = heads.remove(&out_id) {
                existing.finish();
                changed = true;
            }
        }
        changed
    }

    pub(super) fn create_head(
        &self,
        output_id: OutputId,
        head_generation: u64,
        snap: &OutputHeadSnapshot,
    ) -> Option<BoundHead> {
        let head_version = self.manager.version();
        let finished = Arc::new(AtomicBool::new(false));
        let head_res = self
            .client
            .create_resource::<ZwlrOutputHeadV1, OutputHeadData, KylverState>(
                self.display,
                head_version,
                OutputHeadData {
                    manager_id: self.manager_id,
                    output_id,
                    head_generation,
                    finished: Arc::clone(&finished),
                },
            )
            .ok()?;
        self.manager.head(&head_res);

        snap.identity.send(&head_res, head_version);
        let mut head = BoundHead {
            version: head_version,
            resource: head_res,
            head_generation,
            finished,
            modes: Vec::with_capacity(snap.modes.len()),
            last_sent: snap.clone(),
        };
        for (idx, &spec) in snap.modes.iter().enumerate() {
            if let Some(mode) =
                self.create_mode(&head, head.mode_data(self, output_id, spec), idx == 0)
            {
                head.modes.push(mode);
            }
        }

        head.resource.enabled(i32::from(snap.enabled));
        if snap.enabled {
            head.send_enabled(snap, None, false);
        }
        Some(head)
    }

    fn create_mode(
        &self,
        head: &BoundHead,
        data: OutputModeData,
        preferred: bool,
    ) -> Option<BoundMode> {
        let spec = data.spec;
        let mode_res = self
            .client
            .create_resource::<ZwlrOutputModeV1, OutputModeData, KylverState>(
                self.display,
                head.version.min(3),
                data,
            )
            .ok()?;
        head.resource.mode(&mode_res);
        let w = i32::try_from(spec.width).unwrap_or(i32::MAX);
        let h = i32::try_from(spec.height).unwrap_or(i32::MAX);
        mode_res.size(w, h);
        if spec.refresh_mhz > 0 {
            let hz = i32::try_from(spec.refresh_mhz).unwrap_or(i32::MAX);
            mode_res.refresh(hz);
        }
        if preferred {
            mode_res.preferred();
        }
        Some(BoundMode {
            spec,
            resource: mode_res,
        })
    }
}

impl HeadIdentity {
    fn send(&self, head_res: &ZwlrOutputHeadV1, head_version: u32) {
        head_res.name(self.name.clone());
        head_res.description(self.description.clone());
        if self.physical_width_mm > 0 && self.physical_height_mm > 0 {
            let pw = i32::try_from(self.physical_width_mm).unwrap_or(i32::MAX);
            let ph = i32::try_from(self.physical_height_mm).unwrap_or(i32::MAX);
            head_res.physical_size(pw, ph);
        }
        if head_version < 2 {
            return;
        }
        if !self.make.is_empty() {
            head_res.make(self.make.clone());
        }
        if !self.model.is_empty() {
            head_res.model(self.model.clone());
        }
        if !self.serial.is_empty() {
            head_res.serial_number(self.serial.clone());
        }
    }
}

impl BoundHead {
    fn finish(self) {
        self.finished.store(true, Ordering::Relaxed);
        for mode in self.modes {
            mode.resource.finished();
        }
        self.resource.finished();
    }

    fn mode_data(
        &self,
        peer: &ManagerClient<'_>,
        output_id: OutputId,
        spec: ModeSpec,
    ) -> OutputModeData {
        OutputModeData {
            manager_id: peer.manager_id,
            output_id,
            head_generation: self.head_generation,
            spec,
        }
    }

    fn update(
        &mut self,
        peer: &ManagerClient<'_>,
        output_id: OutputId,
        next: &OutputHeadSnapshot,
    ) -> bool {
        if self.last_sent == *next {
            return false;
        }
        let recreated = self.sync_modes(peer, output_id, next);
        if self.last_sent.enabled != next.enabled {
            self.resource.enabled(i32::from(next.enabled));
        }
        if next.enabled {
            let previous = self.last_sent.enabled.then_some(&self.last_sent);
            self.send_enabled(next, previous, recreated);
        }

        self.last_sent = next.clone();
        true
    }

    fn sync_modes(
        &mut self,
        peer: &ManagerClient<'_>,
        output_id: OutputId,
        next: &OutputHeadSnapshot,
    ) -> bool {
        if self.last_sent.modes == next.modes {
            return false;
        }
        self.finish_removed_modes(next);
        let mut recreated = false;
        for (idx, &spec) in next.modes.iter().enumerate() {
            if self.modes.iter().any(|m| m.spec == spec) {
                continue;
            }
            let data = self.mode_data(peer, output_id, spec);
            let Some(mode) = peer.create_mode(self, data, idx == 0) else {
                continue;
            };
            if spec == next.current_mode {
                recreated = true;
            }
            self.modes.push(mode);
        }
        recreated
    }

    fn finish_removed_modes(&mut self, next: &OutputHeadSnapshot) {
        let next_set: BTreeSet<ModeSpec> = next.modes.iter().copied().collect();
        let mut retained = Vec::with_capacity(next.modes.len());
        for mode in self.modes.drain(..) {
            if next_set.contains(&mode.spec) {
                retained.push(mode);
            } else {
                mode.resource.finished();
            }
        }
        self.modes = retained;
    }

    // A newly enabled head needs all properties, even when their values did not change.
    fn send_enabled(
        &self,
        next: &OutputHeadSnapshot,
        previous: Option<&OutputHeadSnapshot>,
        recreated: bool,
    ) {
        if recreated || previous.is_none_or(|old| old.current_mode != next.current_mode) {
            self.send_current_mode(next.current_mode);
        }
        self.send_geometry(next, previous);
        if previous.is_none_or(|old| old.adaptive_sync != next.adaptive_sync) && self.version >= 4 {
            self.resource.adaptive_sync(next.adaptive_sync);
        }
    }

    fn send_geometry(&self, next: &OutputHeadSnapshot, previous: Option<&OutputHeadSnapshot>) {
        if previous.is_none_or(|old| old.x != next.x || old.y != next.y) {
            self.resource.position(next.x, next.y);
        }
        if previous.is_none_or(|old| old.transform != next.transform) {
            self.resource
                .transform(quarter_turns_to_wl_transform(next.transform));
        }
        if previous.is_none_or(|old| old.scale_120 != next.scale_120) {
            self.resource.scale(f64::from(next.scale_120) / 120.0);
        }
    }

    fn send_current_mode(&self, spec: ModeSpec) {
        if let Some(mode) = self.modes.iter().find(|mode| mode.spec == spec) {
            self.resource.current_mode(&mode.resource);
        }
    }
}
