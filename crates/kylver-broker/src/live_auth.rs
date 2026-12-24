// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet, VecDeque};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

use kylver_protocol::automation::{ErrorCode, Isolation};
use kylver_protocol::ipc::broker::{TrustedExecutable, scene::path as scene_path};
use rustix::process::geteuid;
use serde_json::{Value, json};

use crate::grants::{Access, Caller, Grants, Permit, Revocation, Target};
use crate::scene::{ActivityWatch, SceneKind, SceneScope, SceneSnapshot, WatchedScene};

#[cfg(test)]
mod tests;

const MAX_REVOKED_IDS: usize = 256;
const PROTECTED_FIELD_KEYS: &[&str] = &[
    "title",
    "text",
    "pixels",
    "png",
    "app_id",
    "name",
    "secret",
    "password",
    "clipboard",
    "wallpaper",
    "content",
    "value",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LeaseId(u64);

impl LeaseId {
    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Debug)]
pub struct LeasePermit {
    pub lease_id: LeaseId,
    pub permit: Permit,
}

#[derive(Clone, Copy, Debug)]
pub struct SceneEndpoint<'a> {
    pub control_socket: &'a Path,
    pub candidate: &'a Path,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptOutcome {
    Approved,
    Denied,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptSummary {
    pub session: String,
    pub isolation: Isolation,
    pub access: Access,
    pub uses: u16,
    pub until: Instant,
    pub scene_kind: SceneKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CancelEvent {
    Stop,
    Lock,
    Disconnect,
    Timeout,
    Restart,
    Denied,
    OutputEpochChanged { output_id: u64, new_epoch: u64 },
    SurfaceProtected { target: Target },
}

pub struct LeaseRequest {
    pub access: Access,
    pub uses: u16,
    pub now: Instant,
    pub until: Instant,
    pub scene: WatchedScene,
    pub activity: ActivityWatch,
    pub protected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SceneBaseline {
    kind: SceneKind,
    output_id: u64,
    output_epoch: u64,
    structural_revision: u64,
    grant_id: u64,
}

impl SceneBaseline {
    fn from_snapshot(snapshot: SceneSnapshot) -> Result<Self, ErrorCode> {
        let output_id = snapshot.output_id();
        let output_epoch = snapshot.output_epoch();
        let structural_revision = snapshot.structural_revision();
        if [output_id, output_epoch, structural_revision].contains(&0) {
            return Err(ErrorCode::StaleFrame);
        }
        Ok(Self {
            kind: snapshot.kind(),
            output_id,
            output_epoch,
            structural_revision,
            grant_id: snapshot.grant_id(),
        })
    }

    fn matches(self, snapshot: SceneSnapshot) -> bool {
        self.kind == snapshot.kind()
            && self.output_id == snapshot.output_id()
            && self.output_epoch == snapshot.output_epoch()
            && self.structural_revision == snapshot.structural_revision()
            && self.grant_id == snapshot.grant_id()
    }
}

struct LiveLease {
    access: Access,
    baseline: SceneBaseline,
    until: Instant,
    scene: WatchedScene,
    activity: ActivityWatch,
    protected: bool,
}

impl LiveLease {
    fn validate(&self, now: Instant) -> Result<SceneSnapshot, ErrorCode> {
        if self.protected {
            return Err(ErrorCode::ProtectedSurface);
        }
        if now >= self.until || !self.activity.current() {
            return Err(ErrorCode::Revoked);
        }
        let snapshot = self.scene.current().ok_or(ErrorCode::Revoked)?;
        self.baseline
            .matches(snapshot)
            .then_some(snapshot)
            .ok_or(ErrorCode::Revoked)
    }
}

fn has_clean_absolute_components(path: &Path) -> bool {
    path.is_absolute()
        && path
            .components()
            .all(|component| matches!(component, Component::RootDir | Component::Normal(_)))
        && path
            .as_os_str()
            .as_bytes()
            .split(|&byte| byte == b'/')
            .all(|segment| segment != b"." && segment != b"..")
}

fn is_private_dir(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_dir() && meta.uid() == geteuid().as_raw() && meta.mode() & 0o077 == 0
}

fn verify_private_parent(path: &Path) -> Result<(), ErrorCode> {
    let parent = path.parent().ok_or(ErrorCode::Denied)?;
    let mut current = PathBuf::new();
    for component in parent.components() {
        current.push(component);
        let meta = std::fs::symlink_metadata(&current).map_err(|_| ErrorCode::Denied)?;
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return Err(ErrorCode::Denied);
        }
    }
    let meta = std::fs::symlink_metadata(parent).map_err(|_| ErrorCode::Denied)?;
    if !is_private_dir(&meta) {
        return Err(ErrorCode::Denied);
    }
    Ok(())
}

pub fn validate_scene_endpoint(endpoint: SceneEndpoint<'_>) -> Result<PathBuf, ErrorCode> {
    let control = endpoint.control_socket;
    let candidate = endpoint.candidate;
    if !has_clean_absolute_components(control) || !has_clean_absolute_components(candidate) {
        return Err(ErrorCode::Denied);
    }
    if candidate == control {
        return Err(ErrorCode::Denied);
    }
    let expected = scene_path(control);
    if candidate != expected {
        return Err(ErrorCode::Denied);
    }
    verify_private_parent(candidate)?;
    let meta = std::fs::symlink_metadata(candidate).map_err(|_| ErrorCode::Denied)?;
    if !meta.file_type().is_socket() || meta.uid() != geteuid().as_raw() {
        return Err(ErrorCode::Denied);
    }
    Ok(expected)
}

pub async fn open_scene_endpoint(
    endpoint: SceneEndpoint<'_>,
    compositor: TrustedExecutable,
    scope: SceneScope,
    deadline: Instant,
) -> Result<WatchedScene, ErrorCode> {
    let path = validate_scene_endpoint(endpoint)?;
    WatchedScene::open(&path, compositor, scope, deadline)
        .await
        .ok_or(ErrorCode::Denied)
}

pub fn sanitize_scene_snapshot(snapshot: SceneSnapshot) -> Result<Value, ErrorCode> {
    let value = match snapshot {
        SceneSnapshot::Panel(panel) => json!({
            "kind": "panel",
            "structural_revision": panel.structural_revision,
            "shell_generation": panel.shell_generation,
            "wl_surface_id": panel.wl_surface_id,
            "output_id": panel.output_id,
            "output_epoch": panel.output_epoch,
            "origin_logical": panel.origin_logical,
            "size_logical": panel.size_logical,
            "scale_120": panel.scale_120,
            "last_frame_seq": panel.last_frame_seq,
            "routing": {
                "keyboard_owner": panel.routing.keyboard_owner,
                "pointer_target": panel.routing.pointer_target,
                "blocking_modal": panel.routing.blocking_modal,
            },
        }),
        SceneSnapshot::Window(window) => json!({
            "kind": "window",
            "structural_revision": window.structural_revision,
            "output_id": window.output_id,
            "output_epoch": window.output_epoch,
            "bounds_logical": window.bounds_logical,
            "scale_120": window.scale_120,
            "focused": window.focused,
            "keyboard_owner": window.keyboard_owner,
            "pointer_target": window.pointer_target,
            "blocking_modal": window.blocking_modal,
        }),
        SceneSnapshot::Output(output) => json!({
            "kind": "output",
            "structural_revision": output.structural_revision,
            "output_id": output.output_id,
            "output_epoch": output.output_epoch,
            "bounds_logical": output.bounds_logical,
            "usable_bounds_logical": output.usable_bounds_logical,
            "exclusive_zones": output.exclusive_zones,
            "scale_120": output.scale_120,
            "transform": output.transform,
            "active_workspace": output.active_workspace,
        }),
    };
    ensure_no_protected_keys(&value)?;
    Ok(value)
}

fn ensure_no_protected_keys(value: &Value) -> Result<(), ErrorCode> {
    match value {
        Value::Object(map) => {
            for (key, nested) in map {
                if PROTECTED_FIELD_KEYS.contains(&key.as_str()) {
                    return Err(ErrorCode::ProtectedSurface);
                }
                ensure_no_protected_keys(nested)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for item in items {
                ensure_no_protected_keys(item)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

pub struct LiveAuthController {
    caller: Caller,
    deadline: Instant,
    grants: Grants,
    next_lease: u64,
    leases: HashMap<LeaseId, LiveLease>,
    revoked_leases: HashSet<LeaseId>,
    revoked_order: VecDeque<LeaseId>,
}

impl LiveAuthController {
    pub fn new(caller: Caller, deadline: Instant) -> Result<Self, ErrorCode> {
        let grants = Grants::new(caller.clone(), deadline)?;
        Ok(Self {
            caller,
            deadline,
            grants,
            next_lease: 1,
            leases: HashMap::new(),
            revoked_leases: HashSet::new(),
            revoked_order: VecDeque::new(),
        })
    }

    pub fn revocation(&self) -> Option<Revocation> {
        self.grants.revocation()
    }

    pub fn active_lease_count(&self) -> usize {
        self.leases.len()
    }

    pub fn revoke(&mut self, reason: Revocation) {
        self.grants.revoke(reason);
        self.mark_all_revoked();
        self.leases.clear();
    }

    pub fn handle_event(&mut self, event: CancelEvent) {
        match event {
            CancelEvent::Stop => self.revoke(Revocation::Stop),
            CancelEvent::Lock => self.revoke(Revocation::Lock),
            CancelEvent::Disconnect => self.revoke(Revocation::Disconnect),
            CancelEvent::Timeout => self.revoke(Revocation::Timeout),
            CancelEvent::Restart => self.revoke(Revocation::Restart),
            CancelEvent::Denied => self.revoke(Revocation::Denied),
            CancelEvent::OutputEpochChanged {
                output_id,
                new_epoch,
            } => self.invalidate_output_epoch(output_id, new_epoch),
            CancelEvent::SurfaceProtected { target } => self.invalidate_target(&target),
        }
    }

    pub fn expire_if_due(&mut self, now: Instant) -> bool {
        if now >= self.deadline {
            self.revoke(Revocation::Timeout);
            return true;
        }
        let stale: Vec<LeaseId> = self
            .leases
            .iter()
            .filter_map(|(id, lease)| lease.validate(now).err().map(|_| *id))
            .collect();
        for id in stale {
            self.drop_lease(id);
        }
        self.grants.revocation().is_some()
    }

    pub fn open_lease(
        &mut self,
        caller: &Caller,
        req: LeaseRequest,
        approve: impl FnOnce(&PromptSummary) -> PromptOutcome,
    ) -> Result<LeaseId, ErrorCode> {
        self.open_lease_with_clock(caller, req, (approve, Instant::now))
    }

    fn open_lease_with_clock(
        &mut self,
        caller: &Caller,
        req: LeaseRequest,
        (approve, now_after): (
            impl FnOnce(&PromptSummary) -> PromptOutcome,
            impl FnOnce() -> Instant,
        ),
    ) -> Result<LeaseId, ErrorCode> {
        self.preflight_lease(caller, &req)?;
        let initial = req.scene.current().ok_or(ErrorCode::Revoked)?;
        let baseline = SceneBaseline::from_snapshot(initial)?;
        let consent =
            self.grants
                .request(caller, req.access.clone(), req.uses, req.until, req.now)?;
        let summary = PromptSummary {
            session: caller.session.clone(),
            isolation: caller.isolation,
            access: req.access.clone(),
            uses: req.uses,
            until: req.until,
            scene_kind: baseline.kind,
        };
        let outcome = approve(&summary);
        let post_now = now_after().max(req.now);
        if outcome != PromptOutcome::Approved {
            let timed_out = post_now >= self.deadline || post_now >= req.until;
            let result = self.grants.resolve(caller, consent, false, post_now);
            let reason = if timed_out {
                Revocation::Timeout
            } else {
                Revocation::Denied
            };
            self.revoke(reason);
            let code = if timed_out {
                ErrorCode::Revoked
            } else {
                result.err().unwrap_or(ErrorCode::Denied)
            };
            return Err(code);
        }
        if let Err(code) = self.revalidate_after_prompt(&req, baseline, post_now) {
            let reason = self.prompt_failure_reason(&req, post_now);
            self.revoke(reason);
            return Err(code);
        }
        self.grants.resolve(caller, consent, true, post_now)?;
        self.store_lease(req, baseline)
    }

    pub fn check_lease(
        &mut self,
        caller: &Caller,
        lease_id: LeaseId,
        now: Instant,
    ) -> Result<SceneSnapshot, ErrorCode> {
        self.with_live_lease((caller, now), lease_id, |grants, access, snapshot| {
            grants.has_active(caller, access, now)?;
            Ok(snapshot)
        })
    }

    pub fn acquire_lease(
        &mut self,
        caller: &Caller,
        lease_id: LeaseId,
        now: Instant,
    ) -> Result<LeasePermit, ErrorCode> {
        let permit = self.with_live_lease((caller, now), lease_id, |grants, access, _| {
            grants.acquire(caller, access, now)
        })?;
        Ok(LeasePermit { lease_id, permit })
    }

    pub fn finish_lease(
        &mut self,
        caller: &Caller,
        ticket: LeasePermit,
        now: Instant,
    ) -> Result<(), ErrorCode> {
        self.with_live_lease((caller, now), ticket.lease_id, |grants, access, _| {
            grants.finish(caller, access, ticket.permit, now)
        })
    }

    pub fn revoke_lease(&mut self, lease_id: LeaseId) {
        self.drop_lease(lease_id);
    }

    fn with_live_lease<T>(
        &mut self,
        (caller, now): (&Caller, Instant),
        lease_id: LeaseId,
        op: impl FnOnce(&mut Grants, &Access, SceneSnapshot) -> Result<T, ErrorCode>,
    ) -> Result<T, ErrorCode> {
        self.ensure_session_caller(caller, now)?;
        let (access, snapshot) = self.validate_lease(lease_id, now)?;
        op(&mut self.grants, &access, snapshot)
    }

    fn store_lease(
        &mut self,
        req: LeaseRequest,
        baseline: SceneBaseline,
    ) -> Result<LeaseId, ErrorCode> {
        let id = self.alloc_lease_id()?;
        self.leases.insert(
            id,
            LiveLease {
                access: req.access,
                baseline,
                until: req.until,
                scene: req.scene,
                activity: req.activity,
                protected: req.protected,
            },
        );
        Ok(id)
    }

    fn preflight_lease(&mut self, caller: &Caller, req: &LeaseRequest) -> Result<(), ErrorCode> {
        self.ensure_session_caller(caller, req.now)?;
        if req.protected {
            return Err(ErrorCode::ProtectedSurface);
        }
        if !matches!(req.access.target, Target::Surface(_) | Target::Reference(_)) {
            return Err(ErrorCode::Denied);
        }
        if !req.activity.current() || !req.scene.is_live() {
            return Err(ErrorCode::Denied);
        }
        Ok(())
    }

    fn prompt_failure_reason(&self, req: &LeaseRequest, now: Instant) -> Revocation {
        if now >= self.deadline || now >= req.until {
            Revocation::Timeout
        } else {
            Revocation::Stop
        }
    }

    fn revalidate_after_prompt(
        &self,
        req: &LeaseRequest,
        baseline: SceneBaseline,
        now: Instant,
    ) -> Result<(), ErrorCode> {
        if req.protected {
            return Err(ErrorCode::ProtectedSurface);
        }
        let within_bounds = now < self.deadline && now < req.until;
        if !within_bounds || !req.activity.current() {
            return Err(ErrorCode::Revoked);
        }
        let snapshot = req.scene.current().ok_or(ErrorCode::Revoked)?;
        baseline
            .matches(snapshot)
            .then_some(())
            .ok_or(ErrorCode::Revoked)
    }

    fn ensure_session_caller(&mut self, caller: &Caller, now: Instant) -> Result<(), ErrorCode> {
        if now >= self.deadline {
            self.revoke(Revocation::Timeout);
        }
        if self.grants.revocation().is_some() {
            return Err(ErrorCode::Revoked);
        }
        if caller != &self.caller {
            return Err(ErrorCode::Denied);
        }
        Ok(())
    }

    fn validate_lease(
        &mut self,
        lease_id: LeaseId,
        now: Instant,
    ) -> Result<(Access, SceneSnapshot), ErrorCode> {
        let result = match self.leases.get(&lease_id) {
            Some(lease) => lease
                .validate(now)
                .map(|snapshot| (lease.access.clone(), snapshot)),
            None if self.revoked_leases.contains(&lease_id) => return Err(ErrorCode::Revoked),
            None => return Err(ErrorCode::Denied),
        };
        match result {
            Ok(pair) => Ok(pair),
            Err(code) => {
                self.drop_lease(lease_id);
                Err(code)
            }
        }
    }

    fn invalidate_output_epoch(&mut self, output_id: u64, new_epoch: u64) {
        let stale: Vec<LeaseId> = self
            .leases
            .iter()
            .filter(|(_, lease)| {
                lease.baseline.output_id == output_id && lease.baseline.output_epoch != new_epoch
            })
            .map(|(id, _)| *id)
            .collect();
        for id in stale {
            self.drop_lease(id);
        }
    }

    fn invalidate_target(&mut self, target: &Target) {
        self.grants.invalidate(target);
        let stale: Vec<LeaseId> = self
            .leases
            .iter()
            .filter(|(_, lease)| lease.access.target == *target)
            .map(|(id, _)| *id)
            .collect();
        for id in stale {
            self.remember_revoked(id);
            self.leases.remove(&id);
        }
    }

    fn drop_lease(&mut self, lease_id: LeaseId) {
        if let Some(lease) = self.leases.remove(&lease_id) {
            self.grants.invalidate(&lease.access.target);
            self.remember_revoked(lease_id);
        }
    }

    fn mark_all_revoked(&mut self) {
        let ids: Vec<LeaseId> = self.leases.keys().copied().collect();
        for id in ids {
            self.remember_revoked(id);
        }
    }

    fn remember_revoked(&mut self, id: LeaseId) {
        if !self.revoked_leases.insert(id) {
            return;
        }
        if self.revoked_order.len() >= MAX_REVOKED_IDS
            && let Some(oldest) = self.revoked_order.pop_front()
        {
            self.revoked_leases.remove(&oldest);
        }
        self.revoked_order.push_back(id);
    }

    fn alloc_lease_id(&mut self) -> Result<LeaseId, ErrorCode> {
        let id = self.next_lease;
        self.next_lease = self
            .next_lease
            .checked_add(1)
            .ok_or(ErrorCode::Unavailable)?;
        Ok(LeaseId(id))
    }
}
