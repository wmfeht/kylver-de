// SPDX-License-Identifier: MIT

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Instant;

use kylver_protocol::automation::{Capability, ErrorCode, Isolation};
use tokio::sync::watch;

#[cfg(test)]
mod tests;

const MAX_GRANTS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    pub uid: u32,
    pub pid: NonZeroU32,
    pub process_generation: u64,
    pub session: String,
    pub isolation: Isolation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    DefaultAudio,
    Surface(String),
    Reference(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Access {
    pub capability: Capability,
    pub target: Target,
    pub generation: u64,
}

impl Access {
    fn valid(&self, isolation: Isolation, uses: u16) -> bool {
        if uses == 0 {
            return false;
        }
        if self.capability == Capability::AudioSetMuted
            && !matches!(self.target, Target::Reference(_))
        {
            return false;
        }
        match &self.target {
            Target::DefaultAudio => self.capability == Capability::AudioInspect && uses == 1,
            Target::Surface(id) | Target::Reference(id) => {
                valid_id(id)
                    && self.capability != Capability::AudioInspect
                    && (self.capability != Capability::ForegroundInput
                        || isolation == Isolation::Sandboxed)
            }
        }
    }
}

fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_graphic())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Revocation {
    Denied,
    Timeout,
    Disconnect,
    Lock,
    Stop,
    Restart,
}

struct Grant {
    identity: Arc<()>,
    access: Access,
    until: Instant,
    remaining: u16,
    live: watch::Sender<()>,
}

impl Grant {
    fn pending(&self) -> Cancellation {
        Cancellation {
            until: self.until,
            live: self.live.subscribe(),
        }
    }

    fn owns(&self, work: &Cancellation) -> bool {
        work.live.same_channel(&self.live.subscribe())
    }
}

// Closing the grant's sender wakes every waiter, even after its last use is reserved.
#[derive(Clone, Debug)]
pub struct Cancellation {
    until: Instant,
    live: watch::Receiver<()>,
}

impl Cancellation {
    pub fn cancelled(&self, now: Instant) -> bool {
        now >= self.until || self.live.is_closed()
    }

    pub async fn wait(&self) {
        let mut live = self.live.clone();
        let _ = tokio::time::timeout_at(self.until.into(), live.changed()).await;
    }
}

#[derive(Debug)]
pub struct Consent(Cancellation);

impl Consent {
    pub fn cancellation(&self) -> &Cancellation {
        &self.0
    }
}

#[derive(Debug)]
pub struct Permit(Cancellation, Arc<()>);

impl Permit {
    pub(crate) fn identity(&self) -> &Arc<()> {
        &self.1
    }

    pub fn cancellation(&self) -> &Cancellation {
        &self.0
    }
}

pub struct Grants {
    caller: Caller,
    deadline: Instant,
    ended: Option<Revocation>,
    invalidation_epoch: u64,
    pending: Option<Grant>,
    active: Vec<Grant>,
}

impl Grants {
    pub fn new(caller: Caller, deadline: Instant) -> Result<Self, ErrorCode> {
        if !valid_id(&caller.session)
            || !matches!(
                caller.isolation,
                Isolation::Sandboxed | Isolation::LocalUnconfined
            )
        {
            return Err(ErrorCode::InvalidArgument);
        }
        Ok(Self {
            caller,
            deadline,
            ended: None,
            invalidation_epoch: 0,
            pending: None,
            active: Vec::new(),
        })
    }

    pub fn revoke(&mut self, reason: Revocation) {
        self.ended.get_or_insert(reason);
        self.pending = None;
        self.active.clear();
    }

    pub fn revocation(&self) -> Option<Revocation> {
        self.ended
    }

    pub fn invalidation_epoch(&self) -> u64 {
        self.invalidation_epoch
    }

    pub fn check_caller(&mut self, caller: &Caller, now: Instant) -> Result<(), ErrorCode> {
        self.check(caller, now)
    }

    fn check(&mut self, caller: &Caller, now: Instant) -> Result<(), ErrorCode> {
        if now >= self.deadline {
            self.revoke(Revocation::Timeout);
        }
        if self.ended.is_some() {
            return Err(ErrorCode::Revoked);
        }
        if *caller != self.caller {
            return Err(ErrorCode::Denied);
        }
        self.active.retain(|grant| {
            now < grant.until && (grant.remaining > 0 || grant.live.receiver_count() > 0)
        });
        if self
            .pending
            .as_ref()
            .is_some_and(|grant| now >= grant.until)
        {
            self.pending = None;
        }
        Ok(())
    }

    pub fn invalidate(&mut self, target: &Target) {
        self.invalidation_epoch = self.invalidation_epoch.wrapping_add(1);
        self.active.retain(|grant| grant.access.target != *target);
        if self
            .pending
            .as_ref()
            .is_some_and(|g| g.access.target == *target)
        {
            self.pending = None;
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
        self.check(caller, now)?;
        if !access.valid(caller.isolation, uses) || until <= now || until > self.deadline {
            return Err(ErrorCode::Denied);
        }
        self.active.retain(|grant| {
            grant.access.target != access.target
                || (grant.access.generation == access.generation
                    && grant.access.capability != access.capability)
        });
        if self.active.len() == MAX_GRANTS {
            return Err(ErrorCode::Unavailable);
        }
        let (live, receiver) = watch::channel(());
        self.pending = Some(Grant {
            identity: Arc::new(()),
            access,
            until,
            remaining: uses,
            live,
        });
        Ok(Consent(Cancellation {
            until,
            live: receiver,
        }))
    }

    pub fn resolve(
        &mut self,
        caller: &Caller,
        consent: Consent,
        approved: bool,
        now: Instant,
    ) -> Result<(), ErrorCode> {
        self.check(caller, now)?;
        let grant = self
            .pending
            .take_if(|grant| grant.owns(&consent.0))
            .ok_or(ErrorCode::Revoked)?;
        if !approved {
            self.revoke(Revocation::Denied);
            return Err(ErrorCode::Denied);
        }
        self.active.push(grant);
        Ok(())
    }

    fn ensure_grant(
        &mut self,
        (caller, now): (&Caller, Instant),
        missing: ErrorCode,
        predicate: impl Fn(&Grant) -> bool,
    ) -> Result<(), ErrorCode> {
        self.check(caller, now)?;
        self.active
            .iter()
            .any(predicate)
            .then_some(())
            .ok_or(missing)
    }

    pub fn has_active(
        &mut self,
        caller: &Caller,
        access: &Access,
        now: Instant,
    ) -> Result<(), ErrorCode> {
        self.ensure_grant((caller, now), ErrorCode::Denied, |grant| {
            grant.access == *access && grant.remaining > 0
        })
    }

    pub fn acquire(
        &mut self,
        caller: &Caller,
        access: &Access,
        now: Instant,
    ) -> Result<Permit, ErrorCode> {
        self.check(caller, now)?;
        let grant = self
            .active
            .iter_mut()
            .find(|grant| grant.access == *access && grant.remaining > 0)
            .ok_or(ErrorCode::Denied)?;
        grant.remaining -= 1;
        Ok(Permit(grant.pending(), Arc::clone(&grant.identity)))
    }

    pub fn finish(
        &mut self,
        caller: &Caller,
        access: &Access,
        permit: Permit,
        now: Instant,
    ) -> Result<(), ErrorCode> {
        self.ensure_grant((caller, now), ErrorCode::Revoked, |grant| {
            grant.access == *access && grant.owns(&permit.0)
        })
    }
}
