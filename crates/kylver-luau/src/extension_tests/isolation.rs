// SPDX-License-Identifier: MIT

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

use super::*;

#[derive(Default)]
struct GatedHostBridge {
    block_slow: AtomicBool,
    entered: Mutex<Option<mpsc::Sender<()>>>,
    release: Mutex<Option<mpsc::Receiver<()>>>,
    slow_calls: AtomicUsize,
}

impl GatedHostBridge {
    fn arm_gate(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        *self.entered.lock().expect("entered") = Some(entered_tx);
        *self.release.lock().expect("release") = Some(release_rx);
        self.block_slow.store(true, Ordering::Release);
        (entered_rx, release_tx)
    }

    fn clear_gate(&self) {
        self.block_slow.store(false, Ordering::Release);
    }
}

impl HostBridge for GatedHostBridge {
    fn compositor_call(
        &self,
        ext_id: &str,
        _method: &str,
        _params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        if ext_id == "kylver.slow" {
            self.slow_calls.fetch_add(1, Ordering::SeqCst);
            if self.block_slow.load(Ordering::Acquire) {
                if let Some(tx) = self.entered.lock().expect("entered").take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = self.release.lock().expect("release").take() {
                    let _ = rx.recv_timeout(Duration::from_secs(5));
                }
            }
            return Ok(serde_json::json!([self.slow_calls.load(Ordering::SeqCst)]));
        }
        Ok(serde_json::json!(["fast"]))
    }
}

fn write_slow_and_fast(bundled: &Path) {
    write_ext(
        &bundled.join("slow"),
        ExtensionFiles {
            manifest: r#"
id = "kylver.slow"
name = "Slow"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["compositor"]
"#,
            init_luau: r#"
local M = {}
function M.init()
    shell.on("demo.tick")
    return { label = "good-v1" }
end
function M.on_event(state, _topic, payload)
    local out = shell.compositor.workspaces()
    if payload and payload.label then
        state.label = payload.label .. ":" .. tostring(out[1])
    end
    return true
end
function M.render_bar(state)
    local out = shell.compositor.workspaces()
    return ui.text(state.label .. ":" .. tostring(out[1]))
end
return M
"#,
        },
    );
    write_ext(
        &bundled.join("fast"),
        ExtensionFiles {
            manifest: r#"
id = "kylver.fast"
name = "Fast"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["compositor"]
"#,
            init_luau: r#"
local M = {}
function M.init()
    shell.on("demo.tick")
    return { label = "healthy" }
end
function M.on_event(state, _topic, payload)
    if payload and payload.label then
        state.label = payload.label
    end
    return true
end
function M.render_bar(state)
    return ui.text(state.label)
end
return M
"#,
        },
    );
}

#[test]
fn stalled_widget_keeps_last_good_bar_and_blocks_neither_siblings_nor_manager() {
    let tmp = TempDir::new().expect("tempdir");
    let bundled = tmp.path().join("bundled");
    write_slow_and_fast(&bundled);

    let host = Arc::new(GatedHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(host.clone(), Some(bundled), None);
    let errs = mgr.discover_and_load();
    assert!(errs.is_empty(), "unexpected load errors: {errs:?}");

    let slow = mgr.extension_handle("kylver.slow").expect("slow handle");
    let fast = mgr.extension_handle("kylver.fast").expect("fast handle");
    let ctx = MonitorCtx::default();

    // Warm last-good render for both widgets.
    let initial = slow.render_bar(&ctx).expect("slow initial render");
    assert!(matches!(initial, ViewNode::Text { text, .. } if text == "good-v1:1"));
    let fast_init = fast.render_bar(&ctx).expect("fast initial render");
    assert!(matches!(fast_init, ViewNode::Text { text, .. } if text == "healthy"));

    // Gate widget A inside a dirty render and verify it times out gracefully with stale last-good.
    let (entered_rx, release_tx) = host.arm_gate();
    slow.mark_dirty_nonblocking();
    let (redraw_tx, redraw_rx) = mpsc::channel();
    let outcome = slow.render_bar_with_timeout(&ctx, Duration::from_millis(30), move || {
        let _ = redraw_tx.send(());
    });
    assert!(
        outcome.is_stale(),
        "stalled widget render must return Stale"
    );
    match outcome.into_node().expect("stale last-good node") {
        ViewNode::Text { text, props, .. } => {
            assert_eq!(text, "good-v1:1");
            assert!(props.style.opacity.unwrap_or(1.0) <= 0.65);
            assert!(
                props
                    .events
                    .tooltip
                    .as_deref()
                    .is_some_and(|tip| tip.contains("stale")),
                "expected stale tooltip, got {:?}",
                props.events.tooltip
            );
        }
        other => panic!("expected preserved ViewNode::Text, got {other:?}"),
    }
    entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("slow widget entered host gate");
    assert!(slow.diagnostics().stale);
    assert!(slow.diagnostics().timeouts >= 1);

    // Single in-flight guard prevents overlapping events from piling up workers.
    let (ev_tx, _ev_rx) = mpsc::channel();
    assert!(!slow.spawn_event_if_idle(
        "demo.tick".to_owned(),
        serde_json::json!({ "label": "coalesced-1" }),
        move |_| {
            let _ = ev_tx.send(());
        }
    ));
    assert!(!slow.spawn_event_if_idle(
        "demo.tick".to_owned(),
        serde_json::json!({ "label": "coalesced-2" }),
        |_| {}
    ));

    // Sibling widget and manager summary remain completely responsive while slow widget is blocked.
    assert!(fast.deliver_event("demo.tick", &serde_json::json!({ "label": "fresh-b" })));
    let fast_out = fast.render_bar_with_timeout(&ctx, Duration::from_millis(50), || {});
    assert!(!fast_out.is_stale());
    assert!(matches!(
        fast_out.into_node(),
        Some(ViewNode::Text { text, .. }) if text == "fresh-b"
    ));
    let summaries = mgr.list_extensions();
    assert_eq!(summaries.len(), 2);
    assert!(
        summaries
            .iter()
            .any(|s| s.id == "kylver.slow" && s.diagnostics.stale)
    );

    // Releasing the gate completes the slow worker, requests redraw, and clears stale state.
    host.clear_gate();
    release_tx.send(()).expect("release gate");
    redraw_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("redraw callback after slow worker completed");
    assert!(!slow.diagnostics().stale);
}

#[test]
fn wall_clock_budget_aborts_repeated_host_calls_even_under_pcall() {
    struct SleepingHostBridge;
    impl HostBridge for SleepingHostBridge {
        fn compositor_call(
            &self,
            _ext_id: &str,
            _method: &str,
            _params: serde_json::Value,
        ) -> HostResult<serde_json::Value> {
            std::thread::sleep(Duration::from_millis(20));
            Ok(serde_json::json!([]))
        }
    }

    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("host_loop");
    write_ext(
        &ext_dir,
        ExtensionFiles {
            manifest: r#"
id = "kylver.host-loop"
name = "Host Loop"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["compositor"]
"#,
            init_luau: r#"
local M = {}
function M.on_action()
    for _ = 1, 100 do
        pcall(shell.compositor.workspaces)
    end
end
return M
"#,
        },
    );

    let mut mgr = ExtensionManager::new(Arc::new(SleepingHostBridge))
        .with_interrupt_budget(Duration::from_millis(50))
        .with_wall_budget(Duration::from_millis(60));
    mgr.load_extension_dir(&ext_dir, ManifestSource::User)
        .expect("load host_loop");

    let started = Instant::now();
    let err = mgr
        .dispatch_action("kylver.host-loop", "spin", serde_json::Value::Null)
        .expect_err("wall-clock budget must abort repeated host calls");
    assert!(matches!(err, LuauError::InterruptTimeout { .. }));
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "wall-clock guard took {:?}",
        started.elapsed()
    );
}

#[test]
fn panicking_host_calls_on_theme_timer_and_fs_are_contained() {
    struct AlwaysPanicBridge;
    impl HostBridge for AlwaysPanicBridge {
        fn theme_tokens(&self) -> HostResult<serde_json::Value> {
            panic!("theme boom");
        }
        fn timer_schedule(&self, _ext_id: &str, _spec: TimerSpec) -> HostResult<String> {
            panic!("timer boom");
        }
        fn fs_exists(&self, _ext_id: &str, _path: &str) -> HostResult<bool> {
            panic!("fs boom");
        }
        fn xdg_paths(&self) -> HostResult<XdgPaths> {
            panic!("xdg boom");
        }
    }

    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("panic_all");
    write_ext(
        &ext_dir,
        ExtensionFiles {
            manifest: r#"
id = "kylver.panic-all"
name = "Panic All"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["theme", "timer", "fs"]
"#,
            init_luau: r#"
local M = {}
function M.init()
    local errs = 0
    if not pcall(shell.theme.tokens) then errs += 1 end
    if not pcall(shell.timer.after_ms, 50, "t") then errs += 1 end
    if not pcall(shell.fs.exists, "/tmp/x") then errs += 1 end
    if not pcall(shell.fs.xdg_paths) then errs += 1 end
    return { errs = errs }
end
function M.render_bar(state)
    return ui.text(tostring(state.errs))
end
return M
"#,
        },
    );

    let mut mgr = load_extension(Arc::new(AlwaysPanicBridge), &ext_dir, ManifestSource::User);
    let node = mgr
        .render_bar("kylver.panic-all", &MonitorCtx::default())
        .expect("render");
    assert!(matches!(node, ViewNode::Text { text, .. } if text == "4"));
}

#[test]
fn view_node_stale_badge_and_hint_preserve_value() {
    let badge = ViewNode::stale_badge("kylver.net", "timeout");
    assert!(matches!(
        badge,
        ViewNode::BarIconButton {
            slot: BarSlotKind::Status,
            color: Some(c),
            active: false,
            ..
        } if c == "warning"
    ));

    let node = ViewNode::Text {
        props: NodeProps::default(),
        text: "22C".to_owned(),
        align: TextAlign::default(),
    }
    .with_stale_hint("kylver.weather", "timed out");
    match node {
        ViewNode::Text { text, props, .. } => {
            assert_eq!(text, "22C");
            assert!(props.style.opacity.unwrap_or(1.0) <= 0.6);
            assert!(
                props
                    .events
                    .tooltip
                    .as_deref()
                    .is_some_and(|t| t.contains("timed out"))
            );
        }
        other => panic!("expected Text, got {other:?}"),
    }
}

#[test]
fn newer_event_supersedes_older_stranded_pending_event() {
    let tmp = TempDir::new().expect("tempdir");
    let bundled = tmp.path().join("bundled");
    write_slow_and_fast(&bundled);

    let host = Arc::new(GatedHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(host, Some(bundled), None);
    assert!(mgr.discover_and_load().is_empty());

    let fast = mgr.extension_handle("kylver.fast").expect("fast handle");
    let ctx = MonitorCtx::default();
    let _ = fast.render_bar(&ctx);

    // Simulate an older event left in pending_events while an action/render held `in_flight`.
    fast.enqueue_pending_event(
        "demo.tick".to_owned(),
        serde_json::json!({ "label": "old" }),
    );

    let (tx, rx) = mpsc::channel();
    assert!(fast.spawn_events_if_idle(
        vec![(
            "demo.tick".to_owned(),
            serde_json::json!({ "label": "new" })
        )],
        move |changed| {
            let _ = tx.send(changed);
        },
    ));
    assert!(
        rx.recv_timeout(Duration::from_secs(2))
            .expect("event worker finished")
    );

    assert!(matches!(
        fast.render_bar(&ctx),
        Some(ViewNode::Text { text, .. }) if text == "new"
    ));
}
