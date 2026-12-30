// SPDX-License-Identifier: MIT

use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use kylver_portal::{
    RequestRegistry, SessionRegistry,
    request::{
        ActiveRequestGuard, PortalLifecycleError, is_unique_name_disconnect, validate_object_path,
    },
};
use zbus::zvariant::OwnedObjectPath;

use super::actions::{RequestBeginSpec, SessionRegSpec};

pub struct RegistryOps {
    requests: RequestRegistry,
    sessions: SessionRegistry,
    live_requests: BTreeMap<u8, ActiveRequestGuard>,
    live_sessions: BTreeMap<u8, (String, String, Arc<AtomicUsize>)>,
}

impl RegistryOps {
    pub fn new() -> Self {
        Self {
            requests: RequestRegistry::new(),
            sessions: SessionRegistry::new(),
            live_requests: BTreeMap::new(),
            live_sessions: BTreeMap::new(),
        }
    }

    pub fn active_request_count(&self) -> usize {
        self.requests.active_count()
    }

    pub fn active_session_count(&self) -> usize {
        self.sessions.active_count()
    }

    fn owner_name(owner: u8) -> String {
        format!(":1.{}", 100 + usize::from(owner % 2))
    }

    fn req_path(slot: u8) -> OwnedObjectPath {
        OwnedObjectPath::try_from(format!("/org/freedesktop/portal/desktop/request/r{slot}"))
            .expect("valid request path")
    }

    fn sess_path(slot: u8) -> OwnedObjectPath {
        OwnedObjectPath::try_from(format!("/org/freedesktop/portal/desktop/session/s{slot}"))
            .expect("valid session path")
    }

    pub fn begin_request(&mut self, spec: RequestBeginSpec) -> Result<(), (String, String)> {
        if spec.invalid_path {
            return verify_invalid_object_paths();
        }
        let path = Self::req_path(spec.slot);
        if self.live_requests.contains_key(&spec.slot) {
            return self.expect_duplicate_request(&path);
        }
        if spec.duplicate {
            return Ok(());
        }
        let guard = self
            .requests
            .begin_local(&path)
            .map_err(|e| ("begin-request".to_owned(), e.to_string()))?;
        self.live_requests.insert(spec.slot, guard);
        Ok(())
    }

    fn expect_duplicate_request(&self, path: &OwnedObjectPath) -> Result<(), (String, String)> {
        match self.requests.begin_local(path) {
            Err(PortalLifecycleError::DuplicateHandle(_)) => Ok(()),
            other => Err((
                "duplicate-request-handle".to_owned(),
                format!("expected DuplicateHandle for {path}, got {other:?}"),
            )),
        }
    }

    pub fn cancel_request(&mut self, slot: u8) -> Result<(), (String, String)> {
        let path = Self::req_path(slot);
        let existed = self.live_requests.contains_key(&slot);
        let cancelled = self.requests.cancel_by_path(path.as_str());
        if existed != cancelled {
            return Err((
                "cancel-request-mismatch".to_owned(),
                format!("existed={existed} but cancel_by_path returned {cancelled}"),
            ));
        }
        if self
            .live_requests
            .get(&slot)
            .is_some_and(|g| !g.is_cancelled())
        {
            return Err((
                "request-guard-not-cancelled".to_owned(),
                "cancel_by_path returned true but guard.is_cancelled() is false".to_owned(),
            ));
        }
        Ok(())
    }

    pub fn finish_request(
        &mut self,
        rt: &tokio::runtime::Runtime,
        slot: u8,
        drop_guard: bool,
    ) -> Result<(), (String, String)> {
        let Some(guard) = self.live_requests.remove(&slot) else {
            return Ok(());
        };
        if drop_guard {
            drop(guard);
        } else {
            rt.block_on(guard.finish());
        }
        Ok(())
    }

    pub fn cancel_all_requests(&mut self) -> Result<(), (String, String)> {
        self.requests.cancel_all();
        for (&slot, guard) in &self.live_requests {
            if !guard.is_cancelled() {
                return Err((
                    "cancel-all-missed-guard".to_owned(),
                    format!("request slot {slot} was not cancelled by cancel_all()"),
                ));
            }
        }
        Ok(())
    }

    pub fn register_session(&mut self, spec: SessionRegSpec) -> Result<(), (String, String)> {
        let path = Self::sess_path(spec.slot);
        let owner_name = Self::owner_name(spec.owner);
        if self.live_sessions.contains_key(&spec.slot) {
            return self.expect_duplicate_session(&path, owner_name);
        }
        if spec.duplicate {
            return Ok(());
        }
        let closed_hits = Arc::new(AtomicUsize::new(0));
        let hits_cb = Arc::clone(&closed_hits);
        self.sessions
            .register_local(
                path.clone(),
                Some(owner_name.clone()),
                Arc::new(move || {
                    hits_cb.fetch_add(1, Ordering::AcqRel);
                }),
            )
            .map_err(|e| ("register-session".to_owned(), e.to_string()))?;
        self.live_sessions
            .insert(spec.slot, (path.to_string(), owner_name, closed_hits));
        Ok(())
    }

    fn expect_duplicate_session(
        &self,
        path: &OwnedObjectPath,
        owner_name: String,
    ) -> Result<(), (String, String)> {
        let res = self
            .sessions
            .register_local(path.clone(), Some(owner_name), Arc::new(|| {}));
        if matches!(res, Err(PortalLifecycleError::DuplicateHandle(_))) {
            Ok(())
        } else {
            Err((
                "duplicate-session-handle".to_owned(),
                format!("expected DuplicateHandle for {path}, got {res:?}"),
            ))
        }
    }

    pub fn close_session_by_caller(
        &mut self,
        rt: &tokio::runtime::Runtime,
        slot: u8,
        caller: u8,
    ) -> Result<(), (String, String)> {
        let caller_name = Self::owner_name(caller);
        let Some((path, owner_name, hits)) = self.live_sessions.get(&slot).cloned() else {
            return Ok(());
        };
        let res = rt.block_on(
            self.sessions
                .close_session_for_caller(&path, Some(&caller_name)),
        );
        if caller_name != owner_name {
            return self.verify_denied_close(res.is_ok(), &path, &hits);
        }
        if res.is_err() {
            return Err((
                "session-close-owner-failed".to_owned(),
                format!("owner close failed: {res:?}"),
            ));
        }
        self.live_sessions.remove(&slot);
        verify_single_close_hit(&hits, "session-close-callback-count")
    }

    fn verify_denied_close(
        &self,
        allowed: bool,
        path: &str,
        hits: &AtomicUsize,
    ) -> Result<(), (String, String)> {
        if allowed {
            return Err((
                "session-close-wrong-caller-allowed".to_owned(),
                format!("non-owner closed session {path}"),
            ));
        }
        if !self.sessions.contains(path) || hits.load(Ordering::Acquire) != 0 {
            return Err((
                "session-closed-despite-access-denied".to_owned(),
                "session was torn down despite AccessDenied".to_owned(),
            ));
        }
        Ok(())
    }

    pub fn disconnect_owner(
        &mut self,
        rt: &tokio::runtime::Runtime,
        owner: u8,
    ) -> Result<(), (String, String)> {
        let owner_name = Self::owner_name(owner);
        if is_unique_name_disconnect(&owner_name, Some(&owner_name), Some(""))
            != Some(owner_name.as_str())
        {
            return Err((
                "unique-name-disconnect-check".to_owned(),
                "is_unique_name_disconnect failed for valid unique bus disconnect".to_owned(),
            ));
        }
        let matching_slots: Vec<u8> = self
            .live_sessions
            .iter()
            .filter_map(|(&slot, (_, o, _))| (o == &owner_name).then_some(slot))
            .collect();
        let closed = rt.block_on(self.sessions.close_sessions_for_owner(&owner_name));
        if closed != matching_slots.len() {
            return Err((
                "owner-disconnect-count".to_owned(),
                format!("expected {} closed, got {closed}", matching_slots.len()),
            ));
        }
        for slot in matching_slots {
            if let Some((_, _, hits)) = self.live_sessions.remove(&slot) {
                verify_single_close_hit(&hits, "owner-disconnect-cb-count")?;
            }
        }
        Ok(())
    }

    pub fn close_all_sessions(
        &mut self,
        rt: &tokio::runtime::Runtime,
    ) -> Result<(), (String, String)> {
        let entries: Vec<_> = self.live_sessions.values().cloned().collect();
        self.live_sessions.clear();
        rt.block_on(self.sessions.close_all());
        for (_, _, hits) in entries {
            verify_single_close_hit(&hits, "close-all-cb-count")?;
        }
        Ok(())
    }

    pub fn verify_invariants(&self) -> Result<(), (String, String)> {
        if self.requests.active_count() != self.live_requests.len() {
            return Err((
                "request-registry-leak".to_owned(),
                format!(
                    "RequestRegistry active_count={} != tracked {}",
                    self.requests.active_count(),
                    self.live_requests.len()
                ),
            ));
        }
        if self.sessions.active_count() != self.live_sessions.len() {
            return Err((
                "session-registry-leak".to_owned(),
                format!(
                    "SessionRegistry active_count={} != tracked {}",
                    self.sessions.active_count(),
                    self.live_sessions.len()
                ),
            ));
        }
        Ok(())
    }
}

fn verify_invalid_object_paths() -> Result<(), (String, String)> {
    if validate_object_path("not/leading/slash").is_ok()
        || validate_object_path("/bad/\x01ctrl").is_ok()
    {
        return Err((
            "invalid-object-path-accepted".to_owned(),
            "validate_object_path accepted malformed path".to_owned(),
        ));
    }
    Ok(())
}

fn verify_single_close_hit(hits: &AtomicUsize, label: &str) -> Result<(), (String, String)> {
    let count = hits.load(Ordering::Acquire);
    if count != 1 {
        return Err((
            label.to_owned(),
            format!("expected 1 close callback, got {count}"),
        ));
    }
    Ok(())
}
