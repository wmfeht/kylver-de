// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};

use crate::gpu_policy::is_internal_panel_connector;
use crate::output::OutputId;
use crate::power::{DesiredOutputPower, PowerOutputInput, PowerState};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DisplayMode {
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutputTopology<P> {
    pub name: String,
    pub user_enabled: bool,
    pub mode: DisplayMode,
    pub scale_120: u32,
    pub transform: u8,
    pub x: i32,
    pub y: i32,
    pub mirror_of: Option<String>,
    pub hdr: bool,
    pub policy: P,
}

impl<P: Clone + PartialEq> OutputTopology<P> {
    #[must_use]
    pub const fn is_independent(&self) -> bool {
        self.user_enabled && self.mirror_of.is_none()
    }

    #[must_use]
    pub fn power_input(&self, id: OutputId) -> PowerOutputInput {
        PowerOutputInput {
            id,
            user_enabled: self.user_enabled,
            is_internal: is_internal_panel_connector(&self.name),
        }
    }

    #[must_use]
    pub fn safe_fallback(&self) -> Self {
        Self {
            user_enabled: true,
            mirror_of: None,
            hdr: false,
            ..self.clone()
        }
    }

    const fn apply_rank(&self) -> u8 {
        if self.is_independent() {
            0
        } else if self.user_enabled {
            1
        } else {
            2
        }
    }

    pub(super) fn rebase(&mut self, before: &Self, after: &Self) {
        rebase_field(&mut self.name, &before.name, &after.name);
        rebase_field(
            &mut self.user_enabled,
            &before.user_enabled,
            &after.user_enabled,
        );
        rebase_field(&mut self.mode, &before.mode, &after.mode);
        rebase_field(&mut self.scale_120, &before.scale_120, &after.scale_120);
        rebase_field(&mut self.transform, &before.transform, &after.transform);
        rebase_field(&mut self.x, &before.x, &after.x);
        rebase_field(&mut self.y, &before.y, &after.y);
        rebase_field(&mut self.mirror_of, &before.mirror_of, &after.mirror_of);
        rebase_field(&mut self.hdr, &before.hdr, &after.hdr);
        rebase_field(&mut self.policy, &before.policy, &after.policy);
    }
}

fn rebase_field<T: Clone + PartialEq>(target: &mut T, before: &T, after: &T) {
    if before != after {
        target.clone_from(after);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputDiff<P> {
    pub id: OutputId,
    pub from: OutputTopology<P>,
    pub to: OutputTopology<P>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayTopology<P> {
    outputs: BTreeMap<OutputId, OutputTopology<P>>,
}

impl<P> Default for DisplayTopology<P> {
    fn default() -> Self {
        Self {
            outputs: BTreeMap::new(),
        }
    }
}

impl<P> FromIterator<(OutputId, OutputTopology<P>)> for DisplayTopology<P> {
    fn from_iter<I: IntoIterator<Item = (OutputId, OutputTopology<P>)>>(iter: I) -> Self {
        Self {
            outputs: iter.into_iter().collect(),
        }
    }
}

impl<P: Clone + PartialEq> DisplayTopology<P> {
    #[must_use]
    pub fn get(&self, id: OutputId) -> Option<&OutputTopology<P>> {
        self.outputs.get(&id)
    }

    pub(super) fn get_mut(&mut self, id: OutputId) -> Option<&mut OutputTopology<P>> {
        self.outputs.get_mut(&id)
    }

    pub fn insert(&mut self, id: OutputId, output: OutputTopology<P>) {
        self.outputs.insert(id, output);
    }

    pub(super) fn remove(&mut self, id: OutputId) {
        self.outputs.remove(&id);
    }

    pub(super) fn disconnect(&mut self, id: OutputId) {
        let Some(gone) = self.outputs.remove(&id) else {
            return;
        };
        for out in self.outputs.values_mut() {
            if out.mirror_of.as_deref() == Some(gone.name.as_str()) {
                out.mirror_of = None;
            }
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (OutputId, &OutputTopology<P>)> {
        self.outputs.iter().map(|(&id, out)| (id, out))
    }

    #[must_use]
    pub fn id_by_name(&self, name: &str) -> Option<OutputId> {
        self.iter()
            .find(|(_, out)| out.name == name)
            .map(|(id, _)| id)
    }

    #[must_use]
    pub fn power_inputs(&self) -> Vec<PowerOutputInput> {
        self.iter().map(|(id, out)| out.power_input(id)).collect()
    }

    #[must_use]
    pub fn desired_power(&self, id: OutputId, power: &PowerState) -> Option<DesiredOutputPower> {
        let input = self.get(id)?.power_input(id);
        Some(power.resolve_output(input, &self.power_inputs()))
    }

    #[must_use]
    pub fn changed_outputs(&self, next: &Self) -> BTreeSet<OutputId> {
        next.iter()
            .filter(|&(id, out)| self.get(id).is_some_and(|prev| prev != out))
            .map(|(id, _)| id)
            .collect()
    }

    #[must_use]
    pub fn diff(&self, next: &Self, included: &BTreeSet<OutputId>) -> Vec<OutputDiff<P>> {
        let mut ids = self.changed_outputs(next);
        ids.extend(included.iter().copied());
        next.apply_order(&ids)
            .into_iter()
            .filter_map(|id| {
                Some(OutputDiff {
                    id,
                    from: self.get(id)?.clone(),
                    to: next.get(id)?.clone(),
                })
            })
            .collect()
    }

    fn apply_order(&self, ids: &BTreeSet<OutputId>) -> Vec<OutputId> {
        let mut ranked: Vec<(OutputId, &OutputTopology<P>)> =
            self.iter().filter(|(id, _)| ids.contains(id)).collect();
        ranked.sort_by_key(|(_, out)| out.apply_rank());
        let mut visited = BTreeSet::new();
        let mut ordered = Vec::with_capacity(ranked.len());
        for (id, _) in ranked {
            self.visit_with_mirror_targets(id, ids, &mut visited, &mut ordered);
        }
        ordered
    }

    fn visit_with_mirror_targets(
        &self,
        id: OutputId,
        ids: &BTreeSet<OutputId>,
        visited: &mut BTreeSet<OutputId>,
        ordered: &mut Vec<OutputId>,
    ) {
        if !visited.insert(id) {
            return;
        }
        if let Some(target) = self.mirror_target(id).filter(|t| ids.contains(t)) {
            self.visit_with_mirror_targets(target, ids, visited, ordered);
        }
        ordered.push(id);
    }

    fn mirror_target(&self, id: OutputId) -> Option<OutputId> {
        let out = self.get(id).filter(|out| out.user_enabled)?;
        self.id_by_name(out.mirror_of.as_deref()?)
    }

    pub(super) fn ensure_enabled_output(
        &mut self,
        preferred: &BTreeSet<OutputId>,
        fallback: &BTreeSet<OutputId>,
    ) -> Option<OutputId> {
        if self.iter().any(|(_, out)| out.is_independent()) {
            return None;
        }
        let rescued = preferred
            .iter()
            .chain(fallback)
            .copied()
            .find(|&id| self.get(id).is_some())?;
        let out = self.get_mut(rescued)?;
        *out = out.safe_fallback();
        Some(rescued)
    }
}
