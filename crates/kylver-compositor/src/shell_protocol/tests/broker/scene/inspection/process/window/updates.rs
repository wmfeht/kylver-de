// SPDX-License-Identifier: MIT

use super::*;

fn receive(scene: &mut Scene, cli: &mut Cli, id: u32) -> Value {
    let deadline = Instant::now() + TIMEOUT;
    let timeout = Timespec::try_from(Duration::from_millis(2)).expect("poll interval");
    loop {
        scene.poll();
        if poll(
            &mut [PollFd::new(cli.stream.get_ref(), PollFlags::IN)],
            Some(&timeout),
        )
        .expect("CLI poll")
            != 0
        {
            return cli.receive(&json!(id));
        }
        assert!(Instant::now() < deadline, "no window reply for {id}");
    }
}

impl Prompt {
    pub(super) fn since(&mut self, id: u32, previous: &Value) -> Value {
        let surface = previous["surface"].as_str().expect("surface");
        let mut query = snapshot(id, surface);
        query["changes_since"] = previous["cursor"].clone();
        self.cli.send(&query);
        receive(&mut self.demo.scene, &mut self.cli, id)
    }

    fn assert_revoked(&mut self, first: &Value) {
        self.demo.scene.poll();
        assert!(!self.demo.scene.state.broker_activity);
        refused(&self.since(7, first));
        self.cli.denied(snapshot(8, UPDATES));
    }

    fn float(&mut self) {
        let scene = &mut self.demo.scene;
        scene.state.dispatch(Action::ToggleFloating {
            id: self.app.window_id,
        });
        settle(scene);
        assert_eq!(scene.state.core.focused_window(), Some(self.app.window_id));
        scene.poll();
    }
}

pub(super) fn assert_fresh(previous: &Value, changed: &Value) {
    assert_eq!(changed["ok"], true, "{changed}");
    assert_eq!(changed["surface"], previous["surface"]);
    assert!(changed["window"].is_string());
    assert_ne!(changed["window"], previous["window"]);
    assert_eq!(changed["focused_window"], changed["window"]);
    assert!(
        changed["cursor"].as_u64().expect("new cursor")
            > previous["cursor"].as_u64().expect("old cursor")
    );
    let text = changed.to_string();
    for secret in [
        "Secret title",
        "fixture.private",
        "app_id",
        "window_id",
        "grant",
    ] {
        assert!(!text.contains(secret), "{changed}");
    }
}

fn assert_unchanged(previous: &Value, reply: &Value) {
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["unchanged"], true);
    assert_eq!(reply["cursor"], previous["cursor"]);
    assert_eq!(reply["surface"], previous["surface"]);
    assert!(reply.get("window").is_none());
}

#[test]
#[ignore = "run mise run test-panel-inspection to build the matching CLI and broker"]
fn panel_process_window_updates_require_the_new_shell_event() {
    let mut prompt = Prompt::open();
    prompt.demo.show();
    answer(&mut prompt.decision, false);
    prompt.demo.scene.poll();
    refused(&prompt.cli.receive(&json!(2)));
    prompt.demo.hide();
    let mut cli = connect(prompt.dir.path());
    cli.send(&snapshot(2, UPDATES));
    let scene = &mut prompt.demo.scene;
    refused(&receive(scene, &mut cli, 2));
    scene.pump_bar();
    assert!(scene.shell.2.window_consents.is_empty());
    assert!(scene.shell.2.window_updates_consents.is_empty());
    assert!(!scene.state.broker_activity);

    prompt.cli = connect(prompt.dir.path());
    prompt.cli.send(&snapshot(2, FIXED));
    prompt.decision = wait_for_prompt(scene, &prompt.cli, FIXED);
    prompt.approve();
}

#[test]
#[ignore = "run mise run test-panel-inspection to build the matching CLI and broker"]
fn panel_process_window_updates_follow_geometry_only_with_explicit_approval() {
    let mut fixed = Prompt::open_for(16, FIXED);
    let initial = fixed.approve();
    fixed.cli.denied(snapshot(3, UPDATES));
    fixed.float();
    fixed.assert_revoked(&initial);

    let mut prompt = Prompt::open_for(16, UPDATES);
    let first = prompt.approve();
    prompt.cli.denied(snapshot(9, FIXED));
    assert_unchanged(&first, &prompt.since(3, &first));
    prompt.float();
    let next = prompt.since(4, &first);
    assert_fresh(&first, &next);
    let [window] = prompt
        .demo
        .scene
        .state
        .window_summaries()
        .try_into()
        .expect("one focused window");
    assert!(window.focused && window.floating);
    assert_eq!(next["bounds_logical"], json!(window.geometry));
    assert_ne!(next["bounds_logical"], first["bounds_logical"]);
    let stale = prompt.since(5, &first);
    assert_eq!(stale["error"]["code"], "cursor_expired");
    assert!(stale.get("window").is_none());
    assert_unchanged(&next, &prompt.since(6, &next));
    prompt.demo.stop();
    prompt.assert_revoked(&next);
}

#[test]
#[ignore = "run mise run test-panel-inspection to build the matching CLI and broker"]
fn panel_process_window_updates_end_on_lock_or_focus_replacement_even_if_restored() {
    for restore in [false, true] {
        let mut prompt = Prompt::open_for(16, UPDATES);
        let first = prompt.approve();
        let replacement = focus_app(&mut prompt.demo.scene);
        assert_ne!(replacement.window_id, prompt.app.window_id);
        if restore {
            prompt.demo.scene.state.dispatch(Action::FocusWindow {
                id: prompt.app.window_id,
            });
            assert_eq!(
                prompt.demo.scene.state.core.focused_window(),
                Some(prompt.app.window_id)
            );
        }
        prompt.assert_revoked(&first);
    }
    let mut prompt = Prompt::open_for(16, UPDATES);
    let first = prompt.approve();
    prompt.demo.scene.state.dispatch(Action::LockSession);
    prompt.assert_revoked(&first);
}
