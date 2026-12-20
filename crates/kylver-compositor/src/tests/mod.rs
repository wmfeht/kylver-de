// SPDX-License-Identifier: MIT

mod gestures;
mod overview;
mod scene;
mod theme;
mod viewport;

use crate::state::KylverState;
use kylver_core::{Action, Size, WindowId};
use smithay::reexports::wayland_server::Display;

fn test_state(name: &str) -> (Display<KylverState>, KylverState) {
    let display = Display::new().expect("create Wayland display");
    let state = KylverState::new(
        display.handle(),
        name.to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    (display, state)
}

fn settle(state: &mut KylverState, frames: usize) {
    for _ in 0..frames {
        let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
    }
}

fn add_named_window(state: &mut KylverState, id: WindowId, app_id: &str, title: String) {
    state.dispatch(Action::WindowAdded { id });
    state.dispatch(Action::WindowMetadataChanged {
        id,
        app_id: app_id.to_owned(),
        title,
    });
}

#[test]
fn backend_auto_detection_prefers_drm_on_bare_tty() {
    use crate::BackendKind;
    assert_eq!(
        BackendKind::detect_default_from_env(false, false),
        BackendKind::Drm
    );
    assert_eq!(
        BackendKind::detect_default_from_env(true, false),
        BackendKind::Nested
    );
    assert_eq!(
        BackendKind::detect_default_from_env(false, true),
        BackendKind::Nested
    );
}

#[test]
fn vt_switch_keysym_decoding_maps_f1_through_f12() {
    use crate::state::vt_switch_target;
    for (keysym, target) in [
        (0x1008_fe01, Some(1)),
        (0x1008_fe02, Some(2)),
        (0x1008_fe0c, Some(12)),
        (0x1008_fe00, None),
        (0x0061, None),
    ] {
        assert_eq!(vt_switch_target(keysym), target, "keysym {keysym:#x}");
    }
}

#[test]
fn xwayland_host_starts_x11wm_when_xwayland_is_installed() {
    use std::time::{Duration, Instant};

    use crate::xwayland::XWaylandHost;

    if !std::path::Path::new("/usr/bin/Xwayland").exists() {
        return;
    }

    let (mut display, mut state) = test_state("kylver-xwayland-unit-test");

    let mut xwayland = XWaylandHost::start(&mut state).expect("spawn XWaylandHost");
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && state.xwayland_display.is_none() {
        display
            .dispatch_clients(&mut state)
            .expect("dispatch Wayland clients");
        xwayland.dispatch(&mut state);
        display.flush_clients().expect("flush Wayland clients");
        std::thread::sleep(Duration::from_millis(10));
    }

    assert!(
        state.xwm.is_some(),
        "X11Wm must initialize once XWayland reports Ready"
    );
    let disp = state
        .xwayland_display
        .as_deref()
        .expect("XWayland DISPLAY must be assigned");
    assert!(
        disp.starts_with(':'),
        "expected X11 DISPLAY like `:1`, got `{disp}`"
    );
}
