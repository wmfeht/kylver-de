// SPDX-License-Identifier: MIT

use super::client::{HeadlessShellClient, IdleTestClient, NotifEvent};
use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
    DpmsMode as ClientDpmsMode, KylverShellManagerV1,
};
use std::time::{Duration, Instant};
use wayland_client::EventQueue;

fn poll_timer(
    app: &mut IdleTestClient,
    app_queue: &mut EventQueue<IdleTestClient>,
    pending: impl Fn(&IdleTestClient) -> bool,
    context: &str,
) {
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline && pending(app) {
        std::thread::sleep(Duration::from_millis(15));
        app_queue.roundtrip(app).expect(context);
    }
}

pub(super) fn check_inhibited_timer(
    app: &mut IdleTestClient,
    app_queue: &mut EventQueue<IdleTestClient>,
) {
    // Wait up to 1s for `input_notif` to fire Idled while `reg_notif` remains inhibited.
    poll_timer(
        app,
        app_queue,
        |app| app.input_events.is_empty(),
        "poll input idle",
    );
    assert_eq!(
        app.input_events,
        vec![NotifEvent::Idled],
        "get_input_idle_notification must idle even while surface inhibits idle"
    );
    assert!(
        app.regular_events.is_empty(),
        "get_idle_notification must stay active while inhibiting window is on workspace 1"
    );
}

pub(super) fn check_hidden_timer(
    app: &mut IdleTestClient,
    app_queue: &mut EventQueue<IdleTestClient>,
) {
    poll_timer(
        app,
        app_queue,
        |app| app.regular_events.is_empty(),
        "poll ws2 idle",
    );
    assert_eq!(
        app.regular_events,
        vec![NotifEvent::Idled],
        "moving away from inhibiting window's workspace must un-inhibit idle"
    );
}

pub(super) fn check_visible_timer(
    app: &mut IdleTestClient,
    app_queue: &mut EventQueue<IdleTestClient>,
) {
    poll_timer(
        app,
        app_queue,
        |app| app.regular_events.len() < 2,
        "poll ws1 resume",
    );
    assert_eq!(
        app.regular_events,
        vec![NotifEvent::Idled, NotifEvent::Resumed]
    );
}

pub(super) fn check_shell_power(
    shell: &mut HeadlessShellClient,
    shell_queue: &mut EventQueue<HeadlessShellClient>,
    shell_mgr: &KylverShellManagerV1,
) {
    // Exercise v4 set_dpms + request_lock end-to-end and verify dpms_changed + lock_state_changed.
    shell_mgr.set_dpms(ClientDpmsMode::Off, String::new());
    shell_mgr.set_dpms(ClientDpmsMode::On, String::new());
    shell_mgr.request_lock();
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline && awaiting_shell_events(shell) {
        std::thread::sleep(Duration::from_millis(10));
        shell_queue.roundtrip(shell).expect("poll shell v4 events");
    }
    assert_eq!(
        shell.dpms_events,
        vec![
            ("kylver-0".to_owned(), false),
            ("kylver-0".to_owned(), true)
        ]
    );
    assert_eq!(shell.lock_events, vec![(true, false)]);
}
fn awaiting_shell_events(shell: &HeadlessShellClient) -> bool {
    shell.dpms_events.len() < 2 || shell.lock_events.is_empty()
}
