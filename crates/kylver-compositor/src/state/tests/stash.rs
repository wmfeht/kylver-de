// SPDX-License-Identifier: MIT

use super::*;
use kylver_protocol::{
    ipc::ActivitySnapshot,
    wayland::client::kylver_shell_manager_v1::{Event as ManagerEvent, KylverShellManagerV1},
};
use std::{os::fd::BorrowedFd, sync::Mutex};
use wayland_client::protocol::{
    wl_data_device, wl_data_device_manager::WlDataDeviceManager, wl_data_offer::WlDataOffer,
    wl_data_source::WlDataSource,
};
use wayland_protocols::wp::primary_selection::zv1::client::{
    zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1,
    zwp_primary_selection_device_v1::{self, ZwpPrimarySelectionDeviceV1},
    zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1,
    zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1,
};

desktop_event!(KylverShellManagerV1, () => shell_manager_event);
delegate_noop!(DesktopProtoClient: ignore WlDataDeviceManager);
delegate_noop!(DesktopProtoClient: ignore WlDataSource);
delegate_noop!(DesktopProtoClient: ignore WlDataOffer);
delegate_noop!(DesktopProtoClient: ignore ZwpPrimarySelectionDeviceManagerV1);
delegate_noop!(DesktopProtoClient: ignore ZwpPrimarySelectionSourceV1);
delegate_noop!(DesktopProtoClient: ignore ZwpPrimarySelectionOfferV1);

// Offers are server-created objects. Register them even though we only observe ownership.
desktop_event!(wl_data_device::WlDataDevice, () => ignore_offer;
    wayland_client::event_created_child!(DesktopProtoClient, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
);
desktop_event!(ZwpPrimarySelectionDeviceV1, () => ignore_offer;
    wayland_client::event_created_child!(DesktopProtoClient, ZwpPrimarySelectionDeviceV1, [
        zwp_primary_selection_device_v1::EVT_DATA_OFFER_OPCODE => (ZwpPrimarySelectionOfferV1, ()),
    ]);
);

impl DesktopProtoClient {
    fn ignore_offer<P: Proxy>(&mut self, _: &P, _: P::Event, (): &()) {}

    fn shell_manager_event(&mut self, _: &KylverShellManagerV1, event: ManagerEvent, (): &()) {
        if let ManagerEvent::ShellCommand {
            seq,
            target,
            action,
            args_json,
        } = event
        {
            self.shell_commands.push((seq, target, action, args_json));
        }
    }
}

#[test]
fn wayland_toplevel_stash_suspend_single_resume_configure_and_wake_before_close() {
    let (mut display, mut state, mut client) =
        desktop("kylver-wayland-stash-suspend-test", Size::new(1600, 900));
    let window = client.shell(6, 6).window();
    let win_id = client.map(&mut display, &mut state, &window);
    let suspended_code = u32::from(xdg_toplevel::State::Suspended);
    let activated_code = u32::from(xdg_toplevel::State::Activated);
    assert!(!client.events.last_states.contains(&suspended_code));
    assert!(client.events.last_states.contains(&activated_code));

    // 1. Stash sends xdg_toplevel::State::Suspended and clears Activated.
    state.dispatch(Action::StashFocused);
    client.pump(&mut display, &mut state);
    assert!(state.core.is_window_stashed(win_id));
    assert!(
        client.events.last_states.contains(&suspended_code),
        "stashing must advertise xdg_toplevel::State::Suspended"
    );
    assert!(
        !client.events.last_states.contains(&activated_code),
        "stashing must clear xdg_toplevel::State::Activated"
    );

    // 2. Unstash sends a SINGLE combined configure (clearing Suspended + restoring Activated),
    //    never a redundant intermediate configure.
    let cfg_before_unstash = client.events.configure_count;
    state.dispatch(Action::UnstashWindow {
        id: win_id,
        target_workspace: 1,
    });
    client.pump(&mut display, &mut state);
    assert_eq!(
        client.events.configure_count,
        cfg_before_unstash + 1,
        "unstashing must coalesce ResumeStashedWindow and ConfigureWindow into one configure"
    );
    assert!(!client.events.last_states.contains(&suspended_code));
    assert!(client.events.last_states.contains(&activated_code));

    // 3. Re-stash and close_window: clears State::Suspended before sending xdg_toplevel::close!
    state.dispatch(Action::StashFocused);
    client.pump(&mut display, &mut state);
    assert!(client.events.last_states.contains(&suspended_code));

    let cfg_before_close = client.events.configure_count;
    assert!(state.close_window(win_id));
    client.pump(&mut display, &mut state);
    assert!(
        client.events.configure_count > cfg_before_close,
        "closing a stashed Wayland window must emit a wake configure clearing Suspended"
    );
    assert!(
        !client.events.last_states.contains(&suspended_code),
        "closing a stashed Wayland window must clear xdg_toplevel::State::Suspended first"
    );
}

#[test]
fn overview_close_save_changes_modal_rescue_unstashes_parent_and_focuses_dialog_via_set_parent_and_activation()
 {
    let (mut display, mut state, mut client) =
        desktop("kylver-close-rescue-test", Size::new(1600, 900));
    let shell = client.shell(5, 6);
    let activation = client.bind::<XdgActivationV1>(1);
    let parent = shell.window();
    let parent_id = client.map(&mut display, &mut state, &parent);
    state.dispatch(Action::StashFocused);
    assert!(state.core.is_window_stashed(parent_id));

    state.dispatch(Action::OpenOverview);
    assert!(state.core.is_overview_active());
    assert!(state.close_window(parent_id));
    client.pump(&mut display, &mut state);

    // Client opens a "Save changes?" transient child with `xdg_toplevel::set_parent`.
    let modal = shell.window();
    modal.top.set_parent(Some(&parent.top));
    let modal_id = client.map(&mut display, &mut state, &modal);
    assert!(
        !state.core.is_overview_active(),
        "close-triggered Save Changes modal must exit overview automatically"
    );
    assert!(
        !state.core.is_window_stashed(parent_id),
        "parent window must be unstashed automatically when rescuing its Save Changes modal"
    );
    assert_eq!(
        state.core.focused_window(),
        Some(modal_id),
        "Save Changes modal dialog must receive focus immediately"
    );

    // An off-workspace window can also respond to overview close via xdg_activation_v1.
    state.dispatch(Action::SwitchWorkspace(2));
    let doc = shell.window();
    let doc_id = client.map(&mut display, &mut state, &doc);
    assert_eq!(state.core.window(doc_id).expect("doc").workspace, 2);

    // Switch back to WS 1, open overview, and close the off-workspace WS 2 window.
    state.dispatch(Action::SwitchWorkspace(1));
    state.dispatch(Action::OpenOverview);
    assert!(state.core.is_overview_active());
    assert!(state.close_window(doc_id));
    client.pump(&mut display, &mut state);

    // Client fires an unserialed xdg_activation_v1 request on `doc_surf`.
    let tok_obj = activation.get_activation_token(&shell.qh, ());
    tok_obj.commit();
    client.pump(&mut display, &mut state);
    let token_str = client.events.tokens.pop().expect("activation token");
    activation.activate(token_str, &doc.surface);
    client.pump(&mut display, &mut state);

    assert!(
        !state.core.is_overview_active(),
        "close-triggered xdg_activation_v1 rescue must exit overview"
    );
    assert_eq!(
        state.core.active_workspace(),
        2,
        "overview rescue must land directly on the closed window's workspace"
    );
    assert_eq!(
        state.core.focused_window(),
        Some(doc_id),
        "rescued off-workspace window must receive focus"
    );
}

#[derive(Default)]
pub(super) struct FreezerLog {
    frozen: Vec<String>,
    thawed: Vec<String>,
    thaw_attempts: Vec<String>,
    pub(super) fail_next_thaws: usize,
}

#[derive(Clone)]
pub(super) struct RecordingFreezer {
    unit: &'static str,
    pub(super) log: Arc<Mutex<FreezerLog>>,
}

impl RecordingFreezer {
    pub(super) fn install(state: &mut KylverState, unit: &'static str) -> Self {
        let freezer = Self {
            unit,
            log: Arc::default(),
        };
        state.stash.set_freezer(Box::new(freezer.clone()));
        freezer
    }

    fn assert_freeze_deferred(&self, state: &mut KylverState, now: Instant) {
        assert!(!state.tick_stash_suspend(now));
        assert!(self.log.lock().expect("log").frozen.is_empty());
    }

    fn assert_thaws(&self, count: usize) {
        assert_eq!(self.log.lock().expect("log").thawed, vec![self.unit; count]);
    }
}

impl crate::stash::UnitFreezer for RecordingFreezer {
    fn resolve_unit_for_pidfd(&self, _pidfd: BorrowedFd<'_>, pid: u32) -> Option<String> {
        (pid == std::process::id()).then(|| self.unit.to_owned())
    }

    fn freeze_unit(&mut self, unit: &str) -> Result<(), String> {
        self.log.lock().expect("log").frozen.push(unit.to_owned());
        Ok(())
    }

    fn thaw_unit(&mut self, unit: &str) -> Result<(), String> {
        let mut guard = self.log.lock().expect("log");
        guard.thaw_attempts.push(unit.to_owned());
        if guard.fail_next_thaws > 0 {
            guard.fail_next_thaws -= 1;
            return Err("D-Bus ThawUnit failed".to_owned());
        }
        guard.thawed.push(unit.to_owned());
        Ok(())
    }
}

pub(super) fn after_grace() -> Instant {
    Instant::now() + Duration::from_secs(2)
}

pub(super) fn assert_suspend(state: &KylverState, id: WindowId, expected: StashSuspendState) {
    assert_eq!(
        state
            .core
            .window(id)
            .expect("stashed window")
            .stash_suspend_state,
        expected
    );
}

pub(super) struct ShellSession {
    pub(super) client: DesktopClient,
    pub(super) manager: KylverShellManagerV1,
}

impl ShellSession {
    pub(super) fn connect(display: &mut Display<KylverState>, state: &mut KylverState) -> Self {
        let mut client = DesktopClient::connect(display, state, ClientState::trusted_shell());
        assert_eq!(client.events.globals["kylver_shell_manager_v1"].1, 20);
        let manager = client.bind(20);
        client.pump(display, state);
        Self { client, manager }
    }

    pub(super) fn sync(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        snapshot: ActivitySnapshot,
    ) {
        self.manager
            .sync_activity_snapshot(serde_json::to_string(&snapshot).expect("json"));
        self.client.pump(display, state);
    }
}

fn check_explicit_sync_deferral(state: &mut KylverState, w1: WindowId, freezer: &RecordingFreezer) {
    let t_due = after_grace();
    freezer.assert_freeze_deferred(state, t_due);
    assert!(
        state
            .next_stash_freeze_deadline(t_due)
            .is_some_and(|d| d >= Duration::from_millis(crate::stash::FREEZE_DEFER_POLL_MS)),
        "explicit-sync deferral must reschedule >= 50ms later to avoid 100% CPU spin"
    );

    // Explicit sync signals -> after 50ms defer poll window, tick freezes w1's isolated scope!
    state.test_unsignaled_sync_windows.remove(&w1);
    assert!(
        state.tick_stash_suspend(t_due + Duration::from_millis(crate::stash::FREEZE_DEFER_POLL_MS))
    );
    assert_suspend(state, w1, StashSuspendState::ProcessFrozen);
    assert!(!state.should_ping_window(w1));
    assert_eq!(
        freezer.log.lock().expect("log").frozen,
        ["app-editor-1.scope"]
    );
}

#[test]
fn stash_hybrid_freeze_sync_activity_snapshot_explicit_sync_and_second_window_thaw_e2e() {
    let (mut display, mut state) = test_state("kylver-stash-v6-e2e-test", Size::new(1600, 900));
    let freezer = RecordingFreezer::install(&mut state, "app-editor-1.scope");
    let mut shell = ShellSession::connect(&mut display, &mut state);
    let mut app = DesktopClient::connect(&mut display, &mut state, ClientState::default());
    let windows = app.shell(6, 6);
    let first = windows.window();
    first.top.set_app_id("org.example.editor".to_owned());
    let w1 = app.map(&mut display, &mut state, &first);

    // Without a fresh shell snapshot, the compositor must defer freezing.
    assert!(!state.stash.is_activity_snapshot_fresh());
    state.dispatch(Action::StashFocused);
    assert!(state.core.is_window_stashed(w1));
    freezer.assert_freeze_deferred(&mut state, after_grace());

    state.test_unsignaled_sync_windows.insert(w1);
    shell.sync(&mut display, &mut state, ActivitySnapshot::default());
    app.pump(&mut display, &mut state);
    assert!(state.stash.is_activity_snapshot_fresh());
    check_explicit_sync_deferral(&mut state, w1, &freezer);

    shell.sync(
        &mut display,
        &mut state,
        ActivitySnapshot {
            active_media_pids: vec![std::process::id()],
            ..ActivitySnapshot::default()
        },
    );
    app.pump(&mut display, &mut state);
    assert_suspend(&state, w1, StashSuspendState::StashedExempt);
    freezer.assert_thaws(1);
    assert!(state.should_ping_window(w1));

    // Media stops. A second window in the same scope must thaw the app again.
    shell.sync(&mut display, &mut state, ActivitySnapshot::default());
    app.pump(&mut display, &mut state);
    assert!(state.tick_stash_suspend(after_grace()));
    assert_suspend(&state, w1, StashSuspendState::ProcessFrozen);
    app.map(&mut display, &mut state, &windows.window());
    assert_suspend(&state, w1, StashSuspendState::WaylandSuspended);
    freezer.assert_thaws(2);

    shell.manager.destroy();
    shell.client.pump(&mut display, &mut state);
    assert!(
        !state.stash.is_activity_snapshot_fresh(),
        "disconnecting kylver-shell must mark activity snapshot stale to hold new FreezeUnit calls"
    );
}

fn claim_selections(client: &DesktopClient) -> ZwpPrimarySelectionSourceV1 {
    let qh = client.queue.handle();
    let seat = client.bind::<WlSeat>(8);
    let data_mgr = client.bind::<WlDataDeviceManager>(3);
    let primary_mgr = client.bind::<ZwpPrimarySelectionDeviceManagerV1>(1);
    let data_dev = data_mgr.get_data_device(&seat, &qh, ());
    let data_src = data_mgr.create_data_source(&qh, ());
    data_src.offer("text/plain;charset=utf-8".to_owned());
    data_dev.set_selection(Some(&data_src), 1);

    let prim_dev = primary_mgr.get_device(&seat, &qh, ());
    let prim_src = primary_mgr.create_source(&qh, ());
    prim_src.offer("text/plain;charset=utf-8".to_owned());
    prim_dev.set_selection(Some(&prim_src), 2);
    prim_src
}

fn assert_backpressure_thaw(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    client_id: &ClientId,
    w1: WindowId,
) {
    // A successful flush breaks a streak of two blocked flushes.
    state.on_frozen_client_flush_would_block(client_id);
    state.on_frozen_client_flush_would_block(client_id);
    assert_suspend(state, w1, StashSuspendState::ProcessFrozen);
    state.flush_display_clients(display).expect("clean flush");
    state.on_frozen_client_flush_would_block(client_id);
    state.on_frozen_client_flush_would_block(client_id);
    assert_suspend(state, w1, StashSuspendState::ProcessFrozen);
    let rev_before = state.state_revision;
    state.on_frozen_client_flush_would_block(client_id);
    assert_suspend(state, w1, StashSuspendState::WaylandSuspended);
    assert!(state.state_revision > rev_before);
}

#[test]
fn stash_per_client_flush_backpressure_and_exact_selection_owner_tracking_and_takeover() {
    let (mut display, mut state, mut client) =
        desktop("kylver-sel-backpressure-test", Size::new(1600, 900));
    let freezer = RecordingFreezer::install(&mut state, "app-notes-1.scope");
    state.on_shell_activity_snapshot(ActivitySnapshot::default());
    let client_id = client.server.id();
    let window = client.shell(5, 6).window();
    window.top.set_app_id("org.example.notes".to_owned());
    let w1 = client.map(&mut display, &mut state, &window);
    let prim_src = claim_selections(&client);
    client.pump(&mut display, &mut state);

    assert_eq!(state.clipboard_owner_client, Some(client_id.clone()));
    assert_eq!(
        state.primary_selection_owner_client,
        Some(client_id.clone())
    );

    // Stash w1: selection ownership blocks FreezeUnit.
    state.dispatch(Action::StashFocused);
    freezer.assert_freeze_deferred(&mut state, after_grace());

    // Compositor takeover clears clipboard ownership independently of primary selection.
    assert!(state.publish_compositor_clipboard(vec![(
        "text/plain".to_owned(),
        b"compositor-takeover".to_vec()
    )]));
    assert_eq!(state.clipboard_owner_client, None);
    // Primary selection is still owned by client -> still holds freeze.
    freezer.assert_freeze_deferred(&mut state, after_grace());

    // Destroy primary selection source -> now w1 becomes freeze-eligible and freezes after grace!
    prim_src.destroy();
    client.pump(&mut display, &mut state);
    assert_eq!(state.primary_selection_owner_client, None);
    assert!(state.tick_stash_suspend(after_grace()));
    assert_suspend(&state, w1, StashSuspendState::ProcessFrozen);
    assert_backpressure_thaw(&mut display, &mut state, &client_id, w1);
    freezer.assert_thaws(1);
}

pub(super) fn assert_retry_cleared(
    shell: &ShellSession,
    id: WindowId,
    state: &KylverState,
    app: &DesktopClient,
) {
    let suspended_code = u32::from(xdg_toplevel::State::Suspended);
    assert!(!app.events.last_states.contains(&suspended_code));
    assert!(state.stash.frozen_units().is_empty());
    assert_eq!(
        shell.client.events.shell_commands,
        vec![(
            0,
            "notifications".to_owned(),
            "stash-resume-cleared".to_owned(),
            serde_json::json!([id.0.to_string()]).to_string()
        )]
    );
}

#[test]
fn stash_resume_failure_keeps_process_frozen_notifies_retry_and_recovers() {
    let (mut display, mut state) = test_state("kylver-stash-retry-test", Size::new(1600, 900));
    let freezer = RecordingFreezer::install(&mut state, "app-editor-retry.scope");
    let mut shell = ShellSession::connect(&mut display, &mut state);
    let mut app = DesktopClient::connect(&mut display, &mut state, ClientState::default());
    let win = app.shell(6, 6).window();
    win.top.set_app_id("org.example.editor".to_owned());
    let w1 = app.map(&mut display, &mut state, &win);
    let suspended_code = u32::from(xdg_toplevel::State::Suspended);

    shell.sync(&mut display, &mut state, ActivitySnapshot::default());
    state.dispatch(Action::StashFocused);
    assert!(state.tick_stash_suspend(after_grace()));

    shell.client.events.shell_commands.clear();
    freezer.log.lock().expect("log").fail_next_thaws = 1;
    state.dispatch(Action::UnstashWindow {
        id: w1,
        target_workspace: 1,
    });
    app.pump(&mut display, &mut state);
    shell.client.pump(&mut display, &mut state);

    assert!(!state.core.is_window_stashed(w1));
    assert_eq!(state.core.focused_window(), Some(w1));
    assert_suspend(&state, w1, StashSuspendState::ProcessFrozen);
    assert!(state.core.window(w1).expect("w1").configured_suspended);
    assert!(app.events.last_states.contains(&suspended_code));
    assert!(!state.should_ping_window(w1));
    assert_eq!(state.stash.frozen_units().len(), 1);
    assert_eq!(
        shell.client.events.shell_commands,
        vec![(
            0,
            "notifications".to_owned(),
            "stash-resume-failed".to_owned(),
            serde_json::json!([
                w1.0.to_string(),
                "org.example.editor",
                "D-Bus ThawUnit failed"
            ])
            .to_string()
        )]
    );

    shell.client.events.shell_commands.clear();
    let (lo, hi) = kylver_protocol::wayland::pack_u64(w1.0);
    shell.manager.retry_resume_window(lo, hi);
    shell.client.pump(&mut display, &mut state);
    app.pump(&mut display, &mut state);

    assert_suspend(&state, w1, StashSuspendState::Active);
    assert!(!state.core.window(w1).expect("w1").configured_suspended);
    assert!(state.should_ping_window(w1));
    assert_retry_cleared(&shell, w1, &state, &app);
    freezer.assert_thaws(1);
}

#[test]
fn close_from_stash_retains_failed_thaw_defers_close_and_recovers_on_retry() {
    let (mut display, mut state) =
        test_state("kylver-stash-close-retry-test", Size::new(1600, 900));
    let freezer = RecordingFreezer::install(&mut state, "app-notes-close.scope");
    let mut shell = ShellSession::connect(&mut display, &mut state);
    let mut app = DesktopClient::connect(&mut display, &mut state, ClientState::default());
    let win = app.shell(6, 6).window();
    win.top.set_app_id("notes".to_owned());
    let w1 = app.map(&mut display, &mut state, &win);
    let suspended_code = u32::from(xdg_toplevel::State::Suspended);

    shell.sync(&mut display, &mut state, ActivitySnapshot::default());
    state.dispatch(Action::StashFocused);
    assert!(state.tick_stash_suspend(after_grace()));
    assert_suspend(&state, w1, StashSuspendState::ProcessFrozen);

    shell.client.events.shell_commands.clear();
    freezer.log.lock().expect("log").fail_next_thaws = 1;
    assert!(state.close_window(w1));
    app.pump(&mut display, &mut state);
    shell.client.pump(&mut display, &mut state);

    assert_eq!(app.events.close_count, 0);
    assert!(app.events.last_states.contains(&suspended_code));
    assert_suspend(&state, w1, StashSuspendState::ProcessFrozen);
    assert!(state.stash.frozen_units().contains("app-notes-close.scope"));
    assert_eq!(
        shell.client.events.shell_commands,
        vec![(
            0,
            "notifications".to_owned(),
            "stash-resume-failed".to_owned(),
            serde_json::json!([w1.0.to_string(), "notes", "D-Bus ThawUnit failed"]).to_string()
        )]
    );

    shell.client.events.shell_commands.clear();
    let (lo, hi) = kylver_protocol::wayland::pack_u64(w1.0);
    shell.manager.retry_resume_window(lo, hi);
    shell.client.pump(&mut display, &mut state);
    app.pump(&mut display, &mut state);

    assert_eq!(app.events.close_count, 1);
    assert!(!app.events.last_states.contains(&suspended_code));
    assert_suspend(&state, w1, StashSuspendState::WaylandSuspended);
    assert!(state.stash.frozen_units().is_empty());
    assert_eq!(
        shell.client.events.shell_commands,
        vec![(
            0,
            "notifications".to_owned(),
            "stash-resume-cleared".to_owned(),
            serde_json::json!([w1.0.to_string()]).to_string()
        )]
    );
}
