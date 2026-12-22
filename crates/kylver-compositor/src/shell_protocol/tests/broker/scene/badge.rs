// SPDX-License-Identifier: MIT

use smithay::backend::input::{ButtonState, InputEvent};
use winit::event::{
    ElementState::{self, Pressed, Released},
    MouseButton::{self, Left, Right},
};

use super::{Scene, revoked};
use crate::backend::nested::{
    NestedEvent, NestedInputAdapter, NestedInputBackend, NestedInputDevice,
};

fn button(scene: &mut Scene, button: MouseButton, transition: ElementState) -> bool {
    let adapter = NestedInputAdapter::new(1920, 1080, false);
    let NestedEvent::Input(input) = adapter.translate_mouse_button(button, transition, 5000) else {
        panic!("expected a pointer button")
    };
    scene.server.intercept_broker_stop(&scene.state, &input)
}

fn aim(scene: &mut Scene, name: &str) {
    let output = scene.state.outputs.output_by_name(name).expect("output");
    let rect = output.logical_rect;
    let badge = scene
        .state
        .broker_badge_rect(output.id, [rect.width, rect.height]);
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

#[test]
fn broker_scene_badge_clears_the_visible_bar_only_on_its_own_output() {
    let mut scene = Scene::new();
    scene.bar.set_geometry(0, 0, 1920, 30);
    scene.pump_bar();
    let primary = scene.state.core.focused_output();
    let other = scene
        .state
        .outputs
        .iter()
        .find(|out| out.id != primary)
        .expect("other")
        .id;
    let badge = |scene: &Scene, id, height| scene.state.broker_badge_rect(id, [1920., height]);
    assert_eq!(badge(&scene, primary, 1080.).y, 38.);
    assert_eq!(badge(&scene, other, 1080.).y, 8.);
    assert_eq!(badge(&scene, primary, 66.).y, 30.);
    let short = badge(&scene, primary, 40.);
    assert!(short.y + short.height <= 40.);
    scene.bar.set_geometry(0, 4, 1920, 48);
    scene.pump_bar();
    assert_eq!(badge(&scene, primary, 1080.).y, 60.);
    scene.bar.set_visible(0);
    scene.pump_bar();
    assert_eq!(badge(&scene, primary, 1080.).y, 8.);
}

#[test]
fn broker_scene_badge_shields_hover_and_revokes_only_on_press() {
    let mut scene = Scene::new();
    scene.bar.set_geometry(0, 0, 1920, 1080);
    scene.pump_bar();
    let peer = {
        scene.grant();
        let peer = scene.inspect(scene.scope);
        assert!(matches!(super::event(&peer), super::Event::Panel(_)));
        peer
    };
    let output = scene
        .state
        .focused_output()
        .expect("focused output")
        .info
        .name
        .clone();
    aim(&mut scene, &output);
    assert!(scene.state.shell_panel_under_pointer().is_some());
    assert!(scene.state.surface_under_pointer().is_none());
    scene.poll();
    assert!(scene.state.broker_activity);
    assert!(button(&mut scene, Left, Pressed));
    revoked(peer);
    scene.poll();
    assert!(scene.state.surface_under_pointer().is_some());
}

#[test]
fn broker_scene_badge_shields_overview_pointer_motion_over_a_bar() {
    use kylver_core::{Action, OverviewItemId};

    let mut scene = Scene::new();
    scene.bar.set_geometry(0, 0, 1920, 1080);
    scene.pump_bar();
    let id = scene.state.core.allocate_window_id();
    scene.state.dispatch(Action::WindowAdded { id });
    scene.state.dispatch(Action::OpenOverview);
    scene.grant();
    scene.poll();
    aim(&mut scene, "DP-1");
    let center = scene.state.pointer_location;
    let state = &mut scene.state;
    assert!(state.core.is_overview_active());
    assert!(state.broker_badge_contains(center));
    let delta = (100.0, 0.0).into();
    state.apply_pointer_motion(center - delta, 10);
    assert!(state.pointer.current_focus().is_some());
    state.apply_relative_pointer_motion(delta, delta, 20, 20_000);
    assert!(state.pointer.current_focus().is_none());
    assert!(state.shell_panel_under_pointer().is_some());

    scene.poll();
    assert!(scene.state.broker_activity);

    let state = &mut scene.state;
    let item = OverviewItemId::Window(id);
    state.dispatch(Action::OverviewHoverItem(Some(item)));
    assert!(state.core.overview().hovered_item.is_some());
    state.apply_pointer_motion(center, 30);
    assert!(state.core.overview().hovered_item.is_none());
    assert!(state.pointer.current_focus().is_none());
}
