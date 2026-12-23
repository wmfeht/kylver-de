// SPDX-License-Identifier: MIT

use super::*;

fn snapshot_cursor(cli: &mut Cli, surface: &str) -> u64 {
    let old = cli.request(json!({"id":3,"op":"desktop.snapshot","scope":surface}));
    old["cursor"].as_u64().expect("initial snapshot cursor")
}

fn begin_refresh(demo: &mut Inspection, seq: u32) -> UnixDatagram {
    demo.scene.commit_bar(seq);
    demo.scene.poll();
    demo.scene.pump_bar();
    let [(id, reply)] = std::mem::take(&mut demo.scene.shell.2.observations)
        .try_into()
        .expect("one fresh observation");
    assert_eq!(id, demo.scene.bar_surface_id);
    UnixDatagram::from(reply)
}

fn finish_refresh(demo: &mut Inspection, socket: &UnixDatagram, seq: u32) {
    demo.scene.commit_bar(seq);
    let mut tree = demo.scene.tree(seq);
    tree.semantic_revision = u64::from(seq);
    tree.nodes = vec![button("Updated panel")];
    socket.send(&observation::encode(&tree)).expect("new tree");
    demo.scene.poll();
}

fn wait_through_refresh(cli: &mut Cli, demo: &mut Inspection, surface: &str) -> Value {
    cli.send(&json!({"id":4,"op":"ui.wait","until":{"surface":surface,"stable_ms":300}}));
    cli.pending();
    let socket = begin_refresh(demo, 4);
    cli.pending();
    let changed = Instant::now();
    finish_refresh(demo, &socket, 5);
    let stable = cli.receive(&json!(4));
    assert_eq!(stable["ok"], true, "{stable}");
    assert_eq!(stable["stable_ms"], 300);
    assert!(changed.elapsed() >= Duration::from_millis(295));
    stable
}

#[test]
#[ignore = "run mise run test-panel-inspection to build the matching CLI and broker"]
fn panel_process_wait_restarts_on_bar_change_and_stop_blocks_refresh() {
    with_approved_bar(|cli, demo, first| {
        let surface = first["surface"].as_str().expect("surface");
        let cursor = snapshot_cursor(cli, surface);
        let stable = wait_through_refresh(cli, demo, surface);
        assert_ne!(stable["frame_id"], first["frame_id"]);
        let changed = cli.request(json!({
            "id":5,"op":"desktop.snapshot","scope":surface,"changes_since":cursor
        }));
        assert_ne!(changed["cursor"].as_u64().expect("new cursor"), cursor);
        assert_eq!(changed["bounds_logical"], json!([12, 34, 320, 30]));
        let same = cli.request(json!({
            "id":6,"op":"desktop.snapshot","scope":surface,"changes_since":changed["cursor"]
        }));
        assert_eq!(same["unchanged"], true);
        assert_eq!(same["cursor"], changed["cursor"]);
        let found = cli.request(json!({
            "id":7,"op":"ui.find","within":{"surface":surface},"role":"button","name":"Updated panel"
        }));
        let view = cli.request(json!({"id":8,"op":"ui.inspect","scope":surface}));
        let control = &view["controls"][0];
        assert_eq!(control["name"], "Updated panel");
        assert_eq!(control["actions"], json!([]));
        assert!(control["ref"].is_string());
        assert_ne!(control["ref"], first["controls"][0]["ref"]);
        assert_eq!(found["ref"], control["ref"]);
        for reply in [&stable, &changed, &same, &found, &view] {
            assert_eq!(reply["ok"], true, "{reply}");
            assert_eq!(reply["surface"], surface);
            assert_eq!(reply["frame_id"], stable["frame_id"]);
            assert_eq!(reply["semantic_revision"], 5);
        }
        let _pending = begin_refresh(demo, 6);
        cli.send(&json!({"id":9,"op":"ui.inspect","scope":surface}));
        cli.pending();
        demo.stop();
        refused(&cli.receive(&json!(9)));
        demo.scene.poll();
        assert!(!demo.scene.state.broker_activity);
    });
}

#[test]
#[ignore = "run mise run test-panel-inspection to build the matching CLI and broker"]
fn panel_process_snapshot_history_counts_updates_between_queries() {
    with_approved_bar(|cli, demo, first| {
        let surface = first["surface"].as_str().expect("surface");
        let cursor = snapshot_cursor(cli, surface);
        let mut delta = json!({
            "id":4,"op":"desktop.snapshot","scope":surface,"changes_since":cursor
        });
        for seq in [4, 6, 8] {
            let socket = begin_refresh(demo, seq);
            finish_refresh(demo, &socket, seq + 1);
        }
        let latest = cli.request(delta.clone());
        assert_eq!(latest["ok"], true, "{latest}");
        assert_eq!(latest["semantic_revision"], 9);
        let socket = begin_refresh(demo, 10);
        finish_refresh(demo, &socket, 11);
        delta["id"] = json!(5);
        let expired = cli.request(delta);
        assert_eq!(expired["ok"], false);
        assert_eq!(expired["error"]["code"], "cursor_expired");
        assert!(expired.get("frame_id").is_none());
        let fresh = cli.request(json!({"id":6,"op":"desktop.snapshot","scope":surface}));
        assert_eq!(fresh["ok"], true, "{fresh}");
        assert_eq!(fresh["semantic_revision"], 11);
    });
}
