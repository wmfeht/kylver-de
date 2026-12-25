// SPDX-License-Identifier: MIT

use std::os::unix::fs::DirBuilderExt;
use std::thread;

use kylver_protocol::automation::decisions::{Candidate, Choice};

use super::*;

fn driver() -> TrustedExecutable {
    let exe = std::env::current_exe().expect("test binary");
    TrustedExecutable::sibling("", Some(&exe)).expect("identity")
}

fn request() -> Request {
    Request {
        frame_id: 9,
        semantic_revision: 3,
        max_marks: 1,
        intent: Some("change volume".into()),
        size_px: [64, 48],
        candidates: vec![Candidate {
            id: 1,
            name: Some("Volume".into()),
            role: "slider".into(),
            actions: vec!["increment".into()],
            bounds_px: [4, 2, 24, 16],
            states: vec![],
            parent: None,
        }],
        png_base64: Some("crop-canary".into()),
    }
}

fn ranking(id: u32) -> Ranking {
    Ranking {
        choices: vec![Choice {
            id,
            suggested_label: None,
        }],
    }
}

#[test]
fn decisions_socket_enforces_privacy_budget_and_provider_validation() {
    let (server, mut peer) = UnixStream::pair().expect("pair");
    peer.set_read_timeout(Some(Duration::from_secs(3)))
        .expect("timeout");
    let handle = thread::spawn(move || {
        let config = Config {
            enabled: true,
            max_requests: 3,
            ..Config::default()
        };
        let mut calls = 0;
        serve(&server, &driver(), &config, |r| {
            calls += 1;
            assert!(r.png_base64.is_none());
            Some(ranking(calls))
        })
        .expect("serve");
        calls
    });
    let mut reader = BufReader::new(peer.try_clone().expect("read end"));
    let mut ask = |request: &Request| {
        write_frame(&mut peer, request, MAX_FRAME_BYTES).expect("write");
        read_frame::<Response>(&mut reader, MAX_FRAME_BYTES)
            .expect("read")
            .expect("response")
            .ranking
    };
    let mut input = request();
    assert_eq!(ask(&input), Some(ranking(1)));
    assert_eq!(ask(&input), None);
    input.max_marks = 0;
    assert_eq!(ask(&input), None);
    assert_eq!(handle.join().expect("worker"), 2);
    assert!(
        read_frame::<Response>(&mut reader, MAX_FRAME_BYTES)
            .expect("end")
            .is_none()
    );
}

#[test]
fn decisions_socket_rejects_other_executables_and_disabled_config() {
    let (server, _peer) = UnixStream::pair().expect("pair");
    let wrong = TrustedExecutable::sibling("", Some(Path::new("/usr/bin/true"))).expect("binary");
    let enabled = Config {
        enabled: true,
        ..Config::default()
    };
    assert!(serve(&server, &wrong, &enabled, |_| panic!("unexpected call")).is_err());
    assert!(
        serve(&server, &driver(), &Config::default(), |_| panic!(
            "unexpected call"
        ))
        .is_err()
    );
}

#[test]
fn decisions_socket_stops_after_disconnect_and_expiry() {
    let (server, mut peer) = UnixStream::pair().expect("pair");
    assert!(!active(&server, &driver(), Instant::now()));
    write_frame(&mut peer, &request(), MAX_FRAME_BYTES).expect("write");
    drop(peer);
    let config = Config {
        enabled: true,
        ..Config::default()
    };
    serve(&server, &driver(), &config, |_| {
        panic!("no upload after disconnect")
    })
    .expect("stop");
}

#[test]
fn decisions_socket_retires_path_before_processing() {
    let root = tempfile::tempdir().expect("root");
    let dir = root.path().join("private");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .expect("directory");
    let path = dir.join("ranking.sock");
    let socket = path.clone();
    let handle = thread::spawn(move || accept_once(&socket).expect("accept"));
    let deadline = Instant::now() + Duration::from_secs(3);
    let _peer = loop {
        if let Ok(stream) = UnixStream::connect(&path) {
            break stream;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    };
    let _service = handle.join().expect("service");
    assert!(!path.exists());
    fs::write(&path, "original").expect("other file");
    assert!(accept_once(&path).is_err());
    assert_eq!(fs::read_to_string(&path).expect("read"), "original");
    fs::remove_file(&path).expect("remove");
    fs::set_permissions(&dir, Permissions::from_mode(0o755)).expect("permissions");
    assert!(accept_once(&path).is_err());
    assert!(!path.exists());
}
