// SPDX-License-Identifier: MIT

use std::path::Path;
use std::process::Stdio;

use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};

use super::*;

fn command(dir: &Path, program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear()
        .env("HOME", dir)
        .env("XDG_RUNTIME_DIR", dir)
        .env("PIPEWIRE_RUNTIME_DIR", dir)
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
        .env("DBUS_SYSTEM_BUS_ADDRESS", "unix:path=/nonexistent")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    cmd
}

async fn start_server(dir: &Path) -> Child {
    let config = dir.join("server.conf");
    std::fs::write(&config, include_str!("pipewire.conf")).expect("write server config");
    let mut child = command(dir, "/usr/bin/pipewire")
        .arg("-c")
        .arg(config)
        .spawn()
        .expect("start private PipeWire");
    while tokio::net::UnixStream::connect(dir.join("kylver-audio"))
        .await
        .is_err()
    {
        assert!(
            child.try_wait().expect("PipeWire status").is_none(),
            "PipeWire exited before binding"
        );
        sleep(Duration::from_millis(10)).await;
    }
    child
}

async fn select_sink(dir: &Path, name: &str) {
    let status = command(dir, "/usr/bin/pw-metadata")
        .arg("-r")
        .arg(dir.join("kylver-audio"))
        .args(["-n", "default", "0", "default.audio.sink"])
        .arg(serde_json::json!({"name": name}).to_string())
        .arg("Spa:String:JSON")
        .status()
        .await
        .expect("set private default sink");
    assert!(status.success());
}

fn reader(dir: &Path) -> PipeWireService {
    let script = dir.join("pw-dump");
    let body = r#"#!/bin/sh
# SPDX-License-Identifier: MIT
dir=${0%/*}
exec /usr/bin/env -i HOME="$dir" XDG_RUNTIME_DIR="$dir" PIPEWIRE_RUNTIME_DIR="$dir" \
    DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent DBUS_SYSTEM_BUS_ADDRESS=unix:path=/nonexistent \
    /usr/bin/pw-dump -r "$dir/kylver-audio"
"#;
    std::fs::write(&script, body).expect("write isolated pw-dump launcher");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).expect("permissions");
    PipeWireService::offline_with_programs(script.to_string_lossy(), "/nonexistent")
}

async fn read_once(service: &AgentConsentService, pw: &PipeWireService) -> Option<(bool, u32)> {
    let (ticket, _peer) = begin(service).await;
    assert_ne!(ticket, 0);
    let result = service.read_audio(OWNER, ticket, pw).await;
    assert!(service.read_audio(OWNER, ticket, pw).await.is_err());
    result.ok()
}

#[test]
#[ignore = "requires pipewire, pw-metadata and pw-dump"]
fn inspect_private_pipewire_default() {
    let dir = tempfile::tempdir_in("/tmp").expect("private runtime");
    let pw = reader(dir.path());
    let (hub, service) = fixture(approve);
    hub.runtime_handle().block_on(async {
        timeout(Duration::from_secs(10), async {
            let mut server = start_server(dir.path()).await;
            assert_eq!(read_once(&service, &pw).await, None);
            select_sink(dir.path(), "speaker").await;
            assert_eq!(read_once(&service, &pw).await, Some((true, 50)));
            let cached = pw.refresh_now().await.expect("seed cached default");
            assert_eq!(cached.default_sink().expect("speaker").volume_pct, 50);
            select_sink(dir.path(), "headphones").await;
            assert_eq!(read_once(&service, &pw).await, Some((false, 80)));
            assert_eq!(pw.snapshot(), cached);
            server.kill().await.expect("stop private PipeWire");
            assert_eq!(read_once(&service, &pw).await, None);
        })
        .await
        .expect("private PipeWire deadline");
    });
}
