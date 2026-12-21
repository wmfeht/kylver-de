// SPDX-License-Identifier: MIT

use super::*;

fn write_layout_listener(tmp: &TempDir) {
    let ext_dir = tmp.path().join("test.kbd_events");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.kbd_events"
name = "Keyboard Layout Events"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["compositor", "ipc"]
"#,
    )
    .expect("manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local M = {}
function M.init()
    shell.compositor.on_change()
    shell.compositor.on_event("keyboard_layout_changed")
    return {
        comp_events = 0,
        kbd_events = 0,
        last_code = "",
        last_index = -1,
        layout_count = 0,
    }
end
function M.on_event(state, topic, payload)
    if topic == "compositor.changed" then
        state.comp_events += 1
        return true
    elseif topic == "compositor.keyboard_layout_changed" then
        state.kbd_events += 1
        state.last_code = payload.active_short_code or ""
        state.last_index = payload.active_index or -1
        state.layout_count = if payload.layouts then #payload.layouts else 0
        return true
    end
    return false
end
function M.on_ipc(state, action, _args)
    if action == "stats" then
        return {
            comp_events = state.comp_events,
            kbd_events = state.kbd_events,
            last_code = state.last_code,
            last_index = state.last_index,
            layout_count = state.layout_count,
        }
    end
    return nil
end
return M
"#,
    )
    .expect("script");
}

fn check_german_layout(stats2: &Value) {
    assert_eq!(stats2["last_code"], json!("DE"));
    assert_eq!(stats2["last_index"], json!(1));
    assert_eq!(stats2["layout_count"], json!(2));
}

fn seed_layouts(hub: &ServiceHub) -> (CompositorSnapshot, [XkbLayoutEntry; 3]) {
    let us = XkbLayoutEntry {
        index: 0,
        code: "us".to_owned(),
        variant: String::new(),
        name: "English (US)".to_owned(),
        short_code: "US".to_owned(),
    };
    let de = XkbLayoutEntry {
        index: 1,
        code: "de".to_owned(),
        variant: String::new(),
        name: "German".to_owned(),
        short_code: "DE".to_owned(),
    };
    let jp = XkbLayoutEntry {
        index: 2,
        code: "jp".to_owned(),
        variant: String::new(),
        name: "Japanese".to_owned(),
        short_code: "JP".to_owned(),
    };

    let comp = CompositorSnapshot {
        outputs: vec![kylver_protocol::ipc::OutputSummary {
            name: "DP-1".to_owned(),
            focused: true,
            active_workspace: 1,
            ..kylver_protocol::ipc::OutputSummary::default()
        }],
        input: InputSnapshot {
            keyboard: KeyboardLayoutSnapshot {
                active_index: 0,
                active_name: "English (US)".to_owned(),
                active_short_code: "US".to_owned(),
                layouts: vec![us.clone(), de.clone()],
                ..KeyboardLayoutSnapshot::default()
            },
            ..InputSnapshot::default()
        },
        ..CompositorSnapshot::default()
    };
    hub.update_compositor_snapshot(comp.clone());
    (comp, [us, de, jp])
}

use kylver_protocol::ipc::{CompositorSnapshot, InputSnapshot, XkbLayoutEntry};

#[test]
fn compositor_keyboard_layout_changed_event_fires_only_on_layout_changes() {
    let (bridge, hub, _rx) = make_bridge();
    let (mut comp, [us, de, jp]) = seed_layouts(&hub);

    let tmp = TempDir::new().expect("tempdir");
    write_layout_listener(&tmp);

    let bridge_arc = Arc::new(bridge);
    let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
        Arc::clone(&bridge_arc) as Arc<dyn HostBridge>,
        Some(tmp.path().to_path_buf()),
        None,
    )));
    bridge_arc.attach_extensions(&ext_mgr);
    {
        let mut mgr = ext_mgr.lock().expect("ext lock");
        assert!(mgr.discover_and_load().is_empty());
    }

    let guard =
        wire_service_events_to_extensions(&hub, Arc::clone(&ext_mgr), ShellDispatcher::noop());

    let wait_stats = |expected_comp: i64, expected_kbd: i64| -> Value {
        for _ in 0..50 {
            let stats = {
                let mut mgr = ext_mgr.lock().expect("ext lock");
                mgr.on_ipc("test.kbd_events", "stats", Vec::new())
                    .expect("stats")
            };
            if stats["comp_events"].as_i64() == Some(expected_comp)
                && stats["kbd_events"].as_i64() == Some(expected_kbd)
            {
                return stats;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut mgr = ext_mgr.lock().expect("ext lock");
        mgr.on_ipc("test.kbd_events", "stats", Vec::new())
            .expect("stats")
    };

    // 1. Unrelated workspace/repeat update must NOT emit compositor.keyboard_layout_changed.
    comp.outputs[0].active_workspace = 2;
    comp.input.keyboard.repeat_rate = 45;
    hub.update_compositor_snapshot(comp.clone());
    let stats1 = wait_stats(1, 0);
    assert_eq!(stats1["comp_events"], json!(1));
    assert_eq!(stats1["kbd_events"], json!(0));

    // 2. Switching active layout (US -> DE) emits compositor.keyboard_layout_changed once.
    comp.input.keyboard.active_index = 1;
    comp.input.keyboard.active_name = "German".to_owned();
    comp.input.keyboard.active_short_code = "DE".to_owned();
    hub.update_compositor_snapshot(comp.clone());
    let stats2 = wait_stats(2, 1);
    assert_eq!(stats2["comp_events"], json!(2));
    assert_eq!(stats2["kbd_events"], json!(1));
    check_german_layout(&stats2);

    // 3. Another unrelated update (workspace 2 -> 3) must NOT re-emit layout event.
    comp.outputs[0].active_workspace = 3;
    hub.update_compositor_snapshot(comp.clone());
    let stats3 = wait_stats(3, 1);
    assert_eq!(stats3["comp_events"], json!(3));
    assert_eq!(stats3["kbd_events"], json!(1));

    // 4. Changing configured layouts vector emits compositor.keyboard_layout_changed again.
    comp.input.keyboard.layouts = vec![us, de, jp];
    hub.update_compositor_snapshot(comp);
    let stats4 = wait_stats(4, 2);
    assert_eq!(stats4["comp_events"], json!(4));
    assert_eq!(stats4["kbd_events"], json!(2));
    assert_eq!(stats4["layout_count"], json!(3));

    drop(guard);
    hub.stop();
}
