// SPDX-License-Identifier: MIT

use std::os::unix::fs::PermissionsExt;

use super::*;

fn mock(dir: &std::path::Path, name: &str, body: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("script");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).expect("permissions");
    path.into_os_string().into_string().expect("script path")
}

fn fixture(dir: &std::path::Path) -> PipeWireService {
    let dump = mock(
        dir,
        "pw-dump",
        r#"
cat <<'JSON'
[
    {"id":1,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},"metadata":[{"key":"default.audio.sink","value":{"name":"headphones"}}]},
    {"id":42,"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"speakers","media.class":"Audio/Sink"},"params":{"Props":[{"channelVolumes":[0.12500001]}]}}},
    {"id":43,"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"headphones","media.class":"Audio/Sink"}}}
]
JSON
"#,
    );
    let control = mock(dir, "wpctl", r#"echo "$@" >> "${0%/*}/writes""#);
    PipeWireService::offline_with_programs(dump, control)
}

fn edit(action: &str, args: &[&str]) -> Edit {
    let args: Vec<_> = args.iter().map(|s| (*s).to_owned()).collect();
    Edit::parse(SettingsRequest {
        action,
        args: &args,
    })
    .expect("edit")
}

#[tokio::test]
async fn audio_edits_recheck_stale_default_before_delivery() {
    let dir = tempfile::tempdir().expect("fixture");
    let service = fixture(dir.path());
    let mut stale = service.refresh_now().await.expect("dump");
    stale.default_sink_id = Some(42);
    service.set_snapshot(stale.clone());
    let guarded = edit("audio-set-volume", &["42", "0.8", "require_default"]);
    assert!(guarded.deliver(&service).await.is_err());
    service.set_snapshot(stale);
    let default = edit("audio-set-default-sink", &["42"]);
    assert_eq!(default.deliver(&service).await.expect("write"), "accepted");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("writes")).expect("control log"),
        "set-default 42\n"
    );
}

#[tokio::test]
async fn audio_edits_do_not_confirm_pending_slider_updates() {
    let dir = tempfile::tempdir().expect("fixture");
    let service = fixture(dir.path());
    let paused = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("paused writer");
    service.refresh_now().await.expect("dump");
    service.set_volume_optimistic(paused.handle(), 42, 0.8);
    let volume = edit("audio-set-volume", &["42", "0.8"]);
    assert_eq!(volume.deliver(&service).await.expect("write"), "accepted");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("writes")).expect("control log"),
        "set-volume -l 1.5 42 0.8000\n"
    );
    assert_eq!(
        service
            .snapshot()
            .sinks
            .iter()
            .find(|d| d.id == 42)
            .expect("speaker")
            .volume_pct,
        80
    );
    paused.shutdown_background();
}

#[tokio::test]
async fn audio_edits_use_wpctl_precision_after_cubic_round_trip() {
    let dir = tempfile::tempdir().expect("fixture");
    let service = fixture(dir.path());
    let volume = edit("audio-set-volume", &["42", "0.50001"]);
    assert_eq!(volume.deliver(&service).await.expect("check"), "unchanged");
    assert!(!dir.path().join("writes").exists());
}

#[tokio::test]
async fn audio_edits_do_not_confirm_missing_properties_before_or_after_writing() {
    let dir = tempfile::tempdir().expect("fixture");
    let service = fixture(dir.path());
    for (action, args) in [
        ("audio-set-muted", ["43", "false"]),
        ("audio-set-volume", ["43", "1"]),
        ("audio-set-muted", ["42", "false"]),
    ] {
        let result = edit(action, &args).deliver(&service).await.expect("write");
        assert_eq!(result, "accepted");
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("writes")).expect("control log"),
        "set-mute 43 0\nset-volume -l 1.5 43 1.0000\nset-mute 42 0\n"
    );
}

#[tokio::test]
async fn audio_edits_confirm_only_an_observed_property_after_delivery() {
    let dir = tempfile::tempdir().expect("fixture");
    let service = fixture(dir.path());
    mock(
        dir.path(),
        "pw-dump",
        r#"
if [ -e "${0%/*}/writes" ]; then
    props='{"mute":false}'
else
    props='{"mute":true,"volume":0.125}'
fi
echo '[{"id":43,"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"headphones","media.class":"Audio/Sink"},"params":{"Props":['"$props"']}}}]'
"#,
    );
    let volume = edit("audio-set-volume", &["43", "1.0"]);
    assert_eq!(volume.deliver(&service).await.expect("write"), "accepted");
    let mute = edit("audio-set-muted", &["43", "false"]);
    assert_eq!(mute.deliver(&service).await.expect("read"), "unchanged");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("writes")).expect("control log"),
        "set-volume -l 1.5 43 1.0000\n"
    );
}
