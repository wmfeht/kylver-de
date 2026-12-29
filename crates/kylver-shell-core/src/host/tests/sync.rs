// SPDX-License-Identifier: MIT

use super::*;
use kylver_protocol::ipc::{
    SyncPreviewReport, SyncRunReport, SyncStatusSnapshot, SyncTargetRunOutcome, SyncTargetState,
    SyncToneOverride,
};
use kylver_services::ServicePaths;
use kylver_tokens::ThemeTone;

#[test]
fn shell_command_sync_handles_list_status_tone_preview_and_invalid_inherit() {
    let tmp = tempfile::TempDir::new().expect("create tempdir");
    let paths = ServicePaths::in_dir(tmp.path());

    write_plugin(&tmp);
    let hub = ServiceHub::with_paths(paths);
    let (mut runtime, records) =
        new_test_host_with_hub(hub, DisplayCutouts::empty(), tmp.path().join("stay-awake"));

    // 1. List discovers our plugin with default tone and never-run status.
    let (ok, payload) = send_sync(&mut runtime, &records, 1, &SyncCommand::List);
    assert!(ok, "List must succeed: {payload}");
    let list_snap: SyncStatusSnapshot =
        serde_json::from_str(&payload).expect("decode SyncStatusSnapshot");
    assert_eq!(list_snap.global_tone, ThemeTone::Default);
    assert_eq!(list_snap.targets.len(), 1);
    assert_eq!(list_snap.targets[0].id, "kylver.test-app");
    assert!(!list_snap.targets[0].active);

    // 2. Preview produces unified diff with ZERO disk writes.
    let target_file = tmp.path().join("config/test-app/theme.conf");
    assert!(!target_file.exists());
    let (ok, payload) = send_sync(
        &mut runtime,
        &records,
        2,
        &SyncCommand::Preview {
            target: Some("kylver.test-app".to_owned()),
        },
    );
    assert!(ok, "Preview must succeed: {payload}");
    let preview: SyncPreviewReport =
        serde_json::from_str(&payload).expect("decode SyncPreviewReport");
    assert_eq!(preview.targets.len(), 1);
    assert_eq!(preview.targets[0].files.len(), 1);
    assert!(preview.targets[0].files[0].changed);
    assert!(
        preview.targets[0].files[0]
            .unified_diff
            .contains("+tone=default")
    );
    assert!(!target_file.exists(), "Preview must not write to disk");

    // Enable the target explicitly before testing tone/reconciliation (plugins start disabled).
    let (ok, payload) = send_sync(
        &mut runtime,
        &records,
        3,
        &SyncCommand::SetMode {
            target: "kylver.test-app".to_owned(),
            mode: kylver_protocol::ipc::SyncTargetMode::Enabled,
        },
    );
    assert!(ok, "SetMode(Enabled) must succeed: {payload}");

    set_tone(&mut runtime, &records, &target_file);
    check_invalid_and_revert(&mut runtime, &records, &target_file);
}

fn write_plugin(tmp: &tempfile::TempDir) {
    // Create a real hermetically isolated sync plugin under `config/kylver/sync/kylver.test-app/`.
    let plugin_dir = tmp.path().join("config/kylver/sync/kylver.test-app");
    std::fs::create_dir_all(&plugin_dir).expect("mkdir plugin");
    std::fs::write(
        plugin_dir.join("manifest.toml"),
        r#"
id = "kylver.test-app"
name = "Test App"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "terminal"
description = "Hermetic test sync target"
default_mode = "always"

[detect]
binaries = []
paths = []

[permissions]
writes = ["$XDG_CONFIG_HOME/test-app/theme.conf"]
reads = []
gsettings_schemas = []
signals = []
commands = []
"#,
    )
    .expect("write manifest.toml");
    std::fs::write(
        plugin_dir.join("sync.luau"),
        r#"
--!strict
local Sync = {}
function Sync.reduce(ctx: SyncContext): SyncPlan
	return {
		ops = {
			{
				kind = "write",
				path = "$XDG_CONFIG_HOME/test-app/theme.conf",
				content = "tone=" .. ctx.theme.tone .. "\nbg=" .. ctx.theme.surface.base .. "\n",
			},
		},
	}
end
return Sync
"#,
    )
    .expect("write sync.luau");
}

fn send_sync(
    rt: &mut HostRuntime<MockHostTransport>,
    recs: &Arc<Mutex<MockRecords>>,
    seq: u32,
    cmd: &SyncCommand,
) -> (bool, String) {
    let args_json = serde_json::to_string(cmd).expect("serialize SyncCommand");
    rt.wayland.push_event(WaylandEvent::ShellCommand {
        seq,
        target: SYNC_SHELL_COMMAND_TARGET.to_owned(),
        action: SYNC_SHELL_COMMAND_ACTION.to_owned(),
        args_json,
    });
    rt.process_wayland_events();
    let rec = recs.lock().expect("records lock");
    let last = rec.shell_replies.last().expect("expected shell_reply");
    assert_eq!(last.0, seq);
    (last.1, last.2.clone())
}

fn assert_global_tone_rejected(runtime: &mut TestHost, records: &Records) {
    let (ok, payload) = send_sync(
        runtime,
        records,
        3,
        &SyncCommand::SetTone {
            target: None,
            tone: SyncToneOverride::Darker,
        },
    );
    assert!(!ok, "global SetTone(Darker) must be rejected: {payload}");
    let err_val: serde_json::Value = serde_json::from_str(&payload).expect("decode error JSON");
    assert!(
        err_val["error"]
            .as_str()
            .is_some_and(|msg| msg.contains("Appearance")),
        "expected Appearance diagnostic, got {err_val}"
    );
}

fn set_tone(runtime: &mut TestHost, records: &Records, target_file: &Path) {
    assert_global_tone_rejected(runtime, records);

    // 3b. Per-target SetTone(Darker) overrides only that target and reconciles it.
    let (ok, payload) = send_sync(
        runtime,
        records,
        4,
        &SyncCommand::SetTone {
            target: Some("kylver.test-app".to_owned()),
            tone: SyncToneOverride::Darker,
        },
    );
    assert!(ok, "per-target SetTone(Darker) must succeed: {payload}");
    let run_report: SyncRunReport = serde_json::from_str(&payload).expect("decode SyncRunReport");
    assert_eq!(
        (
            run_report.targets.len(),
            run_report.targets[0].status,
            run_report.targets[0].files_written,
        ),
        (1, SyncTargetState::Ok, 1)
    );
    let written = std::fs::read_to_string(target_file).expect("read synced file");
    assert!(written.contains("tone=darker"));

    // 4. Status keeps global_tone at Appearance's Default while showing the target override.
    let (ok, payload) = send_sync(runtime, records, 5, &SyncCommand::Status);
    assert!(ok, "Status must succeed: {payload}");
    let status_snap: SyncStatusSnapshot =
        serde_json::from_str(&payload).expect("decode SyncStatusSnapshot");
    assert_eq!(
        (
            status_snap.global_tone,
            status_snap.targets[0].tone_override,
            status_snap.targets[0].effective_tone,
            status_snap.targets[0].status,
        ),
        (
            ThemeTone::Default,
            Some(ThemeTone::Darker),
            ThemeTone::Darker,
            SyncTargetState::Ok,
        )
    );
}

fn check_invalid_and_revert(runtime: &mut TestHost, records: &Records, target_file: &Path) {
    // 5. Invalid global SetTone(Inherit) returns ok=false with a clear error message.
    let (ok, payload) = send_sync(
        runtime,
        records,
        5,
        &SyncCommand::SetTone {
            target: None,
            tone: SyncToneOverride::Inherit,
        },
    );
    assert!(!ok, "global SetTone(Inherit) must fail");
    let err_val: serde_json::Value = serde_json::from_str(&payload).expect("decode error JSON");
    assert!(
        err_val["error"]
            .as_str()
            .is_some_and(|msg| msg.contains("inherit")),
        "expected inherit diagnostic, got {err_val}"
    );

    // 6. Revert cleanly removes the Kylver-created file and returns SyncTargetRunOutcome.
    let (ok, payload) = send_sync(
        runtime,
        records,
        6,
        &SyncCommand::Revert {
            target: "kylver.test-app".to_owned(),
            mode: kylver_protocol::ipc::SyncRevertMode::Safe,
        },
    );
    assert!(ok, "Revert must succeed: {payload}");
    let revert: SyncTargetRunOutcome =
        serde_json::from_str(&payload).expect("decode SyncTargetRunOutcome");
    assert_eq!(revert.target_id, "kylver.test-app");
    assert_eq!(revert.status, SyncTargetState::Ok);
    assert_eq!(revert.files_written, 1);
    assert!(
        !target_file.exists(),
        "Revert must remove Kylver-created file"
    );
}

#[test]
fn shell_command_sync_offloads_to_blocking_pool_and_replies_on_calloop_thread() {
    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    let (reply_tx, reply_rx): (Sender<DeferredShellReply>, Channel<DeferredShellReply>) =
        channel::channel();
    runtime.sync_reply_tx = Some(reply_tx);

    let mut event_loop: EventLoop<'_, HostRuntime<MockHostTransport>> =
        EventLoop::try_new().expect("create calloop EventLoop");
    let calloop_thread = std::thread::current().id();
    let reply_thread: Arc<Mutex<Option<std::thread::ThreadId>>> = Arc::new(Mutex::new(None));
    let reply_thread_cb = Arc::clone(&reply_thread);
    event_loop
        .handle()
        .insert_source(
            reply_rx,
            move |event, _, rt: &mut HostRuntime<MockHostTransport>| {
                if let ChannelEvent::Msg(reply) = event {
                    *reply_thread_cb.lock().expect("reply_thread lock") =
                        Some(std::thread::current().id());
                    rt.wayland.shell_reply(reply.seq, reply.ok, &reply.payload);
                }
            },
        )
        .expect("insert sync_reply_rx source");

    // 1. Valid command is offloaded to the blocking pool and does NOT send an immediate inline
    //    reply on the calling turn.
    runtime.wayland.push_event(WaylandEvent::ShellCommand {
        seq: 77,
        target: SYNC_SHELL_COMMAND_TARGET.to_owned(),
        action: SYNC_SHELL_COMMAND_ACTION.to_owned(),
        args_json: serde_json::to_string(&SyncCommand::Status).expect("encode Status"),
    });
    runtime.process_wayland_events();
    assert!(
        records
            .lock()
            .expect("records lock")
            .shell_replies
            .is_empty(),
        "offloaded sync command must not block or emit inline reply before calloop dispatch"
    );

    drive_until_reply(&mut event_loop, &mut runtime, &records);
    assert_eq!(
        *reply_thread.lock().expect("reply_thread lock"),
        Some(calloop_thread),
        "deferred shell_reply must be emitted on the calloop thread"
    );
    {
        let rec = records.lock().expect("records lock");
        assert_eq!(rec.shell_replies.len(), 1);
        assert_eq!(rec.shell_replies[0].0, 77);
        assert!(rec.shell_replies[0].1);
        let snap: SyncStatusSnapshot =
            serde_json::from_str(&rec.shell_replies[0].2).expect("decode SyncStatusSnapshot");
        assert_eq!(snap.global_tone, ThemeTone::Default);
    }

    check_invalid_command(&mut runtime, &records);
}

fn check_invalid_command(runtime: &mut TestHost, records: &Records) {
    // 2. Invalid command fails fast on validation without needing a blocking worker round-trip.
    runtime.wayland.push_event(WaylandEvent::ShellCommand {
        seq: 78,
        target: SYNC_SHELL_COMMAND_TARGET.to_owned(),
        action: SYNC_SHELL_COMMAND_ACTION.to_owned(),
        args_json: serde_json::to_string(&SyncCommand::SetTone {
            target: None,
            tone: SyncToneOverride::Inherit,
        })
        .expect("encode invalid SetTone"),
    });
    runtime.process_wayland_events();
    {
        let rec = records.lock().expect("records lock");
        let last = rec
            .shell_replies
            .last()
            .expect("fast validation error reply");
        assert_eq!(last.0, 78);
        assert!(!last.1);
        assert!(last.2.contains("inherit"));
    }
}

fn drive_until_reply(
    event_loop: &mut EventLoop<'_, TestHost>,
    runtime: &mut TestHost,
    records: &Records,
) {
    // Drive calloop until the background blocking worker delivers the DeferredShellReply.
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        event_loop
            .dispatch(Some(Duration::from_millis(50)), runtime)
            .expect("dispatch calloop");
        if !records
            .lock()
            .expect("records lock")
            .shell_replies
            .is_empty()
        {
            break;
        }
    }
}
