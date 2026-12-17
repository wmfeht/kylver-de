// SPDX-License-Identifier: MIT

use super::*;

fn panicking_panel() -> Box<dyn PanelDriver> {
    let mut spec = SurfaceSpec::launcher(LUAU_PANEL_SURFACE_ID);
    spec.initially_visible = true;
    // Use the real driver: glass is computed inside step_frame before rendering.
    let panel = RunePanelComponent::new(spec, (), |_, _| el())
        .expect("create panic fixture")
        .with_glass_fn(|_, _| panic!("simulated widget render panic"))
        .with_on_key(|_, _, _| panic!("simulated widget key panic"))
        .with_on_command(|_, _, _, _| panic!("simulated widget command panic"));
    Box::new(panel)
}

#[test]
fn host_runtime_isolates_panicking_panel_driver_and_keeps_siblings_alive() {
    let (mut host, records) = new_test_host(DisplayCutouts::empty());

    // Mount a healthy sibling bar and a panicking `luau-panel`.
    let bar_spec = SurfaceSpec::bar("bar:DP-1", BarEdge::Top, 30.0);
    host.mount_panel(build_mock_panel(bar_spec, "Healthy Bar"), None)
        .expect("mount healthy bar");
    host.mount_panel(panicking_panel(), None)
        .expect("mount panicking luau-panel");

    // Stepping frames must catch the `luau-panel` panic, hide it to prevent panic loops,
    // and still commit the healthy bar's frame!
    host.commit_pending_frames();
    assert!(
        !host.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible(),
        "panicking luau-panel must be hidden automatically to avoid panic loops"
    );
    assert!(
        records
            .lock()
            .expect("records lock")
            .commits
            .iter()
            .any(|(id, _)| id == "bar:DP-1"),
        "healthy sibling bar must still commit frames after another panel panics"
    );

    // Sending a shell_command to a panicking panel must return an error reply instead of crashing.
    host.wayland.push_event(WaylandEvent::ShellCommand {
        seq: 42,
        target: LUAU_PANEL_SURFACE_ID.to_owned(),
        action: "boom".to_owned(),
        args_json: String::new(),
    });
    host.process_wayland_events();
    let replies = records.lock().expect("records lock").shell_replies.clone();
    assert!(
        replies
            .iter()
            .any(|(seq, ok, body)| *seq == 42 && !ok && body.contains("panicked")),
        "expected error shell_reply for panicking panel command, got {replies:?}"
    );
}
