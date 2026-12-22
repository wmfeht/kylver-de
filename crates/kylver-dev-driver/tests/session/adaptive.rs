// SPDX-License-Identifier: MIT

use std::fs::{self, Permissions};
use std::io::{self, BufReader, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use base64::prelude::*;
use kylver_protocol::automation::{
    decisions::{MAX_FRAME_BYTES, Request},
    read_frame,
};
use serde_json::{Value, json};

use super::Client;

const DRIVER: &str = env!("CARGO_BIN_EXE_kylver-dev-driver");
const REMOTE: &str = "remote_decisions_api";
const GRANTS: &[&str] = &[
    "inspect",
    "capture",
    "semantic_act",
    "foreground_input",
    REMOTE,
];

struct Mock {
    bin_dir: tempfile::TempDir,
    socket_dir: tempfile::TempDir,
    listener: UnixListener,
}

impl Mock {
    fn new() -> Self {
        let mut private = tempfile::Builder::new();
        private.permissions(Permissions::from_mode(0o700));
        let bin_dir = private
            .tempdir_in(Path::new(DRIVER).parent().expect("driver directory"))
            .expect("private executable directory");
        // A concurrent fork can inherit a writable copy and make exec fail with ETXTBSY.
        fs::hard_link(DRIVER, bin_dir.path().join("driver")).expect("link driver");
        symlink(
            std::env::current_exe().expect("mock"),
            bin_dir.path().join("kylver-broker"),
        )
        .expect("trusted mock");
        let socket_dir = private.tempdir().expect("private socket directory");
        let socket = socket_dir.path().join("rank.sock");
        let listener = UnixListener::bind(&socket).expect("bind");
        fs::set_permissions(socket, Permissions::from_mode(0o600)).expect("socket mode");
        listener.set_nonblocking(true).expect("nonblocking");
        Self {
            bin_dir,
            socket_dir,
            listener,
        }
    }

    fn open(&self, grants: &[&str], dry_run: bool) -> Client {
        let mut command = Command::new(self.bin_dir.path().join("driver"));
        command
            .arg("--decisions-socket")
            .arg(self.socket_dir.path().join("rank.sock"));
        let (client, hello) = Client::launch(command, grants, dry_run);
        assert_eq!(hello["granted"], json!(grants));
        client
    }

    fn accept(&self) -> BufReader<UnixStream> {
        let start = Instant::now();
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(3)))
                        .expect("deadline");
                    return BufReader::new(stream);
                }
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        && start.elapsed() < Duration::from_secs(5) =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => panic!("expected a broker request: {e}"),
            }
        }
    }

    fn assert_unused(&self) {
        assert_eq!(
            self.listener
                .accept()
                .expect_err("unexpected connection")
                .kind(),
            io::ErrorKind::WouldBlock
        );
    }
}

fn screenshot() -> Value {
    json!({"id":2,"op":"ui.screenshot","annotate":{"mode":"interactive","strategy":"adaptive","max_marks":2,"intent":"mute speakers"}})
}

fn request(peer: &mut BufReader<UnixStream>) -> Request {
    let data: Value = read_frame(peer, MAX_FRAME_BYTES)
        .expect("valid request")
        .expect("frame");
    let serialized = data.to_string();
    for private in ["test_key", "offline-", "luau-bar:", "\"ref\""] {
        assert!(!serialized.contains(private), "{private}");
    }
    let req: Request = serde_json::from_value(data).expect("typed request");
    assert!(req.is_valid());
    req
}

#[test]
fn adaptive_ranking_reorders_marks_without_changing_actions_or_original_name() {
    let mock = Mock::new();
    let mut client = mock.open(GRANTS, false);
    let bar=client.send(json!({"id":2,"op":"ui.find","within":{"surface":"bar"},"key":"luau-bar:kylver.audio:audio_bar_btn"}));
    let click=client.send(json!({"id":3,"op":"input.perform","request_id":"click","ref":bar["ref"],"events":[{"click":true}]}));
    assert_eq!(click["ok"], true, "{click}");
    let shot = screenshot();
    client.write(&shot);
    let mut peer = mock.accept();
    let req = request(&mut peer);
    assert_eq!(req.max_marks, 2);
    assert!(req.candidates.len() > 2);
    assert_eq!(req.intent.as_deref(), Some("mute speakers"));
    assert!(req.png_base64.is_none());
    let mute = req
        .candidates
        .iter()
        .find(|c| c.name.as_deref() == Some("Mute default output"))
        .expect("mute");
    let last = req
        .candidates
        .iter()
        .rev()
        .find(|c| c.id != mute.id)
        .expect("other control");
    writeln!(peer.get_mut(),"{}",json!({"ranking":{"choices":[{"id":last.id},{"id":mute.id,"suggested_label":"Fake label"}]}})).expect("reply");
    let image = client.receive(&shot);
    let map = &image["control_map"];
    assert_eq!(map["strategy"], "adaptive", "{map}");
    assert_eq!(map["marks"][0]["bounds_px"], json!(last.bounds_px));
    let mark = &map["marks"][1];
    assert_eq!(mark["name"], "Mute default output");
    assert_eq!(mark["source"], "model");
    assert_eq!(mark["suggested_label"], "Fake label");
    assert_eq!(mark["actions"], json!(mute.actions));
    let action = json!({"id":4,"op":"ui.act","request_id":"change","capture":image["capture"],"mark":2,"action":"click"});
    assert_eq!(client.send(action)["ok"], true);
    assert_eq!(client.audio()["muted"], true);
}

#[test]
fn adaptive_ignores_forged_or_duplicate_rankings_and_redacts_crop() {
    let mock = Mock::new();
    let mut client = mock.open(GRANTS, false);
    let reference = client
        .send(json!({"id":1,"op":"ui.screenshot","annotate":{"mode":"interactive","max_marks":2}}));
    let mut shot = screenshot();
    shot["annotate"]["send_crop"] = json!(true);
    client.write(&shot);
    let mut peer = mock.accept();
    let req = request(&mut peer);
    let png = BASE64_STANDARD
        .decode(req.png_base64.expect("crop"))
        .expect("base64");
    let masked = image::load_from_memory(&png).expect("image").to_rgba8();
    let mut visible = 0;
    let mut hidden = 0;
    for (px, py, color) in masked.enumerate_pixels() {
        if req.candidates.iter().any(|c| {
            let [x, y, w, h] = c.bounds_px;
            px >= x && px < x + w && py >= y && py < y + h
        }) {
            visible += usize::from(color[3] != 0);
        } else {
            hidden += 1;
            assert_eq!(color.0, [0, 0, 0, 0]);
        }
    }
    assert!(visible > 0 && hidden > 0);
    let zoom = json!({"id":3,"op":"ui.zoom","capture":"pending","region_px":[0,0,req.size_px[0],req.size_px[1]],"annotate":{"mode":"interactive","strategy":"adaptive","max_marks":2}});
    for choices in [
        json!([{"id":999}]),
        json!([{"id":2},{"id":2}]),
        json!([{"id":2,"actions":["inject"]}]),
    ] {
        if shot["op"] == "ui.zoom" {
            client.write(&shot);
            assert!(request(&mut peer).png_base64.is_none());
        }
        writeln!(peer.get_mut(), "{}", json!({"ranking":{"choices":choices}})).expect("reply");
        let image = client.receive(&shot);
        let map = &image["control_map"];
        assert_eq!(map["strategy"], "deterministic", "{image}");
        assert_eq!(map["fallback_reason"], "unavailable");
        assert_eq!(map["marks"], reference["control_map"]["marks"]);
        shot = zoom.clone();
        shot["capture"] = image["capture"].clone();
    }
}

#[test]
fn adaptive_needs_host_opt_in_explicit_grant_and_execution() {
    let (_, hello) = Client::launch(Command::new(DRIVER), GRANTS, false);
    assert!(
        !hello["granted"]
            .as_array()
            .expect("grants")
            .contains(&json!(REMOTE))
    );
    let mock = Mock::new();
    for (grants, dry_run, per_call, reason) in [
        (&GRANTS[..4], false, false, "denied"),
        (GRANTS, true, false, "dry_run"),
        (GRANTS, false, true, "dry_run"),
    ] {
        let mut client = mock.open(grants, dry_run);
        let mut shot = screenshot();
        shot["dry_run"] = json!(per_call);
        let image = client.send(shot);
        assert_eq!(image["control_map"]["fallback_reason"], reason, "{image}");
        mock.assert_unused();
    }
    let invalid = Command::new(DRIVER)
        .args(["--decisions-socket", "/unused", "--stdio", "--isolated"])
        .output()
        .expect("driver");
    assert_eq!(invalid.status.code(), Some(2));
}

#[test]
fn adaptive_rejects_untrusted_broker_before_writing() {
    let mock = Mock::new();
    let path = mock.bin_dir.path().join("kylver-broker");
    fs::remove_file(&path).expect("remove symlink");
    symlink(DRIVER, path).expect("wrong executable");
    let mut client = mock.open(GRANTS, false);
    let result = client.send(screenshot());
    assert_eq!(result["control_map"]["fallback_reason"], "unavailable");
    assert!(
        read_frame::<Value>(&mut mock.accept(), MAX_FRAME_BYTES)
            .expect("EOF")
            .is_none()
    );
}

#[test]
fn adaptive_drop_falls_back_without_reconnect() {
    let mock = Mock::new();
    let mut client = mock.open(GRANTS, false);
    let shot = screenshot();
    client.write(&shot);
    let mut peer = mock.accept();
    let _ = request(&mut peer);
    drop(peer);
    let first = client.receive(&shot);
    assert_eq!(first["control_map"]["strategy"], "deterministic");
    let second = client.send(shot);
    assert_eq!(
        second["control_map"]["marks"],
        first["control_map"]["marks"]
    );
    mock.assert_unused();
}
