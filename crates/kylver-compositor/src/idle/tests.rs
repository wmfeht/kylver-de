// SPDX-License-Identifier: MIT

use super::test_client as client;
mod fixture;
mod headless;
mod input;
mod surface;

use kylver_core::{Action, Size};
use kylver_protocol::wayland::client::kylver_shell_manager_v1::KylverShellManagerV1;
use smithay::backend::input::{ButtonState, KeyState, Keycode, SwitchState};
use std::{
    os::unix::net::UnixStream,
    time::{Duration, Instant},
};
use wayland_client::{Connection, EventQueue, Proxy};

use super::{IdleClockCore, IdleTransition};
use crate::{BackendKind, CompositorConfig, spawn_headless};
use client::{HeadlessShellClient, IdleTestClient, NotifEvent, Profile};
use fixture::Fixture;
use headless::{check_hidden_timer, check_inhibited_timer, check_shell_power, check_visible_timer};
use surface::{
    attach_shm, check_roleless_commits, check_surface_destruction, check_toplevel_remapping,
};

#[test]
fn clock_core_timeout_firing_and_activity_reset() {
    let t0 = Instant::now();
    let mut core = IdleClockCore::new();
    let n1 = core.add(Duration::from_secs(5), true, t0);
    let n2 = core.add(Duration::from_secs(10), true, t0);

    // Before first deadline: nothing fires, shortest remaining is 5s.
    let (tx, wait) = core.poll(t0 + Duration::from_secs(2));
    assert!(tx.is_empty());
    assert_eq!(wait, Some(Duration::from_secs(3)));

    // At 5s: n1 fires, next deadline is 5s away (for n2 at t0+10s).
    let (tx, wait) = core.poll(t0 + Duration::from_secs(5));
    assert_eq!(tx, vec![IdleTransition::Idled(n1)]);
    assert_eq!(wait, Some(Duration::from_secs(5)));

    // Polling again at 6s must NEVER emit duplicate Idled for n1.
    let (tx, wait) = core.poll(t0 + Duration::from_secs(6));
    assert!(tx.is_empty());
    assert_eq!(wait, Some(Duration::from_secs(4)));

    // Activity at 7s wakes n1 only (n2 was not idle) and resets both timers to t0+7s.
    let resumed = core.notify_activity(t0 + Duration::from_secs(7));
    assert_eq!(resumed, vec![IdleTransition::Resumed(n1)]);
    assert_eq!(
        core.next_deadline(t0 + Duration::from_secs(7)),
        Some(Duration::from_secs(5))
    );

    // Activity again while active must NOT emit spurious Resumed.
    assert!(core.notify_activity(t0 + Duration::from_secs(8)).is_empty());

    // At t0+13s (5s after t0+8s): n1 idles again; n2 still has 5s remaining.
    let (tx, wait) = core.poll(t0 + Duration::from_secs(13));
    assert_eq!(tx, vec![IdleTransition::Idled(n1)]);
    assert_eq!(wait, Some(Duration::from_secs(5)));

    // At t0+18s: n2 idles; no more pending deadlines.
    let (tx, wait) = core.poll(t0 + Duration::from_secs(18));
    assert_eq!(tx, vec![IdleTransition::Idled(n2)]);
    assert_eq!(wait, None);
}

#[test]
fn clock_core_inhibitor_pause_and_full_resume_reset_never_instant_locks() {
    let t0 = Instant::now();
    let mut core = IdleClockCore::new();
    let regular = core.add(Duration::from_secs(30), true, t0);
    let input_only = core.add(Duration::from_secs(30), false, t0);

    // Let both timers idle at t0+30s.
    let (tx, wait) = core.poll(t0 + Duration::from_secs(30));
    assert_eq!(
        tx,
        vec![
            IdleTransition::Idled(regular),
            IdleTransition::Idled(input_only)
        ]
    );
    assert_eq!(wait, None);

    // Enabling inhibition wakes `regular` (`resumed`), while `input_only` stays idled.
    let woke = core.set_inhibited(true, t0 + Duration::from_secs(35));
    assert_eq!(woke, vec![IdleTransition::Resumed(regular)]);
    assert!(!core.entry(regular).expect("regular entry").is_idle);
    assert!(core.entry(input_only).expect("input_only entry").is_idle);

    // Redundant `set_inhibited(true)` is a no-op.
    assert!(
        core.set_inhibited(true, t0 + Duration::from_secs(40))
            .is_empty()
    );

    // While inhibited for 2 minutes, `regular` must NEVER idle and next_deadline is None.
    let (tx, wait) = core.poll(t0 + Duration::from_secs(155));
    assert!(tx.is_empty());
    assert_eq!(wait, None);
    assert_eq!(core.next_deadline(t0 + Duration::from_secs(155)), None);

    // Ending inhibition at t0+160s resets `regular.last_activity = t0+160s` so it measures a
    // full 30s idle period rather than instant-locking!
    assert!(
        core.set_inhibited(false, t0 + Duration::from_secs(160))
            .is_empty()
    );
    assert_eq!(
        core.next_deadline(t0 + Duration::from_secs(160)),
        Some(Duration::from_secs(30))
    );

    let (tx, wait) = core.poll(t0 + Duration::from_secs(189));
    assert!(tx.is_empty());
    assert_eq!(wait, Some(Duration::from_secs(1)));

    let (tx, wait) = core.poll(t0 + Duration::from_secs(190));
    assert_eq!(tx, vec![IdleTransition::Idled(regular)]);
    assert_eq!(wait, None);
}

#[test]
fn clock_core_input_idle_notification_ignores_inhibitors() {
    let t0 = Instant::now();
    let mut core = IdleClockCore::new();
    assert!(core.set_inhibited(true, t0).is_empty());

    let regular = core.add(Duration::from_secs(10), true, t0);
    let input_only = core.add(Duration::from_secs(10), false, t0);

    // Next deadline reflects only `input_only`.
    assert_eq!(core.next_deadline(t0), Some(Duration::from_secs(10)));

    // At t0+10s: `input_only` idles even though inhibited; `regular` stays active.
    let (tx, wait) = core.poll(t0 + Duration::from_secs(10));
    assert_eq!(tx, vec![IdleTransition::Idled(input_only)]);
    assert_eq!(wait, None);
    assert!(!core.entry(regular).expect("regular").is_idle);
    assert!(core.entry(input_only).expect("input_only").is_idle);

    // User activity wakes `input_only`.
    let woke = core.notify_activity(t0 + Duration::from_secs(12));
    assert_eq!(woke, vec![IdleTransition::Resumed(input_only)]);
}

#[test]
fn clock_core_zero_timeout_fires_immediately_without_panic() {
    let t0 = Instant::now();
    let mut core = IdleClockCore::new();
    let zero = core.add(Duration::ZERO, true, t0);

    assert_eq!(core.next_deadline(t0), Some(Duration::ZERO));
    let (tx, wait) = core.poll(t0);
    assert_eq!(tx, vec![IdleTransition::Idled(zero)]);
    assert_eq!(wait, None);
}

#[test]
fn wayland_idle_notify_v2_and_inhibit_visibility_across_workspaces_and_lock() {
    let mut fixture = Fixture::new(
        "kylver-idle-wayland-test",
        Size::new(1280, 720),
        Profile::Notifications,
    );
    assert_eq!(
        fixture.client.idle_notifier_version,
        Some(2),
        "ext_idle_notifier_v1 must be advertised at version 2"
    );
    let compositor = fixture.client.compositor.clone().expect("wl_compositor");
    let subcompositor = fixture
        .client
        .subcompositor
        .clone()
        .expect("wl_subcompositor");
    let wm_base = fixture.client.wm_base();
    let (seat, notifier) = fixture.client.notification_globals();
    let inhibit_mgr = fixture
        .client
        .inhibit_manager
        .clone()
        .expect("zwp_idle_inhibit_manager_v1");

    // Create a mapped toplevel window on workspace 1 with a child subsurface.
    let surface = compositor.create_surface(&fixture.qh, ());
    let xdg_surf = wm_base.get_xdg_surface(&surface, &fixture.qh, ());
    let toplevel = xdg_surf.get_toplevel(&fixture.qh, ());
    toplevel.set_title("Video player".into());
    let child_surface = compositor.create_surface(&fixture.qh, ());
    let _subsurface = subcompositor.get_subsurface(&child_surface, &surface, &fixture.qh, ());
    child_surface.commit();
    surface.commit();
    fixture.pump();
    assert_eq!(fixture.state.windows.len(), 1);

    // Register both a regular inhibitor-respecting notification and a v2 input-only
    // notification with a 5-second timeout.
    let reg_notif = notifier.get_idle_notification(5_000, &seat, &fixture.qh, true);
    let input_notif = notifier.get_input_idle_notification(5_000, &seat, &fixture.qh, false);
    fixture.pump();
    assert_eq!(fixture.state.idle_tracker.notification_count(), 2);

    // Attach TWO reference-counted inhibitors on the child subsurface (testing subsurface
    // root resolution AND ref-counting).
    let inh1 = inhibit_mgr.create_inhibitor(&child_surface, &fixture.qh, ());
    let inh2 = inhibit_mgr.create_inhibitor(&child_surface, &fixture.qh, ());
    fixture.pump();
    assert!(
        fixture.state.idle_tracker.is_inhibited(),
        "inhibitor on subsurface of visible workspace-1 window must inhibit idle"
    );
    assert_eq!(fixture.state.idle_tracker.total_inhibitor_count(), 2);
    check_private_labels(&fixture, &["Video player"]);

    // Destroying only one inhibitor must keep inhibition active (refcount 2 -> 1).
    inh1.destroy();
    toplevel.set_app_id("mpv".into());
    fixture.pump();
    check_private_labels(&fixture, &["mpv"]);
    assert!(fixture.state.idle_tracker.is_inhibited());
    assert_eq!(fixture.state.idle_tracker.total_inhibitor_count(), 1);

    check_inhibited_input(&mut fixture);
    check_workspace_visibility(&mut fixture);
    check_session_lock(&mut fixture);
    // Destroying the remaining inhibitor clears inhibition cleanly.
    inh2.destroy();
    reg_notif.destroy();
    input_notif.destroy();
    fixture.pump();
    assert!(!fixture.state.idle_tracker.is_inhibited());
    assert_eq!(fixture.state.idle_tracker.inhibitor_surface_count(), 0);
    assert_eq!(fixture.state.idle_tracker.notification_count(), 0);
}

fn check_private_labels(fixture: &Fixture, labels: &[&str]) {
    let trusted = fixture.state.compositor_snapshot();
    let public = fixture.state.public_compositor_snapshot();
    assert_eq!(trusted.wayland_inhibitors, labels);
    assert!(public.wayland_inhibitors.is_empty());
}

fn check_inhibited_input(fixture: &mut Fixture) {
    // Polling +10s while inhibited: ONLY input_notif fires Idled; reg_notif stays active.
    let t_future = Instant::now() + Duration::from_secs(10);
    fixture.state.poll_idle_notifications(t_future);
    fixture.pump();
    assert!(fixture.client.regular_events.is_empty());
    assert_eq!(fixture.client.input_events, vec![NotifEvent::Idled]);

    // Pointer motion counts as user activity and wakes input_notif.
    fixture.state.apply_pointer_motion((42.0, 42.0).into(), 100);
    fixture.pump();
    assert_eq!(
        fixture.client.input_events,
        vec![NotifEvent::Idled, NotifEvent::Resumed]
    );
}

fn check_workspace_visibility(fixture: &mut Fixture) {
    // Switching to workspace 2 hides the workspace-1 window -> MUST un-inhibit idle.
    fixture.state.dispatch(Action::SwitchWorkspace(2));
    assert!(
        !fixture.state.idle_tracker.is_inhibited(),
        "moving away from inhibiting window's workspace must un-inhibit idle"
    );

    // Now polling +10s fires Idled for BOTH regular and input notifications.
    let t_ws2 = Instant::now() + Duration::from_secs(10);
    fixture.state.poll_idle_notifications(t_ws2);
    fixture.pump();
    assert_eq!(fixture.client.regular_events, vec![NotifEvent::Idled]);
    assert_eq!(
        fixture.client.input_events,
        vec![NotifEvent::Idled, NotifEvent::Resumed, NotifEvent::Idled]
    );

    // Switching back to workspace 1 re-inhibits idle and emits Resumed for reg_notif!
    fixture.state.dispatch(Action::SwitchWorkspace(1));
    fixture.pump();
    assert!(
        fixture.state.idle_tracker.is_inhibited(),
        "switching back to workspace 1 must re-inhibit idle"
    );
    assert_eq!(
        fixture.client.regular_events,
        vec![NotifEvent::Idled, NotifEvent::Resumed]
    );
}

fn check_session_lock(fixture: &mut Fixture) {
    // Locking the session hides background app windows -> MUST clear inhibition so DPMS off
    // can still trigger on the lock screen!
    let lock_mgr = fixture
        .client
        .lock_manager
        .clone()
        .expect("ext_session_lock_manager_v1");
    let lock = lock_mgr.lock(&fixture.qh, ());
    fixture.pump();
    assert!(!fixture.client.lock_confirmed);
    assert!(fixture.state.mark_all_outputs_locked_frame_presented());
    fixture.pump();
    assert!(fixture.client.lock_confirmed);
    assert!(fixture.state.core.is_locked());
    check_private_labels(fixture, &[]);
    assert!(
        !fixture.state.idle_tracker.is_inhibited(),
        "background window inhibitor must be inactive while session is locked"
    );

    // Unlocking restores workspace-1 visibility and re-activates the window's inhibitor.
    lock.unlock_and_destroy();
    fixture.pump();
    assert!(!fixture.state.core.is_locked());
    assert!(
        fixture.state.idle_tracker.is_inhibited(),
        "unlocking must re-evaluate visible window inhibitors"
    );
}

#[test]
fn input_activity_wakes_on_lid_open_and_presses_but_ignores_lid_close_and_releases() {
    let mut fixture = Fixture::new(
        "kylver-idle-input-test",
        Size::new(1280, 720),
        Profile::Notifications,
    );
    let (seat, notifier) = fixture.client.notification_globals();
    let _notif = notifier.get_idle_notification(1_000, &seat, &fixture.qh, true);
    fixture.pump();

    // Fire Idled.
    fixture
        .state
        .poll_idle_notifications(Instant::now() + Duration::from_secs(5));
    fixture.pump();
    assert_eq!(fixture.client.regular_events, vec![NotifEvent::Idled]);

    check_non_waking_events(&mut fixture);

    // Lid OPENED (`SwitchState::Off`) MUST wake idle.
    input::toggle_lid(&mut fixture.state, SwitchState::Off, 20);
    fixture.pump();
    assert_eq!(
        fixture.client.regular_events,
        vec![NotifEvent::Idled, NotifEvent::Resumed]
    );

    // Idle again, then wake via KeyState::Pressed.
    fixture
        .state
        .poll_idle_notifications(Instant::now() + Duration::from_secs(5));
    fixture.pump();
    assert_eq!(fixture.client.regular_events.len(), 3);
    fixture
        .state
        .handle_key_event(Keycode::new(38), KeyState::Pressed, 30);
    fixture.pump();
    assert_eq!(
        fixture.client.regular_events.last(),
        Some(&NotifEvent::Resumed)
    );

    // Idle again, then wake via ButtonState::Pressed.
    fixture
        .state
        .poll_idle_notifications(Instant::now() + Duration::from_secs(5));
    fixture.pump();
    assert_eq!(fixture.client.regular_events.len(), 5);
    fixture
        .state
        .apply_pointer_button(0x110, ButtonState::Pressed, 40);
    fixture.pump();
    assert_eq!(
        fixture.client.regular_events.last(),
        Some(&NotifEvent::Resumed)
    );
}

fn check_non_waking_events(fixture: &mut Fixture) {
    // Lid CLOSED (`SwitchState::On`) MUST NOT wake idle.
    input::toggle_lid(&mut fixture.state, SwitchState::On, 10);
    // Key RELEASED MUST NOT wake idle.
    fixture
        .state
        .handle_key_event(Keycode::new(38), KeyState::Released, 11);
    // Pointer button RELEASED MUST NOT wake idle.
    fixture
        .state
        .apply_pointer_button(0x110, ButtonState::Released, 12);
    // Hardware power/sleep/suspend keys (evdev 116/142/205 + XKB 8) MUST NOT wake idle.
    for (code, press, release) in [(124, 13, 14), (150, 15, 16), (213, 17, 18)] {
        fixture
            .state
            .handle_key_event(Keycode::new(code), KeyState::Pressed, press);
        fixture
            .state
            .handle_key_event(Keycode::new(code), KeyState::Released, release);
    }
    fixture.pump();
    assert_eq!(
        fixture.client.regular_events,
        vec![NotifEvent::Idled],
        "lid close, key/button releases, and power/sleep/suspend keys must NOT emit resumed"
    );
}

#[test]
fn uncommitted_lock_surface_cannot_inhibit_idle_until_frame_committed() {
    let mut fixture = Fixture::new(
        "kylver-idle-lock-commit-test",
        Size::new(320, 240),
        Profile::LockSurface,
    );
    let (compositor, shm, output) = fixture.client.surface_globals();
    let (inhibit_mgr, lock_mgr) = fixture.client.lock_managers();

    let lock = lock_mgr.lock(&fixture.qh, ());
    let lock_wl = compositor.create_surface(&fixture.qh, ());
    let _lock_surf = lock.get_lock_surface(&lock_wl, &output, &fixture.qh, ());
    let _inhibitor = inhibit_mgr.create_inhibitor(&lock_wl, &fixture.qh, ());
    fixture.pump();
    assert!(fixture.state.mark_all_outputs_locked_frame_presented());
    fixture.pump();

    assert!(fixture.state.core.is_locked());
    assert!(
        !fixture.state.idle_tracker.is_inhibited(),
        "uncommitted black-censored lock surface must NOT inhibit idle"
    );

    let (w, h) = fixture.client.lock_size();
    let (_file, _pool, _buf) = attach_shm(&fixture, &shm, &lock_wl, (w, h));
    fixture.pump();

    assert!(
        fixture.state.idle_tracker.is_inhibited(),
        "committed lock surface with explicit inhibitor must inhibit idle"
    );
}

fn idle_compositor(tmp: &tempfile::TempDir) -> crate::HeadlessHandle {
    let wayland_sock = tmp.path().join("kylver-idle-e2e.sock");
    spawn_headless(CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(wayland_sock.to_string_lossy().into_owned()),
        initial_size: Size::new(1280, 720),
        user_theme_path: Some(tmp.path().join("theme.toml")),
        ..CompositorConfig::default()
    })
    .expect("spawn headless compositor")
}

fn connect_shell(
    handle: &crate::HeadlessHandle,
) -> (HeadlessShellClient, EventQueue<HeadlessShellClient>) {
    let socket = handle
        .connect_trusted_shell()
        .expect("connect trusted shell");
    let conn = Connection::from_socket(socket).expect("shell connection");
    let mut queue = conn.new_event_queue::<HeadlessShellClient>();
    let mut shell = HeadlessShellClient::default();
    let _registry = conn.display().get_registry(&queue.handle(), ());
    queue.roundtrip(&mut shell).expect("shell registry");
    assert_eq!(
        shell.version,
        Some(KylverShellManagerV1::interface().version)
    );
    queue.roundtrip(&mut shell).expect("initial snapshot");
    (shell, queue)
}

fn check_disconnect(shell: &mut HeadlessShellClient, queue: &mut EventQueue<HeadlessShellClient>) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !shell.idle_apps.is_empty() && Instant::now() < deadline {
        queue.roundtrip(shell).expect("app disconnect");
    }
    assert!(shell.idle_apps.is_empty(), "stale peer after disconnect");
}

fn connect_app(
    handle: &crate::HeadlessHandle,
) -> (IdleTestClient, EventQueue<IdleTestClient>, UnixStream) {
    // Connect an unprivileged app client binding ext_idle_notifier_v1 + zwp_idle_inhibit_manager_v1.
    let app_stream = UnixStream::connect(handle.socket_path()).expect("connect app socket");
    let peer = app_stream.try_clone().expect("app socket");
    let app_conn = Connection::from_socket(app_stream).expect("app wayland connection");
    let mut app_queue = app_conn.new_event_queue::<IdleTestClient>();
    let app_qh = app_queue.handle();
    let mut app = IdleTestClient::default();
    let _app_reg = app_conn.display().get_registry(&app_qh, ());
    app_queue.roundtrip(&mut app).expect("app roundtrip");

    assert_eq!(app.idle_notifier_version, Some(2));
    (app, app_queue, peer)
}

#[test]
fn headless_wayland_e2e_idle_notify_inhibit_workspace_switch_and_v4_shell_control() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let handle = idle_compositor(&tmp);
    let (mut app, mut app_queue, peer) = connect_app(&handle);
    let app_qh = app_queue.handle();
    let compositor = app.compositor.clone().expect("wl_compositor");
    let wm_base = app.wm_base();
    let (seat, notifier) = app.notification_globals();
    let inhibit_mgr = app
        .inhibit_manager
        .clone()
        .expect("zwp_idle_inhibit_manager_v1");

    // Map a toplevel window on workspace 1 and inhibit idle on its surface.
    let surface = compositor.create_surface(&app_qh, ());
    let xdg_surf = wm_base.get_xdg_surface(&surface, &app_qh, ());
    let toplevel = xdg_surf.get_toplevel(&app_qh, ());
    toplevel.set_app_id("org.example.Game".into());
    toplevel.set_title("Private document".into());
    surface.commit();
    app_queue.roundtrip(&mut app).expect("map toplevel");

    let inhibitor = inhibit_mgr.create_inhibitor(&surface, &app_qh, ());
    let _reg_notif = notifier.get_idle_notification(60, &seat, &app_qh, true);
    let _input_notif = notifier.get_input_idle_notification(60, &seat, &app_qh, false);
    app_queue.roundtrip(&mut app).expect("register timers");

    let (mut shell, mut shell_queue) = connect_shell(&handle);
    let shell_mgr = shell.manager.clone().expect("v4 shell manager");
    assert_eq!(shell.idle_apps, ["org.example.Game"]);
    check_inhibited_timer(&mut app, &mut app_queue);
    // Switch to workspace 2 via v4 shell manager -> un-inhibits idle; `reg_notif` fires Idled.
    shell_mgr.switch_workspace(2);
    shell_queue
        .roundtrip(&mut shell)
        .expect("switch to workspace 2");
    check_hidden_timer(&mut app, &mut app_queue);
    assert!(shell.idle_apps.is_empty());
    // Switch back to workspace 1 -> re-inhibits idle and delivers Resumed.
    shell_mgr.switch_workspace(1);
    shell_queue
        .roundtrip(&mut shell)
        .expect("switch back to workspace 1");
    check_visible_timer(&mut app, &mut app_queue);
    assert_eq!(shell.idle_apps, ["org.example.Game"]);
    inhibitor.destroy();
    app_queue.roundtrip(&mut app).expect("release");
    shell_queue.roundtrip(&mut shell).expect("released");
    assert!(shell.idle_apps.is_empty());

    let roleless = compositor.create_surface(&app_qh, ());
    let _audio = inhibit_mgr.create_inhibitor(&roleless, &app_qh, ());
    app_queue.roundtrip(&mut app).expect("roleless");
    shell_queue.roundtrip(&mut shell).expect("audio app");
    let name = std::fs::read_to_string("/proc/self/comm").expect("peer name");
    assert_eq!(shell.idle_apps, [name.trim()]);

    // Membership changes must reach the shell even though idle stays inhibited.
    let game = inhibit_mgr.create_inhibitor(&surface, &app_qh, ());
    app_queue.roundtrip(&mut app).expect("second app");
    shell_queue.roundtrip(&mut shell).expect("both apps");
    let mut expected = [name.trim(), "org.example.Game"];
    expected.sort_unstable();
    assert_eq!(shell.idle_apps, expected);
    game.destroy();
    app_queue.roundtrip(&mut app).expect("release game");
    shell_queue.roundtrip(&mut shell).expect("only audio");
    assert_eq!(shell.idle_apps, [name.trim()]);
    peer.shutdown(std::net::Shutdown::Both).expect("disconnect");
    check_disconnect(&mut shell, &mut shell_queue);
    check_shell_power(&mut shell, &mut shell_queue, &shell_mgr);
    handle.stop().expect("stop headless compositor");
}

#[test]
fn roleless_surface_inhibits_idle_when_unlocked_and_respects_lock_and_unmapped_toplevels() {
    let mut fixture = Fixture::new(
        "kylver-idle-roleless-test",
        Size::new(640, 480),
        Profile::Roleless,
    );
    let (compositor, shm, output) = fixture.client.surface_globals();
    let wm_base = fixture.client.wm_base();
    let (inhibit_mgr, lock_mgr) = fixture.client.lock_managers();

    // 1. Plain role-less wl_surface with inhibitor (never committed): MUST inhibit idle.
    let roleless_surf = compositor.create_surface(&fixture.qh, ());
    let roleless_inh = inhibit_mgr.create_inhibitor(&roleless_surf, &fixture.qh, ());
    check_roleless_commits(&mut fixture, &roleless_surf);

    // 3. Locking session MUST suppress role-less inhibitor; only committed lock-surface
    //    inhibitors remain active while locked.
    let lock = lock_mgr.lock(&fixture.qh, ());
    let lock_wl = compositor.create_surface(&fixture.qh, ());
    let _lock_surf = lock.get_lock_surface(&lock_wl, &output, &fixture.qh, ());
    fixture.pump();
    assert!(fixture.state.mark_all_outputs_locked_frame_presented());
    fixture.pump();
    assert!(fixture.state.core.is_locked());
    assert!(
        !fixture.state.idle_tracker.is_inhibited(),
        "role-less wl_surface inhibitor must NOT inhibit idle while session is locked"
    );

    // Committing a lock surface with its own inhibitor still inhibits while locked.
    let lock_inh = inhibit_mgr.create_inhibitor(&lock_wl, &fixture.qh, ());
    let (lw, lh) = fixture.client.lock_size();
    let _lock_buf = attach_shm(&fixture, &shm, &lock_wl, (lw, lh));
    fixture.pump();
    assert!(fixture.state.idle_tracker.is_inhibited());

    // Destroying lock-surface inhibitor drops inhibition again while locked.
    lock_inh.destroy();
    fixture.pump();
    assert!(!fixture.state.idle_tracker.is_inhibited());

    // 4. Unlocking restores role-less inhibition automatically while still alive.
    lock.unlock_and_destroy();
    fixture.pump();
    assert!(!fixture.state.core.is_locked());
    assert!(
        fixture.state.idle_tracker.is_inhibited(),
        "unlocking session must restore active role-less inhibitor"
    );

    // 5. Destroying the inhibitor clears inhibition cleanly.
    roleless_inh.destroy();
    fixture.pump();
    assert!(!fixture.state.idle_tracker.is_inhibited());
    assert_eq!(fixture.state.idle_tracker.total_inhibitor_count(), 0);

    // 6. Destroying the role-less wl_surface directly (without destroying the inhibitor first)
    //    must also immediately clear inhibition.
    let roleless_surf2 = compositor.create_surface(&fixture.qh, ());
    let _roleless_inh2 = inhibit_mgr.create_inhibitor(&roleless_surf2, &fixture.qh, ());
    check_surface_destruction(&mut fixture, &roleless_surf2);

    // 7. Hidden-workspace and null-buffer-unmapped xdg_toplevels retain the `xdg_toplevel`
    //    role and MUST NOT be treated as role-less inhibitors (#147 + #152 interaction).
    let tl_surf = compositor.create_surface(&fixture.qh, ());
    let tl_xdg = wm_base.get_xdg_surface(&tl_surf, &fixture.qh, ());
    let _tl = tl_xdg.get_toplevel(&fixture.qh, ());
    check_toplevel_remapping(&mut fixture, &tl_surf, &inhibit_mgr, &shm);
}
