// SPDX-License-Identifier: MIT

use std::fs::{self, Permissions};
use std::io::{BufReader, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use kylver_protocol::automation::{Hello, MAX_REPLY_BYTES, read_frame};
use serde_json::{Value, json};

const DRIVER: &str = env!("CARGO_BIN_EXE_kylver-dev-driver");

struct Driver(Child);

impl Drop for Driver {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn open(path: &Path, child: &mut Driver) -> BufReader<UnixStream> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(socket) = UnixStream::connect(path) {
            socket
                .set_read_timeout(Some(Duration::from_secs(10)))
                .expect("timeout");
            return BufReader::new(socket);
        }
        assert!(child.0.try_wait().expect("driver status").is_none());
        assert!(Instant::now() < deadline, "driver socket missing");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn request(client: &mut BufReader<UnixStream>, data: Value) -> Value {
    writeln!(client.get_mut(), "{data}").expect("send");
    let reply: Value = read_frame(client, MAX_REPLY_BYTES)
        .expect("valid frame")
        .expect("reply");
    assert_eq!(reply["id"], data["id"]);
    assert_eq!(reply["ok"], true, "{reply}");
    reply
}

fn exercise(mode: &str) {
    let timing = if mode == "isolated" {
        "realtime"
    } else {
        "virtual"
    };
    let dir = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .expect("runtime");
    let path = dir.path().join("driver.sock");
    let mut command = Command::new(DRIVER);
    if mode == "isolated" {
        command.args(["--isolated", "--clients", "4"]);
    }
    let mut child = Driver(command.arg("--socket").arg(&path).spawn().expect("driver"));
    let probe =
        json!({"id":1,"op":"hello","version":1,"client_name":"kylverctl doctor --automation"});
    for _ in 0..2 {
        let mut client = open(&path, &mut child);
        let inode = fs::metadata(&path).expect("socket").ino();
        let reply = request(&mut client, probe.clone());
        let hello: Hello = serde_json::from_value(reply.clone()).expect("hello");
        assert_eq!(hello.session, "driver-probe");
        assert!(hello.granted.is_empty());
        assert_eq!(reply["environment"], mode);
        assert_eq!(reply["timing"], timing);
        assert!(
            read_frame::<Value>(&mut client, MAX_REPLY_BYTES)
                .expect("probe close")
                .is_none()
        );
        assert_eq!(fs::metadata(&path).expect("still listening").ino(), inode);
    }
    let mut client = open(&path, &mut child);
    let welcome = request(
        &mut client,
        json!({"id":1,"op":"hello","version":1,"request":["inspect"]}),
    );
    assert_eq!(welcome["environment"], mode);
    assert_eq!(welcome["timing"], timing);
    assert_eq!(welcome["granted"], json!(["inspect"]));
    assert!(!path.exists());
    let state = request(&mut client, json!({"id":2,"op":"desktop.snapshot"}));
    if mode == "isolated" {
        let windows = state["windows"].as_array().expect("windows");
        assert_eq!(windows.len(), 4);
        for index in 1..=4 {
            let id = format!("org.kylver.Fixture{index}");
            assert!(windows.iter().any(|window| window["app_id"] == id));
        }
    }
    drop(client);
    assert!(child.0.wait().expect("driver exit").success());
    assert!(!path.exists());
}

#[test]
fn doctor_preserves_offline_socket() {
    exercise("offline");
}

#[test]
fn doctor_preserves_isolated_socket() {
    if !Path::new(DRIVER).with_file_name("kylver").is_file() {
        assert!(
            Command::new(env!("CARGO"))
                .args(["build", "-p", "kylver"])
                .status()
                .expect("build compositor")
                .success()
        );
    }
    exercise("isolated");
}
