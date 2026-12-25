// SPDX-License-Identifier: MIT

use super::*;
use kylver_compositor::backend::headless::Relocation::{Output, Workspace};
use kylver_protocol::ipc::{CompositorSnapshot, WindowSummary};

fn window(scene: &CompositorSnapshot, id: WindowId) -> &WindowSummary {
    scene
        .windows
        .iter()
        .find(|w| w.id == id.0)
        .expect("mapped window")
}

#[test]
fn relocate_explicit_fixture_preserves_focused_neighbor_and_source_output() {
    let harness = TestHarness::start_virtual(Size::new(1000, 600));
    let handle = &harness.handle;
    let mut session = harness.connect();
    let first = session.map(1);
    first.toplevel.set_app_id("org.kylver.Fixture1".to_owned());
    first.surface.commit();
    let second = session.map(2);
    session.sync("map both");
    harness.add_dp2(120, "second output");
    let read = || handle.compositor_snapshot().expect("snapshot");
    assert!(read().windows.iter().all(|w| w.settling));
    handle.advance_animations(1500).expect("settle");
    let before = read();
    let target = before
        .windows
        .iter()
        .find(|w| w.app_id == "org.kylver.Fixture1")
        .expect("fixture");
    assert!(!target.focused);
    let id = WindowId(target.id);
    let revision = before.structural_revision;
    let relocate = |id, rev, dest, dry| {
        handle
            .relocate_window(id, rev, dest, dry)
            .expect("relocate")
    };
    let neighbor = before.windows.iter().find(|w| w.focused).expect("focused");
    assert!(!relocate(
        WindowId(neighbor.id),
        revision,
        Workspace(2),
        false
    ));
    assert!(!relocate(WindowId(u64::MAX), revision, Workspace(2), false));
    for dest in [Workspace(0), Workspace(65536), Output("missing".to_owned())] {
        assert!(!relocate(id, revision, dest, false));
    }
    assert!(relocate(id, revision, Workspace(2), true));
    assert_eq!(read().windows, before.windows);
    assert!(relocate(id, revision, Workspace(2), false));
    let hidden = read();
    let moved = window(&hidden, id);
    assert_eq!(moved.workspace_id, 2);
    assert_eq!(moved.output_name, target.output_name);
    assert!(!relocate(id, revision, Workspace(3), false));
    let output = || Output("DP-2".to_owned());
    assert!(relocate(id, hidden.structural_revision, output(), true));
    assert!(relocate(id, hidden.structural_revision, output(), false));
    handle.advance_animations(1500).expect("settle transfer");
    let transferred = read();
    let moved = window(&transferred, id);
    assert_eq!(moved.output_name, "DP-2");
    assert_eq!(moved.workspace_id, 1);
    assert_eq!(transferred.focused_window_id, Some(neighbor.id));
    assert_eq!(moved.visual_bounds_logical, moved.desired_bounds_logical);
    assert!(!moved.settling);
    assert!(!transferred.settling);
    assert!(relocate(
        id,
        transferred.structural_revision,
        Workspace(3),
        false
    ));
    let final_scene = read();
    let moved = window(&final_scene, id);
    assert_eq!(moved.output_name, "DP-2");
    assert_eq!(moved.workspace_id, 3);
    let other = window(&final_scene, WindowId(neighbor.id));
    assert_eq!(other.output_name, neighbor.output_name);
    assert_eq!(other.workspace_id, neighbor.workspace_id);
    first.destroy();
    second.destroy();
    session.try_roundtrip();
    harness.handle.stop().expect("stop");
}

#[test]
fn relocate_rejects_realtime_host() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let mut session = harness.connect();
    let first = session.map(1);
    first.toplevel.set_app_id("org.kylver.Fixture1".to_owned());
    first.surface.commit();
    session.sync("map fixture");
    let scene = harness.handle.compositor_snapshot().expect("snapshot");
    assert!(
        !harness
            .handle
            .relocate_window(
                WindowId(scene.windows[0].id),
                scene.structural_revision,
                Workspace(2),
                false,
            )
            .expect("relocate")
    );
    first.destroy();
    session.try_roundtrip();
    harness.handle.stop().expect("stop");
}
