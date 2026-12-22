// SPDX-License-Identifier: MIT

use smithay::backend::input::{ButtonState, InputEvent};
use winit::event::{
    ElementState::{self, Pressed, Released},
    MouseButton::{self, Left, Right},
};

use super::{Scene, revoked};
use crate::{
    backend::nested::{NestedEvent, NestedInputAdapter, NestedInputBackend, NestedInputDevice},
    state::broker_badge_rect,
};

fn button(scene: &mut Scene, button: MouseButton, transition: ElementState) -> bool {
    let adapter = NestedInputAdapter::new(1920, 1080, false);
    let NestedEvent::Input(input) = adapter.translate_mouse_button(button, transition, 5000) else {
        panic!("expected a pointer button")
    };
    scene.server.intercept_broker_stop(&scene.state, &input)
}

fn aim(scene: &mut Scene, name: &str) {
    let rect = scene
        .state
        .outputs
        .output_by_name(name)
        .expect("output")
        .logical_rect;
    let badge = broker_badge_rect([rect.width, rect.height]);
    scene.state.pointer_location = (
        f64::from(rect.x + badge.x + badge.width * 0.5),
        f64::from(rect.y + badge.y + badge.height * 0.5),
    )
        .into();
}

#[test]
fn broker_scene_badge_consumes_primary_clicks_only_when_visible_on_each_output() {
    for name in ["DP-1", "DP-2"] {
        let mut scene = Scene::new();
        aim(&mut scene, name);
        assert!(!button(&mut scene, Left, Pressed));
        let peer = scene.subscribe();
        assert!(!button(&mut scene, Left, Released));
        assert!(!button(&mut scene, Right, Pressed));
        assert!(!button(&mut scene, Right, Released));
        scene.state.pointer_location = (400., 500.).into();
        assert!(!button(&mut scene, Left, Pressed));
        assert!(!button(&mut scene, Left, Released));
        aim(&mut scene, name);
        assert!(button(&mut scene, Left, Pressed));
        revoked(peer);
        scene.poll();
        assert!(!scene.state.broker_activity);
        scene.state.pointer_location = (50., 600.).into();
        assert!(button(&mut scene, Left, Released));
        assert!(!button(&mut scene, Left, Released));
        revoked(scene.inspect(scene.scope));
    }
}

#[test]
fn broker_scene_badge_preserves_wake_lock_and_protected_input() {
    use kylver_core::{Action, DpmsMode};

    for case in [0, 1, 2] {
        let mut scene = Scene::new();
        let _peer = scene.subscribe();
        aim(&mut scene, "DP-1");
        match case {
            0 => {
                scene.state.dispatch(Action::LockSession);
            }
            1 => {
                scene.state.dispatch(Action::SetDpms(DpmsMode::Off));
            }
            _ => scene.protect(),
        }
        assert!(!button(&mut scene, Left, Pressed));
        assert!(!button(&mut scene, Left, Released));
    }
}

#[test]
fn broker_scene_badge_suppresses_release_per_pointer_until_disconnect() {
    let mut scene = Scene::new();
    let peer = scene.subscribe();
    aim(&mut scene, "DP-2");
    assert!(button(&mut scene, Left, Pressed));
    revoked(peer);
    assert!(
        !scene
            .server
            .intercept_broker_primary(&scene.state, ButtonState::Released, || "other".to_owned())
    );
    assert!(button(&mut scene, Left, Released));

    let peer = scene.subscribe();
    assert!(button(&mut scene, Left, Pressed));
    revoked(peer);
    let removed = InputEvent::<NestedInputBackend>::DeviceRemoved {
        device: NestedInputDevice,
    };
    assert!(!scene.server.intercept_broker_stop(&scene.state, &removed));
    assert!(!button(&mut scene, Left, Released));
}

#[test]
fn broker_scene_badge_consumes_both_pointers_until_poll_clears_it() {
    let mut scene = Scene::new();
    let peer = scene.subscribe();
    aim(&mut scene, "DP-1");
    assert!(button(&mut scene, Left, Pressed));
    revoked(peer);
    assert!(scene.state.broker_activity);
    let other = |scene: &mut Scene, state| {
        scene
            .server
            .intercept_broker_primary(&scene.state, state, || "other".to_owned())
    };
    assert!(other(&mut scene, ButtonState::Pressed));
    scene.poll();
    assert!(!scene.state.broker_activity);
    assert!(button(&mut scene, Left, Released));
    assert!(other(&mut scene, ButtonState::Released));
    assert!(!button(&mut scene, Left, Pressed));
    assert!(!button(&mut scene, Left, Released));
    assert!(!other(&mut scene, ButtonState::Pressed));
    assert!(!other(&mut scene, ButtonState::Released));
}

#[test]
fn broker_scene_badge_preserves_ordinary_click_after_missing_release() {
    let mut scene = Scene::new();
    scene.grant();
    scene.poll();
    aim(&mut scene, "DP-1");
    assert!(button(&mut scene, Left, Pressed));
    scene.server.suspend_broker(&scene.state);
    scene.poll();
    assert!(!scene.state.broker_activity);
    assert!(!button(&mut scene, Left, Pressed));
    assert!(!button(&mut scene, Left, Released));
    revoked(scene.inspect(scene.scope));
}
