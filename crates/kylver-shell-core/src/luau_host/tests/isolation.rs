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
