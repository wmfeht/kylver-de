// SPDX-License-Identifier: MIT

//! Compositor gesture arbitration and surface-local touch delivery.
use kylver_compositor::state::ClientState;
use kylver_core::{Action, Rect, WindowId};
use smithay::{
    backend::input::{InputEvent, TouchSlot},
    utils::{Logical, Point},
};

use crate::harness::*;
#[path = "gestures_and_touch/backend.rs"]
mod backend;
use backend::*;

pub(super) fn check_delivery(mut server: Server, output: (i32, i32)) {
    let mut app = App::connect(&mut server, ClientState::default());

    bind_gestures(&mut app);
    // Map two tiled windows in `kylver.scroll` so 3-finger `Action::LayoutGesture` visibly pans
    // the scrollable column strip.
    let _win1 = app.map_window(&mut server, 640, 480);
    let _win2 = app.map_window(&mut server, 640, 480);
    app.pump(&mut server);
    server.settle_animations();

    let first_win_id = *server.state.windows.keys().next().expect("first window");
    let first_pose_before = server
        .state
        .visual_pose(first_win_id)
        .expect("first window pose");

    focus_content(&mut server, &mut app, first_win_id, first_pose_before.rect);
    swipe_scroll_strip(
        &mut server,
        &mut app,
        first_win_id,
        first_pose_before.rect.x,
    );
    pinch_in_client(&mut server, &mut app);
    swipe_to_overview(&mut server, &mut app);
    let touch_content = prepare_touch(&mut server, first_win_id);
    verify_touch(&mut server, &mut app, touch_content, output);
}

fn bind_gestures(app: &mut App) {
    let app_qh = app.queue.handle();
    let ptr = app.events.pointer.clone().expect("wl_pointer");
    let gest = app
        .events
        .gestures
        .clone()
        .expect("zwp_pointer_gestures_v1");
    app.events.swipe = Some(gest.get_swipe_gesture(&ptr, &app_qh, ()));
    app.events.pinch = Some(gest.get_pinch_gesture(&ptr, &app_qh, ()));
    app.events.hold = Some(gest.get_hold_gesture(&ptr, &app_qh, ()));
    assert!(app.events.touch.is_some(), "Client A must bind wl_touch");
}

fn focus_content(server: &mut Server, app: &mut App, first_win_id: WindowId, rect: Rect) {
    let insets = kylver_compositor::ssd_input::window_content_insets(
        &server.state,
        first_win_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    let content_rect = insets.content_rect(rect);

    // Move pointer into Client A's visible content area so Client A holds pointer focus.
    let ptr_x = f64::from(content_rect.x + 60.0);
    let ptr_y = f64::from(content_rect.y + 60.0);
    server.state.apply_pointer_motion((ptr_x, ptr_y).into(), 10);
    app.pump(server);
}

fn swipe_scroll_strip(server: &mut Server, app: &mut App, first_win_id: WindowId, before: f32) {
    // 1. 3-finger swipe -> compositor `Action::LayoutGesture` fires and scrolls the `kylver.scroll`
    //    strip; focused client receives ZERO `zwp_pointer_gesture_swipe_v1` events.
    server
        .state
        .handle_input_event(InputEvent::<TestInputBackend>::GestureSwipeBegin {
            event: MockGestureBegin {
                fingers: 3,
                time_us: 100_000,
            },
        });
    server
        .state
        .handle_input_event(InputEvent::<TestInputBackend>::GestureSwipeUpdate {
            event: MockSwipeUpdate {
                dx: -80.0,
                dy: 0.0,
                time_us: 116_000,
            },
        });
    let first_desired_during_swipe = server
        .state
        .core
        .window(first_win_id)
        .expect("win1 in core")
        .desired_pose
        .rect
        .x;
    server
        .state
        .handle_input_event(InputEvent::<TestInputBackend>::GestureSwipeEnd {
            event: MockGestureEnd {
                cancelled: false,
                time_us: 132_000,
            },
        });
    app.pump(server);
    assert!(
        (first_desired_during_swipe - before).abs() > 1.0,
        "3-finger swipe must fire Action::LayoutGesture and pan kylver.scroll strip (before={}, during={})",
        before,
        first_desired_during_swipe
    );
    assert!(
        app.events.swipe_log.begins.is_empty()
            && app.events.swipe_log.updates.is_empty()
            && app.events.swipe_log.ends.is_empty(),
        "3-finger compositor swipe must deliver ZERO zwp_pointer_gesture_swipe_v1 events to client"
    );
}

fn pinch_in_client(server: &mut Server, app: &mut App) {
    // 2. 2-finger pinch -> focused client receives `zwp_pointer_gesture_pinch_v1::{begin, update, end}`
    //    with matching scale and rotation.
    server
        .state
        .handle_input_event(InputEvent::<TestInputBackend>::GesturePinchBegin {
            event: MockGestureBegin {
                fingers: 2,
                time_us: 200_000,
            },
        });
    server
        .state
        .handle_input_event(InputEvent::<TestInputBackend>::GesturePinchUpdate {
            event: MockPinchUpdate {
                dx: 4.5,
                dy: -2.25,
                scale: 1.5,
                rotation: 12.5,
                time_us: 216_000,
            },
        });
    server
        .state
        .handle_input_event(InputEvent::<TestInputBackend>::GesturePinchEnd {
            event: MockGestureEnd {
                cancelled: false,
                time_us: 232_000,
            },
        });
    app.pump(server);
    assert_eq!(app.events.pinch_log.begins, vec![2]);
    assert_eq!(app.events.pinch_log.updates.len(), 1);
    let update = &app.events.pinch_log.updates[0];
    assert!((update.dx - 4.5).abs() < 0.05 && (update.dy - (-2.25)).abs() < 0.05);
    assert!((update.scale - 1.5).abs() < 0.05 && (update.rotation - 12.5).abs() < 0.05);
    assert_eq!(app.events.pinch_log.ends, vec![0]);
}

fn swipe_to_overview(server: &mut Server, app: &mut App) {
    // 3. 4-finger swipe up -> opens Overview without leaking swipe events to client.
    assert!(!server.state.core.is_overview_active());
    server
        .state
        .handle_input_event(InputEvent::<TestInputBackend>::GestureSwipeBegin {
            event: MockGestureBegin {
                fingers: 4,
                time_us: 300_000,
            },
        });
    server
        .state
        .handle_input_event(InputEvent::<TestInputBackend>::GestureSwipeUpdate {
            event: MockSwipeUpdate {
                dx: 0.0,
                dy: -90.0,
                time_us: 320_000,
            },
        });
    server
        .state
        .handle_input_event(InputEvent::<TestInputBackend>::GestureSwipeEnd {
            event: MockGestureEnd {
                cancelled: false,
                time_us: 340_000,
            },
        });
    app.pump(server);
    assert!(
        server.state.core.is_overview_active(),
        "4-finger swipe up must open Overview"
    );
    assert!(
        app.events.swipe_log.begins.is_empty(),
        "4-finger overview swipe must NOT forward swipe events to client"
    );
}

fn prepare_touch(server: &mut Server, first_win_id: WindowId) -> Rect {
    // Close overview and place window 1 at an explicit settled rect for exact touch verification.
    server.state.dispatch(Action::CloseOverview {
        mode: kylver_core::CloseOverviewMode::Cancel,
    });
    server.state.dispatch(Action::SetFloatingRect {
        id: first_win_id,
        rect: Rect::new(100.0, 80.0, 600.0, 400.0),
    });
    server.settle_animations();
    let touch_pose = server
        .state
        .visual_pose(first_win_id)
        .expect("settled touch pose");
    let touch_insets = kylver_compositor::ssd_input::window_content_insets(
        &server.state,
        first_win_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    touch_insets.content_rect(touch_pose.rect)
}

fn verify_touch(server: &mut Server, app: &mut App, touch_content: Rect, output: (i32, i32)) {
    // 4. TouchDown / TouchMotion / TouchUp / TouchFrame -> focused `wl_touch` client receives
    //    exact surface-local coordinates.
    app.events.touch_log.clear();
    let local_down = (42.5_f64, 31.25_f64);
    let local_move = (88.0_f64, 64.5_f64);
    let global_down = Point::<f64, Logical>::from((
        f64::from(touch_content.x) + local_down.0,
        f64::from(touch_content.y) + local_down.1,
    ));
    let global_move = Point::<f64, Logical>::from((
        f64::from(touch_content.x) + local_move.0,
        f64::from(touch_content.y) + local_move.1,
    ));
    let slot = TouchSlot::from(Some(0));

    send_touch_sequence(server, slot, (global_down, global_move), output);
    app.pump(server);
    assert_touch_log(&app.events.touch_log, local_down, local_move);
}

fn send_touch_sequence(
    server: &mut Server,
    slot: TouchSlot,
    (global_down, global_move): (Point<f64, Logical>, Point<f64, Logical>),
    (out_w, out_h): (i32, i32),
) {
    server
        .state
        .handle_input_event(InputEvent::<TestInputBackend>::TouchDown {
            event: MockTouchPosEvent {
                slot,
                x_norm: global_down.x / f64::from(out_w),
                y_norm: global_down.y / f64::from(out_h),
                time_us: 400_000,
            },
        });
    server
        .state
        .handle_input_event(InputEvent::<TestInputBackend>::TouchFrame {
            event: MockTouchFrameEvent { time_us: 400_000 },
        });
    server
        .state
        .handle_input_event(InputEvent::<TestInputBackend>::TouchMotion {
            event: MockTouchPosEvent {
                slot,
                x_norm: global_move.x / f64::from(out_w),
                y_norm: global_move.y / f64::from(out_h),
                time_us: 416_000,
            },
        });
    server
        .state
        .handle_input_event(InputEvent::<TestInputBackend>::TouchFrame {
            event: MockTouchFrameEvent { time_us: 416_000 },
        });
    server
        .state
        .handle_input_event(InputEvent::<TestInputBackend>::TouchUp {
            event: MockTouchUpEvent {
                slot,
                time_us: 432_000,
            },
        });
    server
        .state
        .handle_input_event(InputEvent::<TestInputBackend>::TouchFrame {
            event: MockTouchFrameEvent { time_us: 432_000 },
        });
}

fn assert_touch_log(log: &[TouchLog], local_down: (f64, f64), local_move: (f64, f64)) {
    let down = log.iter().find_map(|ev| match ev {
        TouchLog::Down { id, x, y } => Some((*id, *x, *y)),
        _ => None,
    });
    let motion = log.iter().find_map(|ev| match ev {
        TouchLog::Motion { id, x, y } => Some((*id, *x, *y)),
        _ => None,
    });
    let up = log.iter().find_map(|ev| match ev {
        TouchLog::Up { id } => Some(*id),
        _ => None,
    });

    let (down_id, down_x, down_y) = down.expect("wl_touch::down delivered");
    assert_eq!(down_id, 0);
    assert!(
        (down_x - local_down.0).abs() < 0.05 && (down_y - local_down.1).abs() < 0.05,
        "wl_touch::down surface-local coords mismatch: got ({down_x}, {down_y}), expected {local_down:?}"
    );

    let (motion_id, motion_x, motion_y) = motion.expect("wl_touch::motion delivered");
    assert_eq!(motion_id, 0);
    assert!(
        (motion_x - local_move.0).abs() < 0.05 && (motion_y - local_move.1).abs() < 0.05,
        "wl_touch::motion surface-local coords mismatch: got ({motion_x}, {motion_y}), expected {local_move:?}"
    );
    assert_eq!(up, Some(0), "wl_touch::up delivered for slot 0");
}
