// SPDX-License-Identifier: MIT

use std::io::BufReader;
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use kylver_protocol::automation::{MAX_REPLY_BYTES, MAX_REQUEST_BYTES, read_frame, write_frame};
use serde_json::{Value, json};

const DRIVER: &str = env!("CARGO_BIN_EXE_kylver-dev-driver");
pub(super) const POLL: Duration = Duration::from_millis(20);

pub(super) struct Session {
    child: Child,
    stream: BufReader<UnixStream>,
    id: u32,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.stream.get_ref().shutdown(Shutdown::Write);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(Some(status)) = self.child.try_wait() {
                assert!(
                    std::thread::panicking() || status.success(),
                    "driver exited with {status}"
                );
                return;
            }
            std::thread::sleep(POLL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        assert!(std::thread::panicking(), "driver shutdown timed out");
    }
}

impl Session {
    pub(super) fn with_app(grants: &[&str], options: &[&str]) -> Self {
        Self::start(grants, options, None)
    }

    pub(super) fn start(grants: &[&str], options: &[&str], timing: Option<&str>) -> Self {
        let (client, host) = UnixStream::pair().expect("driver channel");
        let timeout = Some(Duration::from_secs(12));
        client.set_read_timeout(timeout).expect("read timeout");
        client.set_write_timeout(timeout).expect("write timeout");
        let child = Command::new(DRIVER)
            .args(["--isolated", "--stdio"])
            .args(options)
            .stdin(OwnedFd::from(host.try_clone().expect("stdin")))
            .stdout(OwnedFd::from(host))
            .spawn()
            .expect("launch driver");
        let mut session = Self {
            child,
            stream: BufReader::new(client),
            id: 0,
        };
        let mut request = json!({"op":"hello","version":1,"request":grants});
        if let Some(mode) = timing {
            request["timing"] = mode.into();
        }
        let hello = session.send(request);
        if let Some(mode) = timing {
            assert_eq!(hello["timing"], mode, "{hello}");
        }
        assert_eq!(hello["environment"], "isolated", "{hello}");
        assert_eq!(hello["granted"], json!(grants));
        session
    }

    pub(super) fn send(&mut self, mut req: Value) -> Value {
        self.id += 1;
        req["id"] = self.id.into();
        write_frame(self.stream.get_mut(), &req, MAX_REQUEST_BYTES).expect("request");
        let reply: Value = read_frame(&mut self.stream, MAX_REPLY_BYTES)
            .expect("reply frame")
            .expect("driver disconnected");
        assert_eq!(reply["id"], self.id, "{reply}");
        reply
    }

    pub(super) fn focus(&mut self, window: &Value) -> Value {
        let focus = self.send(
            json!({"op":"window.manage","request_id":"focus","action":"focus","window":window}),
        );
        assert_eq!(focus["status"], "accepted", "{focus}");
        let state = self.send(json!({"op":"ui.wait","until":{"settled":true},"timeout_ms":5000}));
        assert_eq!(state["focused_window"], *window, "{state}");
        assert_eq!(state["keyboard_owner"]["ref"], *window, "{state}");
        state
    }
}

pub(super) fn input(id: &str, window: &Value, events: Value) -> Value {
    json!({"op":"input.perform","request_id":id,"ref":window,"events":events})
}
