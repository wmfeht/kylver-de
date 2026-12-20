// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use kylver_core::{Action, CloseOverviewMode, OutputInsets};
use kylver_protocol::{
    ipc::HdrPopoverStateSnapshot,
    wayland::client::kylver_shell_manager_v1::{
        Edge as ClientEdge, KeyboardInteractivity as ClientKb, PanelLayer as ClientLayer,
        PanelRole as ClientRole,
    },
};

use super::{
    Fixture,
    hdr::{connect_client, make_hdr_state, map_wayland_toplevel, mount_panel},
};
use crate::shell_protocol::HDR_POPOVER_PANEL_KEY;

#[test]
fn hdr_popover_transient_pinning_deadline_rejection_ack_and_output_removal() {
    let (_tmp, mut display, mut state, dp1, dp2) = make_hdr_state("kylver-hdr-pinning");
    let app = map_wayland_toplevel(&mut display, &mut state, "game", "Game");
    let wid = app.window_id;
    state.dispatch(Action::MoveWindowToOutput {
        window: wid,
        output: dp2,
    });
    state.dispatch(Action::FocusOutput { id: dp1 });

    let (conn, mut queue, mut client) = connect_client(&mut display, &mut state, 7);
    let qh = queue.handle();
    let hdr_panel = mount_panel(
        &client,
        &qh,
        HDR_POPOVER_PANEL_KEY,
        ClientRole::Panel,
        ClientLayer::Overlay,
    );
    let modal = mount_panel(
        &client,
        &qh,
        "luau-modal",
        ClientRole::Modal,
        ClientLayer::Overlay,
    );
    let cap_overlay = mount_panel(
        &client,
        &qh,
        crate::capture::CAPTURE_OVERLAY_PANEL_KEY,
        ClientRole::Modal,
        ClientLayer::Overlay,
    );
    hdr_panel.set_keyboard_interactivity(ClientKb::Exclusive);
    hdr_panel.set_exclusive_zone(ClientEdge::Top, 40);
    modal.set_visible(1);
    cap_overlay.set_visible(1);

    let mut f = Fixture {
        display: &mut display,
        state: &mut state,
        conn: &conn,
        queue: &mut queue,
        client: &mut client,
    };
    f.pump();

    // Suppressed while capture-overlay is visible.
    f.client.panel_events.clear();
    f.state
        .dispatch_hdr_popover_command("toggle", Some(wid), Some(dp2));
    f.pump();
    assert!(f.client.hdr_commands.is_empty());

    // Generic luau-modal MUST NOT suppress opening; pins transiently to DP-2 and configures first.
    cap_overlay.set_visible(0);
    f.pump();
    f.client.panel_events.clear();
    f.client.hdr_snapshots.clear();
    f.state
        .dispatch_hdr_popover_command("toggle", Some(wid), Some(dp2));
    f.pump();
    assert_eq!(
        f.client.panel_events,
        vec!["configure:DP-2".to_owned(), "cmd:toggle:DP-2".to_owned()]
    );
    let snap: HdrPopoverStateSnapshot =
        serde_json::from_str(&f.client.hdr_snapshots[0]).expect("parse snapshot");
    assert_eq!(
        (snap.output_name.as_str(), snap.target_window_id),
        ("DP-2", Some(wid.0))
    );
    let rec = f.state.shell.hdr_popover_panel().expect("hdr record");
    assert_eq!(
        (rec.output_id, rec.effective_output_id()),
        (None, Some(dp2))
    );
    assert_eq!(f.state.panel_output(rec).map(|o| o.id), Some(dp2));

    // reanchor_unpinned_panels_at respects unexpired hidden pin deadline, then expires past it.
    let dp1_wl = f.state.outputs.get(dp1).expect("dp1").wl_output.clone();
    let dp2_wl = f.state.outputs.get(dp2).expect("dp2").wl_output.clone();
    let all = [dp1_wl.clone(), dp2_wl];
    let all_refs: Vec<_> = all.iter().collect();
    let early = Instant::now();
    f.state
        .shell
        .reanchor_unpinned_panels_at(&dp1_wl, 1920, 1080, 120, "DP-1", &all_refs, early);
    assert_eq!(
        f.state
            .shell
            .hdr_popover_panel()
            .expect("hdr")
            .effective_output_id(),
        Some(dp2)
    );
    f.state.shell.reanchor_unpinned_panels_at(
        &dp1_wl,
        1920,
        1080,
        120,
        "DP-1",
        &all_refs,
        early + Duration::from_secs(1),
    );
    assert_eq!(
        f.state
            .shell
            .hdr_popover_panel()
            .expect("hdr")
            .effective_output_id(),
        None
    );

    // Polkit/Portal rejection ACK: set_visible(false) clears pin/AB even when already hidden.
    f.state
        .dispatch_hdr_popover_command("open", Some(wid), Some(dp2));
    f.state.hdr_store.set_hdr_ab_compare(wid, true);
    hdr_panel.set_visible(0);
    f.pump();
    let rec = f.state.shell.hdr_popover_panel().expect("hdr");
    assert_eq!(rec.pinned_output_override, None);
    assert_eq!(rec.pinned_open_deadline, None);
    assert_eq!(rec.output_name.as_deref(), Some("DP-1"));
    assert!(!f.state.hdr_store.is_ab_compare_bypassed(wid));

    // Visible transient pin contributes exclusive insets to DP-2, not focused DP-1.
    f.state
        .dispatch_hdr_popover_command("open", Some(wid), Some(dp2));
    hdr_panel.set_visible(1);
    f.pump();
    assert_eq!(
        f.state.shell.exclusive_insets_for_output(dp2, dp1),
        OutputInsets::new(40, 0, 0, 0)
    );
    assert_eq!(
        f.state.shell.exclusive_insets_for_output(dp1, dp1),
        OutputInsets::default()
    );

    // Disable and remove DP-2 both clear pin and emit close without removing hdr-popover.
    f.client.hdr_commands.clear();
    let mut dp2_off = f.state.outputs.get(dp2).expect("dp2").info.clone();
    dp2_off.enabled = false;
    f.state
        .reconfigure_output(dp2, dp2_off)
        .expect("disable dp2");
    f.pump();
    assert_eq!(
        f.state
            .shell
            .hdr_popover_panel()
            .expect("hdr")
            .pinned_output_override,
        None
    );
    assert!(
        f.client
            .hdr_commands
            .iter()
            .any(|(act, id, out)| act == "close" && *id == 0 && out.is_empty())
    );

    let mut dp2_on = f.state.outputs.get(dp2).expect("dp2").info.clone();
    dp2_on.enabled = true;
    f.state.reconfigure_output(dp2, dp2_on).expect("enable dp2");
    f.state
        .dispatch_hdr_popover_command("open", Some(wid), Some(dp2));
    f.client.hdr_commands.clear();
    let _ = f.state.remove_output(dp2);
    f.pump();
    assert!(f.state.shell.hdr_popover_panel().is_some());
    assert_eq!(
        f.state
            .shell
            .hdr_popover_panel()
            .expect("hdr")
            .pinned_output_override,
        None
    );
    assert!(
        f.client
            .hdr_commands
            .iter()
            .any(|(act, id, out)| act == "close" && *id == 0 && out.is_empty())
    );
}

#[test]
fn hdr_popover_stacking_grab_cancel_overview_lock_and_disconnect_cleanup() {
    let (_tmp, mut display, mut state, dp1, _dp2) = make_hdr_state("kylver-hdr-cleanup");
    let app = map_wayland_toplevel(&mut display, &mut state, "term", "Terminal");
    let wid = app.window_id;
    let (conn, mut queue, mut client) = connect_client(&mut display, &mut state, 7);
    let qh = queue.handle();
    let hdr_panel = mount_panel(
        &client,
        &qh,
        HDR_POPOVER_PANEL_KEY,
        ClientRole::Panel,
        ClientLayer::Overlay,
    );
    let modal = mount_panel(
        &client,
        &qh,
        "luau-modal",
        ClientRole::Modal,
        ClientLayer::Overlay,
    );
    let cap_overlay = mount_panel(
        &client,
        &qh,
        crate::capture::CAPTURE_OVERLAY_PANEL_KEY,
        ClientRole::Modal,
        ClientLayer::Overlay,
    );
    let cap_hud = mount_panel(
        &client,
        &qh,
        crate::capture::CAPTURE_HUD_PANEL_KEY,
        ClientRole::Hud,
        ClientLayer::Overlay,
    );
    hdr_panel.set_visible(1);
    modal.set_visible(1);
    cap_overlay.set_visible(1);
    cap_hud.set_visible(1);
    let mut f = Fixture {
        display: &mut display,
        state: &mut state,
        conn: &conn,
        queue: &mut queue,
        client: &mut client,
    };
    f.pump();

    let order: Vec<&str> = f
        .state
        .shell
        .visible_panels_front_to_back()
        .into_iter()
        .map(|p| p.panel_key.as_str())
        .collect();
    assert_eq!(
        order,
        vec![
            crate::capture::CAPTURE_OVERLAY_PANEL_KEY,
            "luau-modal",
            HDR_POPOVER_PANEL_KEY,
            crate::capture::CAPTURE_HUD_PANEL_KEY,
        ]
    );
    cap_overlay.set_visible(0);
    modal.set_visible(0);
    f.pump();

    // Exclusive keyboard transition on an already-visible panel cancels active compositor grab.
    f.state.dispatch(Action::BeginMove {
        window: wid,
        pointer: (100.0, 100.0),
    });
    assert!(f.state.core.active_grab().is_some());
    hdr_panel.set_keyboard_interactivity(ClientKb::Exclusive);
    f.pump();
    assert!(f.state.core.active_grab().is_none());

    // Overview and lock entry both clear A/B bypass and emit close.
    for action in [Action::OpenOverview, Action::LockSession] {
        f.state
            .dispatch_hdr_popover_command("open", Some(wid), Some(dp1));
        f.state.hdr_store.set_hdr_ab_compare(wid, true);
        f.client.hdr_commands.clear();
        let is_overview = matches!(action, Action::OpenOverview);
        f.state.dispatch(action);
        f.pump();
        assert!(!f.state.hdr_store.is_ab_compare_bypassed(wid));
        assert_eq!(
            f.client
                .hdr_commands
                .iter()
                .filter(|(act, id, out)| act == "close" && *id == 0 && out.is_empty())
                .count(),
            1,
            "expected exactly one close command on {is_overview}"
        );
        if is_overview {
            f.state.dispatch(Action::CloseOverview {
                mode: CloseOverviewMode::Cancel,
            });
        }
    }

    // Unlock, test window close switches snapshot target to None.
    f.state.dispatch(Action::SessionUnlocked);
    f.state
        .dispatch_hdr_popover_command("open", Some(wid), Some(dp1));
    f.state.hdr_store.set_hdr_ab_compare(wid, true);
    f.client.hdr_snapshots.clear();
    f.state.dispatch(Action::WindowRemoved { id: wid });
    f.state.poll_hdr_runtime_events();
    f.pump();
    assert!(!f.state.hdr_store.is_ab_compare_bypassed(wid));
    let last_snap: HdrPopoverStateSnapshot = serde_json::from_str(
        f.client
            .hdr_snapshots
            .last()
            .expect("snapshot on window close"),
    )
    .expect("parse snapshot");
    assert_eq!(
        (last_snap.target_window_id, last_snap.output_name.as_str()),
        (None, "DP-1")
    );

    // Manager disconnect clears A/B bypass cleanly.
    f.state.hdr_store.set_hdr_ab_compare(wid, true);
    drop(hdr_panel);
    drop(modal);
    drop(cap_overlay);
    drop(cap_hud);
    drop(queue);
    drop(conn);
    display.dispatch_clients(&mut state).expect("dispatch drop");
    assert!(!state.hdr_store.is_ab_compare_bypassed(wid));
}

#[test]
fn toggle_focused_output_hdr_and_monitor_set_open_popover_unless_suppressed() {
    let (_tmp, mut display, mut state, dp1, _dp2) = make_hdr_state("kylver-hdr-toggle-output");
    let (conn, mut queue, mut client) = connect_client(&mut display, &mut state, 7);
    let qh = queue.handle();
    let _hdr_panel = mount_panel(
        &client,
        &qh,
        HDR_POPOVER_PANEL_KEY,
        ClientRole::Panel,
        ClientLayer::Overlay,
    );
    let mut f = Fixture {
        display: &mut display,
        state: &mut state,
        conn: &conn,
        queue: &mut queue,
        client: &mut client,
    };
    f.pump();

    // 1. Action::ToggleFocusedOutputHdr enables HDR and opens hdr-popover on Display Output tab.
    f.state.dispatch(Action::ToggleFocusedOutputHdr);
    f.pump();
    assert!(f.state.outputs.get(dp1).expect("dp1").info.hdr_enabled);
    assert_eq!(
        f.client.hdr_commands,
        vec![("open".to_owned(), 0, "DP-1".to_owned())]
    );
    let snap: HdrPopoverStateSnapshot =
        serde_json::from_str(f.client.hdr_snapshots.last().expect("popover snapshot"))
            .expect("parse snapshot");
    assert_eq!(
        (snap.target_window_id, snap.output_name.as_str()),
        (None, "DP-1")
    );
    assert!(snap.revert_pending.is_some());

    // Toggle back OFF.
    f.state.dispatch(Action::ToggleFocusedOutputHdr);
    f.pump();
    assert!(!f.state.outputs.get(dp1).expect("dp1").info.hdr_enabled);

    // 2. MonitorCommand::Set with suppress_confirm_popover = true skips opening hdr-popover.
    f.client.hdr_commands.clear();
    f.client.hdr_revert_events.clear();
    let _ = f
        .state
        .apply_monitor_set_with_hdr(
            "DP-1",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(true),
            false,
            true,
        )
        .expect("suppressed monitor set");
    f.state.poll_hdr_runtime_events();
    f.pump();
    assert!(f.client.hdr_commands.is_empty());
    assert!(
        f.client
            .hdr_revert_events
            .iter()
            .any(|(o, s, _)| o == "DP-1" && *s == 15)
    );

    // 3. Revert and re-apply with suppress_confirm_popover = false opens hdr-popover.
    let _ = f.state.revert_output_hdr("DP-1").expect("revert");
    f.client.hdr_commands.clear();
    let _ = f
        .state
        .apply_monitor_set_with_hdr(
            "DP-1",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(true),
            false,
            false,
        )
        .expect("unsuppressed monitor set");
    f.state.poll_hdr_runtime_events();
    f.pump();
    assert_eq!(
        f.client.hdr_commands,
        vec![("open".to_owned(), 0, "DP-1".to_owned())]
    );
}

#[test]
fn hdr_popover_transient_pin_updates_panel_scale_for_physical_sizing() {
    let (_tmp, mut display, mut state, dp1, dp2) = make_hdr_state("kylver-hdr-pin-scale");
    state.outputs.get_mut(dp1).expect("dp1").info.scale_120 = 120;
    state.outputs.get_mut(dp2).expect("dp2").info.scale_120 = 180;
    state.dispatch(Action::FocusOutput { id: dp1 });

    let (conn, mut queue, mut client) = connect_client(&mut display, &mut state, 7);
    let qh = queue.handle();
    let hdr_panel = mount_panel(
        &client,
        &qh,
        HDR_POPOVER_PANEL_KEY,
        ClientRole::Panel,
        ClientLayer::Overlay,
    );
    hdr_panel.set_geometry(0, 0, 400, 300);

    let mut f = Fixture {
        display: &mut display,
        state: &mut state,
        conn: &conn,
        queue: &mut queue,
        client: &mut client,
    };
    f.pump();
    assert_eq!(
        f.state
            .shell
            .hdr_popover_panel()
            .expect("hdr")
            .physical_size(),
        (400, 300)
    );

    f.state
        .dispatch_hdr_popover_command("open", None, Some(dp2));
    f.pump();
    let rec = f.state.shell.hdr_popover_panel().expect("hdr");
    assert_eq!(rec.scale_120, 180);
    assert_eq!(rec.physical_size(), (600, 450));
}
