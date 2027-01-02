// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_core::{Action, OutputId};
use kylver_protocol::{
    ipc::{HdrPopoverStateSnapshot, MonitorLayoutEntry},
    wayland::client::{
        kylver_shell_manager_v1::{PanelLayer as ClientLayer, PanelRole as ClientRole},
        kylver_shell_panel_v1::KylverShellPanelV1 as ClientPanel,
    },
};
use smithay::reexports::wayland_server::Display;
use wayland_client::{Connection, EventQueue};

use super::{
    hdr::{HdrShellClient, connect_client, make_hdr_state, mount_panel},
    pump,
};
use crate::{shell_protocol::HDR_POPOVER_PANEL_KEY, state::KylverState};

struct Harness {
    _tmp: tempfile::TempDir,
    display: Display<KylverState>,
    state: KylverState,
    conn: Connection,
    queue: EventQueue<HdrShellClient>,
    client: HdrShellClient,
    panel: ClientPanel,
    dp1: OutputId,
    dp2: OutputId,
}

impl Harness {
    fn new() -> Self {
        let (tmp, mut display, mut state, dp1, dp2) = make_hdr_state("kylver-hdr-notice");
        state.dispatch(Action::FocusOutput { id: dp1 });
        let (conn, queue, client) = connect_client(&mut display, &mut state, 7);
        let panel = mount_panel(
            &client,
            &queue.handle(),
            HDR_POPOVER_PANEL_KEY,
            ClientRole::Panel,
            ClientLayer::Overlay,
        );
        let mut harness = Self {
            _tmp: tmp,
            display,
            state,
            conn,
            queue,
            client,
            panel,
            dp1,
            dp2,
        };
        harness.flush();
        harness
    }

    fn flush(&mut self) {
        self.state.poll_hdr_runtime_events();
        pump(
            (&mut self.display, &mut self.state),
            (&self.conn, &mut self.queue, &mut self.client),
            4,
        );
    }

    fn commands(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.client.hdr_commands)
            .into_iter()
            .map(|(action, _, output)| (action, output))
            .collect()
    }

    fn prompt_on_dp2(&mut self) {
        let _ = self
            .state
            .apply_monitor_layout(&[MonitorLayoutEntry {
                name: "DP-2".to_owned(),
                enabled: Some(true),
                hdr: Some(true),
                ..MonitorLayoutEntry::default()
            }])
            .expect("stage HDR");
        self.flush();
        assert_eq!(self.commands(), [open("DP-2")]);
        self.panel.set_visible(1);
        self.flush();
    }

    fn assert_notice_on_dp1(&mut self) {
        self.flush();
        assert_eq!(self.commands(), [open("DP-1")]);
        let snapshot: HdrPopoverStateSnapshot =
            serde_json::from_str(self.client.hdr_snapshots.last().expect("snapshot"))
                .expect("parse snapshot");
        assert_eq!(snapshot.output_name, "DP-1");
        let pending = snapshot.revert_pending.expect("notice");
        assert_eq!(pending.remaining_secs, 0);
        assert!(pending.error_message.is_some());
        let panel = self.state.shell.hdr_popover_panel().expect("panel");
        assert_eq!(panel.pinned_output_override, Some(self.dp1));
    }
}

fn open(output: &str) -> (String, String) {
    ("open".to_owned(), output.to_owned())
}

#[test]
fn removing_the_prompted_output_moves_the_notice_to_a_survivor() {
    let mut h = Harness::new();
    h.prompt_on_dp2();
    let _ = h.state.remove_output(h.dp2);
    h.assert_notice_on_dp1();
}

#[test]
fn drm_style_rollback_before_removal_keeps_the_notice() {
    let mut h = Harness::new();
    h.prompt_on_dp2();
    h.state.rollback_display_for_hotplug(vec![h.dp2]);
    let _ = h.state.remove_output(h.dp2);
    h.assert_notice_on_dp1();

    // The shell hides the popover on its own when the wl_output disappears, then reopens it.
    h.panel.set_visible(0);
    h.panel.set_visible(1);
    h.flush();
    let panel = h.state.shell.hdr_popover_panel().expect("panel");
    assert_eq!(panel.pinned_output_override, Some(h.dp1));
    let snapshot = h
        .state
        .build_hdr_popover_snapshot(None, Some("DP-1"))
        .expect("snapshot");
    assert!(snapshot.revert_pending.is_some());

    h.panel.set_visible(0);
    h.flush();
    let snapshot = h
        .state
        .build_hdr_popover_snapshot(None, Some("DP-1"))
        .expect("snapshot");
    assert!(snapshot.revert_pending.is_none());
}

#[test]
fn rollback_that_disables_the_prompted_output_keeps_the_notice() {
    let mut h = Harness::new();
    let mut off = h.state.outputs.get(h.dp2).expect("dp2").info.clone();
    off.enabled = false;
    let _ = h.state.reconfigure_output(h.dp2, off).expect("disable");
    h.prompt_on_dp2();
    assert!(
        h.state
            .report_display_apply_failure(h.dp2, "modeset failed")
    );
    assert!(!h.state.outputs.get(h.dp2).expect("dp2").info.enabled);
    h.assert_notice_on_dp1();
}

#[test]
fn hotplug_while_off_vt_presents_the_notice_on_return() {
    let mut h = Harness::new();
    h.prompt_on_dp2();
    let now = Instant::now();
    h.state.reset_input_state_for_session_pause();
    h.state.set_display_session_active(false, now);
    let _ = h.state.remove_output(h.dp2);
    h.flush();
    assert_eq!(h.commands(), [("close".to_owned(), String::new())]);
    h.panel.set_visible(0);
    h.flush();
    assert!(h.commands().is_empty());

    h.state.set_display_session_active(true, now);
    h.assert_notice_on_dp1();
}
