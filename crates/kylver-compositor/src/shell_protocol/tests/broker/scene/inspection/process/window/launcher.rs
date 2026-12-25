// SPDX-License-Identifier: MIT

use super::*;
use crate::focus::FocusTarget;
use kylver_protocol::wayland::client::kylver_shell_manager_v1::KeyboardInteractivity;

const LAUNCHER: &str = "private-launcher";

impl Prompt {
    fn reapprove(&mut self, previous: &str) -> Value {
        self.cli = connect(self.dir.path());
        self.cli.send(&snapshot(2, "focused_window"));
        self.decision = wait_for_prompt(&mut self.demo.scene, &self.cli, FIXED);
        let reply = self.approve();
        assert_ne!(reply["surface"], previous);
        self.cli.denied(snapshot(3, previous));
        reply
    }

    fn check_keyboard(&self, launcher_visible: bool) {
        let state = &self.demo.scene.state;
        let id = self.app.window_id;
        assert_eq!(state.core.focused_window(), Some(id));
        let expected = if launcher_visible {
            let launcher = state
                .shell
                .panels()
                .find(|p| p.panel_key == LAUNCHER)
                .expect("launcher");
            FocusTarget::ShellPanel(launcher.surface.clone())
        } else {
            FocusTarget::Wayland(state.windows[&id].wl_surface().expect("app surface"))
        };
        assert_eq!(state.keyboard.current_focus(), Some(expected));
    }

    fn check_routing<'a>(&self, reply: &'a Value, launcher_visible: bool) -> &'a str {
        self.check_keyboard(launcher_visible);
        let window = reply["window"].as_str().expect("opaque window");
        let surface = reply["surface"].as_str().expect("opaque surface");
        assert_eq!(reply["focused_window"], window);
        assert!(!reply.to_string().contains(LAUNCHER));
        assert_eq!(reply.get("selected_item"), Some(&Value::Null));
        let expected = if launcher_visible {
            Value::Null
        } else {
            json!({"kind":"window","ref":window,"surface":surface})
        };
        assert_eq!(reply.get("keyboard_owner"), Some(&expected));
        surface
    }

    fn set_launcher_visible(
        &mut self,
        launcher: &KylverShellPanelV1,
        visible: bool,
        surface: &str,
    ) {
        launcher.set_visible(u32::from(visible));
        let scene = &mut self.demo.scene;
        scene.pump_bar();
        scene.poll();
        assert!(!scene.state.broker_activity);
        self.check_keyboard(visible);
        self.cli.denied(snapshot(4, surface));
        self.cli.denied(snapshot(5, "focused_window"));
    }
}

fn mount_launcher(prompt: &Prompt) -> KylverShellPanelV1 {
    let (_, queue, client) = &prompt.demo.scene.shell;
    let launcher = mount_panel(
        client,
        &queue.handle(),
        LAUNCHER,
        PanelRole::Launcher,
        PanelLayer::Overlay,
    );
    launcher.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    prompt
        .demo
        .modal
        .set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    launcher
}

#[test]
#[ignore = "run mise run test-panel-inspection to build the matching CLI and broker"]
fn panel_process_window_launcher_takes_and_restores_keyboard_with_fresh_consent() {
    let mut prompt = Prompt::open();
    let launcher = mount_launcher(&prompt);
    let initial = prompt.approve();
    let first = prompt.check_routing(&initial, false);

    prompt.set_launcher_visible(&launcher, true, first);
    let overlaid = prompt.reapprove(first);
    let second = prompt.check_routing(&overlaid, true);

    prompt.set_launcher_visible(&launcher, false, second);
    prompt.cli.denied(snapshot(6, first));
    let restored = prompt.reapprove(second);
    prompt.check_routing(&restored, false);
    prompt.cli.denied(snapshot(7, first));
}

#[test]
#[ignore = "run mise run test-panel-inspection to build the matching CLI and broker"]
fn panel_process_window_updates_track_launcher_routing_within_one_budget() {
    let mut prompt = Prompt::open_for(16, UPDATES);
    let launcher = mount_launcher(&prompt);
    let mut last = prompt.approve();
    prompt.check_routing(&last, false);
    for id in 3..=9 {
        let visible = id % 2 == 1;
        launcher.set_visible(u32::from(visible));
        prompt.demo.scene.pump_bar();
        let reply = prompt.since(id, &last);
        updates::assert_fresh(&last, &reply);
        prompt.check_routing(&reply, visible);
        last = reply;
    }
    refused(&prompt.since(10, &last));
    prompt.demo.scene.poll();
    assert!(!prompt.demo.scene.state.broker_activity);
}
