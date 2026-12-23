// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::broker::scene::PanelRouting;
use smithay::{input::pointer::MotionEvent, utils::SERIAL_COUNTER};

use super::*;
use crate::focus::FocusTarget;

impl Scene {
    fn routing(&self) -> Option<PanelRouting> {
        let panel = self
            .state
            .shell
            .panel(kylver_gpu::PanelId(self.scope.panel.get()))?;
        self.state.panel_routing(panel)
    }

    pub(super) fn set_keyboard(&mut self, target: Option<FocusTarget>) {
        let keyboard = self.state.keyboard.clone();
        keyboard.set_focus(&mut self.state, target, SERIAL_COUNTER.next_serial());
    }

    pub(super) fn set_pointer(&mut self, target: Option<FocusTarget>) {
        let pointer = self.state.pointer.clone();
        pointer.motion(
            &mut self.state,
            target.map(|target| (target, (12., 34.).into())),
            &MotionEvent {
                location: (20., 40.).into(),
                serial: SERIAL_COUNTER.next_serial(),
                time: 10,
            },
        );
        pointer.frame(&mut self.state);
    }
}

#[test]
fn broker_scene_matches_keyboard_and_pointer_by_surface_even_for_duplicate_keys() {
    let mut scene = Scene::new();
    let other = mount_panel(
        &scene.shell.2,
        &scene.shell.1.handle(),
        "other",
        PanelRole::Bar,
        PanelLayer::Bar,
    );
    other.set_visible(1);
    scene.pump_bar();
    let other = scene
        .state
        .shell
        .panels()
        .find(|p| p.panel_key == "other")
        .expect("second panel");
    let second = FocusTarget::ShellPanel(other.surface.clone());
    let first = FocusTarget::ShellPanel(scene.panel_mut().surface.clone());
    scene.panel_mut().panel_key = "other".to_owned();
    scene.set_keyboard(Some(first.clone()));
    scene.set_pointer(Some(second.clone()));
    scene.grant();
    let peer = scene.inspect(scene.scope);
    let Event::Panel(panel) = event(&peer) else {
        panic!("no scene")
    };
    assert_eq!(
        panel.routing,
        PanelRouting {
            keyboard_owner: true,
            ..Default::default()
        }
    );
    scene.set_keyboard(Some(second));
    scene.set_pointer(Some(first));
    scene.poll();
    revoked(peer);
    assert_eq!(
        scene.routing(),
        Some(PanelRouting {
            pointer_target: true,
            ..Default::default()
        })
    );
}

#[test]
fn broker_scene_only_the_frontmost_modal_is_the_scoped_blocker() {
    use kylver_protocol::wayland::server::kylver_shell_manager_v1::PanelRole as Role;
    let mut scene = Scene::new();
    scene.panel_mut().role = Role::Modal;
    assert!(scene.routing().expect("modal").blocking_modal);
    let front = mount_panel(
        &scene.shell.2,
        &scene.shell.1.handle(),
        "luau-modal",
        PanelRole::Modal,
        PanelLayer::Overlay,
    );
    front.set_visible(1);
    scene.pump_bar();
    assert!(!scene.routing().expect("obscured modal").blocking_modal);
    front.set_protected(1);
    scene.pump_bar();
    assert!(scene.routing().is_none());
}

#[test]
fn broker_scene_overview_overrides_seat_focus_and_lock_hides_routing() {
    let mut scene = Scene::new();
    scene.state.dispatch(Action::OpenOverview);
    assert!(scene.state.core.is_overview_active());
    let bar = FocusTarget::ShellPanel(scene.panel_mut().surface.clone());
    scene.set_keyboard(Some(bar.clone()));
    scene.set_pointer(Some(bar));
    scene.state.pointer_location = (600., 400.).into();
    assert_eq!(scene.routing(), Some(PanelRouting::default()));
    scene.state.dispatch(Action::LockSession);
    assert!(scene.routing().is_none());
}

#[test]
fn broker_scene_refuses_a_surface_claimed_by_multiple_panels() {
    let mut scene = Scene::new();
    let _other = mount_panel(
        &scene.shell.2,
        &scene.shell.1.handle(),
        "other",
        PanelRole::Bar,
        PanelLayer::Bar,
    );
    scene.pump_bar();
    let surface = scene
        .state
        .shell
        .panels()
        .find(|p| p.panel_key == "other")
        .expect("other panel")
        .surface
        .clone();
    scene.panel_mut().surface = surface.clone();
    scene.set_keyboard(Some(FocusTarget::ShellPanel(surface)));
    scene.grant();
    revoked(scene.inspect(scene.scope));
}
