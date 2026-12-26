// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::ActivitySnapshot;

use super::stash::{
    RecordingFreezer, ShellSession, after_grace, assert_retry_cleared, assert_suspend,
};
use super::*;

struct FrozenResumeFixture {
    display: Display<KylverState>,
    state: KylverState,
    shell: ShellSession,
    app: DesktopClient,
    windows: DesktopShell,
    win: ClientWindow,
    w1: WindowId,
    activation: XdgActivationV1,
    freezer: RecordingFreezer,
}

impl FrozenResumeFixture {
    fn new(socket: &str, unit: &'static str, app_id: &str) -> Self {
        let (mut display, mut state) = test_state(socket, Size::new(1600, 900));
        let freezer = RecordingFreezer::install(&mut state, unit);
        let mut shell = ShellSession::connect(&mut display, &mut state);
        let mut app = DesktopClient::connect(&mut display, &mut state, ClientState::default());
        let windows = app.shell(6, 6);
        let activation = app.bind::<XdgActivationV1>(1);
        let win = windows.window();
        win.top.set_app_id(app_id.to_owned());
        let w1 = app.map(&mut display, &mut state, &win);

        shell.sync(&mut display, &mut state, ActivitySnapshot::default());
        state.dispatch(Action::StashFocused);
        assert!(state.tick_stash_suspend(after_grace()));

        Self {
            display,
            state,
            shell,
            app,
            windows,
            win,
            w1,
            activation,
            freezer,
        }
    }

    fn unstashed(socket: &str, unit: &'static str) -> Self {
        let mut fx = Self::new(socket, unit, "org.example.unstashed");
        fx.freezer.log.lock().expect("log").fail_next_thaws = 1;
        let w1 = fx.w1;
        fx.state.dispatch(Action::UnstashWindow {
            id: w1,
            target_workspace: 1,
        });
        fx.pump();
        assert!(!fx.state.core.is_window_stashed(w1));
        assert_suspend(&fx.state, w1, StashSuspendState::ProcessFrozen);
        fx.shell.client.events.shell_commands.clear();
        fx
    }

    fn deferred_close(socket: &str, unit: &'static str) -> Self {
        let mut fx = Self::new(socket, unit, "notes");
        fx.freezer.log.lock().expect("log").fail_next_thaws = 1;
        assert!(fx.state.close_window(fx.w1));
        fx.pump();
        assert_eq!(fx.state.pending_stash_resumes.get(&fx.w1), Some(&true));
        assert_eq!(fx.app.events.close_count, 0);
        fx.shell.client.events.shell_commands.clear();
        fx
    }

    fn exempt_failed_thaw(socket: &str, unit: &'static str) -> Self {
        let mut fx = Self::new(socket, unit, "notes");
        fx.freezer.log.lock().expect("log").fail_next_thaws = 1;
        fx.shell.sync(
            &mut fx.display,
            &mut fx.state,
            ActivitySnapshot {
                active_media_pids: vec![std::process::id()],
                ..ActivitySnapshot::default()
            },
        );
        fx.pump();
        let suspended_code = u32::from(xdg_toplevel::State::Suspended);
        assert_suspend(&fx.state, fx.w1, StashSuspendState::ProcessFrozen);
        assert!(fx.state.pending_stash_resumes.contains_key(&fx.w1));
        assert!(fx.app.events.last_states.contains(&suspended_code));
        fx.shell.client.events.shell_commands.clear();
        fx
    }

    fn assert_stashed_exempt_recovered(&self) {
        let suspended_code = u32::from(xdg_toplevel::State::Suspended);
        let w1_last_states = &self
            .app
            .events
            .toplevel_configure_history
            .get(&self.win.top.id().protocol_id())
            .expect("w1 configure history")
            .last()
            .expect("w1 configure")
            .1;
        assert_suspend(&self.state, self.w1, StashSuspendState::StashedExempt);
        assert!(!self.state.pending_stash_resumes.contains_key(&self.w1));
        assert!(!w1_last_states.contains(&suspended_code));
        assert!(self.state.stash.frozen_units().is_empty());
        assert_eq!(
            self.shell.client.events.shell_commands,
            vec![(
                0,
                "notifications".to_owned(),
                "stash-resume-cleared".to_owned(),
                serde_json::json!([self.w1.0.to_string()]).to_string()
            )]
        );
    }

    fn pump(&mut self) {
        self.app.pump(&mut self.display, &mut self.state);
        self.shell.client.pump(&mut self.display, &mut self.state);
    }

    fn assert_failed_notification(&self) {
        assert_suspend(&self.state, self.w1, StashSuspendState::ProcessFrozen);
        assert_eq!(
            self.shell.client.events.shell_commands,
            vec![(
                0,
                "notifications".to_owned(),
                "stash-resume-failed".to_owned(),
                serde_json::json!([
                    self.w1.0.to_string(),
                    "org.example.unstashed",
                    "D-Bus ThawUnit failed"
                ])
                .to_string()
            )]
        );
    }

    fn assert_active_and_untracked(&self) {
        assert_suspend(&self.state, self.w1, StashSuspendState::Active);
        assert!(
            !self
                .state
                .core
                .window(self.w1)
                .expect("w1")
                .configured_suspended
        );
        assert_eq!(self.state.stash.window_state(self.w1), None);
        assert_retry_cleared(&self.shell, self.w1, &self.state, &self.app);
    }

    fn assert_deferred_close_sent(&self) {
        let suspended_code = u32::from(xdg_toplevel::State::Suspended);
        let w1_last_states = &self
            .app
            .events
            .toplevel_configure_history
            .get(&self.win.top.id().protocol_id())
            .expect("w1 configure history")
            .last()
            .expect("w1 configure")
            .1;
        assert_eq!(self.app.events.close_count, 1);
        assert!(!self.state.pending_stash_resumes.contains_key(&self.w1));
        assert!(!w1_last_states.contains(&suspended_code));
        assert_suspend(&self.state, self.w1, StashSuspendState::WaylandSuspended);
        assert!(self.state.stash.frozen_units().is_empty());
        assert_eq!(
            self.shell.client.events.shell_commands,
            vec![(
                0,
                "notifications".to_owned(),
                "stash-resume-cleared".to_owned(),
                serde_json::json!([self.w1.0.to_string()]).to_string()
            )]
        );
    }
}

#[test]
fn unstashed_failed_resume_thaws_to_active_and_clears_tracking_across_client_and_unit_paths() {
    let mut fx = FrozenResumeFixture::unstashed("kylver-unstashed-client-thaw", "app-u1.scope");
    let client_id = fx.app.server.id();
    fx.freezer.log.lock().expect("log").fail_next_thaws = 1;
    fx.state.thaw_frozen_windows_for_client(&client_id);
    fx.pump();
    fx.assert_failed_notification();
    fx.shell.client.events.shell_commands.clear();
    let rev_before = fx.state.state_revision;
    fx.state.thaw_frozen_windows_for_client(&client_id);
    fx.pump();
    assert!(fx.state.state_revision > rev_before);
    fx.assert_active_and_untracked();

    let mut fx = FrozenResumeFixture::unstashed("kylver-unstashed-unit-thaw", "app-u2.scope");
    fx.freezer.log.lock().expect("log").fail_next_thaws = 1;
    fx.app
        .map(&mut fx.display, &mut fx.state, &fx.windows.window());
    fx.pump();
    fx.assert_failed_notification();
    fx.shell.client.events.shell_commands.clear();
    fx.app
        .map(&mut fx.display, &mut fx.state, &fx.windows.window());
    fx.pump();
    fx.assert_active_and_untracked();
}

#[test]
fn unstashed_failed_resume_thaws_to_active_on_backpressure_and_close_wake() {
    let mut fx = FrozenResumeFixture::unstashed("kylver-unstashed-bp-thaw", "app-u3.scope");
    let client_id = fx.app.server.id();
    for _ in 0..3 {
        fx.state.on_frozen_client_flush_would_block(&client_id);
    }
    fx.pump();
    fx.assert_active_and_untracked();

    let mut fx = FrozenResumeFixture::unstashed("kylver-unstashed-close-thaw", "app-u4.scope");
    assert!(fx.state.wake_stashed_toplevel_before_close(fx.w1));
    fx.pump();
    fx.assert_active_and_untracked();
}

#[test]
fn failed_background_thaw_preserves_deferred_close_for_retry() {
    let (mut display, mut state) =
        test_state("kylver-stash-bg-preserve-close", Size::new(1600, 900));
    let freezer = RecordingFreezer::install(&mut state, "app-notes-bg.scope");
    let mut shell = ShellSession::connect(&mut display, &mut state);
    let mut app = DesktopClient::connect(&mut display, &mut state, ClientState::default());
    let windows = app.shell(6, 6);
    let activation = app.bind::<XdgActivationV1>(1);
    let win = windows.window();
    win.top.set_app_id("notes".to_owned());
    let w1 = app.map(&mut display, &mut state, &win);
    let suspended_code = u32::from(xdg_toplevel::State::Suspended);

    shell.sync(&mut display, &mut state, ActivitySnapshot::default());
    state.dispatch(Action::StashFocused);
    assert!(state.tick_stash_suspend(after_grace()));

    freezer.log.lock().expect("log").fail_next_thaws = 1;
    assert!(state.close_window(w1));
    app.pump(&mut display, &mut state);
    shell.client.pump(&mut display, &mut state);
    assert_eq!(state.pending_stash_resumes.get(&w1), Some(&true));
    assert_eq!(app.events.close_count, 0);

    let client_id = app.server.id();
    freezer.log.lock().expect("log").fail_next_thaws = 1;
    state.thaw_frozen_windows_for_client(&client_id);
    assert_eq!(state.pending_stash_resumes.get(&w1), Some(&true));

    freezer.log.lock().expect("log").fail_next_thaws = 1;
    let _w2 = app.map(&mut display, &mut state, &windows.window());
    assert_eq!(state.pending_stash_resumes.get(&w1), Some(&true));

    let tok_obj = activation.get_activation_token(&windows.qh, ());
    tok_obj.commit();
    app.pump(&mut display, &mut state);
    let token_str = app.events.tokens.pop().expect("activation token");
    freezer.log.lock().expect("log").fail_next_thaws = 1;
    activation.activate(token_str, &win.surface);
    app.pump(&mut display, &mut state);
    shell.client.pump(&mut display, &mut state);
    assert_eq!(state.pending_stash_resumes.get(&w1), Some(&true));
    assert_eq!(app.events.close_count, 0);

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

#[test]
fn explicit_unstash_failure_clears_deferred_close_for_retry() {
    let (mut display, mut state) =
        test_state("kylver-stash-unstash-clears-close", Size::new(1600, 900));
    let freezer = RecordingFreezer::install(&mut state, "app-notes-unstash.scope");
    let mut shell = ShellSession::connect(&mut display, &mut state);
    let mut app = DesktopClient::connect(&mut display, &mut state, ClientState::default());
    let win = app.shell(6, 6).window();
    win.top.set_app_id("notes".to_owned());
    let w1 = app.map(&mut display, &mut state, &win);

    shell.sync(&mut display, &mut state, ActivitySnapshot::default());
    state.dispatch(Action::StashFocused);
    assert!(state.tick_stash_suspend(after_grace()));

    freezer.log.lock().expect("log").fail_next_thaws = 1;
    assert!(state.close_window(w1));
    assert_eq!(state.pending_stash_resumes.get(&w1), Some(&true));

    freezer.log.lock().expect("log").fail_next_thaws = 1;
    state.dispatch(Action::UnstashWindow {
        id: w1,
        target_workspace: 1,
    });
    assert_eq!(state.pending_stash_resumes.get(&w1), Some(&false));

    shell.client.pump(&mut display, &mut state);
    shell.client.events.shell_commands.clear();
    let (lo, hi) = kylver_protocol::wayland::pack_u64(w1.0);
    shell.manager.retry_resume_window(lo, hi);
    shell.client.pump(&mut display, &mut state);
    app.pump(&mut display, &mut state);

    assert_eq!(app.events.close_count, 0);
    assert_suspend(&state, w1, StashSuspendState::Active);
    assert_retry_cleared(&shell, w1, &state, &app);
}

#[test]
fn background_thaw_executes_deferred_close_across_all_paths() {
    let mut fx = FrozenResumeFixture::deferred_close("kylver-bg-close-client", "app-bc1.scope");
    let client_id = fx.app.server.id();
    let rev = fx.state.state_revision;
    fx.state.thaw_frozen_windows_for_client(&client_id);
    fx.pump();
    assert!(fx.state.state_revision > rev);
    fx.assert_deferred_close_sent();

    let mut fx = FrozenResumeFixture::deferred_close("kylver-bg-close-unit", "app-bc2.scope");
    let rev = fx.state.state_revision;
    let _w2 = fx
        .app
        .map(&mut fx.display, &mut fx.state, &fx.windows.window());
    fx.pump();
    assert!(fx.state.state_revision >= rev + 2);
    fx.assert_deferred_close_sent();

    let mut fx = FrozenResumeFixture::deferred_close("kylver-bg-close-bp", "app-bc3.scope");
    let client_id = fx.app.server.id();
    let rev = fx.state.state_revision;
    for _ in 0..3 {
        fx.state.on_frozen_client_flush_would_block(&client_id);
    }
    fx.pump();
    assert!(fx.state.state_revision > rev);
    fx.assert_deferred_close_sent();

    let mut fx = FrozenResumeFixture::deferred_close("kylver-bg-close-activation", "app-bc4.scope");
    fx.state.dispatch(Action::SetUrgent {
        id: fx.w1,
        urgent: true,
    });
    let tok_obj = fx.activation.get_activation_token(&fx.windows.qh, ());
    tok_obj.commit();
    fx.pump();
    let token_str = fx.app.events.tokens.pop().expect("activation token");
    let rev = fx.state.state_revision;
    fx.activation.activate(token_str, &fx.win.surface);
    fx.pump();
    assert!(fx.state.state_revision > rev);
    fx.assert_deferred_close_sent();
}

#[test]
fn retry_and_bg_thaw_refresh_overview_close_rescue_window() {
    let mut fx =
        FrozenResumeFixture::deferred_close("kylver-bg-close-rescue", "app-rescue-1.scope");
    fx.state.dispatch(Action::OpenOverview);
    let stale = Instant::now() - OVERVIEW_CLOSE_RESCUE_WINDOW - Duration::from_secs(5);
    fx.state.recent_overview_close_requests.insert(fx.w1, stale);
    let client_id = fx.app.server.id();
    for _ in 0..3 {
        fx.state.on_frozen_client_flush_would_block(&client_id);
    }
    fx.pump();
    let refreshed = fx
        .state
        .recent_overview_close_requests
        .get(&fx.w1)
        .copied()
        .expect("refreshed rescue timestamp");
    assert!(refreshed > stale);
    assert_eq!(fx.app.events.close_count, 1);

    let mut fx = FrozenResumeFixture::deferred_close("kylver-retry-rescue", "app-rescue-2.scope");
    fx.state.dispatch(Action::OpenOverview);
    let stale = Instant::now() - OVERVIEW_CLOSE_RESCUE_WINDOW - Duration::from_secs(5);
    fx.state.recent_overview_close_requests.insert(fx.w1, stale);
    let (lo, hi) = kylver_protocol::wayland::pack_u64(fx.w1.0);
    fx.shell.manager.retry_resume_window(lo, hi);
    fx.shell.client.pump(&mut fx.display, &mut fx.state);
    fx.app.pump(&mut fx.display, &mut fx.state);
    let refreshed = fx
        .state
        .recent_overview_close_requests
        .get(&fx.w1)
        .copied()
        .expect("refreshed rescue timestamp");
    assert!(refreshed > stale);
    assert_eq!(fx.app.events.close_count, 1);
}

#[test]
fn retry_stash_resume_clears_stale_process_frozen_when_not_frozen() {
    let mut fx = FrozenResumeFixture::new("kylver-retry-not-frozen", "app-nf.scope", "notes");
    assert!(fx.state.stash.thaw_window(fx.w1).was_thawed());
    fx.state
        .record_stash_resume_failure(fx.w1, "stale error", None);
    fx.state
        .mirror_window_suspend_state(fx.w1, StashSuspendState::ProcessFrozen);
    fx.pump();
    fx.shell.client.events.shell_commands.clear();

    let outcome = fx.state.retry_stash_resume(fx.w1);
    fx.pump();
    assert_eq!(outcome, crate::stash::ThawOutcome::NotFrozen);
    assert_suspend(&fx.state, fx.w1, StashSuspendState::WaylandSuspended);
    assert!(!fx.state.pending_stash_resumes.contains_key(&fx.w1));
    assert!(fx.state.stash.frozen_units().is_empty());
    assert_eq!(
        fx.shell.client.events.shell_commands,
        vec![(
            0,
            "notifications".to_owned(),
            "stash-resume-cleared".to_owned(),
            serde_json::json!([fx.w1.0.to_string()]).to_string()
        )]
    );
}

#[test]
fn retry_unstashed_deferred_close_wakes_toplevel_before_close() {
    let mut fx =
        FrozenResumeFixture::deferred_close("kylver-retry-unstashed-close", "app-uc.scope");
    fx.freezer.log.lock().expect("log").fail_next_thaws = 1;
    let w1 = fx.w1;
    fx.state.dispatch(Action::UnstashWindow {
        id: w1,
        target_workspace: 1,
    });
    fx.state.pending_stash_resumes.insert(w1, true);
    fx.pump();
    assert!(!fx.state.core.is_window_stashed(w1));
    assert!(fx.state.stash.is_window_frozen(w1));

    let _ = fx.state.retry_stash_resume(w1);
    fx.pump();
    let suspended_code = u32::from(xdg_toplevel::State::Suspended);
    assert_eq!(fx.app.events.close_count, 1);
    assert!(!fx.app.events.last_states.contains(&suspended_code));
    assert_suspend(&fx.state, w1, StashSuspendState::Active);
}

#[test]
fn backpressure_and_exempt_eval_failures_notify_retry_and_recover() {
    let mut fx = FrozenResumeFixture::unstashed("kylver-bp-fail", "app-bp-fail.scope");
    let client_id = fx.app.server.id();
    fx.freezer.log.lock().expect("log").fail_next_thaws = 1;
    let rev_before = fx.state.state_revision;
    for _ in 0..3 {
        fx.state.on_frozen_client_flush_would_block(&client_id);
    }
    fx.pump();
    assert!(fx.state.state_revision > rev_before);
    fx.assert_failed_notification();

    let mut fx = FrozenResumeFixture::new("kylver-eval-fail", "app-eval-fail.scope", "notes");
    fx.shell.client.events.shell_commands.clear();
    fx.freezer.log.lock().expect("log").fail_next_thaws = 1;
    fx.shell.sync(
        &mut fx.display,
        &mut fx.state,
        ActivitySnapshot {
            active_media_pids: vec![std::process::id()],
            ..ActivitySnapshot::default()
        },
    );
    fx.pump();
    assert_suspend(&fx.state, fx.w1, StashSuspendState::ProcessFrozen);
    assert!(fx.state.pending_stash_resumes.contains_key(&fx.w1));
    assert_eq!(
        fx.shell.client.events.shell_commands,
        vec![(
            0,
            "notifications".to_owned(),
            "stash-resume-failed".to_owned(),
            serde_json::json!([fx.w1.0.to_string(), "notes", "D-Bus ThawUnit failed"]).to_string()
        )]
    );

    fx.shell.client.events.shell_commands.clear();
    let (lo, hi) = kylver_protocol::wayland::pack_u64(fx.w1.0);
    fx.shell.manager.retry_resume_window(lo, hi);
    fx.shell.client.pump(&mut fx.display, &mut fx.state);
    fx.app.pump(&mut fx.display, &mut fx.state);
    assert_suspend(&fx.state, fx.w1, StashSuspendState::StashedExempt);
    assert!(!fx.state.pending_stash_resumes.contains_key(&fx.w1));
    assert_retry_cleared(&fx.shell, fx.w1, &fx.state, &fx.app);
}

#[test]
fn retry_stashed_exempt_not_frozen_and_non_exempt_does_not_rearm_timer() {
    let mut fx = FrozenResumeFixture::new("kylver-retry-exempt-nf", "app-enf.scope", "notes");
    fx.freezer.log.lock().expect("log").fail_next_thaws = 1;
    fx.shell.sync(
        &mut fx.display,
        &mut fx.state,
        ActivitySnapshot {
            active_media_pids: vec![std::process::id()],
            ..ActivitySnapshot::default()
        },
    );
    fx.pump();
    let suspended_code = u32::from(xdg_toplevel::State::Suspended);
    assert!(fx.app.events.last_states.contains(&suspended_code));
    assert!(
        fx.state
            .stash
            .thaw_unit_if_frozen("app-enf.scope")
            .outcome
            .was_thawed()
    );
    fx.shell.client.events.shell_commands.clear();

    let outcome = fx.state.retry_stash_resume(fx.w1);
    fx.pump();
    assert_eq!(outcome, crate::stash::ThawOutcome::NotFrozen);
    assert_suspend(&fx.state, fx.w1, StashSuspendState::StashedExempt);
    assert!(!fx.state.pending_stash_resumes.contains_key(&fx.w1));
    assert_retry_cleared(&fx.shell, fx.w1, &fx.state, &fx.app);

    let mut fx = FrozenResumeFixture::new("kylver-retry-no-rearm", "app-nr.scope", "notes");
    fx.state
        .stash
        .on_activity_snapshot(ActivitySnapshot::default());
    fx.state
        .record_stash_resume_failure(fx.w1, "D-Bus ThawUnit failed", None);
    fx.pump();
    fx.shell.client.events.shell_commands.clear();

    let outcome = fx.state.retry_stash_resume(fx.w1);
    fx.pump();
    assert_eq!(outcome, crate::stash::ThawOutcome::Thawed);
    assert_suspend(&fx.state, fx.w1, StashSuspendState::WaylandSuspended);
    assert_eq!(fx.state.next_stash_freeze_deadline(Instant::now()), None);
}

#[test]
fn background_thaw_promotes_exempt_stashed_window_and_clears_suspended() {
    let mut fx = FrozenResumeFixture::exempt_failed_thaw("kylver-bg-exempt-client", "app-ec.scope");
    let client_id = fx.app.server.id();
    fx.state.thaw_frozen_windows_for_client(&client_id);
    fx.pump();
    fx.assert_stashed_exempt_recovered();

    let mut fx = FrozenResumeFixture::exempt_failed_thaw("kylver-bg-exempt-bp", "app-eb.scope");
    let client_id = fx.app.server.id();
    for _ in 0..3 {
        fx.state.on_frozen_client_flush_would_block(&client_id);
    }
    fx.pump();
    fx.assert_stashed_exempt_recovered();

    let mut fx = FrozenResumeFixture::exempt_failed_thaw("kylver-bg-exempt-unit", "app-eu.scope");
    let _w2 = fx
        .app
        .map(&mut fx.display, &mut fx.state, &fx.windows.window());
    fx.pump();
    fx.assert_stashed_exempt_recovered();

    let mut fx =
        FrozenResumeFixture::exempt_failed_thaw("kylver-bg-exempt-activation", "app-ea.scope");
    let tok_obj = fx.activation.get_activation_token(&fx.windows.qh, ());
    tok_obj.commit();
    fx.pump();
    let token_str = fx.app.events.tokens.pop().expect("activation token");
    fx.activation.activate(token_str, &fx.win.surface);
    fx.pump();
    fx.assert_stashed_exempt_recovered();
}
