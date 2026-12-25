// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};

use kylver_tokens::SystemBellMode;
use wayland_protocols::xdg::dialog::v1::client::xdg_wm_dialog_v1::XdgWmDialogV1;

use super::*;
use crate::state::bell::{bell_player_candidates, resolve_system_bell_file_in};

type BellHookCalls = Arc<Mutex<Vec<Option<WindowId>>>>;

struct BellModeCtx {
    hook_calls: BellHookCalls,
    shell_toml: std::path::PathBuf,
    mode: SystemBellMode,
    now: Instant,
    count: u64,
    sound_count: u64,
}

impl BellModeCtx {
    fn new(state: &mut KylverState, shell_toml: std::path::PathBuf) -> Self {
        let hook_calls: BellHookCalls = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&hook_calls);
        state.set_system_bell_player_hook(move |target| {
            sink.lock().expect("hook").push(target);
        });
        Self {
            hook_calls,
            shell_toml,
            mode: state.system_bell_mode(),
            now: Instant::now(),
            count: 0,
            sound_count: 0,
        }
    }

    fn reload_mode(&mut self, state: &mut KylverState, mode: SystemBellMode) {
        let raw = format!("[audio]\nsystem_bell_mode = \"{}\"\n", mode.as_str());
        std::fs::write(&self.shell_toml, raw).expect("write shell.toml");
        state.reload_shell_toml_from_paths(std::slice::from_ref(&self.shell_toml));
        assert_eq!(state.system_bell_mode(), mode);
        self.mode = mode;
    }

    fn ring_and_assert(&mut self, state: &mut KylverState, target: WindowId, expect_urgent: bool) {
        let wl = state
            .windows
            .get(&target)
            .and_then(ManagedWindow::wl_surface)
            .expect("surface");
        self.now += BELL_MIN_INTERVAL + Duration::from_millis(10);
        assert!(state.ring_system_bell_at(Some(&wl), self.now));
        self.count += 1;
        if self.mode.plays_sound() {
            self.sound_count += 1;
        }
        assert_eq!(state.system_bell_count(), self.count);
        assert_eq!(state.system_bell_sound_count(), self.sound_count);
        assert_eq!(
            state.core.window(target).expect("target").urgent,
            expect_urgent
        );
        self.assert_feedback(state, target);
        assert!(!state.ring_system_bell_at(Some(&wl), self.now + Duration::from_millis(50)));
    }

    fn assert_feedback(&self, state: &mut KylverState, target: WindowId) {
        let mut calls = self.hook_calls.lock().expect("hook");
        if self.mode.plays_sound() {
            assert_eq!(state.take_pending_bell_event(), Some(Some(target)));
            assert_eq!(calls.as_slice(), &[Some(target)]);
        } else {
            assert_eq!(state.take_pending_bell_event(), None);
            assert!(calls.is_empty());
        }
        calls.clear();
        drop(calls);

        if self.mode.shows_visual() {
            assert_eq!(state.last_visual_bell(), Some(self.now));
            assert!((state.visual_bell_alpha(self.now) - 1.0).abs() < 1e-5);
        } else {
            assert_eq!(state.last_visual_bell(), None);
            assert_eq!(state.visual_bell_alpha(self.now), 0.0);
        }
    }
}

#[test]
fn system_bell_modes_control_feedback_preserve_urgency_and_reload() {
    let (mut display, mut state, mut client) =
        desktop("kylver-bell-modes-test", Size::new(1280, 720));
    let shell = client.shell(6, 6);
    let bg_win = shell.window();
    let w_bg = client.map(&mut display, &mut state, &bg_win);
    let fg_win = shell.window();
    let w_fg = client.map(&mut display, &mut state, &fg_win);
    assert_eq!(state.core.focused_window(), Some(w_fg));

    let dir = tempfile::tempdir().expect("tempdir");
    let mut ctx = BellModeCtx::new(&mut state, dir.path().join("shell.toml"));

    for mode in [
        SystemBellMode::Sound,
        SystemBellMode::Visual,
        SystemBellMode::Both,
        SystemBellMode::Off,
    ] {
        ctx.reload_mode(&mut state, mode);
        state.dispatch(Action::SetUrgent {
            id: w_bg,
            urgent: false,
        });
        ctx.ring_and_assert(&mut state, w_fg, false);
        ctx.ring_and_assert(&mut state, w_bg, true);
    }

    ctx.reload_mode(&mut state, SystemBellMode::Both);
    let fg_wl = state
        .windows
        .get(&w_fg)
        .and_then(ManagedWindow::wl_surface)
        .expect("surface");
    ctx.now += BELL_MIN_INTERVAL + Duration::from_millis(10);
    assert!(state.ring_system_bell_at(Some(&fg_wl), ctx.now));
    assert!(state.last_visual_bell().is_some());
    assert_eq!(state.system_bell_sound_count(), ctx.sound_count + 1);

    ctx.reload_mode(&mut state, SystemBellMode::Off);
    assert_eq!(state.last_visual_bell(), None);
    assert_eq!(state.visual_bell_alpha(ctx.now), 0.0);
    assert_eq!(state.take_pending_bell_event(), None);
}

#[test]
fn headless_mode_skips_system_bell_player_but_records_audible_state() {
    let (mut display, mut state, mut client) =
        desktop("kylver-bell-headless-test", Size::new(1280, 720));
    let shell = client.shell(6, 6);
    let win = shell.window();
    let w_id = client.map(&mut display, &mut state, &win);
    let wl = state
        .windows
        .get(&w_id)
        .and_then(ManagedWindow::wl_surface)
        .expect("surface");

    let hook_calls: BellHookCalls = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&hook_calls);
    state.set_system_bell_player_hook(move |target| {
        sink.lock().expect("hook").push(target);
    });
    state.set_system_bell_mode(SystemBellMode::Both);
    state.headless_mode = true;

    let t0 = Instant::now();
    assert!(state.ring_system_bell_at(Some(&wl), t0));
    assert_eq!(state.last_audible_bell(), Some(t0));
    assert_eq!(state.system_bell_sound_count(), 1);
    assert_eq!(state.take_pending_bell_event(), Some(Some(w_id)));
    assert!(hook_calls.lock().expect("hook").is_empty());

    state.headless_mode = false;
    let t1 = t0 + BELL_MIN_INTERVAL + Duration::from_millis(10);
    assert!(state.ring_system_bell_at(Some(&wl), t1));
    assert_eq!(state.last_audible_bell(), Some(t1));
    assert_eq!(state.system_bell_sound_count(), 2);
    assert_eq!(state.take_pending_bell_event(), Some(Some(w_id)));
    assert_eq!(hook_calls.lock().expect("hook").as_slice(), &[Some(w_id)]);
}

#[test]
fn modal_redirect_visual_bell_respects_mode() {
    let (mut display, mut state, mut client) =
        desktop("kylver-modal-bell-mode-test", Size::new(1280, 720));
    let shell = client.shell(6, 6);
    let parent = shell.window();
    let p_id = client.map(&mut display, &mut state, &parent);
    let modal = shell.window();
    modal.top.set_parent(Some(&parent.top));
    let m_id = client.map(&mut display, &mut state, &modal);
    let wm_dialog = client.bind::<XdgWmDialogV1>(1);
    let role = wm_dialog.get_xdg_dialog(&modal.top, &shell.qh, ());
    role.set_modal();
    client.pump(&mut display, &mut state);
    assert_eq!(state.core.focused_window(), Some(m_id));

    for mode in [SystemBellMode::Off, SystemBellMode::Sound] {
        state.set_system_bell_mode(mode);
        state.dispatch(Action::FocusWindow { id: p_id });
        assert_eq!(state.core.focused_window(), Some(m_id));
        assert_eq!(state.last_visual_bell(), None);
    }

    state.set_system_bell_mode(SystemBellMode::Visual);
    state.dispatch(Action::FocusWindow { id: p_id });
    assert_eq!(state.core.focused_window(), Some(m_id));
    assert!(state.last_visual_bell().is_some());

    state.set_system_bell_mode(SystemBellMode::Sound);
    assert_eq!(state.last_visual_bell(), None);
}

#[test]
fn system_bell_cross_client_audible_rate_limit_and_lock() {
    let (mut display, mut state, mut client_a) =
        desktop("kylver-bell-clients-test", Size::new(1280, 720));
    let mut client_b = DesktopClient::connect(&mut display, &mut state, ClientState::default());
    client_b.pump(&mut display, &mut state);
    let shell_a = client_a.shell(6, 6);
    let shell_b = client_b.shell(6, 6);
    let win_a = shell_a.window();
    let id_a = client_a.map(&mut display, &mut state, &win_a);
    let win_b = shell_b.window();
    let id_b = client_b.map(&mut display, &mut state, &win_b);
    assert_eq!(state.core.focused_window(), Some(id_b));

    let wl_a = state
        .windows
        .get(&id_a)
        .and_then(ManagedWindow::wl_surface)
        .expect("a surface");
    let wl_b = state
        .windows
        .get(&id_b)
        .and_then(ManagedWindow::wl_surface)
        .expect("b surface");

    state.set_system_bell_mode(SystemBellMode::Both);
    let t0 = Instant::now();
    assert!(state.ring_system_bell_at(Some(&wl_a), t0));
    assert!(state.ring_system_bell_at(Some(&wl_b), t0 + Duration::from_millis(20)));
    assert_eq!(state.system_bell_count(), 2);
    assert_eq!(state.system_bell_sound_count(), 1);
    assert!(state.core.window(id_a).expect("a").urgent);

    state.dispatch(Action::LockSession);
    let t1 = t0 + BELL_MIN_INTERVAL + Duration::from_millis(10);
    assert!(!state.ring_system_bell_at(Some(&wl_a), t1));
    assert_eq!(state.system_bell_sound_count(), 1);
    assert_eq!(state.visual_bell_alpha(t0), 0.0);
}

#[test]
fn system_bell_player_uses_distinct_bell_event_and_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bell_file = dir.path().join("bell.oga");
    std::fs::write(&bell_file, b"oga").expect("write bell");
    let resolved = resolve_system_bell_file_in(&[dir.path()]);
    assert_eq!(resolved.as_deref(), Some(bell_file.as_path()));

    let candidates = bell_player_candidates(resolved.as_deref());
    assert_eq!(
        candidates[0],
        (
            "canberra-gtk-play",
            vec!["-i".to_owned(), "bell".to_owned()],
        )
    );
    assert_eq!(
        candidates[1],
        ("pw-play", vec![bell_file.to_string_lossy().into_owned()])
    );
    assert_eq!(
        candidates[2],
        ("paplay", vec![bell_file.to_string_lossy().into_owned()])
    );
    for (_, args) in &candidates {
        assert!(!args.iter().any(|arg| arg.contains("message-new-instant")));
        assert!(!args.iter().any(|arg| arg.contains("audio-volume-change")));
    }
}
