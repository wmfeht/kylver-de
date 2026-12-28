// SPDX-License-Identifier: MIT

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};

use super::PipeWireService;
use crate::hub::ServiceHub;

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

#[test]
#[ignore = "requires pipewire, pw-metadata and pw-dump"]
fn inspect_private_pipewire_default() {
    let dir = tempfile::tempdir_in("/tmp").expect("private runtime");
    let pw = reader(dir.path());
    let hub = ServiceHub::new();
    hub.runtime_handle().block_on(async {
        timeout(Duration::from_secs(10), async {
            let mut server = start_server(dir.path()).await;
            assert_eq!(pw.inspect_default_output().await, None);
            select_sink(dir.path(), "speaker").await;
            assert_eq!(pw.inspect_default_output().await, Some((true, 50)));
            let cached = pw.refresh_now().await.expect("seed cached default");
            assert_eq!(cached.default_sink().expect("speaker").volume_pct, 50);
            select_sink(dir.path(), "headphones").await;
            assert_eq!(pw.inspect_default_output().await, Some((false, 80)));
            assert_eq!(pw.snapshot(), cached);
            server.kill().await.expect("stop private PipeWire");
            assert_eq!(pw.inspect_default_output().await, None);
        })
        .await
        .expect("private PipeWire deadline");
    });
}

const ROUTING_SERVER_CONF: &str = r#"
context.properties = { core.daemon = true core.name = pipewire-0 }
context.spa-libs = {
    audio.convert.* = audioconvert/libspa-audioconvert
    audio.adapt = audioconvert/libspa-audioconvert
    support.* = support/libspa-support
}
context.modules = [
    { name = libpipewire-module-protocol-native }
    { name = libpipewire-module-client-node }
    { name = libpipewire-module-client-device }
    { name = libpipewire-module-adapter }
    { name = libpipewire-module-metadata }
    { name = libpipewire-module-link-factory }
    { name = libpipewire-module-access }
]
context.objects = [
    { factory = adapter args = { factory.name = support.null-audio-sink node.name = sink_hd600 node.description = "HD 600" media.class = Audio/Sink audio.position = "FL,FR" priority.session = 1000 } }
    { factory = adapter args = { factory.name = support.null-audio-sink node.name = sink_desk node.description = "Desk speakers" media.class = Audio/Sink audio.position = "FL,FR" priority.session = 500 } }
    { factory = adapter args = { factory.name = support.null-audio-sink node.name = source_scarlett node.description = "Scarlett 2i2" media.class = Audio/Source/Virtual audio.position = "FL,FR" priority.session = 1000 } }
    { factory = adapter args = { factory.name = support.null-audio-sink node.name = source_builtin node.description = "Built-in mic" media.class = Audio/Source/Virtual audio.position = "FL,FR" priority.session = 500 } }
]
"#;

fn write_isolated_wrapper(dir: &Path, name: &str, bin: &str) -> String {
    let script = dir.join(name);
    let body = format!(
        "#!/bin/sh\ndir=${{0%/*}}\nexec /usr/bin/env -i HOME=\"$dir\" XDG_RUNTIME_DIR=\"$dir\" XDG_CONFIG_HOME=\"$dir/config\" XDG_STATE_HOME=\"$dir/state\" PIPEWIRE_RUNTIME_DIR=\"$dir\" DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent DBUS_SYSTEM_BUS_ADDRESS=unix:path=/nonexistent {bin} \"$@\"\n"
    );
    std::fs::write(&script, body).expect("write wrapper");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))
        .expect("chmod wrapper");
    script.to_string_lossy().into_owned()
}

fn spawn_pw_cat_stream(dir: &Path, mode: &str, device_file: &str) -> tokio::process::Child {
    command(dir, "/usr/bin/pw-cat")
        .args([
            mode,
            "--raw",
            "--rate=48000",
            "--channels=2",
            "--format=s16",
            device_file,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start pw-cat stream")
}

fn streams_ready(snap: &super::snapshot::PipeWireSnapshot) -> bool {
    use super::snapshot::AudioStreamDirection;
    if !snap.routing.capabilities.stream_routing {
        return false;
    }
    has_direct_stream(snap, AudioStreamDirection::Playback)
        && has_direct_stream(snap, AudioStreamDirection::Record)
}

async fn wait_for_linked_streams(pw: &PipeWireService) -> super::snapshot::PipeWireSnapshot {
    let mut snap = pw.refresh_now().await.expect("initial refresh");
    for _ in 0..40 {
        if streams_ready(&snap) {
            return snap;
        }
        sleep(Duration::from_millis(100)).await;
        snap = pw.refresh_now().await.expect("poll refresh");
    }
    snap
}

fn has_direct_stream(
    snap: &super::snapshot::PipeWireSnapshot,
    direction: super::snapshot::AudioStreamDirection,
) -> bool {
    snap.streams
        .iter()
        .any(|s| s.direction == direction && snap.stream_route(s.id).direct_device_id().is_some())
}

async fn move_and_verify_streams(pw: &PipeWireService, snap: &super::snapshot::PipeWireSnapshot) {
    use super::routing::AudioMoveStatus;
    use super::snapshot::AudioStreamDirection;

    let play_stream = snap.playback_streams()[0];
    let rec_stream = snap.record_streams()[0];
    let desk = snap
        .sinks
        .iter()
        .find(|s| s.name == "sink_desk")
        .expect("desk");
    let builtin = snap
        .sources
        .iter()
        .find(|s| s.name == "source_builtin")
        .expect("builtin");

    let play_req = build_move_req(
        snap,
        "private-play-1",
        AudioStreamDirection::Playback,
        (play_stream.id, desk.id),
    );
    assert_eq!(
        pw.move_stream(&play_req).await.status,
        AudioMoveStatus::Accepted
    );

    let rec_req = build_move_req(
        snap,
        "private-rec-1",
        AudioStreamDirection::Record,
        (rec_stream.id, builtin.id),
    );
    assert_eq!(
        pw.move_stream(&rec_req).await.status,
        AudioMoveStatus::Accepted
    );

    for _ in 0..30 {
        let after = pw.refresh_now().await.expect("after move refresh");
        let moved = after.stream_route(play_stream.id).direct_device_id() == Some(desk.id)
            && after.stream_route(rec_stream.id).direct_device_id() == Some(builtin.id);
        if moved {
            assert_eq!(after.default_sink_id, snap.default_sink_id);
            assert_eq!(after.default_source_id, snap.default_source_id);
            return;
        }
        sleep(Duration::from_millis(100)).await;
    }
    panic!("expected both playback and capture links to move");
}

fn build_move_req(
    snap: &super::snapshot::PipeWireSnapshot,
    request_id: &str,
    direction: super::snapshot::AudioStreamDirection,
    ids: (u32, u32),
) -> super::routing::AudioMoveRequest {
    let (stream_id, target_id) = ids;
    let cur = snap
        .stream_route(stream_id)
        .direct_device_id()
        .and_then(|id| snap.device_handle(id));
    super::routing::AudioMoveRequest {
        request_id: request_id.to_owned(),
        direction,
        stream: snap.stream_handle(stream_id).expect("stream handle"),
        expected_device: cur,
        target_device: snap.device_handle(target_id).expect("target handle"),
    }
}

#[test]
#[ignore = "requires pipewire, wireplumber, pw-metadata, pw-dump, and pw-cat"]
fn move_playback_and_capture_streams_in_private_pipewire_wireplumber() {
    let dir = tempfile::tempdir_in("/tmp").expect("private runtime");
    let conf = dir.path().join("routing-server.conf");
    std::fs::write(&conf, ROUTING_SERVER_CONF).expect("write routing conf");
    std::fs::create_dir_all(dir.path().join("config")).expect("config dir");
    std::fs::create_dir_all(dir.path().join("state")).expect("state dir");

    let pw_dump = write_isolated_wrapper(dir.path(), "pw-dump-wrap", "/usr/bin/pw-dump");
    let pw_metadata =
        write_isolated_wrapper(dir.path(), "pw-metadata-wrap", "/usr/bin/pw-metadata");
    let pw = PipeWireService::offline_with_all_programs(pw_dump, "/nonexistent", pw_metadata);
    pw.inner
        .live
        .store(true, std::sync::atomic::Ordering::Release);

    let hub = ServiceHub::new();
    hub.runtime_handle().block_on(async {
        timeout(Duration::from_secs(15), async {
            let mut server = command(dir.path(), "/usr/bin/pipewire")
                .args(["-c", conf.to_str().expect("utf8 conf")])
                .spawn()
                .expect("start pipewire");
            while tokio::net::UnixStream::connect(dir.path().join("pipewire-0"))
                .await
                .is_err()
            {
                sleep(Duration::from_millis(15)).await;
            }
            let mut wp = command(dir.path(), "/usr/bin/wireplumber")
                .env("XDG_CONFIG_HOME", dir.path().join("config"))
                .env("XDG_STATE_HOME", dir.path().join("state"))
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("start wireplumber");
            sleep(Duration::from_millis(800)).await;

            let mut play = spawn_pw_cat_stream(dir.path(), "--playback", "/dev/zero");
            let mut rec = spawn_pw_cat_stream(dir.path(), "--record", "/dev/null");
            let snap = wait_for_linked_streams(&pw).await;
            assert!(snap.routing.capabilities.stream_routing);
            move_and_verify_streams(&pw, &snap).await;

            let _ = play.kill().await;
            let _ = rec.kill().await;
            let _ = wp.kill().await;
            let _ = server.kill().await;
        })
        .await
        .expect("private routing deadline");
    });
}
