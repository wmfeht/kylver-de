// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use kylver_protocol::automation::{
    Environment, ErrorCode, Hello, HelloRequest, Isolation, Limits, Operation, OutcomeStrength,
    Reply, Request, Timing, VERSION,
    command::{Command, TypedRequest},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{journal, readiness};

#[cfg(debug_assertions)]
mod panel;
#[cfg(debug_assertions)]
use kylver_broker::consent::panel::PanelMode;
#[cfg(debug_assertions)]
mod window;

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);
const HISTORY_LIMIT: usize = 256;
const MAX_STRENGTH: OutcomeStrength = OutcomeStrength::Accepted;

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
    deadline: Instant,
    opened: bool,
    dry_run: bool,
    journal: bool,
    history: HashMap<String, [u8; 32]>,
}

impl Session {
    pub fn new(deadline: Instant) -> Self {
        Self {
            #[cfg(debug_assertions)]
            demo: Demo::Disabled,
            reserved: None,
            proof: None,
            deadline,
            opened: false,
            dry_run: false,
            journal: false,
            history: HashMap::new(),
        }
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
        let dry_run = self.dry_run || value["dry_run"] == true;
        let mut reply = self.process(value);
        if journal::record(op, dry_run, &reply).is_err() {
            reply
                .fields
                .insert("journal_error".into(), Value::Bool(true));
        }
        reply
    }

    fn process(&mut self, value: Value) -> Reply {
        let id = match &value["id"] {
            v @ Value::Number(_) => v.clone(),
            Value::String(s) if s.len() <= 128 => Value::String(s.clone()),
            _ => Value::Null,
        };
        if self.expired() {
            return revoked(id);
        }
        if ["scenario", "fixture", "fault", "tick", "host"]
            .iter()
            .any(|key| value.get(key).is_some())
        {
            return unsupported(id);
        }
        if id.is_null() {
            return Reply::failure(Value::Null, ErrorCode::InvalidArgument, "invalid id");
        }
        let Ok(request) = serde_json::from_value::<Request>(value) else {
            return unsupported(id);
        };
        let reply = self.route(request, id);
        if self.expired() {
            return revoked(reply.id);
        }
        reply
    }

    fn expired(&self) -> bool {
        Instant::now() >= self.deadline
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
        let session = self.reserved.clone().unwrap_or_else(|| {
            format!(
                "s{}-{}",
                std::process::id(),
                NEXT_SESSION.fetch_add(1, Ordering::Relaxed)
            )
        });
        #[cfg(debug_assertions)]
        if !hello.journal && !hello.dry_run && self.reserved.is_none() {
            match self.demo {
                Demo::Offered if hello.request == ["audio.inspect"] => {
                    self.demo = Demo::Requested(session.clone());
                }
                Demo::PanelOffered(mode) if hello.request == ["inspect"] => {
                    self.demo = Demo::PanelRequested(session.clone(), mode);
                }
                Demo::WindowOffered if hello.request == ["inspect"] => {
                    self.demo = Demo::WindowRequested(session.clone());
                }
                _ => {}
            }
        }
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
                granted: Vec::new(),
                expires_in_s: self.remaining(),
                delivery_modes: Vec::new(),
            },
        )
    }

    fn route(&mut self, request: Request, id: Value) -> Reply {
        let op = request.op;
        if !self.opened && op != Operation::Hello {
            return Reply::failure(id, ErrorCode::Denied, "hello required");
        }
        if self.opened && op == Operation::Hello {
            return Reply::failure(id, ErrorCode::Denied, "session already open");
        }
        if op == Operation::HarnessReplay
            || request.args.get("route").and_then(Value::as_str) == Some("compositor")
        {
            return unsupported(id);
        }
        if !matches!(op, Operation::Hello | Operation::DoctorAutomation)
            && request.args.contains_key("granted")
        {
            return denied(id, op.is_mutation());
        }
        let typed = match request.decode(Environment::Live, MAX_STRENGTH) {
            Ok(typed) => typed,
            Err(code) => return Reply::failure(id, code, "invalid live request"),
        };
        match typed.command {
            Command::Hello(hello) => self.open(typed.id, hello),
            Command::DoctorAutomation(_) => success(
                typed.id,
                readiness::report(self.remaining(), self.isolation()),
            ),
            _ => self.refuse(typed),
        }
    }

    fn refuse(&mut self, request: TypedRequest) -> Reply {
        let key = match &request.command {
            Command::UiAct(cmd) => &cmd.request_id,
            Command::InputPerform(cmd) => &cmd.request_id,
            Command::WindowManage(cmd) => &cmd.request_id,
            Command::DesktopManage(cmd) => &cmd.request_id,
            Command::Sequence(cmd) => &cmd.request_id,
            _ => return denied(request.id, false),
        };
        if let Err(code) = self.remember(key, &request) {
            return Reply::failure(request.id, code, "invalid mutation identity");
        }
        denied(request.id, true)
    }

    fn remember(&mut self, key: &str, request: &TypedRequest) -> Result<(), ErrorCode> {
        let bytes = serde_json::to_vec(&(&request.command, request.require_strength))
            .map_err(|_| ErrorCode::Internal)?;
        let digest: [u8; 32] = Sha256::digest(bytes).into();
        if let Some(prior) = self.history.get(key) {
            return if *prior == digest {
                Ok(())
            } else {
                Err(ErrorCode::RequestConflict)
            };
        }
        if self.history.len() == HISTORY_LIMIT {
            return Err(ErrorCode::Unavailable);
        }
        self.history.insert(key.to_owned(), digest);
        Ok(())
    }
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
}
