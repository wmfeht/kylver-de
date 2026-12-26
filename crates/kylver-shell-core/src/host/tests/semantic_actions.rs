// SPDX-License-Identifier: MIT

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use kylver_protocol::automation::{Capability, ErrorCode, Status};
use kylver_services::{AudioDevice, PipeWireService, PipeWireSnapshot};

use super::*;
use crate::host::semantic_actions::{
    ActionAuthority, AudioMuteRequest, SemanticActionError, map_settings_future_error,
};
use crate::host::settings::SettingsFutureError;

mod controls;

const AUDIO_AUTH: ActionAuthority<'static> = ActionAuthority {
    granted: &[Capability::AudioSetMuted],
    allowed: true,
};

fn mock_script(dir: &Path, name: &str, body: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write mock script");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).expect("chmod script");
    path.into_os_string().into_string().expect("utf8 path")
}

fn pipewire_fixture(dir: &Path, default_sink: &str, suppress_mute_update: bool) -> PipeWireService {
    let state_file = dir.join("muted");
    std::fs::write(&state_file, "false").expect("write initial mute state");
    let dump_body = format!(
        r#"
muted=$(cat "${{0%/*}}/muted")
cat <<JSON
[
  {{"id":1,"type":"PipeWire:Interface:Metadata","props":{{"metadata.name":"default"}},"metadata":[{{"key":"default.audio.sink","value":{{"name":"{default_sink}"}}}}]}},
  {{"id":42,"type":"PipeWire:Interface:Node","info":{{"props":{{"node.name":"speakers","media.class":"Audio/Sink"}},"params":{{"Props":[{{"mute":$muted,"channelVolumes":[0.314432]}}]}}}}}},
  {{"id":43,"type":"PipeWire:Interface:Node","info":{{"props":{{"node.name":"headphones","media.class":"Audio/Sink"}},"params":{{"Props":[{{"mute":false,"channelVolumes":[0.125]}}]}}}}}}
]
JSON
"#
    );
    let wpctl_body = if suppress_mute_update {
        r#"echo "$@" >> "${0%/*}/writes""#.to_owned()
    } else {
        r#"
echo "$@" >> "${0%/*}/writes"
if [ "$1" = "set-mute" ] && [ "$2" = "42" ]; then
    if [ "$3" = "1" ]; then
        printf 'true' > "${0%/*}/muted"
    else
        printf 'false' > "${0%/*}/muted"
    fi
fi
"#
        .to_owned()
    };
    let dump = mock_script(dir, "pw-dump", &dump_body);
    let wpctl = mock_script(dir, "wpctl", &wpctl_body);
    PipeWireService::offline_with_programs(dump, wpctl)
}

fn sink_device(id: u32, name: &str, volume_pct: u16, is_default: bool) -> AudioDevice {
    AudioDevice {
        id,
        name: name.to_owned(),
        description: name.to_owned(),
        volume: f64::from(volume_pct) / 100.0,
        volume_pct,
        muted: false,
        is_default,
        active_port: None,
        profile: None,
        state: "running".to_owned(),
    }
}

fn new_audio_host() -> (TestHost, Records) {
    let (host, records) = new_test_host(DisplayCutouts::empty());
    host.hub.pipewire().set_snapshot(PipeWireSnapshot {
        available: true,
        default_sink_id: Some(42),
        sinks: vec![
            sink_device(42, "speakers", 68, true),
            sink_device(43, "headphones", 50, false),
        ],
        ..PipeWireSnapshot::default()
    });
    host.hub.sync_service_snapshots();
    (host, records)
}

fn mute_req(device_id: u32, muted: bool, still_default: bool) -> AudioMuteRequest {
    AudioMuteRequest {
        device_id,
        muted,
        still_default,
    }
}

#[test]
fn audio_set_muted_preserves_68_percent_and_repeat_is_unchanged() {
    let dir = tempfile::tempdir().expect("tempdir");
    let service = pipewire_fixture(dir.path(), "speakers", false);
    let (mut host, _) = new_test_host(DisplayCutouts::empty());

    let mute = host
        .dispatch_audio_set_muted_with_service(&service, AUDIO_AUTH, mute_req(42, true, true))
        .expect("mute applied");
    assert_eq!(
        (mute.status, mute.muted, mute.volume_pct),
        (Status::Applied, Some(true), Some(68))
    );

    let repeat = host
        .dispatch_audio_set_muted_with_service(&service, AUDIO_AUTH, mute_req(42, true, true))
        .expect("repeat unchanged");
    assert_eq!(
        (repeat.status, repeat.muted, repeat.volume_pct),
        (Status::Unchanged, Some(true), Some(68))
    );
    let log = std::fs::read_to_string(dir.path().join("writes")).expect("write log");
    assert_eq!(log.lines().count(), 1);
    assert_eq!(log.trim(), "set-mute 42 1");

    let unmute = host
        .dispatch_audio_set_muted_with_service(&service, AUDIO_AUTH, mute_req(42, false, true))
        .expect("unmute applied");
    assert_eq!(
        (unmute.status, unmute.muted, unmute.volume_pct),
        (Status::Applied, Some(false), Some(68))
    );
    let log = std::fs::read_to_string(dir.path().join("writes")).expect("write log");
    assert_eq!(log.lines().count(), 2);
}

#[test]
fn audio_set_muted_offline_preserves_68_percent_and_repeat_is_unchanged() {
    let (mut host, _) = new_audio_host();
    let first = host
        .dispatch_audio_set_muted(AUDIO_AUTH, mute_req(42, true, true))
        .expect("mute offline");
    assert_eq!(
        (first.status, first.volume_pct),
        (Status::Applied, Some(68))
    );
    let revision = host.hub.snapshot().revision;

    let repeat = host
        .dispatch_audio_set_muted(AUDIO_AUTH, mute_req(42, true, true))
        .expect("repeat offline");
    assert_eq!(
        (repeat.status, repeat.volume_pct),
        (Status::Unchanged, Some(68))
    );
    assert_eq!(host.hub.snapshot().revision, revision);
}

#[test]
fn audio_set_muted_rejects_stale_default_and_replaced_device() {
    let dir = tempfile::tempdir().expect("tempdir");
    let service = pipewire_fixture(dir.path(), "headphones", false);
    let (mut host, _) = new_test_host(DisplayCutouts::empty());

    let stale_default = host
        .dispatch_audio_set_muted_with_service(&service, AUDIO_AUTH, mute_req(42, true, true))
        .expect_err("default sink changed");
    assert_eq!(stale_default.code, ErrorCode::StaleTarget);

    let replaced = host
        .dispatch_audio_set_muted_with_service(&service, AUDIO_AUTH, mute_req(99, true, false))
        .expect_err("device replaced");
    assert_eq!(replaced.code, ErrorCode::StaleTarget);
    assert!(!dir.path().join("writes").exists());
}

#[test]
fn audio_set_muted_never_reports_applied_when_service_update_is_suppressed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let service = pipewire_fixture(dir.path(), "speakers", true);
    let (mut host, _) = new_test_host(DisplayCutouts::empty());

    let outcome = host
        .dispatch_audio_set_muted_with_service(&service, AUDIO_AUTH, mute_req(42, true, true))
        .expect("suppressed update accepted");
    assert_eq!(
        (outcome.status, outcome.muted, outcome.volume_pct),
        (Status::Accepted, Some(false), Some(68))
    );
}

#[test]
fn audio_set_muted_fails_closed_for_gates_and_capabilities() {
    let (mut host, _) = new_audio_host();
    let req = mute_req(42, true, true);
    let revoked = ActionAuthority {
        granted: &[Capability::AudioSetMuted],
        allowed: false,
    };
    let wrong_cap = ActionAuthority {
        granted: &[Capability::SemanticAct],
        allowed: true,
    };
    assert_eq!(
        host.dispatch_audio_set_muted(revoked, req)
            .expect_err("revoked")
            .code,
        ErrorCode::Revoked
    );
    assert_eq!(
        host.dispatch_audio_set_muted(wrong_cap, req)
            .expect_err("denied")
            .code,
        ErrorCode::Denied
    );

    host.wayland.push_event(WaylandEvent::LockStateChanged {
        locked: true,
        secure: true,
    });
    host.process_wayland_events();
    assert_eq!(
        host.dispatch_audio_set_muted(AUDIO_AUTH, req)
            .expect_err("locked")
            .code,
        ErrorCode::SessionLocked
    );
    host.wayland.push_event(WaylandEvent::LockStateChanged {
        locked: false,
        secure: false,
    });
    host.process_wayland_events();

    host.active_modal.set(crate::ActiveModal {
        ext_id: POLKIT_MODAL_EXTENSION_ID.to_owned(),
        args: serde_json::Value::Null,
        monitor: None,
        spec: kylver_luau::ModalSpec::default(),
    });
    assert_eq!(
        host.dispatch_audio_set_muted(AUDIO_AUTH, req)
            .expect_err("modal")
            .code,
        ErrorCode::ProtectedSurface
    );
    host.active_modal.clear();

    mount_protected_flag_bar(&mut host);
    assert_eq!(
        host.dispatch_audio_set_muted(AUDIO_AUTH, req)
            .expect_err("panel")
            .code,
        ErrorCode::ProtectedSurface
    );
    assert!(!host.hub.pipewire().snapshot().sinks[0].muted);
}

fn mount_protected_flag_bar(host: &mut TestHost) {
    let mut spec = SurfaceSpec::bar("protected-bar", BarEdge::Top, 32.0);
    spec.initially_visible = true;
    let panel = RunePanelComponent::new(spec, (), |_, _| el().size(40.0, 20.0)).expect("panel");
    host.mount_panel(Box::new(panel), None).expect("mount");
    host.panels
        .get_mut("protected-bar")
        .expect("panel")
        .protected = true;
}

#[test]
fn settings_future_error_maps_timeout_and_panic_to_distinct_codes() {
    let timeout = map_settings_future_error(SettingsFutureError::Timeout("timed out".to_owned()));
    assert_eq!(timeout.code, ErrorCode::Timeout);
    assert_eq!(timeout.message, "timed out");

    let panic = map_settings_future_error(SettingsFutureError::Panic("boom".to_owned()));
    assert_eq!(panic.code, ErrorCode::Internal);
    assert_eq!(panic.message, "boom");
}

#[test]
fn block_on_settings_future_typed_maps_panic_to_internal() {
    let (host, _) = new_test_host(DisplayCutouts::empty());
    let err = host
        .block_on_settings_future_typed("panic-op", async {
            panic!("synthetic panic");
        })
        .expect_err("panicking future must fail");
    assert!(matches!(err, SettingsFutureError::Panic(ref msg) if msg.contains("panic-op")));
    let mapped = map_settings_future_error(err);
    assert_eq!(mapped.code, ErrorCode::Internal);
    assert!(mapped.message.contains("panic-op"));
}

#[test]
fn semantic_action_error_from_blocked_reports_target_is_blocked() {
    let err = SemanticActionError::from_code(ErrorCode::Blocked);
    assert_eq!(err.code, ErrorCode::Blocked);
    assert_eq!(err.message, "target is blocked");
}
