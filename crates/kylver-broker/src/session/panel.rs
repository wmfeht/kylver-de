// SPDX-License-Identifier: MIT

use std::io;
use std::os::unix::net::UnixStream;
use std::time::Instant;

use kylver_broker::consent::panel::PanelSession;
use kylver_protocol::automation::{Environment, Operation, Request};
use kylver_protocol::ipc::broker::scene::PANEL_READ_LIMIT;
use serde::Deserialize;
use serde_json::Value;
use tokio::runtime::{Builder, Runtime};

use super::{Demo, MAX_STRENGTH, Session};

pub(super) struct Active {
    panel: PanelSession,
    runtime: Runtime,
    ids: Vec<Value>,
}

fn read_request(value: &Value) -> Option<Request> {
    let request = Request::deserialize(value).ok()?;
    if !matches!(
        request.op,
        Operation::DesktopSnapshot | Operation::UiInspect | Operation::UiFind | Operation::UiWait
    ) {
        return None;
    }
    request
        .clone()
        .decode(Environment::Live, MAX_STRENGTH)
        .ok()?;
    Some(request)
}

fn asks_for_bar(request: &Request) -> bool {
    request.op == Operation::UiInspect
        && request.args.len() == 1
        && request.args.get("scope").and_then(Value::as_str) == Some("status_bar")
}

impl Session {
    pub fn panel_demo(deadline: Instant) -> Self {
        Self {
            demo: Demo::PanelOffered,
            ..Self::new(deadline)
        }
    }

    fn take_panel_request(&mut self, request: &Request) -> Option<String> {
        if !matches!(self.demo, Demo::PanelRequested(_)) || self.expired() || !asks_for_bar(request)
        {
            return None;
        }
        let Demo::PanelRequested(name) = std::mem::replace(&mut self.demo, Demo::Disabled) else {
            return None;
        };
        Some(name)
    }

    pub fn deliver_panel(&mut self, socket: &UnixStream, value: &Value) -> io::Result<bool> {
        if !matches!(self.demo, Demo::PanelRequested(_) | Demo::PanelActive(_)) || self.expired() {
            return Ok(false);
        }
        let Some(mut request) = read_request(value) else {
            return Ok(false);
        };
        if let Some(name) = self.take_panel_request(&request) {
            let runtime = Builder::new_current_thread().enable_all().build()?;
            let Some(panel) =
                runtime.block_on(PanelSession::request_bar(socket, name, self.deadline))
            else {
                return Ok(false);
            };
            request.args.insert("scope".into(), panel.surface().into());
            self.demo = Demo::PanelActive(Box::new(Active {
                panel,
                runtime,
                ids: Vec::new(),
            }));
        }
        let Demo::PanelActive(active) = &mut self.demo else {
            return Ok(false);
        };
        if active.ids.contains(&request.id) {
            return Ok(false);
        }
        active.ids.push(request.id.clone());
        let sent = active.runtime.block_on(active.panel.deliver(request))?;
        if active.ids.len() >= usize::from(PANEL_READ_LIMIT) {
            self.demo = Demo::Disabled;
        }
        Ok(sent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_direct_inspection_session_can_request_the_bar_once() {
        let deadline = Instant::now() + crate::SESSION_LIFETIME;
        let hello = json!({"id":1,"op":"hello","version":1,"request":["inspect"]});
        let query =
            read_request(&json!({"id":2,"op":"ui.inspect","scope":"status_bar"})).expect("query");
        for mut session in [
            Session::new(deadline),
            Session::audio_demo(deadline),
            Session::reserved(deadline, "reserved".into(), None),
        ] {
            assert!(session.dispatch(hello.clone()).ok);
            assert!(session.take_panel_request(&query).is_none());
        }
        for (key, value) in [
            ("request", json!(["inspect", "capture"])),
            ("request", json!(["audio.inspect"])),
            ("request", json!([])),
            ("journal", json!(true)),
            ("dry_run", json!(true)),
        ] {
            let mut session = Session::panel_demo(deadline);
            let mut request = hello.clone();
            request[key] = value;
            assert!(session.dispatch(request).ok);
            assert!(session.take_panel_request(&query).is_none());
        }
        let mut session = Session::panel_demo(deadline);
        assert!(session.take_panel_request(&query).is_none());
        let reply = session.dispatch(hello);
        assert_eq!(reply.fields["granted"], json!([]));
        for invalid in [
            json!({"id":2,"op":"ui.inspect","scope":"status_bar","depth":1}),
            json!({"id":2,"op":"ui.inspect","scope":"another"}),
            json!({"id":2,"op":"ui.inspect","scope":"audio.default_output"}),
            json!({"id":2,"op":"desktop.snapshot","scope":"status_bar"}),
            json!({"id":null,"op":"ui.inspect","scope":"status_bar"}),
            json!({"id":2,"op":"ui.inspect","ref":"status_bar"}),
        ] {
            assert!(
                read_request(&invalid)
                    .and_then(|request| session.take_panel_request(&request))
                    .is_none()
            );
        }
        let name = session.take_panel_request(&query).expect("one attempt");
        assert_eq!(name, reply.fields["session"]);
        assert!(session.take_panel_request(&query).is_none());
    }
}
