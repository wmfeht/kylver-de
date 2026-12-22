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
const POLL: Duration = Duration::from_millis(20);

struct Session {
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
    fn open(grants: &[&str]) -> Self {
        let (client, host) = UnixStream::pair().expect("driver channel");
        let timeout = Some(Duration::from_secs(12));
        client.set_read_timeout(timeout).expect("read timeout");
        client.set_write_timeout(timeout).expect("write timeout");
        let child = Command::new(DRIVER)
            .args(["--isolated", "--app", "zenity", "--stdio"])
            .stdin(OwnedFd::from(host.try_clone().expect("stdin")))
            .stdout(OwnedFd::from(host))
            .spawn()
            .expect("launch driver");
        let mut session = Self {
            child,
            stream: BufReader::new(client),
            id: 0,
        };
        let hello = session.send(json!({"op":"hello","version":1,"request":grants}));
        assert_eq!(hello["environment"], "isolated", "{hello}");
        assert_eq!(hello["granted"], json!(grants));
        session
    }

    fn send(&mut self, mut req: Value) -> Value {
        self.id += 1;
        req["id"] = self.id.into();
        write_frame(self.stream.get_mut(), &req, MAX_REQUEST_BYTES).expect("request");
        let reply: Value = read_frame(&mut self.stream, MAX_REPLY_BYTES)
            .expect("reply frame")
            .expect("driver disconnected");
        assert_eq!(reply["id"], self.id, "{reply}");
        reply
    }

    fn focus(&mut self, window: &Value) -> Value {
        let focus = self.send(
            json!({"op":"window.manage","request_id":"focus","action":"focus","window":window}),
        );
        assert_eq!(focus["status"], "accepted", "{focus}");
        let state = self.send(json!({"op":"ui.wait","until":{"settled":true},"timeout_ms":5000}));
        assert_eq!(state["focused_window"], *window, "{state}");
        assert_eq!(state["keyboard_owner"]["ref"], *window, "{state}");
        state
    }

    fn result(&mut self) -> Value {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut state = self.send(json!({"op":"desktop.snapshot"}));
            assert_eq!(state["ok"], true, "{state}");
            if state["application"]["status"] != "running" {
                return state["application"].take();
            }
            assert!(Instant::now() < deadline, "Zenity never exited");
            std::thread::sleep(POLL);
        }
    }
}

fn input(id: &str, window: &Value, events: Value) -> Value {
    json!({"op":"input.perform","request_id":id,"ref":window,"events":events})
}

fn verify_refusals(session: &mut Session, target: &Value, other: &Value) {
    let stray = input("wrong", other, json!([{"text":"wrong"}]));
    assert_eq!(session.send(stray)["error"]["code"], "denied");
    let invalid = input(
        "tail",
        target,
        json!([{"text":"invalid"},{"key":"Enter","mods":["super"]}]),
    );
    assert_eq!(session.send(invalid)["error"]["code"], "unsupported");
    let mut dry = input("dry", target, json!([{"text":"dry"},{"key":"Enter"}]));
    dry["dry_run"] = true.into();
    let outcome = session.send(dry);
    assert_eq!(outcome["status"], "rehearsed", "{outcome}");
    assert_eq!(outcome["delivered"], false);
}

#[test]
#[ignore = "requires Zenity and Bubblewrap, run mise run test-zenity"]
fn zenity_receives_exact_text_once() {
    let mut session = Session::open(&["inspect", "window_manage", "foreground_input"]);
    let state = session.send(json!({"op":"desktop.snapshot"}));
    let target = &state["application"]["window"];
    let windows = state["windows"].as_array().expect("windows");
    let find = |app: &str| {
        &windows
            .iter()
            .find(|w| w["app_id"] == app)
            .expect("mapped window")["ref"]
    };
    assert_eq!(target, find("zenity"));
    let focused = session.focus(target);
    verify_refusals(&mut session, target, find("org.kylver.Fixture1"));

    let mut typing = input(
        "type",
        target,
        json!([{"text":"Kylver 42x"},{"key":"Backspace"}]),
    );
    typing["expect_focus"] = target.clone();
    typing["expected_revision"] = focused["structural_revision"].clone();
    for _ in 0..2 {
        let reply = session.send(typing.clone());
        assert_eq!(reply["status"], "accepted", "{reply}");
    }
    let submit = input(
        "submit",
        target,
        json!([{"text":" works!"},{"key":"Enter"}]),
    );
    assert_eq!(session.send(submit.clone())["status"], "accepted");
    let result = session.result();
    assert_eq!(result["window"], *target);
    assert_eq!(result["status"], "submitted", "{result}");
    assert_eq!(result["text"], "Kylver 42 works!");
    assert_eq!(session.send(submit)["status"], "accepted");
    println!("Zenity submitted {}", result["text"]);
}

#[test]
#[ignore = "requires Zenity and Bubblewrap, run mise run test-zenity"]
fn zenity_requires_input_grant() {
    let mut session = Session::open(&["inspect", "window_manage"]);
    let state = session.send(json!({"op":"desktop.snapshot"}));
    let target = &state["application"]["window"];
    session.focus(target);
    assert_eq!(
        session.send(json!({"op":"ui.screenshot","window":target}))["error"]["code"],
        "denied"
    );
    let request = input("deny", target, json!([{"key":"Enter"}]));
    assert_eq!(session.send(request)["error"]["code"], "denied");
    let state = session.send(json!({"op":"desktop.snapshot"}));
    assert_eq!(state["application"]["status"], "running");
}

#[test]
#[ignore = "requires Zenity and Bubblewrap, run mise run test-zenity"]
fn zenity_discards_cancelled_text() {
    let mut session = Session::open(&["inspect", "window_manage", "foreground_input"]);
    let state = session.send(json!({"op":"desktop.snapshot"}));
    let target = &state["application"]["window"];
    session.focus(target);
    let cancel = input("cancel", target, json!([{"text":"draft"},{"key":"Escape"}]));
    assert_eq!(session.send(cancel)["status"], "accepted");
    let result = session.result();
    assert_eq!(result["status"], "cancelled", "{result}");
    assert!(result.get("text").is_none());
}

#[test]
#[ignore = "requires Zenity and Bubblewrap, run mise run test-zenity"]
fn zenity_window_capture_is_bound_to_the_focused_application() {
    use base64::prelude::*;
    let mut session = Session::open(&["inspect", "capture", "window_manage", "foreground_input"]);
    let scene = session.send(json!({"op":"desktop.snapshot"}));
    let window = &scene["application"]["window"];
    let other = scene["windows"]
        .as_array()
        .expect("windows")
        .iter()
        .find(|w| &w["ref"] != window)
        .expect("fixture");
    session.focus(window);
    for (target, code) in [
        (other["ref"].clone(), "denied"),
        (json!("missing"), "stale_target"),
    ] {
        let denied = session.send(json!({"op":"ui.screenshot","window":target}));
        assert_eq!(denied["error"]["code"], code, "{denied}");
    }
    let full = session.send(json!({"op":"ui.screenshot","window":window}));
    assert_eq!(full["surface"], *window, "{full}");
    let first =
        session.send(json!({"op":"image.read","handle":full["image"]["handle"],"offset":0}));
    let png = BASE64_STANDARD
        .decode(first["data"].as_str().expect("base64"))
        .expect("PNG bytes");
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    let outside =
        session.send(json!({"op":"ui.screenshot","window":window,"region_px":[2048,0,1,1]}));
    assert_eq!(outside["error"]["code"], "invalid_argument", "{outside}");
    let preview =
        json!({"op":"ui.screenshot","surface":window,"delivery":"inline","max_width_px":160});
    let before = session.send(preview.clone());
    assert_eq!(before["size_px"][0], 160, "{before}");
    let typing = input("type", window, json!([{"text":"Screenshot"}]));
    assert_eq!(session.send(typing)["status"], "accepted");
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let after = session.send(preview.clone());
        let bytes = BASE64_STANDARD
            .decode(after["image"]["data"].as_str().expect("inline"))
            .expect("PNG bytes");
        assert_eq!(
            image::load_from_memory(&bytes).expect("valid PNG").width(),
            160
        );
        if after["image"]["data"] != before["image"]["data"]
            && after["frame_id"].as_u64() > before["frame_id"].as_u64()
        {
            break;
        }
        assert!(Instant::now() < deadline, "no new GTK frame");
        std::thread::sleep(POLL);
    }
    let close = input("cancel", window, json!([{"key":"Escape"}]));
    assert_eq!(session.send(close)["status"], "accepted");
    assert_eq!(session.result()["status"], "cancelled");
    assert_eq!(session.send(preview)["ok"], false);
}
