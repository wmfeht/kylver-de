// SPDX-License-Identifier: MIT

use std::cell::Cell;
use std::time::{Duration, Instant};

use kylver_core::{Action, WindowId};
use kylver_protocol::automation::ErrorCode;
use kylver_protocol::automation::command::{Event, KeyAction, Modifier, Route};
use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
    PanelLayer as ClientLayer, PanelRole as ClientRole,
};
use smithay::input::pointer::MotionEvent;
use smithay::reexports::x11rb::{
    self, COPY_FROM_PARENT,
    connection::Connection as _,
    protocol::xproto::{AtomEnum, ConnectionExt, CreateWindowAux, PropMode, WindowClass},
    wrapper::ConnectionExt as _,
};
use smithay::utils::{Point, SERIAL_COUNTER};

use super::*;
use crate::xwayland::XWaylandHost;

fn text_req(text: &str) -> InputPerformRequest {
    InputPerformRequest {
        route: None,
        events: vec![Event::Text { text: text.into() }],
    }
}

fn key_down_req(key: &str, modifier: Modifier) -> InputPerformRequest {
    InputPerformRequest {
        route: None,
        events: vec![Event::Key {
            key: key.into(),
            mods: vec![modifier],
            action: Some(KeyAction::Down),
        }],
    }
}

#[test]
fn input_perform_refuses_compositor_route_in_live_mode() {
    let mut f = Fixture::new("broker-actions-in-route");
    let win = f.map_window("in.route", 640, 480);
    let _ = f.state.focus_window(win.id);
    f.grant_input(win.id, false);

    assert_eq!(
        f.channels
            .handle_input_perform(
                &mut f.state,
                InputPerformRequest {
                    route: Some(Route::Compositor),
                    events: vec![Event::Text { text: "a".into() }],
                },
                || true,
            )
            .expect_err("compositor route unsupported in live mode")
            .code,
        ErrorCode::Unsupported
    );
}

#[test]
fn input_perform_delivers_text_keys_click_wheel_drag_and_ignores_pointer_jitter() {
    let mut f = Fixture::new("broker-actions-in-deliver");
    let win = f.map_window("in.deliver", 640, 480);
    let _ = f.state.focus_window(win.id);
    f.settle();
    f.pump(4);
    f.grant_input(win.id, false);

    // Physical pointer jitter must not interrupt input.perform.
    f.state.pointer_location = Point::from((12.0, 12.0));
    f.state.pointer_location = Point::from((999.0, 500.0));

    let reply = f
        .channels
        .handle_input_perform(
            &mut f.state,
            InputPerformRequest {
                route: Some(Route::Target),
                events: vec![
                    Event::Text { text: "Hi".into() },
                    Event::Key {
                        key: "Enter".into(),
                        mods: vec![Modifier::Ctrl],
                        action: Some(KeyAction::Press),
                    },
                    Event::ClickPx { click_px: [80, 80] },
                    Event::Wheel { wheel: [0, 2] },
                    Event::DragPx {
                        drag_px: [[60, 60], [180, 140]],
                    },
                ],
            },
            || true,
        )
        .expect("input delivery");
    assert_eq!(reply.delivered_events, 5);
    assert_eq!(f.channels.held_counts(), (0, 0));
    f.pump(6);

    assert!(!f.app.keys.is_empty());
    assert!(!f.app.pointer_buttons.is_empty());
    assert!(!f.app.pointer_axes.is_empty());
    assert!(!f.app.pointer_motions.is_empty());
}

#[test]
fn synthetic_super_chord_never_invokes_live_global_shortcuts() {
    let mut f = Fixture::new("broker-actions-in-super");
    let mut overrides = kylver_luau::KeybindOverrides::default();
    overrides
        .bindings
        .insert("toggle_overview".into(), "Mod+O".into());
    f.state.workflow_registry.set_overrides(overrides);

    let win = f.map_window("in.super", 640, 480);
    let _ = f.state.focus_window(win.id);
    f.settle();
    f.pump(4);
    f.grant_input(win.id, false);

    let reply = f
        .channels
        .handle_input_perform(
            &mut f.state,
            InputPerformRequest {
                route: Some(Route::Target),
                events: vec![Event::Key {
                    key: "o".into(),
                    mods: vec![Modifier::Super],
                    action: Some(KeyAction::Press),
                }],
            },
            || true,
        )
        .expect("super+o delivered to client");
    assert_eq!(reply.delivered_events, 1);
    assert!(!f.state.core.is_overview_active());
    f.pump(6);

    assert!(
        f.app
            .modifiers
            .iter()
            .any(|&(dep, _, _, _)| dep & 0x40 != 0)
    );
    assert_eq!(f.channels.held_counts(), (0, 0));
}

#[test]
fn input_perform_rejects_stale_frame_clipping_and_occlusion() {
    let mut f = Fixture::new("broker-actions-in-geom");
    let parent = f.map_window("in.parent", 640, 480);
    let _ = f.state.focus_window(parent.id);
    f.settle();
    f.pump(4);

    f.grant_input(parent.id, true);
    parent._client_surface.damage_buffer(0, 0, 10, 10);
    parent._client_surface.commit();
    f.pump(4);
    assert_eq!(
        f.channels
            .handle_input_perform(&mut f.state, text_req("z"), || true)
            .expect_err("stale frame")
            .code,
        ErrorCode::StaleFrame
    );

    f.grant_input(parent.id, false);
    assert_eq!(
        f.channels
            .handle_input_perform(
                &mut f.state,
                InputPerformRequest {
                    route: None,
                    events: vec![Event::ClickPx {
                        click_px: [5000, 5000],
                    }],
                },
                || true,
            )
            .expect_err("clipped")
            .code,
        ErrorCode::Blocked
    );

    let _occluder = f.mount_panel(PanelSpec {
        key: "in-occluder",
        role: ClientRole::Modal,
        layer: ClientLayer::Overlay,
        protected: false,
        rect: (0, 0, 1280, 720),
    });
    f.grant_input(parent.id, false);
    assert_eq!(
        f.channels
            .handle_input_perform(
                &mut f.state,
                InputPerformRequest {
                    route: None,
                    events: vec![Event::ClickPx { click_px: [40, 40] }],
                },
                || true,
            )
            .expect_err("occluded")
            .code,
        ErrorCode::Blocked
    );
}

#[test]
fn input_perform_routes_only_to_innermost_modal() {
    let mut f = Fixture::new("broker-actions-in-modal");
    let parent = f.map_window("in.parent", 640, 480);
    let _ = f.state.focus_window(parent.id);
    f.settle();
    f.pump(4);

    let (modal, _dialog) = f.map_modal("in.modal", &parent);
    f.grant_input(parent.id, false);
    assert_eq!(
        f.channels
            .handle_input_perform(&mut f.state, text_req("x"), || true)
            .expect_err("parent blocked by modal")
            .code,
        ErrorCode::Blocked
    );

    let _ = f.state.focus_window(modal.id);
    f.settle();
    f.pump(4);
    f.grant_input(modal.id, false);
    let reply = f
        .channels
        .handle_input_perform(&mut f.state, text_req("m"), || true)
        .expect("innermost modal receives input");
    assert_eq!(reply.delivered_events, 1);
}

#[test]
fn atomic_release_unwinds_held_keys_on_stop_and_disconnect() {
    let mut f = Fixture::new("broker-actions-in-release-stop");
    let win = f.map_window("in.release", 640, 480);
    let _ = f.state.focus_window(win.id);
    f.settle();
    f.pump(4);

    f.grant_input(win.id, false);
    f.channels
        .handle_input_perform(&mut f.state, key_down_req("a", Modifier::Ctrl), || true)
        .expect("hold down");
    assert_eq!(f.channels.held_counts(), (2, 0));
    assert!(f.channels.revoke());
    assert!(f.channels.needs_poll());
    f.channels.poll(&mut f.state);
    assert_eq!(f.channels.held_counts(), (0, 0));

    f.grant_input(win.id, false);
    f.channels
        .handle_input_perform(&mut f.state, key_down_req("e", Modifier::Ctrl), || true)
        .expect("hold ctrl+e");
    assert_eq!(f.channels.held_counts(), (2, 0));
    assert!(f.channels.revoke_and_release(&mut f.state));
    assert_eq!(f.channels.held_counts(), (0, 0));

    f.grant_input(win.id, false);
    let alive = Cell::new(true);
    let req = InputPerformRequest {
        route: None,
        events: vec![
            Event::Key {
                key: "b".into(),
                mods: vec![Modifier::Shift],
                action: Some(KeyAction::Down),
            },
            Event::Key {
                key: "c".into(),
                mods: vec![],
                action: Some(KeyAction::Press),
            },
        ],
    };
    let err = f
        .channels
        .handle_input_perform(&mut f.state, req, || {
            let current = alive.get();
            alive.set(false);
            current
        })
        .expect_err("disconnect");
    assert_eq!(err.code, ErrorCode::Interrupted);
    assert_eq!(f.channels.held_counts(), (0, 0));
}

#[test]
fn atomic_release_on_lock_does_not_leak_releases_to_pre_lock_client() {
    let mut f = Fixture::new("broker-actions-in-release-lock");
    let win = f.map_window("in.lock", 640, 480);
    let _ = f.state.focus_window(win.id);
    f.settle();
    f.pump(4);

    f.grant_input(win.id, false);
    f.channels
        .handle_input_perform(&mut f.state, key_down_req("d", Modifier::Alt), || true)
        .expect("hold alt+d");
    assert_eq!(f.channels.held_counts(), (2, 0));
    f.pump(4);
    let keys_before_lock = f.app.keys.len();
    f.state.dispatch(Action::LockSession);
    f.channels.poll(&mut f.state);
    assert_eq!(f.channels.held_counts(), (0, 0));
    f.pump(4);
    assert_eq!(f.app.keys.len(), keys_before_lock);
}

fn wait_for_xwayland(
    f: &mut Fixture,
    host: &mut XWaylandHost,
    ready: impl Fn(&KylverState) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready(&f.state) {
        assert!(Instant::now() < deadline, "XWayland timed out");
        f.display.dispatch_clients(&mut f.state).expect("dispatch");
        host.dispatch(&mut f.state);
        f.display.flush_clients().expect("flush");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn map_x11_test_window(f: &mut Fixture, host: &mut XWaylandHost) -> (u32, WindowId) {
    let name = f.state.xwayland_display.as_deref().expect("display");
    let (client, screen) = x11rb::connect(Some(name)).expect("x11 connect");
    let root = client.setup().roots[screen].root;
    let xid = client.generate_id().expect("xid");
    client
        .create_window(
            0,
            xid,
            root,
            0,
            0,
            400,
            300,
            0,
            WindowClass::INPUT_OUTPUT,
            COPY_FROM_PARENT,
            &CreateWindowAux::default().background_pixel(0x224466),
        )
        .expect("create_window");
    client
        .change_property8(
            PropMode::REPLACE,
            xid,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            b"inst\0xw.test\0",
        )
        .expect("wm_class");
    client.map_window(xid).expect("map");
    client.flush().expect("flush x11");
    wait_for_xwayland(f, host, |s| {
        s.x11_to_window
            .get(&xid)
            .and_then(|id| s.windows.get(id))
            .and_then(|w| w.wl_surface())
            .is_some()
    });
    let win_id = f.state.x11_to_window[&xid];
    (xid, win_id)
}

#[test]
fn input_perform_validates_xwayland_target_identity() {
    let mut f = Fixture::new("broker-actions-in-xwayland");
    f.state.suppress_activation_env = true;
    let mut host = XWaylandHost::start(&mut f.state).expect("start XWayland");
    wait_for_xwayland(&mut f, &mut host, |s| s.xwayland_display.is_some());

    let (xid, win_id) = map_x11_test_window(&mut f, &mut host);
    let _ = f.state.focus_window(win_id);
    f.settle();
    let pointer = f.state.pointer.clone();
    pointer.motion(
        &mut f.state,
        None,
        &MotionEvent {
            location: Point::from((5.0, 5.0)),
            serial: SERIAL_COUNTER.next_serial(),
            time: 1,
        },
    );
    f.grant_input(win_id, false);
    assert!(matches!(
        f.channels.input_perform.as_ref().expect("grant").kind,
        TargetWindowKind::Xwayland { xid: granted_xid, .. } if granted_xid == xid
    ));
    let reply = f
        .channels
        .handle_input_perform(&mut f.state, text_req("x"), || true)
        .expect("xwayland text delivered");
    assert_eq!(reply.delivered_events, 1);

    let mut bad_grant = f.channels.input_perform.clone().expect("grant");
    bad_grant.kind = TargetWindowKind::Xwayland {
        xid: xid.wrapping_add(1),
        frame: 0,
        serial: None,
    };
    f.channels.grant_input_perform(bad_grant);
    assert_eq!(
        f.channels
            .handle_input_perform(&mut f.state, text_req("x"), || true)
            .expect_err("wrong xid")
            .code,
        ErrorCode::StaleTarget
    );

    host.shutdown(&mut f.state);
}
