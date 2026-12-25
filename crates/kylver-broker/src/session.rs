// SPDX-License-Identifier: MIT

use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use kylver_broker::images;
use kylver_broker::journal;
use kylver_broker::live_session::{LiveEndpoints, LiveSession};
use kylver_broker::mutations::{self, Lookup};
use kylver_protocol::automation::{
    Environment, ErrorCode, Hello, HelloRequest, Isolation, Limits, Operation, OutcomeStrength,
    Reply, Request, Timing, VERSION,
    command::{Command, TypedRequest},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::readiness;

mod live;
#[cfg(debug_assertions)]
mod panel;
#[cfg(debug_assertions)]
use kylver_broker::consent::panel::PanelMode;
#[cfg(debug_assertions)]
mod window;

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);
const MAX_STRENGTH: OutcomeStrength = OutcomeStrength::Accepted;
const HARNESS_KEYS: &[&str] = &["scenario", "fixture", "fault", "tick", "host"];

#[cfg(debug_assertions)]
enum Demo {
    Disabled,
    Offered,
    Requested(String),
    PanelOffered(PanelMode),
    PanelRequested(String, PanelMode),
    PanelActive(Box<panel::Active>),
    WindowOffered,
    WindowRequested(String),
    WindowActive(Box<window::Active>),
}

pub struct Session {
    #[cfg(debug_assertions)]
    demo: Demo,
    reserved: Option<String>,
    proof: Option<crate::sandbox::Proof>,
    client: Option<UnixStream>,
    live_endpoints: Option<LiveEndpoints>,
    live: Option<LiveSession>,
    deadline: Instant,
    opened: bool,
    dry_run: bool,
    journal: bool,
    history: mutations::History,
    images: images::ImageStore,
}

impl Session {
    pub fn new(deadline: Instant) -> Self {
        Self {
            #[cfg(debug_assertions)]
            demo: Demo::Disabled,
            reserved: None,
            proof: None,
            client: None,
            live_endpoints: None,
            live: None,
            deadline,
            opened: false,
            dry_run: false,
            journal: false,
            history: mutations::History::new(),
            images: images::ImageStore::new(),
        }
    }

    pub fn set_client(&mut self, client: Option<UnixStream>) {
        self.client = client;
    }

    #[cfg(debug_assertions)]
    fn is_demo_active(&self) -> bool {
        !matches!(self.demo, Demo::Disabled)
    }

    #[cfg(debug_assertions)]
    pub fn audio_demo(deadline: Instant) -> Self {
        Self {
            demo: Demo::Offered,
            ..Self::new(deadline)
        }
    }

    #[cfg(debug_assertions)]
    pub fn take_audio_request(&mut self, value: &Value) -> Option<(Value, String)> {
        use kylver_protocol::automation::command::{AudioScope, Scope, Subject};

        if !matches!(self.demo, Demo::Requested(_)) || self.expired() {
            return None;
        }
        let request = Request::deserialize(value).ok()?;
        if request.args.len() != 1 {
            return None;
        }
        let typed = request.decode(Environment::Live, MAX_STRENGTH).ok()?;
        let Command::UiInspect(inspect) = typed.command else {
            return None;
        };
        let Subject::Scope {
            scope: Scope::Audio(AudioScope::DefaultOutput),
        } = inspect.subject
        else {
            return None;
        };
        let Demo::Requested(name) = std::mem::replace(&mut self.demo, Demo::Disabled) else {
            return None;
        };
        Some((typed.id, name))
    }

    pub fn reserved(deadline: Instant, id: String, proof: Option<crate::sandbox::Proof>) -> Self {
        Self {
            reserved: Some(id),
            proof,
            ..Self::new(deadline)
        }
    }

    fn isolation(&self) -> Isolation {
        if self
            .proof
            .as_ref()
            .is_some_and(crate::sandbox::Proof::current)
        {
            Isolation::Sandboxed
        } else {
            Isolation::LocalUnconfined
        }
    }

    pub fn dispatch(&mut self, value: Value) -> Reply {
        if !self.journal {
            return self.process(value);
        }
        let Ok(op) = Operation::deserialize(&value["op"]) else {
            return self.process(value);
        };
        let dry_run = mutations::effective_dry_run(self.dry_run, value["dry_run"] == true);
        let mut reply = self.process(value);
        journal::record_or_flag(op, dry_run, &mut reply);
        reply
    }

    fn process(&mut self, value: Value) -> Reply {
        let id = request_envelope_id(&value);
        if self.expire_if_due() {
            return revoked(id);
        }
        if HARNESS_KEYS.iter().any(|key| value.get(key).is_some()) {
            return unsupported(id);
        }
        if id.is_null() {
            return Reply::failure(Value::Null, ErrorCode::InvalidArgument, "invalid id");
        }
        let Ok(request) = serde_json::from_value::<Request>(value) else {
            return unsupported(id);
        };
        let reply = self.route(request, id);
        if self.expire_if_due() {
            return revoked(reply.id);
        }
        reply
    }

    fn expired(&self) -> bool {
        Instant::now() >= self.deadline
    }

    fn expire_if_due(&mut self) -> bool {
        if self.expired() {
            self.revoke_live(ErrorCode::Timeout);
            self.history.mark_all_in_flight_unknown(ErrorCode::Timeout);
            self.images.purge();
            return true;
        }
        false
    }

    fn remaining(&self) -> u64 {
        self.deadline
            .saturating_duration_since(Instant::now())
            .as_secs()
            .max(1)
    }

    fn open(&mut self, id: Value, hello: HelloRequest) -> Reply {
        if self.reserved.is_some() && hello.journal {
            return Reply::failure(id, ErrorCode::Denied, "journal unavailable");
        }
        self.opened = true;
        self.dry_run = hello.dry_run;
        self.journal = hello.journal;
        let session = self.next_session_id();
        #[cfg(debug_assertions)]
        self.maybe_arm_demo(&hello, &session);
        let (granted, delivery_modes) = self.try_open_live(&hello, &session);
        success(
            id,
            Hello {
                version: VERSION,
                session,
                environment: Environment::Live,
                timing: Timing::Realtime,
                isolation: self.isolation(),
                max_outcome_strength: MAX_STRENGTH,
                limits: Limits::default(),
                granted,
                expires_in_s: self.remaining(),
                delivery_modes,
            },
        )
    }

    fn next_session_id(&self) -> String {
        self.reserved.clone().unwrap_or_else(|| {
            format!(
                "s{}-{}",
                std::process::id(),
                NEXT_SESSION.fetch_add(1, Ordering::Relaxed)
            )
        })
    }

    #[cfg(debug_assertions)]
    fn maybe_arm_demo(&mut self, hello: &HelloRequest, session: &str) {
        if self.reserved.is_some() || hello.journal {
            return;
        }
        if hello.dry_run {
            return;
        }
        let requested = hello.request.as_slice();
        match self.demo {
            Demo::Offered if requested == ["audio.inspect"] => {
                self.demo = Demo::Requested(session.to_owned());
            }
            Demo::PanelOffered(mode) if requested == ["inspect"] => {
                self.demo = Demo::PanelRequested(session.to_owned(), mode);
            }
            Demo::WindowOffered if requested == ["inspect"] => {
                self.demo = Demo::WindowRequested(session.to_owned());
            }
            _ => {}
        }
    }

    fn check_route_guard(&self, request: &Request, id: &Value) -> Option<Reply> {
        let op = request.op;
        if !self.opened && op != Operation::Hello {
            return Some(Reply::failure(
                id.clone(),
                ErrorCode::Denied,
                "hello required",
            ));
        }
        if self.opened && op == Operation::Hello {
            return Some(Reply::failure(
                id.clone(),
                ErrorCode::Denied,
                "session already open",
            ));
        }
        if is_unsupported_live_route(request) {
            return Some(unsupported(id.clone()));
        }
        if !matches!(op, Operation::Hello | Operation::DoctorAutomation)
            && request.args.contains_key("granted")
        {
            return Some(denied(id.clone(), op.is_mutation()));
        }
        None
    }

    fn route(&mut self, request: Request, id: Value) -> Reply {
        if let Some(reply) = self.check_route_guard(&request, &id) {
            return reply;
        }
        let typed = match request.decode(Environment::Live, MAX_STRENGTH) {
            Ok(typed) => typed,
            Err(code) => return Reply::failure(id, code, "invalid live request"),
        };
        self.handle_command(typed)
    }

    fn handle_command(&mut self, typed: TypedRequest) -> Reply {
        if let Command::Hello(hello) = typed.command {
            return self.open(typed.id, hello);
        }
        if self.live.is_some() {
            return self.dispatch_live(typed);
        }
        self.dispatch_ungranted(typed)
    }

    fn dispatch_ungranted(&mut self, typed: TypedRequest) -> Reply {
        match typed.command {
            Command::DoctorAutomation(_) => success(
                typed.id,
                readiness::report(self.remaining(), self.isolation()),
            ),
            Command::UiWait(ref wait) if wait.until.is_none() => {
                let Some(request_id) = wait.request_id.as_deref() else {
                    return denied(typed.id, false);
                };
                match self
                    .history
                    .query(request_id, !self.expired(), || Err(ErrorCode::Denied))
                {
                    Ok(reply) => mutations::with_id(reply, typed.id),
                    Err(ErrorCode::Revoked) => revoked(typed.id),
                    Err(ErrorCode::Denied) => denied(typed.id, false),
                    Err(code) => Reply::failure(typed.id, code, "wait query refused"),
                }
            }
            Command::ImageRead(ref read) => {
                let context = images::ReadContext {
                    now: Instant::now(),
                    alive: !self.expired(),
                };
                match self.images.read(read, context, || Err(ErrorCode::Denied)) {
                    Ok(value) => success(typed.id, value),
                    Err(ErrorCode::Revoked) => revoked(typed.id),
                    Err(ErrorCode::Denied) => denied(typed.id, false),
                    Err(code) => Reply::failure(typed.id, code, "image read refused"),
                }
            }
            _ => self.refuse(typed),
        }
    }

    fn refuse(&mut self, request: TypedRequest) -> Reply {
        let id = request.id.clone();
        let key = match mutations::mutation_key(&request) {
            Ok(Some((key, _))) => key,
            Ok(None) => return denied(id, false),
            Err(code) => return Reply::failure(id, code, "invalid mutation identity"),
        };
        let alive = !self.expired();
        match self.history.check(&key, alive, || Err(ErrorCode::Denied)) {
            Ok(Lookup::New) => {
                let reply = denied(id, true);
                let _ = self.history.record_refusal(&key, reply.clone());
                reply
            }
            Ok(Lookup::Replay(cached)) => mutations::with_id(cached, id),
            Ok(Lookup::InFlight) => mutations::in_flight_reply(id, key.request_id),
            Ok(Lookup::Unknown(reason)) => mutations::unknown_reply(id, key.request_id, reason),
            Err(ErrorCode::Denied) => denied(id, true),
            Err(ErrorCode::Revoked) => revoked(id),
            Err(ErrorCode::Unavailable) => {
                Reply::failure(id, ErrorCode::Unavailable, "mutation history full")
            }
            Err(ErrorCode::RequestConflict) => {
                Reply::failure(id, ErrorCode::RequestConflict, "mutation request conflict")
            }
            Err(code) => Reply::failure(id, code, "mutation refused"),
        }
    }
}

fn request_envelope_id(value: &Value) -> Value {
    match &value["id"] {
        v @ Value::Number(_) => v.clone(),
        Value::String(s) if s.len() <= 128 => Value::String(s.clone()),
        _ => Value::Null,
    }
}

fn is_unsupported_live_route(request: &Request) -> bool {
    request.op == Operation::HarnessReplay
        || request.args.get("route").and_then(Value::as_str) == Some("compositor")
}

fn success(id: Value, payload: impl Serialize) -> Reply {
    match json!(payload) {
        Value::Object(fields) => Reply::success(id, fields),
        _ => Reply::failure(id, ErrorCode::Internal, "invalid reply"),
    }
}

fn denied(id: Value, mutation: bool) -> Reply {
    let mut reply = Reply::failure(id, ErrorCode::Denied, "no active grant");
    if mutation {
        reply.fields.insert("delivered".into(), Value::Bool(false));
    }
    reply
}

fn unsupported(id: Value) -> Reply {
    Reply::failure(id, ErrorCode::Unsupported, "unsupported live operation")
}

fn revoked(id: Value) -> Reply {
    Reply::failure(id, ErrorCode::Revoked, "session expired")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_session_loses_even_diagnostic_access() {
        let mut session = Session::new(Instant::now() + crate::SESSION_LIFETIME);
        assert!(
            session
                .dispatch(json!({"id":1,"op":"hello","version":1}))
                .ok
        );
        session.deadline = Instant::now();
        let reply = session.dispatch(json!({"id":2,"op":"doctor.automation"}));
        assert_eq!(reply.error.expect("expired").code, ErrorCode::Revoked);
        assert!(reply.fields.is_empty());
    }

    #[test]
    fn wait_query_fails_closed_without_grant_and_expiry_marks_in_flight_unknown() {
        let mut session = Session::new(Instant::now() + crate::SESSION_LIFETIME);
        assert!(
            session
                .dispatch(json!({"id":1,"op":"hello","version":1,"dry_run":true}))
                .ok
        );
        assert!(session.dry_run);
        let wait = session.dispatch(json!({"id":2,"op":"ui.wait","request_id":"r1"}));
        assert_eq!(wait.error.expect("denied").code, ErrorCode::Denied);

        let key = mutations::MutationKey {
            request_id: "in-flight",
            op: Operation::UiAct,
            digest: [7; 32],
        };
        session.history.reserve(&key).expect("reserve");
        session.deadline = Instant::now();
        let expired = session.dispatch(json!({"id":3,"op":"ui.wait","request_id":"in-flight"}));
        assert_eq!(expired.error.expect("revoked").code, ErrorCode::Revoked);
        let queried = session
            .history
            .query("in-flight", true, || Ok(()))
            .expect("recorded unknown");
        assert_eq!(queried.fields["status"], "unknown");
        assert_eq!(queried.fields["reason"], "timeout");
    }

    #[test]
    fn refuse_labels_history_full_and_conflict_accurately() {
        let mut session = Session::new(Instant::now() + crate::SESSION_LIFETIME);
        assert!(
            session
                .dispatch(json!({"id":0,"op":"hello","version":1}))
                .ok
        );
        for i in 0..mutations::HISTORY_LIMIT {
            let reply = session.dispatch(json!({
                "id": i + 1, "op": "ui.act", "request_id": format!("r{i}"),
                "ref": "w1", "action": "click"
            }));
            assert_eq!(reply.error.expect("denied").code, ErrorCode::Denied);
        }
        let full = session.dispatch(json!({
            "id": 999, "op": "ui.act", "request_id": "overflow",
            "ref": "w1", "action": "click"
        }));
        let full_err = full.error.expect("unavailable");
        assert_eq!(full_err.code, ErrorCode::Unavailable);
        assert_eq!(full_err.message, "mutation history full");

        let conflict = session.dispatch(json!({
            "id": 1000, "op": "ui.act", "request_id": "r0",
            "ref": "w2", "action": "click"
        }));
        let conflict_err = conflict.error.expect("conflict");
        assert_eq!(conflict_err.code, ErrorCode::RequestConflict);
        assert_eq!(conflict_err.message, "mutation request conflict");
    }

    #[cfg(debug_assertions)]
    #[test]
    fn audio_demo_arms_one_exact_request_only_after_opt_in() {
        let deadline = Instant::now() + crate::SESSION_LIFETIME;
        let hello = json!({"id":1,"op":"hello","version":1,"request":["audio.inspect"]});
        let inspect = json!({"id":2,"op":"ui.inspect","scope":"audio.default_output"});
        for mut session in [
            Session::new(deadline),
            Session::reserved(deadline, "s".into(), None),
        ] {
            assert!(session.dispatch(hello.clone()).ok);
            assert!(session.take_audio_request(&inspect).is_none());
        }
        for (key, value) in [
            ("journal", json!(true)),
            ("dry_run", json!(true)),
            ("request", json!(["audio.inspect", "inspect"])),
            ("request", json!([])),
        ] {
            let mut session = Session::audio_demo(deadline);
            let mut request = hello.clone();
            request[key] = value;
            assert!(session.dispatch(request).ok);
            assert!(session.take_audio_request(&inspect).is_none());
        }
        let mut session = Session::audio_demo(deadline);
        assert!(session.take_audio_request(&inspect).is_none());
        let reply = session.dispatch(hello);
        assert_eq!(reply.fields["granted"], json!([]));
        for invalid in [
            json!({"id":2,"op":"ui.inspect","scope":"audio.default_output","depth":1}),
            json!({"id":2,"op":"ui.inspect","scope":"bar"}),
            json!({"id":2,"op":"desktop.snapshot","scope":"audio.default_output"}),
            json!({"id":null,"op":"ui.inspect","scope":"audio.default_output"}),
        ] {
            assert!(session.take_audio_request(&invalid).is_none());
            assert!(!session.dispatch(invalid).ok);
        }
        let (id, name) = session.take_audio_request(&inspect).expect("one attempt");
        assert_eq!(id, 2);
        assert_eq!(reply.fields["session"], name);
        assert!(session.take_audio_request(&inspect).is_none());
        assert!(!session.dispatch(inspect).ok);
    }

    fn stage_session_export(
        session: &mut Session,
        capture_id: &str,
        png: Vec<u8>,
    ) -> std::path::PathBuf {
        let reply = session
            .images
            .deliver(
                images::DeliveryRequest {
                    mode: kylver_protocol::automation::Delivery::File,
                    capture_id,
                    png,
                    now: Instant::now(),
                    deadline: session.deadline,
                },
                || Ok(()),
                |image| Ok(json!({ "image": image })),
            )
            .expect("staged export");
        std::path::PathBuf::from(reply["image"]["path"].as_str().expect("path"))
    }

    #[test]
    fn live_session_denies_image_read_and_purges_exports_on_expiry_and_drop() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .expect("private dir");
        let deadline = Instant::now() + crate::SESSION_LIFETIME;
        let mut session = Session::new(deadline);
        session.images = images::ImageStore::with_export_dir(dir.path().to_path_buf());
        let hello =
            session.dispatch(json!({"id":1,"op":"hello","version":1,"request":["capture"]}));
        assert_eq!(hello.fields["granted"], json!([]));
        assert_eq!(hello.fields["delivery_modes"], json!([]));

        let path = stage_session_export(&mut session, "1", vec![1, 2, 3]);
        assert!(path.exists());
        let denied = session.dispatch(json!({"id":2,"op":"image.read","handle":"p1","offset":0}));
        assert_eq!(denied.error.expect("denied").code, ErrorCode::Denied);
        assert!(!path.exists());

        let second = stage_session_export(&mut session, "2", vec![4, 5, 6]);
        assert!(second.exists());
        session.deadline = Instant::now();
        let expired = session.dispatch(json!({"id":3,"op":"image.read","handle":"p2","offset":0}));
        assert_eq!(expired.error.expect("revoked").code, ErrorCode::Revoked);
        assert!(!second.exists());

        session.deadline = Instant::now() + crate::SESSION_LIFETIME;
        let third = stage_session_export(&mut session, "3", vec![7, 8, 9]);
        assert!(third.exists());
        drop(session);
        assert!(!third.exists());
    }
}
