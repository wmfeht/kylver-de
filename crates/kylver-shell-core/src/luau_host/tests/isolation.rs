// SPDX-License-Identifier: MIT

use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

#[derive(Clone)]
struct BlockingServiceBridge {
    inner: Arc<RealHostBridge>,
    block_slow: Arc<AtomicBool>,
    entered: Arc<Mutex<Option<mpsc::Sender<()>>>>,
    release: Arc<Mutex<Option<mpsc::Receiver<()>>>>,
}

impl HostBridge for BlockingServiceBridge {
    fn compositor_call(
        &self,
        ext_id: &str,
        method: &str,
        params: Value,
    ) -> kylver_luau::HostResult<Value> {
        if ext_id == "test.slow" && self.block_slow.load(Ordering::Acquire) {
            if let Some(tx) = self.entered.lock().expect("entered").take() {
                let _ = tx.send(());
            }
            if let Some(rx) = self.release.lock().expect("release").take() {
                let _ = rx.recv_timeout(Duration::from_secs(5));
            }
        }
        self.inner.compositor_call(ext_id, method, params)
    }
}

#[test]
fn try_block_on_times_out_stalled_futures_by_default() {
    let (bridge, hub, _rx) = make_bridge();
    // Override with short timeout helper check to keep unit test fast while proving try_block_on
    // routes through timeout enforcement.
    let err = bridge
        .try_block_on_timeout(Duration::from_millis(25), "test.hang", async {
            std::future::pending::<()>().await;
        })
        .expect_err("pending future must time out");
    assert!(err.to_string().contains("timed out"), "got {err}");
    hub.stop();
}

#[test]
fn service_events_isolate_stalled_widget_from_healthy_sibling() {
    let tmp = TempDir::new().expect("tempdir");
    let slow_dir = tmp.path().join("slow");
    let fast_dir = tmp.path().join("fast");
    std::fs::create_dir_all(&slow_dir).expect("mkdir slow");
    std::fs::create_dir_all(&fast_dir).expect("mkdir fast");

    std::fs::write(
        slow_dir.join("manifest.toml"),
        r#"
id = "test.slow"
name = "Slow"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["compositor"]
"#,
    )
    .expect("write slow manifest");
    std::fs::write(
        slow_dir.join("init.luau"),
        r#"
local M = {}
function M.init()
    shell.compositor.on_change()
    return { count = 0 }
end
function M.on_event(state, topic)
    if topic == "compositor.changed" then
        pcall(shell.compositor.workspaces)
        state.count += 1
        return true
    end
    return false
end
function M.render_bar(state)
    return ui.text("slow:" .. tostring(state.count))
end
return M
"#,
    )
    .expect("write slow script");

    std::fs::write(
        fast_dir.join("manifest.toml"),
        r#"
id = "test.fast"
name = "Fast"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["compositor"]
"#,
    )
    .expect("write fast manifest");
    std::fs::write(
        fast_dir.join("init.luau"),
        r#"
local M = {}
function M.init()
    shell.compositor.on_change()
    return { count = 0 }
end
function M.on_event(state, topic)
    if topic == "compositor.changed" then
        state.count += 1
        return true
    end
    return false
end
function M.render_bar(state)
    return ui.text("fast:" .. tostring(state.count))
end
return M
"#,
    )
    .expect("write fast script");

    let (raw_bridge, hub, _rx) = make_bridge();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let bridge = Arc::new(BlockingServiceBridge {
        inner: Arc::new(raw_bridge),
        block_slow: Arc::new(AtomicBool::new(true)),
        entered: Arc::new(Mutex::new(Some(entered_tx))),
        release: Arc::new(Mutex::new(Some(release_rx))),
    });

    let mut mgr = ExtensionManager::with_dirs(bridge.clone(), Some(tmp.path().to_path_buf()), None);
    let errs = mgr.discover_and_load();
    assert!(errs.is_empty(), "unexpected load errors: {errs:?}");
    let ext_arc = Arc::new(Mutex::new(mgr));
    let _guard =
        wire_service_events_to_extensions(&hub, Arc::clone(&ext_arc), ShellDispatcher::noop());

    // Emit compositor change: slow widget blocks inside host call, fast sibling must still update!
    hub.update_compositor_snapshot(kylver_protocol::ipc::CompositorSnapshot::default());
    entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("slow widget entered blocking host call");

    let fast_handle = ext_arc
        .lock()
        .expect("outer lock must stay unblocked")
        .extension_handle("test.fast")
        .expect("fast handle");

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut fast_updated = false;
    while Instant::now() < deadline {
        if let Some(kylver_luau::ViewNode::Text { text, .. }) =
            fast_handle.render_bar(&kylver_luau::MonitorCtx::default())
            && text == "fast:1"
        {
            fast_updated = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        fast_updated,
        "healthy sibling widget must update while slow widget is stalled in on_event"
    );

    bridge.block_slow.store(false, Ordering::Release);
    let _ = release_tx.send(());
    hub.stop();
}

#[test]
fn config_update_while_busy_is_applied_after_worker_finishes() {
    let tmp = TempDir::new().expect("tempdir");
    let slow_dir = tmp.path().join("slow_cfg");
    std::fs::create_dir_all(&slow_dir).expect("mkdir slow_cfg");
    std::fs::write(
        slow_dir.join("manifest.toml"),
        r#"
id = "test.slow"
name = "Slow Config"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["compositor"]
"#,
    )
    .expect("manifest");
    std::fs::write(
        slow_dir.join("init.luau"),
        r#"
local M = {}
function M.init()
    shell.compositor.on_change()
    return { label = "initial" }
end
function M.on_event(state, topic)
    if topic == "compositor.changed" then
        pcall(shell.compositor.workspaces)
        return true
    end
    return false
end
function M.on_config_changed(state, cfg)
    if cfg and cfg.label then
        state.label = cfg.label
    end
end
function M.render_bar(state)
    return ui.text(state.label)
end
return M
"#,
    )
    .expect("script");

    let (raw_bridge, hub, _rx) = make_bridge();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let bridge = Arc::new(BlockingServiceBridge {
        inner: Arc::new(raw_bridge),
        block_slow: Arc::new(AtomicBool::new(true)),
        entered: Arc::new(Mutex::new(Some(entered_tx))),
        release: Arc::new(Mutex::new(Some(release_rx))),
    });

    let mut mgr = ExtensionManager::with_dirs(bridge.clone(), Some(tmp.path().to_path_buf()), None);
    assert!(mgr.discover_and_load().is_empty());
    let ext_arc = Arc::new(Mutex::new(mgr));
    let _guard =
        wire_service_events_to_extensions(&hub, Arc::clone(&ext_arc), ShellDispatcher::noop());

    hub.update_compositor_snapshot(kylver_protocol::ipc::CompositorSnapshot::default());
    entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("slow widget entered gate");

    let handle = ext_arc
        .lock()
        .expect("outer lock")
        .extension_handle("test.slow")
        .expect("handle");

    // Queue two shell.toml config updates while the widget is busy (latest-wins).
    hub.update_config(|cfg| {
        let _ = cfg
            .extensions
            .set_extension_setting("test.slow", "label", json!("v1"));
    })
    .expect("update config v1");
    hub.update_config(|cfg| {
        let _ = cfg
            .extensions
            .set_extension_setting("test.slow", "label", json!("v2"));
    })
    .expect("update config v2");

    let queue_deadline = Instant::now() + Duration::from_secs(2);
    while !handle.has_pending_config() && Instant::now() < queue_deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        handle.has_pending_config(),
        "config update arriving while busy must be stored in pending_config"
    );

    bridge.block_slow.store(false, Ordering::Release);
    let _ = release_tx.send(());

    let apply_deadline = Instant::now() + Duration::from_secs(2);
    let mut saw_v2 = false;
    while Instant::now() < apply_deadline {
        if !handle.is_in_flight()
            && !handle.has_pending_config()
            && matches!(
                handle.render_bar(&kylver_luau::MonitorCtx::default()),
                Some(kylver_luau::ViewNode::Text { text, .. }) if text == "v2"
            )
        {
            saw_v2 = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        saw_v2,
        "latest config update (v2) must be applied after busy worker completes"
    );
    hub.stop();
}

#[test]
fn bluetooth_async_error_waits_for_lock_survives_changed_and_ignores_skipped() {
    use kylver_services::ServiceError;
    use kylver_services::bluetooth::DeviceOpOutcome;

    let tmp = TempDir::new().expect("tempdir");
    let bt_dir = tmp.path().join("kylver.bluetooth");
    std::fs::create_dir_all(&bt_dir).expect("mkdir bt");
    std::fs::write(
        bt_dir.join("manifest.toml"),
        r#"
id = "kylver.bluetooth"
name = "Bluetooth"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["bluetooth"]
"#,
    )
    .expect("write manifest");
    std::fs::write(
        bt_dir.join("init.luau"),
        r#"
local M = {}
function M.init()
    shell.bluetooth.on_change()
    shell.bluetooth.on_error()
    return { err = "" }
end
function M.on_event(state, topic, payload)
    if topic == "bluetooth.error" and type(payload) == "table" and type(payload.error) == "string" then
        state.err = payload.error
        return true
    end
    return false
end
function M.render_bar(state)
    return ui.text(state.err)
end
return M
"#,
    )
    .expect("write init.luau");

    let (bridge, hub, _rx) = make_bridge();
    let mut mgr =
        ExtensionManager::with_dirs(Arc::new(bridge), Some(tmp.path().to_path_buf()), None);
    assert!(mgr.discover_and_load().is_empty());
    let ext_arc = Arc::new(Mutex::new(mgr));
    let weak_ext = Some(Arc::downgrade(&ext_arc));
    let dispatcher = ShellDispatcher::noop();

    let handle = ext_arc
        .lock()
        .expect("outer lock")
        .extension_handle("kylver.bluetooth")
        .expect("handle");

    // 1. Lock contention must not drop the async error.
    let guard = ext_arc.lock().expect("hold lock");
    let weak_for_thread = weak_ext.clone();
    let disp_for_thread = dispatcher.clone();
    let hub_for_thread = hub.clone();
    let worker = thread::spawn(move || {
        crate::luau_host::device_bridge::finish_async_bluetooth_outcome(
            &hub_for_thread,
            &weak_for_thread,
            &disp_for_thread,
            "bluetooth.pair",
            DeviceOpOutcome::Failed(ServiceError::Dbus("pair auth rejected".to_owned())),
        );
        crate::luau_host::device_bridge::finish_async_bluetooth_outcome(
            &hub_for_thread,
            &weak_for_thread,
            &disp_for_thread,
            "bluetooth.connect",
            DeviceOpOutcome::Skipped("skipped Device1.Connect after pairing failed".to_owned()),
        );
    });
    thread::sleep(Duration::from_millis(25));
    drop(guard);
    worker.join().expect("worker join");

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut saw_err = false;
    while Instant::now() < deadline {
        if !handle.is_in_flight()
            && !handle.has_pending_events()
            && matches!(
                handle.render_bar(&kylver_luau::MonitorCtx::default()),
                Some(kylver_luau::ViewNode::Text { text, .. }) if text.contains("pair auth rejected")
            )
        {
            saw_err = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        saw_err,
        "root-cause pair error must survive lock contention and not be overwritten by skipped follow-up"
    );

    // 2. Concurrent plain bluetooth.changed in pending_events must not overwrite bluetooth.error.
    handle.enqueue_pending_event("bluetooth.changed".to_owned(), json!({ "available": true }));
    handle.enqueue_pending_event(
        "bluetooth.error".to_owned(),
        json!({ "error": "connect timed out", "operation": "bluetooth.connect" }),
    );
    handle.enqueue_pending_event(
        "bluetooth.changed".to_owned(),
        json!({ "available": false }),
    );

    let pending = handle.take_pending_events();
    let topics: Vec<&str> = pending.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(topics, vec!["bluetooth.changed", "bluetooth.error"]);
    assert_eq!(pending[1].1["error"], json!("connect timed out"));

    hub.stop();
}
