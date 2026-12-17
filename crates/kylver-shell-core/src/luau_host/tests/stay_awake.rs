// SPDX-License-Identifier: MIT

//! Exercise initial status, asynchronous service events and clicks against the bundled widget.
use super::*;
use kylver_luau::{MonitorCtx, ViewNode};
use kylver_protocol::ipc::CompositorSnapshot;

const ID: &str = "kylver.stay-awake";

fn publish(hub: &ServiceHub, apps: &[&str]) {
    let wire = json!({ "wayland_inhibitors": apps });
    hub.update_compositor_snapshot(
        serde_json::from_value::<CompositorSnapshot>(wire).expect("snapshot"),
    );
}

#[test]
fn stay_awake_wayland_status_and_events_are_separate_from_idle_policy() {
    let (bridge, hub, _rx) = make_bridge();
    publish(&hub, &["Game"]);
    let status = bridge
        .service_call(ID, ServiceDomain::Idle, "status", Value::Null)
        .expect("status");
    assert_eq!(status["wayland_inhibitors"], json!(["Game"]));
    assert_eq!(status["app_inhibitors"], json!([]));
    assert_eq!(status["active_inhibitors"], 0);
    assert!(!hub.idle().snapshot().is_inhibited());
    let snap = hub.snapshot();
    let event = snapshot_domain_to_json(&snap, ServiceDomain::Idle).expect("idle event");
    assert_eq!(event["wayland_inhibitors"], json!(["Game"]));
    assert!(event.get("windows").is_none());
    let comp = snapshot_domain_to_json(&snap, ServiceDomain::Compositor).expect("compositor");
    assert!(comp.get("wayland_inhibitors").is_none());

    publish(&hub, &["Game"]);
    assert_eq!(snap.slices, hub.snapshot().slices);
    publish(&hub, &[]);
    assert!(
        hub.snapshot()
            .slices
            .changed_slices(&snap.slices)
            .contains(&ServiceSlice::Idle)
    );
}

fn load_widget(bridge: RealHostBridge) -> Arc<Mutex<ExtensionManager>> {
    let bridge = Arc::new(bridge);
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions");
    let mut mgr = ExtensionManager::with_dirs(bridge.clone(), Some(dir), None);
    assert!(mgr.discover_and_load().is_empty());
    let mgr = Arc::new(Mutex::new(mgr));
    bridge.attach_extensions(&mgr);
    mgr
}

fn check_button(mgr: &Mutex<ExtensionManager>, color: &str, manual: bool, tip: &str) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let node = mgr
            .lock()
            .expect("lock")
            .render_bar(ID, &MonitorCtx::default());
        let Some(ViewNode::BarIconButton {
            color: token,
            active,
            props,
            glyph,
            ..
        }) = node
        else {
            panic!("missing static Stay Awake button: {node:?}");
        };
        if props.events.tooltip.as_deref() == Some(tip) || Instant::now() >= deadline {
            assert_eq!(props.events.tooltip.as_deref(), Some(tip));
            assert_eq!(glyph.as_deref(), Some("\u{ef59}"));
            assert_eq!(token.as_deref(), Some(color));
            assert_eq!(active, manual);
            assert_eq!(props.events.on_press.expect("click").handler, "toggle");
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn stay_awake_renders_live_wayland_dbus_and_manual_changes() {
    let (bridge, hub, _rx) = make_bridge();
    hub.idle().set_local_screensaver_owned(true);
    publish(&hub, &["Game"]);
    let mgr = load_widget(bridge);
    let _guard = wire_service_events_to_extensions(&hub, Arc::clone(&mgr), ShellDispatcher::noop());
    let click = || {
        mgr.lock()
            .expect("lock")
            .dispatch_action(ID, "toggle", Value::Null)
            .expect("click")
    };
    let off = "Stay Awake: Off (click to enable)";
    let manual = "Stay Awake: On (Manual)";
    let game = "Idle inhibited by Game";
    check_button(&mgr, "warning", false, game);
    click();
    check_button(&mgr, "warning", true, &format!("{manual} · {game}"));
    click();
    check_button(&mgr, "warning", false, game);

    let iface = hub.idle().screensaver_interface();
    let cookie = iface
        .inhibit_for_owner(":1.5", "mpv", "Video")
        .expect("lease");
    hub.sync_service_snapshots();
    check_button(
        &mgr,
        "warning",
        false,
        "Idle inhibited by mpv (Video), Game",
    );
    publish(&hub, &[]);
    check_button(&mgr, "warning", false, "Idle inhibited by mpv (Video)");
    assert!(iface.uninhibit_for_owner(":1.5", cookie));
    hub.sync_service_snapshots();
    check_button(&mgr, "muted", false, off);
    click();
    check_button(&mgr, "accent", true, manual);
    click();
    check_button(&mgr, "muted", false, off);
    publish(&hub, &["Browser"]);
    check_button(&mgr, "warning", false, "Idle inhibited by Browser");
    publish(&hub, &[]);
    check_button(&mgr, "muted", false, off);
}
