// SPDX-License-Identifier: MIT

use super::*;
use crate::SurfaceContext;
use kylver_services::portal_picker::PortalPickerRequest;

#[test]
fn polkit_auto_modal_opens_and_reentrant_cancel_clears_without_deadlock() {
    use kylver_luau::NoopHostBridge;
    use kylver_services::polkit::PolkitIdentity;

    let tmp = tempfile::TempDir::new().expect("tempdir");
    write_polkit(&tmp);
    let hub = ServiceHub::offline();
    let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    )));
    {
        let mut mgr = ext_mgr.lock().expect("lock ext_mgr");
        assert!(mgr.discover_and_load().is_empty());
    }

    let mut host = ShellHost::new(hub.clone()).with_extensions(Arc::clone(&ext_mgr));
    host.attach_polkit_auto_modal();
    let active_modal = host.active_modal();
    let action_rx = host.action_rx.take().expect("action_rx");

    // 1. Enqueuing a Polkit prompt auto-opens kylver.polkit and dispatches ShowPanel("luau-modal").
    let _reply_rx = hub.polkit().enqueue_test_prompt(
        "cookie-auto-1",
        "org.freedesktop.policykit.exec",
        "Authenticate to install packages",
        "dialog-password",
        vec![PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(1000),
            username: "alice".to_owned(),
        }],
    );

    assert_polkit_open(&active_modal, &action_rx);
    // 2. Simulate a re-entrant cancel while ExtensionManager's mutex is ALREADY held on this thread.
    // Must offload to spawn_blocking and complete cleanly without deadlocking once the lock drops!
    {
        let _held_guard = ext_mgr.lock().expect("hold ext_mgr lock");
        assert!(hub.polkit().cancel("cookie-auto-1"));
    }

    let deadline = Instant::now() + Duration::from_secs(2);
    while active_modal.is_open() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !active_modal.is_open(),
        "active_modal must clear cleanly after re-entrant cancel"
    );

    let mut close_actions = Vec::new();
    while let Ok(act) = action_rx.try_recv() {
        close_actions.push(act);
    }
    assert!(
        close_actions
            .iter()
            .any(|a| matches!(a, ShellAction::HidePanel(id) if id == LUAU_MODAL_SURFACE_ID)),
        "expected HidePanel(luau-modal), got {close_actions:?}"
    );

    let stats = ext_mgr
        .lock()
        .expect("lock ext_mgr")
        .on_ipc(POLKIT_MODAL_EXTENSION_ID, "stats", Vec::new())
        .expect("ipc stats");
    assert_eq!(stats["opened"], serde_json::json!(1));
    assert_eq!(stats["closed"], serde_json::json!(1));
    assert_eq!(stats["last_reason"], serde_json::json!("polkit-cleared"));

    hub.stop();
}

fn write_polkit(tmp: &tempfile::TempDir) {
    let ext_dir = tmp.path().join("kylver.polkit");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "kylver.polkit"
name = "Auth Prompt"
version = "1.0.0"
kinds = ["modal"]
capabilities = ["ui", "ipc"]

[modal]
placement = "center"
width = 420.0
dismiss_on_escape = false
dismiss_on_outside_click = false
"#,
    )
    .expect("write manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local M = {}
function M.init()
    return { opened = 0, closed = 0, last_reason = "" }
end
function M.on_open(state, _args, _ctx)
    state.opened = state.opened + 1
    return { cancel = false }
end
function M.on_close(state, reason)
    state.closed = state.closed + 1
    state.last_reason = tostring(reason)
end
function M.on_ipc(state, action, _args)
    if action == "stats" then
        return { opened = state.opened, closed = state.closed, last_reason = state.last_reason }
    end
    return "unknown"
end
return M
"#,
    )
    .expect("write script");
}

fn assert_polkit_open(active_modal: &ActiveModalState, action_rx: &Channel<ShellAction>) {
    let modal = active_modal.get().expect("kylver.polkit must auto-open");
    assert_eq!(modal.ext_id, POLKIT_MODAL_EXTENSION_ID);
    assert_eq!(modal.args["cookie"], serde_json::json!("cookie-auto-1"));
    assert_eq!(modal.args["mode"], serde_json::json!("polkit"));
    assert!(!modal.spec.dismiss_on_escape);

    let mut actions = Vec::new();
    while let Ok(act) = action_rx.try_recv() {
        actions.push(act);
    }
    assert!(
        actions
            .iter()
            .any(|a| matches!(a, ShellAction::ShowPanel(id) if id == LUAU_MODAL_SURFACE_ID)),
        "expected ShowPanel(luau-modal), got {actions:?}"
    );
}

#[test]
fn portal_picker_auto_modal_opens_and_closes_on_cancel() {
    use kylver_services::portal_picker::{PortalCandidate, PortalPickerRequest, PortalSourceKind};

    let hub = ServiceHub::offline();
    let mut host = ShellHost::new(hub.clone());
    host.attach_portal_picker_auto_modal();
    let active_modal = host.active_modal();
    let action_rx = host.action_rx.take().expect("action_rx");

    let req = PortalPickerRequest {
        request_id: "req-auto-1".to_owned(),
        app_id: "org.mozilla.firefox".to_owned(),
        mode: kylver_services::portal_picker::PortalPickerMode::ScreenCast,
        allow_monitors: true,
        allow_windows: true,
        multiple: false,
        allow_persist: true,
        cursor_mode: 2,
        wallpaper: None,
        shortcuts: None,
        remote_desktop: None,
        input_capture: None,
        candidates: vec![PortalCandidate {
            id: "mon:DP-1".to_owned(),
            kind: PortalSourceKind::Monitor,
            title: "DP-1".to_owned(),
            subtitle: "2560×1440".to_owned(),
            app_id: None,
            width: 2560,
            height: 1440,
            thumbnail_path: None,
            icon_name: None,
            icon_path: None,
        }],
    };
    let _reply_rx = hub.portal_picker().enqueue_test_request(req);

    let modal = active_modal
        .get()
        .expect("kylver.portal-picker must auto-open");
    assert_eq!(modal.ext_id, PORTAL_PICKER_MODAL_EXTENSION_ID);
    assert_eq!(modal.args["request_id"], serde_json::json!("req-auto-1"));
    assert_eq!(
        modal.args["app_id"],
        serde_json::json!("org.mozilla.firefox")
    );

    let mut open_actions = Vec::new();
    while let Ok(act) = action_rx.try_recv() {
        open_actions.push(act);
    }
    assert!(
        open_actions
            .iter()
            .any(|a| matches!(a, ShellAction::ShowPanel(id) if id == LUAU_MODAL_SURFACE_ID)),
        "expected ShowPanel(luau-modal), got {open_actions:?}"
    );

    assert!(hub.portal_picker().cancel("req-auto-1"));
    assert!(!active_modal.is_open());

    let mut close_actions = Vec::new();
    while let Ok(act) = action_rx.try_recv() {
        close_actions.push(act);
    }
    assert!(
        close_actions
            .iter()
            .any(|a| matches!(a, ShellAction::HidePanel(id) if id == LUAU_MODAL_SURFACE_ID)),
        "expected HidePanel(luau-modal), got {close_actions:?}"
    );

    hub.stop();
}

#[test]
fn handle_shell_command_routes_polkit_unlock_drive_and_portal_picker() {
    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());

    // 1. polkit unlockDrive <device> [label]
    runtime.handle_shell_command(
        CommandRoute {
            seq: 1,
            target: "polkit",
            action: "unlockDrive",
        },
        r#"["/dev/nvme0n1p3", "Backup"]"#,
    );
    {
        let rec = records.lock().expect("records");
        let (seq, ok, payload) = rec.shell_replies.last().expect("unlockDrive reply");
        assert_eq!(*seq, 1);
        assert!(*ok, "unlockDrive should succeed: {payload}");
        let parsed: serde_json::Value = serde_json::from_str(payload).expect("json");
        assert_eq!(
            parsed["cookie"],
            serde_json::json!("drive-unlock:/dev/nvme0n1p3")
        );
        assert_eq!(parsed["label"], serde_json::json!("Backup"));
    }
    assert!(runtime.active_modal.is_active(POLKIT_MODAL_EXTENSION_ID));
    assert!(runtime.hub.polkit().snapshot().active.is_some());

    runtime.handle_shell_command(
        CommandRoute {
            seq: 5,
            target: "polkit",
            action: "snapshot",
        },
        "[]",
    );
    {
        let rec = records.lock().expect("records");
        let (_, ok, payload) = rec.shell_replies.last().expect("polkit snapshot");
        assert!(*ok);
        assert!(!payload.contains("nvme0"));
        assert!(!payload.contains("Backup"));
    }

    // 2. polkit cancel clears active drive unlock
    runtime.handle_shell_command(
        CommandRoute {
            seq: 2,
            target: "polkit",
            action: "cancel",
        },
        "[]",
    );
    {
        let rec = records.lock().expect("records");
        let (seq, ok, payload) = rec.shell_replies.last().expect("polkit cancel reply");
        assert_eq!(*seq, 2);
        assert!(*ok);
        let parsed: serde_json::Value = serde_json::from_str(payload).expect("json");
        assert_eq!(parsed, serde_json::json!({"cancelled": true}));
    }
    assert!(runtime.hub.polkit().snapshot().active.is_none());

    check_picker(&mut runtime, &records);
}

#[test]
fn handle_shell_command_routes_polkit_expect_and_propagates_modal_args() {
    use kylver_services::polkit::PolkitIdentity;
    use std::collections::BTreeMap;

    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());

    // Wrong arg count and empty fields must return errors cleanly.
    runtime.handle_shell_command(
        CommandRoute {
            seq: 10,
            target: "polkit",
            action: "expect",
        },
        r#"["only-command"]"#,
    );
    assert!(
        !records
            .lock()
            .expect("records")
            .shell_replies
            .last()
            .expect("reply")
            .1
    );

    runtime.handle_shell_command(
        CommandRoute {
            seq: 11,
            target: "polkit",
            action: "expect",
        },
        r#"["pacman -Syu", ""]"#,
    );
    assert!(
        !records
            .lock()
            .expect("records")
            .shell_replies
            .last()
            .expect("reply")
            .1
    );

    // Valid registration via Kylver shell dispatch.
    runtime.handle_shell_command(
        CommandRoute {
            seq: 12,
            target: "polkit",
            action: "expect",
        },
        r#"["pacman -Syu", "Install system updates"]"#,
    );
    {
        let rec = records.lock().expect("records");
        let (seq, ok, payload) = rec.shell_replies.last().expect("expect reply");
        assert_eq!(*seq, 12);
        assert!(*ok, "polkit expect should succeed: {payload}");
        let parsed: serde_json::Value = serde_json::from_str(payload).expect("json");
        assert_eq!(parsed["ok"], serde_json::json!(true));
        assert_eq!(parsed["command"], serde_json::json!("pacman -Syu"));
        assert_eq!(
            parsed["reason"],
            serde_json::json!("Install system updates")
        );
        assert_eq!(parsed["ttl_secs"], serde_json::json!(60));
    }

    let mut details = BTreeMap::new();
    details.insert("program".to_owned(), "/usr/bin/pacman".to_owned());
    details.insert("command_line".to_owned(), "/usr/bin/pacman -Syu".to_owned());
    let _rx = runtime.hub.polkit().enqueue_test_prompt_with_details(
        "expect-cookie-1",
        "org.freedesktop.policykit.exec",
        "Authenticate to run pacman",
        "dialog-password",
        details,
        vec![PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(1000),
            username: "alice".to_owned(),
        }],
    );

    let active = runtime.hub.polkit().snapshot().active.expect("active");
    assert_eq!(
        active.expected_reason.as_deref(),
        Some("Install system updates")
    );
    let modal_args = super::super::auto_modal::polkit_modal_args(&active);
    assert_eq!(
        modal_args["expected_reason"],
        serde_json::json!("Install system updates")
    );
    assert_eq!(
        modal_args["details"]["command_line"],
        serde_json::json!("/usr/bin/pacman -Syu")
    );
    assert!(runtime.hub.polkit().cancel("expect-cookie-1"));
}

fn check_picker(runtime: &mut TestHost, records: &Records) {
    // 3. portal-picker status & cancel
    let _rx = runtime
        .hub
        .portal_picker()
        .enqueue_test_request(PortalPickerRequest {
            request_id: "cmd-pick-1".to_owned(),
            app_id: "obs".to_owned(),
            mode: kylver_services::portal_picker::PortalPickerMode::ScreenCast,
            allow_monitors: true,
            allow_windows: true,
            multiple: false,
            allow_persist: false,
            cursor_mode: 1,
            wallpaper: None,
            shortcuts: None,
            remote_desktop: None,
            input_capture: None,
            candidates: vec![],
        });
    runtime.handle_shell_command(
        CommandRoute {
            seq: 3,
            target: "portal-picker",
            action: "status",
        },
        "[]",
    );
    {
        let rec = records.lock().expect("records");
        let (seq, ok, payload) = rec.shell_replies.last().expect("portal status reply");
        assert_eq!(*seq, 3);
        assert!(*ok);
        let parsed: serde_json::Value = serde_json::from_str(payload).expect("json");
        assert_eq!(parsed, serde_json::json!({"queue_len": 1}));
    }
    runtime.handle_shell_command(
        CommandRoute {
            seq: 4,
            target: "portal-picker",
            action: "cancel",
        },
        "[]",
    );
    {
        let rec = records.lock().expect("records");
        let (seq, ok, payload) = rec.shell_replies.last().expect("portal cancel reply");
        assert_eq!(*seq, 4);
        assert!(*ok);
        let parsed: serde_json::Value = serde_json::from_str(payload).expect("json");
        assert_eq!(parsed, serde_json::json!({"cancelled": true}));
    }
    assert!(runtime.hub.portal_picker().snapshot().active.is_none());
}

struct ProtectedModal(std::rc::Rc<std::cell::Cell<bool>>);

impl crate::ShellComponent for ProtectedModal {
    fn is_protected(&self) -> bool {
        self.0.get()
    }

    fn spec(&self) -> SurfaceSpec {
        let mut spec = SurfaceSpec::launcher(LUAU_MODAL_SURFACE_ID);
        spec.role = PanelRole::Modal;
        spec
    }

    fn view(&self, _: &SurfaceContext, _: &mut Cx<crate::ComponentHost>) -> El {
        el().w_full().h_full().fill(Color::WHITE)
    }
}

pub(super) fn mount_protected_modal(host: &mut TestHost) -> std::rc::Rc<std::cell::Cell<bool>> {
    let ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::clone(&host.latest_snapshot),
        None,
        (800., 600.),
        1.,
        false,
    );
    let sensitive = std::rc::Rc::new(std::cell::Cell::new(true));
    let driver = crate::ComponentPanelDriver::new(
        Box::new(ProtectedModal(sensitive.clone())),
        ctx,
        ShellDispatcher::noop(),
    )
    .expect("driver");
    host.mount_panel(Box::new(driver), None).expect("mount");
    sensitive
}

#[test]
fn protected_modal_requires_support_before_show_and_commit() {
    for legacy in [false, true] {
        let (mut host, records) = new_test_host(DisplayCutouts::empty());
        records.lock().expect("records").legacy_manager = legacy;
        let sensitive = mount_protected_modal(&mut host);
        host.set_panel_visibility(LUAU_MODAL_SURFACE_ID, true);
        {
            let rec = records.lock().expect("records");
            assert_eq!(rec.visibilities.last().expect("visibility").1, !legacy);
            assert_eq!(
                rec.protections.last().map(|(_, protection)| *protection),
                (!legacy).then_some(true)
            );
        }
        host.commit_pending_frames();
        host.set_panel_visibility(LUAU_MODAL_SURFACE_ID, false);
        sensitive.set(false);
        host.set_panel_visibility(LUAU_MODAL_SURFACE_ID, true);
        {
            let rec = records.lock().expect("records");
            assert_eq!(rec.commits.len(), usize::from(!legacy));
            assert_eq!(rec.protections.len(), usize::from(!legacy));
        }
        host.commit_pending_frames();
        let rec = records.lock().expect("records");
        assert_eq!(rec.commits.len(), 1 + usize::from(!legacy));
        assert_eq!(
            rec.protections.last().map(|(_, protection)| *protection),
            (!legacy).then_some(false)
        );
    }
}
