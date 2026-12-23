// SPDX-License-Identifier: MIT

use std::hash::{BuildHasher, RandomState};
use std::time::Instant;

use kylver_protocol::automation::{Capability, ErrorCode, Output};

use crate::grants::{Access, Caller, Consent, Grants, Permit, Revocation, Target};

#[cfg(test)]
mod tests;

const MAX_BINDINGS: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Window(u64),
    Output,
    Panel(String),
    Control { node: u64, item: String },
    Application { window: u64, path: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Identity {
    DefaultOutput(u32),
    Visual {
        surface: String,
        output: Output,
        item: Item,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub identity: Identity,
    pub owner_generation: u64,
    pub revision: u64,
    pub structural_revision: u64,
    pub protected: bool,
}

fn valid_key(value: &str) -> bool {
    (1..=256).contains(&value.len()) && !value.chars().any(char::is_control)
}

impl Item {
    fn same_slot(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Control { node: a, .. }, Self::Control { node: b, .. }) => a == b,
            _ => self == other,
        }
    }
}

impl Identity {
    fn valid(&self) -> bool {
        let Self::Visual {
            surface,
            output,
            item,
        } = self
        else {
            return true;
        };
        valid_key(surface)
            && valid_key(&output.target)
            && match item {
                Item::Output | Item::Window(_) => true,
                Item::Panel(key)
                | Item::Control { item: key, .. }
                | Item::Application { path: key, .. } => valid_key(key),
            }
    }

    fn supports(&self, capability: Capability) -> bool {
        match capability {
            Capability::AudioInspect | Capability::AudioSetMuted => {
                matches!(self, Self::DefaultOutput(_))
            }
            Capability::WindowManage => matches!(
                self,
                Self::Visual {
                    item: Item::Window(_),
                    ..
                }
            ),
            Capability::DesktopManage => matches!(
                self,
                Self::Visual {
                    item: Item::Output,
                    ..
                }
            ),
            Capability::Inspect
            | Capability::Capture
            | Capability::SemanticAct
            | Capability::ForegroundInput
            | Capability::RemoteDecisionsApi => matches!(self, Self::Visual { .. }),
        }
    }

    fn prefix(&self) -> char {
        match self {
            Self::DefaultOutput(_) => 'd',
            Self::Visual { item, .. } => match item {
                Item::Window(_) => 'w',
                Item::Output => 'o',
                Item::Panel(_) => 's',
                Item::Control { .. } | Item::Application { .. } => 'b',
            },
        }
    }

    fn scope(&self) -> Target {
        match self {
            Self::DefaultOutput(_) => Target::DefaultAudio,
            Self::Visual { surface, .. } => Target::Surface(surface.clone()),
        }
    }

    fn within(&self, target: &Target) -> bool {
        match (self, target) {
            (Self::DefaultOutput(_), Target::DefaultAudio) => true,
            (Self::Visual { surface, .. }, Target::Surface(id)) => surface == id,
            _ => false,
        }
    }
}

impl Snapshot {
    fn matches(&self, other: &Self) -> bool {
        self.identity == other.identity
            && self.owner_generation == other.owner_generation
            && self.revision == other.revision
    }

    fn supersedes_surface(&self, bound: &Self) -> bool {
        matches!(
            (&self.identity, &bound.identity),
            (
                Identity::Visual { surface, output, .. },
                Identity::Visual { surface: old, output: prior, .. },
            ) if surface == old && (output != prior || self.owner_generation != bound.owner_generation)
        )
    }

    fn replaces(&self, bound: &Self) -> bool {
        match (&self.identity, &bound.identity) {
            (Identity::DefaultOutput(_), Identity::DefaultOutput(_)) => true,
            (
                Identity::Visual { surface, item, .. },
                Identity::Visual {
                    surface: old,
                    item: other,
                    ..
                },
            ) => self.supersedes_surface(bound) || (surface == old && item.same_slot(other)),
            _ => false,
        }
    }
}

struct Binding {
    id: String,
    bound: Snapshot,
}

impl Binding {
    fn allows(&self, access: &Access) -> bool {
        if self.bound.owner_generation != access.generation
            || !self.bound.identity.supports(access.capability)
        {
            return false;
        }
        match &access.target {
            Target::Reference(id) => self.id == *id,
            target => self.bound.identity.within(target),
        }
    }
}

pub struct Delivery<'a> {
    pub caller: &'a Caller,
    pub access: &'a Access,
    pub permit: Permit,
    pub now: Instant,
}

pub struct References {
    grants: Grants,
    namespace: u64,
    next: u64,
    entries: Vec<Binding>,
}

impl References {
    pub fn new(grants: Grants) -> Self {
        Self {
            grants,
            // Separate even reconnects with identical caller metadata. IDs convey no authority.
            namespace: RandomState::new().hash_one(0u8),
            next: 0,
            entries: Vec::new(),
        }
    }

    pub fn request(
        &mut self,
        caller: &Caller,
        access: Access,
        uses: u16,
        until: Instant,
        now: Instant,
    ) -> Result<Consent, ErrorCode> {
        self.grants.request(caller, access, uses, until, now)
    }

    pub fn decide(
        &mut self,
        caller: &Caller,
        consent: Consent,
        approved: bool,
        now: Instant,
    ) -> Result<(), ErrorCode> {
        self.grants.resolve(caller, consent, approved, now)
    }

    pub fn acquire(
        &mut self,
        caller: &Caller,
        access: &Access,
        now: Instant,
    ) -> Result<Permit, ErrorCode> {
        self.grants.acquire(caller, access, now)
    }

    pub fn revoke(&mut self, reason: Revocation) {
        self.grants.revoke(reason);
        self.entries.clear();
    }

    pub fn invalidate(&mut self, target: &Target) {
        self.grants.invalidate(target);
        self.retire(|entry| {
            entry.bound.identity.within(target)
                || matches!(target, Target::Reference(id) if *id == entry.id)
        });
    }

    #[cfg(debug_assertions)]
    pub(crate) fn retire_surface(&mut self, surface: &str) {
        let target = Target::Surface(surface.to_owned());
        self.retire(|entry| entry.bound.identity.within(&target));
    }

    fn retire(&mut self, remove: impl Fn(&Binding) -> bool) {
        self.entries.retain(|entry| {
            if remove(entry) {
                self.grants.invalidate(&Target::Reference(entry.id.clone()));
                return false;
            }
            true
        });
    }

    fn finish(&mut self, delivery: Delivery<'_>) -> Result<(), ErrorCode> {
        self.grants.finish(
            delivery.caller,
            delivery.access,
            delivery.permit,
            delivery.now,
        )
    }

    pub fn bind(&mut self, delivery: Delivery<'_>, current: Snapshot) -> Result<String, ErrorCode> {
        let access = delivery.access;
        self.finish(delivery)?;
        if !matches!(
            access.capability,
            Capability::Inspect | Capability::AudioInspect
        ) {
            return Err(ErrorCode::Denied);
        }
        self.publish(access, vec![current])?
            .pop()
            .ok_or(ErrorCode::Unavailable)
    }

    pub fn bind_batch(
        &mut self,
        delivery: Delivery<'_>,
        current: Vec<Snapshot>,
    ) -> Result<Vec<String>, ErrorCode> {
        let access = delivery.access;
        self.finish(delivery)?;
        if access.capability != Capability::Inspect || !matches!(access.target, Target::Surface(_))
        {
            return Err(ErrorCode::Denied);
        }
        self.publish(access, current)
    }

    fn validate_scope(&mut self, access: &Access, current: &[Snapshot]) -> Result<(), ErrorCode> {
        let in_scope = || current.iter().filter(|s| s.identity.within(&access.target));
        if in_scope().any(|s| s.protected) {
            self.invalidate(&access.target);
            return Err(ErrorCode::ProtectedSurface);
        }
        if let Some(changed) = in_scope().find(|s| s.owner_generation != access.generation) {
            self.grants.invalidate(&access.target);
            self.retire(|entry| {
                entry.bound.owner_generation != changed.owner_generation
                    && entry.bound.identity.within(&access.target)
            });
            return Err(ErrorCode::Denied);
        }
        if in_scope().count() != current.len() {
            return Err(ErrorCode::Denied);
        }
        Ok(())
    }

    fn validate_observation(current: &[Snapshot]) -> Result<(), ErrorCode> {
        if current.len() > MAX_BINDINGS {
            return Err(ErrorCode::Unavailable);
        }
        for (index, snapshot) in current.iter().enumerate() {
            if !snapshot.identity.valid()
                || snapshot.structural_revision != current[0].structural_revision
                || current[..index]
                    .iter()
                    .any(|prior| snapshot.replaces(prior))
            {
                return Err(ErrorCode::InvalidArgument);
            }
        }
        Ok(())
    }

    fn publish(
        &mut self,
        access: &Access,
        current: Vec<Snapshot>,
    ) -> Result<Vec<String>, ErrorCode> {
        self.validate_scope(access, &current)?;
        Self::validate_observation(&current)?;
        let mut ids = Vec::with_capacity(current.len());
        let mut additions = Vec::new();
        let mut next = self.next;
        for bound in current {
            if let Some(entry) = self.entries.iter().find(|e| e.bound.matches(&bound)) {
                ids.push(entry.id.clone());
                continue;
            }
            next = next.checked_add(1).ok_or(ErrorCode::Unavailable)?;
            let id = format!("{}{:016x}-{next}", bound.identity.prefix(), self.namespace);
            ids.push(id.clone());
            additions.push(Binding { id, bound });
        }

        let replaced =
            |entry: &Binding| additions.iter().any(|new| new.bound.replaces(&entry.bound));
        let retained = self.entries.iter().filter(|entry| !replaced(entry)).count();
        if retained + additions.len() > MAX_BINDINGS {
            return Err(ErrorCode::Unavailable);
        }
        self.retire(replaced);
        self.entries.extend(additions);
        self.next = next;
        Ok(ids)
    }

    pub fn resolve(
        &mut self,
        delivery: Delivery<'_>,
        id: &str,
        expected_revision: Option<u64>,
        lookup: impl FnOnce(&Identity) -> Option<Snapshot>,
    ) -> Result<Snapshot, ErrorCode> {
        let access = delivery.access;
        self.finish(delivery)?;
        let entry = self
            .entries
            .iter()
            .find(|entry| entry.id == id)
            .ok_or(ErrorCode::StaleTarget)?;
        if !entry.allows(access) {
            return Err(ErrorCode::Denied);
        }
        if expected_revision.is_some_and(|rev| rev != entry.bound.revision) {
            return Err(ErrorCode::StaleTarget);
        }
        let Some(current) = lookup(&entry.bound.identity) else {
            self.invalidate(&Target::Reference(id.to_owned()));
            return Err(ErrorCode::StaleTarget);
        };
        if current.protected {
            self.invalidate(&entry.bound.identity.scope());
            return Err(ErrorCode::ProtectedSurface);
        }
        if current.matches(&entry.bound)
            && current.structural_revision >= entry.bound.structural_revision
        {
            return Ok(current);
        }
        if current.supersedes_surface(&entry.bound) {
            let scope = entry.bound.identity.scope();
            self.retire(|entry| entry.bound.identity.within(&scope));
        } else {
            self.invalidate(&Target::Reference(id.to_owned()));
        }
        Err(ErrorCode::StaleTarget)
    }
}
