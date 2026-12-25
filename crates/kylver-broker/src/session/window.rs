// SPDX-License-Identifier: MIT

use std::io;
use std::os::unix::net::UnixStream;
use std::time::Instant;

use kylver_broker::{consent::window::WindowSession, window::WindowMode};
use kylver_protocol::automation::{Environment, Operation, Request};
use kylver_protocol::ipc::broker::scene::PANEL_READ_LIMIT;
use serde::Deserialize;
use serde_json::Value;
use tokio::runtime::{Builder, Runtime};

use super::{Demo, MAX_STRENGTH, Session};

pub(super) struct Active {
    window: WindowSession,
    runtime: Runtime,
    ids: Vec<Value>,
}

fn snapshot(value: &Value, scope: &str, opening: bool) -> Option<Request> {
    let request = Request::deserialize(value).ok()?;
    if request.op != Operation::DesktopSnapshot
        || request.args.get("scope")?.as_str()? != scope
        || (opening && request.args.len() != 1)
    {
        return None;
    }
    request
        .clone()
        .decode(Environment::Live, MAX_STRENGTH)
        .ok()?;
    Some(request)
}

impl Session {
    pub fn window_demo(deadline: Instant) -> Self {
        Self {
            demo: Demo::WindowOffered,
            ..Self::new(deadline)
        }
    }

    fn take_window_request(&mut self, value: &Value) -> Option<(String, Request, WindowMode)> {
        if !matches!(self.demo, Demo::WindowRequested(_)) || self.expired() {
            return None;
        }
        let scope = value.get("scope")?.as_str()?;
        let mode = match scope {
            "focused_window" => WindowMode::Fixed,
            "focused_window_updates" => WindowMode::Updates,
            _ => return None,
        };
        let request = snapshot(value, scope, true)?;
        let Demo::WindowRequested(name) = std::mem::replace(&mut self.demo, Demo::Disabled) else {
            return None;
        };
        Some((name, request, mode))
    }

    pub fn deliver_window(&mut self, socket: &UnixStream, value: &Value) -> io::Result<bool> {
        let request = if let Some((name, mut request, mode)) = self.take_window_request(value) {
            let runtime = Builder::new_current_thread().enable_all().build()?;
            let Some(window) = runtime.block_on(WindowSession::request_focused(
                socket,
                name,
                self.deadline,
                mode,
            )) else {
                return Ok(false);
            };
            request.args.insert("scope".into(), window.surface().into());
            self.demo = Demo::WindowActive(Box::new(Active {
                window,
                runtime,
                ids: Vec::new(),
            }));
            request
        } else if let Demo::WindowActive(active) = &self.demo {
            let Some(request) = snapshot(value, active.window.surface(), false) else {
                return Ok(false);
            };
            request
        } else {
            return Ok(false);
        };
        let Demo::WindowActive(active) = &mut self.demo else {
            return Ok(false);
        };
        if active.ids.contains(&request.id) {
            return Ok(false);
        }
        active.ids.push(request.id.clone());
        let sent = active.runtime.block_on(active.window.deliver(request))?;
        if !sent || active.ids.len() >= usize::from(PANEL_READ_LIMIT) {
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
    fn window_request_needs_a_direct_inspect_session_and_exact_opening_snapshot() {
        let deadline = Instant::now() + crate::SESSION_LIFETIME;
        let hello = json!({"id":1,"op":"hello","version":1,"request":["inspect"]});
        let open = json!({"id":2,"op":"desktop.snapshot","scope":"focused_window"});
        for mut session in [
            Session::new(deadline),
            Session::panel_demo(deadline),
            Session::audio_demo(deadline),
            Session::reserved(deadline, "reserved".into(), None),
        ] {
            assert!(session.dispatch(hello.clone()).ok);
            assert!(session.take_window_request(&open).is_none());
        }
        for (key, value) in [
            ("request", json!(["inspect", "capture"])),
            ("request", json!([])),
            ("dry_run", json!(true)),
            ("journal", json!(true)),
        ] {
            let mut opt_in = hello.clone();
            opt_in[key] = value;
            let mut session = Session::window_demo(deadline);
            assert!(session.dispatch(opt_in).ok);
            assert!(session.take_window_request(&open).is_none());
        }
        let mut session = Session::window_demo(deadline);
        assert!(session.take_window_request(&open).is_none());
        let reply = session.dispatch(hello);
        assert_eq!(reply.fields["granted"], json!([]));
        for invalid in [
            json!({"id":2,"op":"ui.inspect","scope":"focused_window"}),
            json!({"id":2,"op":"desktop.snapshot","scope":"focused_window","changes_since":1}),
            json!({"id":2,"op":"desktop.snapshot","scope":"focused_window","max_items":1}),
            json!({"id":2,"op":"desktop.snapshot","scope":"status_bar"}),
            json!({"id":2,"op":"desktop.snapshot"}),
            json!({"id":null,"op":"desktop.snapshot","scope":"focused_window"}),
        ] {
            assert!(session.take_window_request(&invalid).is_none());
        }
        let (name, request, mode) = session.take_window_request(&open).expect("exact snapshot");
        assert_eq!(reply.fields["session"], name);
        assert_eq!(request.id, 2);
        assert_eq!(mode, WindowMode::Fixed);
        assert!(session.take_window_request(&open).is_none());
    }
}
