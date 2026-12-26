// SPDX-License-Identifier: MIT

use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;

use super::*;

fn write_marker_script(dir: &Path, marker: &Path) -> String {
    let script = dir.join("fake-settings.sh");
    let body = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\n",
        marker.display()
    );
    std::fs::write(&script, body).expect("write marker script");
    let mut perms = std::fs::metadata(&script)
        .expect("stat script")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).expect("chmod script");
    script.to_string_lossy().into_owned()
}

fn wait_for_settings_error_toast(host: &TestHost, expected_substr: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Some(toast) = host
            .hub
            .snapshot()
            .notifications
            .active_toasts
            .iter()
            .find(|t| t.summary() == "Could Not Open Settings")
        {
            let body = toast.record.body_plain.clone();
            assert!(
                body.contains(expected_substr),
                "expected toast body containing `{expected_substr}`, got `{body}`"
            );
            return body;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    panic!("timed out waiting for Settings error toast containing `{expected_substr}`");
}

#[test]
fn open_settings_surfaces_activation_failure_without_spawning_duplicate() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let sock_path = tmp.path().join("kylver-settings.sock");
    let marker = tmp.path().join("spawned.log");
    let listener = UnixListener::bind(&sock_path).expect("bind mock settings sock");
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
        let mut line = String::new();
        reader.read_line(&mut line).expect("read");
        stream
            .write_all(b"{\"ok\":false,\"error\":\"window is stashed and session is locked\"}\n")
            .expect("reply");
        line
    });

    let (mut host, _) = new_test_host(DisplayCutouts::empty());
    host.settings_socket_override = Some(sock_path);
    host.settings_bin_override = Some(write_marker_script(tmp.path(), &marker));
    host.handle_action(ShellAction::OpenSettings(Some("notifications".to_owned())));

    let received: serde_json::Value =
        serde_json::from_str(server.join().expect("server").trim()).expect("json");
    assert_eq!(received["page"], serde_json::json!("notifications"));
    let body = wait_for_settings_error_toast(&host, "session is locked");
    assert!(
        !body.contains("unstash"),
        "actionable server error must not append generic recovery hint: {body}"
    );
    assert!(!marker.exists(), "must not spawn duplicate on ok:false");
    host.hub.stop();
}

#[test]
fn open_settings_surfaces_timeout_on_frozen_instance_without_spawning_duplicate() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let sock_path = tmp.path().join("kylver-settings.sock");
    let marker = tmp.path().join("spawned.log");
    let listener = UnixListener::bind(&sock_path).expect("bind frozen mock sock");
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        std::thread::sleep(Duration::from_millis(1250));
        drop(stream);
    });

    let (mut host, _) = new_test_host(DisplayCutouts::empty());
    host.settings_socket_override = Some(sock_path);
    host.settings_bin_override = Some(write_marker_script(tmp.path(), &marker));
    host.handle_action(ShellAction::OpenSettings(Some("bar".to_owned())));

    let body = wait_for_settings_error_toast(&host, "did not respond");
    assert!(body.contains("frozen"), "unexpected body: {body}");
    assert!(
        body.contains("kylverctl window unstash <id>"),
        "missing recovery hint: {body}"
    );
    assert!(
        !marker.exists(),
        "must not spawn duplicate on frozen timeout"
    );
    server.join().expect("frozen server");
    host.hub.stop();
}

#[test]
fn open_settings_spawns_when_not_running_and_notifies_on_spawn_error() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let marker = tmp.path().join("spawned.log");
    let (mut host, _) = new_test_host(DisplayCutouts::empty());
    host.settings_socket_override = Some(tmp.path().join("missing.sock"));
    host.settings_bin_override = Some(write_marker_script(tmp.path(), &marker));
    host.handle_action(ShellAction::OpenSettings(Some("appearance".to_owned())));

    let deadline = Instant::now() + Duration::from_secs(2);
    while !marker.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(
        std::fs::read_to_string(&marker)
            .expect("read marker")
            .trim(),
        "appearance"
    );

    host.settings_bin_override = Some(tmp.path().join("does-not-exist").to_string_lossy().into());
    host.handle_action(ShellAction::OpenSettings(Some("audio".to_owned())));
    let _ = wait_for_settings_error_toast(&host, "Failed to launch");
    host.hub.stop();
}
