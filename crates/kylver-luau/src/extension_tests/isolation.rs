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

#[test]
fn bounded_host_calls_with_longer_timeout_are_not_discarded_after_wall_budget() {
    struct DelayedBoundedBridge;
    impl HostBridge for DelayedBoundedBridge {
        fn polkit_call(
            &self,
            _ext_id: &str,
            method: &str,
            _params: serde_json::Value,
        ) -> HostResult<serde_json::Value> {
            if method == "submit" {
                std::thread::sleep(Duration::from_millis(100));
                return Ok(serde_json::json!({ "ok": true, "outcome": "succeeded" }));
            }
            Ok(serde_json::Value::Null)
        }

        fn process_run(
            &self,
            _ext_id: &str,
            _req: ProcessRunRequest,
        ) -> HostResult<ProcessRunOutput> {
            std::thread::sleep(Duration::from_millis(100));
            Ok(ProcessRunOutput {
                exit_code: 0,
                stdout: "done".to_owned(),
                stderr: String::new(),
                timed_out: false,
            })
        }

        fn http_get(&self, _ext_id: &str, _req: HttpRequest) -> HostResult<HttpResponse> {
            std::thread::sleep(Duration::from_millis(100));
            Ok(HttpResponse {
                status: 200,
                body: "ok".to_owned(),
                headers: std::collections::BTreeMap::new(),
            })
        }
    }

    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("bounded_ok");
    write_ext(
        &ext_dir,
        ExtensionFiles {
            manifest: r#"
id = "kylver.bounded-ok"
name = "Bounded Ok"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["polkit", "process", "http"]
"#,
            init_luau: r#"
local M = {}
function M.init()
    return { result = "init", cleaned = false }
end
function M.on_action(state, action_id)
    if action_id == "polkit" then
        local res = shell.polkit.submit("c1", "alice", "pw")
        state.cleaned = true
        local _active = shell.polkit.active()
        state.result = if res.ok then "polkit-ok" else "polkit-fail"
    elseif action_id == "proc" then
        local res = shell.process.run("echo", {"hi"}, { timeout_ms = 500 })
        state.cleaned = true
        state.result = res.stdout
    elseif action_id == "http" then
        local res = shell.http.get("https://example.test", { timeout_ms = 500 })
        state.cleaned = true
        state.result = res.body
    end
end
function M.render_bar(state)
    return ui.text(state.result .. ":" .. tostring(state.cleaned))
end
return M
"#,
        },
    );

    let mut mgr = ExtensionManager::new(Arc::new(DelayedBoundedBridge))
        .with_interrupt_budget(Duration::from_millis(50))
        .with_wall_budget(Duration::from_millis(60));
    mgr.load_extension_dir(&ext_dir, ManifestSource::User)
        .expect("load bounded_ok");

    for (action, expected) in [
        ("polkit", "polkit-ok:true"),
        ("proc", "done:true"),
        ("http", "ok:true"),
    ] {
        mgr.dispatch_action("kylver.bounded-ok", action, serde_json::Value::Null)
            .unwrap_or_else(|e| panic!("bounded action '{action}' must succeed: {e}"));
        assert!(matches!(
            mgr.render_bar("kylver.bounded-ok", &MonitorCtx::default()),
            Some(ViewNode::Text { text, .. }) if text == expected
        ));
    }
}

#[test]
fn repeated_bounded_host_calls_still_abort_with_wall_budget_ms() {
    struct SlowProcBridge {
        calls: AtomicUsize,
    }
    impl HostBridge for SlowProcBridge {
        fn process_run(
            &self,
            _ext_id: &str,
            _req: ProcessRunRequest,
        ) -> HostResult<ProcessRunOutput> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(100));
            Ok(ProcessRunOutput {
                exit_code: 0,
                stdout: "tick".to_owned(),
                stderr: String::new(),
                timed_out: false,
            })
        }
    }

    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("bounded_loop");
    write_ext(
        &ext_dir,
        ExtensionFiles {
            manifest: r#"
id = "kylver.bounded-loop"
name = "Bounded Loop"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["process"]
"#,
            init_luau: r#"
local M = {}
function M.on_action()
    for _ = 1, 10 do
        pcall(shell.process.run, "echo", {}, { timeout_ms = 500 })
    end
end
return M
"#,
        },
    );

    let bridge = Arc::new(SlowProcBridge {
        calls: AtomicUsize::new(0),
    });
    let mut mgr = ExtensionManager::new(bridge.clone())
        .with_interrupt_budget(Duration::from_millis(50))
        .with_wall_budget(Duration::from_millis(60));
    mgr.load_extension_dir(&ext_dir, ManifestSource::User)
        .expect("load bounded_loop");

    let err = mgr
        .dispatch_action("kylver.bounded-loop", "loop", serde_json::Value::Null)
        .expect_err("repeated bounded calls must abort at wall budget");
    assert!(matches!(
        err,
        LuauError::InterruptTimeout { budget_ms: 60, .. }
    ));
    assert_eq!(bridge.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn timed_out_render_drains_pending_events_after_clearing_stale() {
    let tmp = TempDir::new().expect("tempdir");
    let bundled = tmp.path().join("bundled");
    write_slow_and_fast(&bundled);

    let host = Arc::new(GatedHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(host.clone(), Some(bundled), None);
    assert!(mgr.discover_and_load().is_empty());

    let slow = mgr.extension_handle("kylver.slow").expect("slow handle");
    let ctx = MonitorCtx::default();
    let _ = slow.render_bar(&ctx);

    let (entered_rx, release_tx) = host.arm_gate();
    slow.mark_dirty_nonblocking();
    let (redraw_tx, redraw_rx) = mpsc::channel();
    let outcome = slow.render_bar_with_timeout(&ctx, Duration::from_millis(30), move || {
        let _ = redraw_tx.send(());
    });
    assert!(outcome.is_stale());
    entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("slow entered gate");

    // Queue an event while the timed-out render is still running.
    assert!(!slow.spawn_event_if_idle(
        "demo.tick".to_owned(),
        serde_json::json!({ "label": "after-timeout" }),
        |_| {}
    ));

    host.clear_gate();
    release_tx.send(()).expect("release gate");
    redraw_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("first redraw from render completion");

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut updated = false;
    while Instant::now() < deadline {
        if !slow.has_pending_events()
            && !slow.is_in_flight()
            && matches!(
                slow.render_bar(&ctx),
                Some(ViewNode::Text { text, .. }) if text.starts_with("after-timeout:")
            )
        {
            updated = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        updated,
        "pending event queued during timed-out render must drain once stale clears"
    );
}

#[test]
fn action_health_clears_stale_and_marks_timeout_for_sync_and_try_dispatch() {
    let tmp = TempDir::new().expect("tempdir");
    let ok_dir = tmp.path().join("ok_act");
    write_ext(
        &ok_dir,
        ExtensionFiles {
            manifest: r#"
id = "kylver.act-ok"
name = "Act Ok"
version = "0.1.0"
kinds = ["bar"]
"#,
            init_luau: r#"
local M = {}
function M.on_action() end
function M.render_bar() return ui.text("ok") end
return M
"#,
        },
    );
    let spin_dir = tmp.path().join("spin_act");
    write_ext(
        &spin_dir,
        ExtensionFiles {
            manifest: r#"
id = "kylver.act-spin"
name = "Act Spin"
version = "0.1.0"
kinds = ["bar"]
"#,
            init_luau: r#"
local M = {}
function M.on_action()
    while true do end
end
return M
"#,
        },
    );

    let mut mgr = ExtensionManager::new(Arc::new(NoopHostBridge))
        .with_interrupt_budget(Duration::from_millis(30));
    mgr.load_extension_dir(&ok_dir, ManifestSource::User)
        .expect("load ok");
    mgr.load_extension_dir(&spin_dir, ManifestSource::User)
        .expect("load spin");

    let ok_handle = mgr.extension_handle("kylver.act-ok").expect("ok handle");
    ok_handle.mark_stale("previous stall");
    assert!(ok_handle.is_stale());
    ok_handle
        .dispatch_action("ping", serde_json::Value::Null)
        .expect("sync action ok");
    assert!(!ok_handle.is_stale());

    ok_handle.mark_stale("previous stall 2");
    assert!(ok_handle.is_stale());
    assert!(
        ok_handle
            .try_dispatch_action("ping", serde_json::Value::Null)
            .expect("try action ok")
    );
    assert!(!ok_handle.is_stale());

    let spin_handle = mgr
        .extension_handle("kylver.act-spin")
        .expect("spin handle");
    let err = spin_handle
        .try_dispatch_action("hang", serde_json::Value::Null)
        .expect_err("spin must time out");
    assert!(matches!(err, LuauError::InterruptTimeout { .. }));
    assert!(spin_handle.is_stale());
}

#[test]
fn active_none_render_removes_last_good_bar() {
    let tmp = TempDir::new().expect("tempdir");
    let hide_dir = tmp.path().join("hideable");
    write_ext(
        &hide_dir,
        ExtensionFiles {
            manifest: r#"
id = "kylver.hideable"
name = "Hideable"
version = "0.1.0"
kinds = ["bar"]
"#,
            init_luau: r#"
local M = {}
function M.init()
    return { visible = true }
end
function M.on_action(state, action_id)
    state.visible = (action_id == "show")
end
function M.render_bar(state)
    if not state.visible then return nil end
    return ui.text("shown")
end
return M
"#,
        },
    );

    let mut mgr = ExtensionManager::new(Arc::new(NoopHostBridge));
    mgr.load_extension_dir(&hide_dir, ManifestSource::User)
        .expect("load hideable");
    let handle = mgr.extension_handle("kylver.hideable").expect("handle");
    let ctx = MonitorCtx::default();

    assert!(handle.render_bar(&ctx).is_some());
    assert!(handle.last_good_bar(&ctx.monitor_name).is_some());

    handle
        .dispatch_action("hide", serde_json::Value::Null)
        .expect("hide");
    assert!(handle.render_bar(&ctx).is_none());
    assert!(
        handle.last_good_bar(&ctx.monitor_name).is_none(),
        "returning None while Active must drop last_good_bar so stale fallbacks cannot resurrect it"
    );
}

#[test]
fn stalled_panel_modal_and_hud_renders_time_out_without_blocking() {
    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("slow_surfaces");
    write_ext(
        &ext_dir,
        ExtensionFiles {
            manifest: r#"
id = "kylver.slow"
name = "Slow Surfaces"
version = "0.1.0"
kinds = ["bar", "panel", "hud", "modal"]
capabilities = ["compositor"]
"#,
            init_luau: r#"
local M = {}
function M.render_panel()
    shell.compositor.workspaces()
    return ui.text("panel-ok")
end
function M.render_hud()
    shell.compositor.workspaces()
    return ui.text("hud-ok")
end
function M.render_modal()
    shell.compositor.workspaces()
    return ui.text("modal-ok")
end
return M
"#,
        },
    );

    let host = Arc::new(GatedHostBridge::default());
    let mut mgr = ExtensionManager::new(host.clone());
    mgr.load_extension_dir(&ext_dir, ManifestSource::User)
        .expect("load slow_surfaces");
    let handle = mgr.extension_handle("kylver.slow").expect("handle");

    for surface in ["panel", "modal", "hud"] {
        let (entered_rx, release_tx) = host.arm_gate();
        let (done_tx, done_rx) = mpsc::channel();
        let started = Instant::now();
        let node = match surface {
            "panel" => handle.render_panel_with_timeout(
                &PanelCtx::default(),
                Duration::from_millis(30),
                move || {
                    let _ = done_tx.send(());
                },
            ),
            "modal" => handle.render_modal_with_timeout(
                &ModalCtx::default(),
                Duration::from_millis(30),
                move || {
                    let _ = done_tx.send(());
                },
            ),
            _ => handle.render_hud_with_timeout(
                &OverlayCtx::default(),
                Duration::from_millis(30),
                move || {
                    let _ = done_tx.send(());
                },
            ),
        };
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "{surface} render blocked past wait budget"
        );
        if surface == "hud" {
            assert!(node.is_none());
        } else {
            assert!(matches!(node, Some(ViewNode::BarIconButton { .. })));
        }
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("surface entered gate");
        host.clear_gate();
        release_tx.send(()).expect("release gate");
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("on_complete callback after late surface render");
        assert!(!handle.is_stale());
    }
}
