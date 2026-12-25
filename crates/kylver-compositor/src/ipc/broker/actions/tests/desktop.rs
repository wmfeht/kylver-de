// SPDX-License-Identifier: MIT

use kylver_core::{Action, OutputId};
use kylver_protocol::automation::ErrorCode;
use kylver_protocol::ipc::Direction;
use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
    PanelLayer as ClientLayer, PanelRole as ClientRole,
};

use super::*;

#[test]
fn desktop_manage_executes_workspaces_and_layouts() {
    let mut f = Fixture::new("broker-actions-dm-ws-layout");
    let _win = f.map_window("dm.ws", 640, 480);
    let primary = f.primary_output();
    f.grant_desktop(vec![primary]);

    let ws = f
        .channels
        .handle_desktop_manage(
            &mut f.state,
            DesktopManageRequest::SwitchWorkspace {
                output: Some(primary),
                workspace: Some(3),
            },
        )
        .expect("switch workspace");
    assert_eq!(ws.workspace, Some(3));
    assert_eq!(f.state.core.active_workspace_on(primary), 3);

    f.grant_desktop(vec![primary]);
    let layout = f
        .channels
        .handle_desktop_manage(
            &mut f.state,
            DesktopManageRequest::SetLayout {
                output: Some(primary),
                layout: Some("dwindle".into()),
            },
        )
        .expect("set layout");
    assert_eq!(layout.layout.as_deref(), Some("kylver.dwindle"));

    f.grant_desktop(vec![primary]);
    let cycled = f
        .channels
        .handle_desktop_manage(
            &mut f.state,
            DesktopManageRequest::CycleLayout {
                output: Some(primary),
            },
        )
        .expect("cycle layout");
    assert!(cycled.layout.is_some());
}

#[test]
fn desktop_manage_executes_overview_and_launcher() {
    let mut f = Fixture::new("broker-actions-dm-ov-launcher");
    f.connect_shell();
    let _win = f.map_window("dm.app", 640, 480);
    let primary = f.primary_output();

    for (req, active, filter) in [
        (DesktopManageRequest::OverviewOpen, true, None),
        (
            DesktopManageRequest::OverviewSetFilter {
                filter: "dm".into(),
            },
            true,
            Some("dm"),
        ),
        (
            DesktopManageRequest::OverviewMoveSelection {
                direction: Direction::Right,
            },
            true,
            None,
        ),
        (DesktopManageRequest::OverviewConfirmPull, false, None),
        (DesktopManageRequest::OverviewToggle, true, None),
        (
            DesktopManageRequest::OverviewClose { confirm: false },
            false,
            None,
        ),
    ] {
        f.grant_desktop(vec![primary]);
        let reply = f
            .channels
            .handle_desktop_manage(&mut f.state, req)
            .expect("overview");
        assert_eq!(reply.overview_active, Some(active));
        if let Some(expected) = filter {
            assert_eq!(reply.overview_filter.as_deref(), Some(expected));
        }
    }

    for (req, expected) in [
        (DesktopManageRequest::LauncherOpen, "show"),
        (DesktopManageRequest::LauncherToggle, "toggle"),
        (DesktopManageRequest::LauncherClose, "close"),
    ] {
        f.grant_desktop(vec![primary]);
        let reply = f
            .channels
            .handle_desktop_manage(&mut f.state, req)
            .expect("launcher");
        assert_eq!(reply.launcher_action, Some(expected));
    }
    f.pump(4);
    let (_, _, shell) = f.shell.as_ref().expect("shell");
    let actions: Vec<&str> = shell
        .launcher_commands
        .iter()
        .map(|(a, _)| a.as_str())
        .collect();
    assert_eq!(actions, vec!["show", "toggle", "close"]);
}

#[test]
fn desktop_manage_rejects_all_session_power_requests_even_when_granted() {
    let mut f = Fixture::new("broker-actions-dm-power");
    let primary = f.primary_output();
    f.grant_desktop(vec![primary]);

    for action in [
        SessionPowerAction::QuitSession,
        SessionPowerAction::Suspend,
        SessionPowerAction::Poweroff,
        SessionPowerAction::Lock,
    ] {
        assert_eq!(
            f.channels
                .handle_desktop_manage(&mut f.state, DesktopManageRequest::SessionPower(action))
                .expect_err("power action forbidden")
                .code,
            ErrorCode::Denied
        );
    }
    for raw in [
        "QuitSession",
        "quit_session",
        "suspend",
        "poweroff",
        "lock",
        "lock_session",
        "reboot",
        "hibernate",
        "shutdown",
        "logout",
        "session.lock",
        "session.suspend",
        "session.poweroff",
        "session.quit",
        "power.off",
    ] {
        assert!(is_session_power_action(raw), "must classify `{raw}`");
    }
    assert!(!is_session_power_action("switch_workspace"));
    assert!(!f.state.core.is_locked());
    assert!(!f.state.should_quit);
}

#[test]
fn desktop_manage_rejects_missing_dest_and_invalid_layout() {
    let mut f = Fixture::new("broker-actions-dm-invalid");
    let primary = f.primary_output();
    f.grant_desktop(vec![primary]);

    let cases = [
        (
            DesktopManageRequest::SwitchWorkspace {
                output: None,
                workspace: Some(1),
            },
            ErrorCode::InvalidArgument,
        ),
        (
            DesktopManageRequest::SwitchWorkspace {
                output: Some(primary),
                workspace: None,
            },
            ErrorCode::InvalidArgument,
        ),
        (
            DesktopManageRequest::SwitchWorkspace {
                output: Some(OutputId(777)),
                workspace: Some(1),
            },
            ErrorCode::NotFound,
        ),
        (
            DesktopManageRequest::SetLayout {
                output: Some(primary),
                layout: Some("nonexistent-layout".into()),
            },
            ErrorCode::InvalidArgument,
        ),
        (
            DesktopManageRequest::OverviewSetFilter {
                filter: "abc".into(),
            },
            ErrorCode::Blocked,
        ),
        (DesktopManageRequest::LauncherOpen, ErrorCode::Unavailable),
    ];
    for (req, expected) in cases {
        assert_eq!(
            f.channels
                .handle_desktop_manage(&mut f.state, req)
                .expect_err("must reject")
                .code,
            expected
        );
    }
}

#[test]
fn desktop_manage_rejects_protected_stale_and_locked_state() {
    let mut f = Fixture::new("broker-actions-dm-guards");
    let primary = f.primary_output();
    let panel = f.mount_panel(PanelSpec {
        key: "dm-protected",
        role: ClientRole::Modal,
        layer: ClientLayer::Overlay,
        protected: true,
        rect: (0, 0, 300, 200),
    });
    f.grant_desktop(vec![primary]);
    assert_eq!(
        f.channels
            .handle_desktop_manage(&mut f.state, DesktopManageRequest::OverviewOpen)
            .expect_err("protected")
            .code,
        ErrorCode::ProtectedSurface
    );
    panel.set_visible(0);
    f.pump(4);

    f.grant_desktop(vec![primary]);
    f.state.bump_structure();
    assert_eq!(
        f.channels
            .handle_desktop_manage(&mut f.state, DesktopManageRequest::OverviewOpen)
            .expect_err("stale")
            .code,
        ErrorCode::StaleTarget
    );

    f.state.dispatch(Action::LockSession);
    f.grant_desktop(vec![primary]);
    assert_eq!(
        f.channels
            .handle_desktop_manage(&mut f.state, DesktopManageRequest::OverviewOpen)
            .expect_err("locked")
            .code,
        ErrorCode::SessionLocked
    );
}
