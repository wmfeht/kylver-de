// SPDX-License-Identifier: MIT

use super::*;

fn write_mutator(tmp: &TempDir) {
    let ext_dir = tmp.path().join("mutator");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.mutator"
name = "Mutator"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["notifications", "clipboard"]
"#,
    )
    .expect("manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local ext = {}
function ext.init()
    shell.notifications.on_change()
    shell.clipboard.on_change()
    return { notif_events = 0, clip_events = 0 }
end
function ext.on_event(state, topic, _payload)
    if topic == "notifications.changed" then
        state.notif_events = (state.notif_events or 0) + 1
    elseif topic == "clipboard.changed" then
        state.clip_events = (state.clip_events or 0) + 1
    end
end
function ext.on_action(_state, action, _payload)
    if action == "mutate" then
        shell.notifications.send_test()
        shell.clipboard.copy("deadlock-free")
    end
end
function ext.render_bar(state, _ctx)
    return ui.text(string.format("n=%d,c=%d", state.notif_events or 0, state.clip_events or 0))
end
return ext
"#,
    )
    .expect("script");
}

#[test]
fn wire_service_events_does_not_deadlock_when_extension_mutates_services() {
    let (bridge, hub, _rx) = make_bridge();
    let bridge = Arc::new(bridge);
    let tmp = TempDir::new().expect("tempdir");
    write_mutator(&tmp);

    let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(tmp.path().to_path_buf()),
        None,
    )));
    bridge.attach_extensions(&ext_mgr);
    {
        let mut mgr = ext_mgr.lock().expect("ext lock");
        assert!(mgr.discover_and_load().is_empty());
    }

    let guard =
        wire_service_events_to_extensions(&hub, Arc::clone(&ext_mgr), ShellDispatcher::noop());

    // Dispatch action while holding the ExtensionManager mutex; previously this self-deadlocked
    // inside ServiceHub's synchronous subscriber callback.
    {
        let mut mgr = ext_mgr.lock().expect("ext lock");
        mgr.dispatch_action("test.mutator", "mutate", json!({}))
            .expect("dispatch mutate");
    }

    // Wait briefly for the async event worker thread to deliver both events.
    let bar_ctx = kylver_luau::MonitorCtx {
        monitor_name: "eDP-1".to_owned(),
        width: 1440,
        height: 900,
        scale: 1.0,
        bar_position: "top".to_owned(),
        bar_thickness: 32.0,
        available_bar_span: None,
        font_scale: 1.0,
        vertical: false,
        panel_open: false,
        fullscreen: false,
        reduce_motion: true,
    };
    let mut saw_events = false;
    for _ in 0..40 {
        let rendered = {
            let mut mgr = ext_mgr.lock().expect("ext lock");
            mgr.render_bar("test.mutator", &bar_ctx)
        };
        if let Some(kylver_luau::ViewNode::Text { text, .. }) = rendered
            && text.contains("n=1")
            && text.contains("c=1")
        {
            saw_events = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(
        saw_events,
        "async event worker must deliver notifications.changed and clipboard.changed without deadlock"
    );
    drop(guard);
}

#[test]
fn one_shot_after_ms_timers_prune_after_completion() {
    let (bridge, _hub, _rx) = make_bridge();
    let bridge = Arc::new(bridge);
    let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        None,
        None,
    )));
    bridge.attach_extensions(&ext_mgr);

    // Schedule MAX_TIMERS_PER_EXT one-shot timers with minimum delay (50ms).
    for idx in 0..MAX_TIMERS_PER_EXT {
        let id = bridge
            .timer_schedule(
                "timer.ext",
                TimerSpec::AfterMs {
                    delay_ms: 50,
                    topic: format!("tick.{idx}"),
                },
            )
            .expect("schedule first wave");
        assert!(id.starts_with("timer:timer.ext:"));
    }

    // Wait for one-shot tasks to fire and remove themselves.
    let mut drained = false;
    for _ in 0..40 {
        if bridge.timers.lock().expect("timers lock").is_empty() {
            drained = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(drained, "completed AfterMs timers must be removed from map");

    // Scheduling additional timers must succeed without hitting MAX_TIMERS_PER_EXT.
    let next_id = bridge
        .timer_schedule(
            "timer.ext",
            TimerSpec::AfterMs {
                delay_ms: 50,
                topic: "tick.after".to_owned(),
            },
        )
        .expect("schedule after prune");
    assert!(bridge.timer_cancel("timer.ext", &next_id).expect("cancel"));
}

fn write_sample(ext_root: &Path) {
    let ext_dir = ext_root.join("sample");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.sample"
name = "Sample"
version = "0.1.0"
kinds = ["bar"]
[defaults]
label = "default"
"#,
    )
    .expect("manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local M = {}
function M.init()
    return { label = "default" }
end
function M.on_config_changed(state, cfg)
    state.label = cfg.label or state.label
end
function M.render_bar(state, _ctx)
    return ui.text(state.label)
end
return M
"#,
    )
    .expect("script");
}

#[test]
fn sync_extensions_config_applies_disabled_list_and_setting_overrides_on_startup_and_reload() {
    use kylver_luau::NoopHostBridge;
    use kylver_services::ServicePaths;

    let tmp = TempDir::new().expect("tempdir");
    let ext_root = tmp.path().join("extensions");
    write_sample(&ext_root);

    let mut mgr = ExtensionManager::with_dirs(Arc::new(NoopHostBridge), Some(ext_root), None);
    assert!(mgr.discover_and_load().is_empty());

    // 1. Startup sync disables extensions listed in `[extensions] disabled`.
    let mut ext_cfg = ExtensionsConfig::default();
    ext_cfg.set_disabled("test.sample", true);
    assert!(sync_extensions_config(&mut mgr, &ext_cfg));
    assert!(matches!(
        mgr.extension_status("test.sample"),
        Some(ExtensionStatus::Disabled)
    ));

    // 2. Live ServiceHub config update re-enables and pushes setting overrides via
    //    `wire_service_events_to_extensions`.
    let hub = ServiceHub::with_paths(ServicePaths::in_dir(tmp.path()));
    let ext_mgr = Arc::new(Mutex::new(mgr));
    let _guard =
        wire_service_events_to_extensions(&hub, Arc::clone(&ext_mgr), ShellDispatcher::noop());
    hub.update_config(|cfg| {
        cfg.extensions.set_disabled("test.sample", false);
        let _ = cfg
            .extensions
            .set_extension_setting("test.sample", "label", json!("persisted"));
    })
    .expect("update config");

    let mut active_with_override = false;
    for _ in 0..40 {
        let mut locked = ext_mgr.lock().expect("lock");
        if matches!(
            locked.extension_status("test.sample"),
            Some(ExtensionStatus::Active)
        ) && let Some(node) =
            locked.render_bar("test.sample", &kylver_luau::MonitorCtx::default())
        {
            let rendered = serde_json::to_string(&node).unwrap_or_default();
            if rendered.contains("persisted") {
                active_with_override = true;
                break;
            }
        }
        drop(locked);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        active_with_override,
        "config reload must re-enable extension and deliver persisted settings"
    );
}

fn count_ws(node: &kylver_luau::ViewNode) -> usize {
    match node {
        kylver_luau::ViewNode::Row { children, .. }
        | kylver_luau::ViewNode::Col { children, .. }
        | kylver_luau::ViewNode::Scroll { children, .. } => children.iter().map(count_ws).sum(),
        kylver_luau::ViewNode::BarIconButton { props, .. } => usize::from(
            props
                .events
                .key
                .as_deref()
                .is_some_and(|k| k.starts_with("ws-") && k != "ws-layout-badge"),
        ),
        _ => 0,
    }
}

fn wait_for_slots(count: impl Fn() -> usize, expected: usize) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if count() == expected {
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
}

fn check_compositor_counts(hub: &ServiceHub, ws_slot_count: impl Fn() -> usize) {
    // 1. Connected compositor snapshot whose workspace_count (9) differs from ShellConfig (5)
    //    (e.g. higher-precedence kylver.toml or runtime Action::SetWorkspaceCount) must NOT be
    //    shadowed by RealHostBridge's injected ShellConfig.workspace_count.
    hub.update_compositor_snapshot(kylver_protocol::ipc::CompositorSnapshot {
        wayland_display: "wayland-test".to_owned(),
        outputs: vec![kylver_protocol::ipc::OutputSummary {
            name: "DP-1".to_owned(),
            focused: true,
            active_workspace: 1,
            active_layout: "master".to_owned(),
            ..kylver_protocol::ipc::OutputSummary::default()
        }],
        workspace_count: 9,
        ..kylver_protocol::ipc::CompositorSnapshot::default()
    });

    wait_for_slots(&ws_slot_count, 9);

    assert_eq!(
        ws_slot_count(),
        9,
        "connected CompositorSnapshot workspace_count = 9 must take effect over ShellConfig default 5"
    );

    // 2. Updating an unrelated extension setting (show_layout_badge = false) while
    //    ShellConfig.workspace_count is unchanged (5) must NOT clobber the live compositor
    //    snapshot count (9).
    let mut cfg_badge = hub.snapshot().config;
    let _ = cfg_badge.extensions.set_extension_setting(
        WORKSPACES_EXTENSION_ID,
        "show_layout_badge",
        json!(false),
    );
    hub.set_config(cfg_badge);
    thread::sleep(Duration::from_millis(60));
    assert_eq!(
        ws_slot_count(),
        9,
        "unrelated extension config change must not revert connected compositor workspace_count"
    );

    // 3. Subsequent connected compositor snapshot update (9 -> 7) takes effect live.
    hub.update_compositor_snapshot(kylver_protocol::ipc::CompositorSnapshot {
        wayland_display: "wayland-test".to_owned(),
        outputs: vec![kylver_protocol::ipc::OutputSummary {
            name: "DP-1".to_owned(),
            focused: true,
            active_workspace: 1,
            active_layout: "master".to_owned(),
            ..kylver_protocol::ipc::OutputSummary::default()
        }],
        workspace_count: 7,
        ..kylver_protocol::ipc::CompositorSnapshot::default()
    });
    wait_for_slots(&ws_slot_count, 7);

    assert_eq!(
        ws_slot_count(),
        7,
        "connected CompositorSnapshot update 9 -> 7 must update kylver.workspaces live"
    );
}

fn check_config_counts(hub: &ServiceHub, ws_slot_count: impl Fn() -> usize) {
    // 4. Unified ShellConfig.workspace_count change (5 -> 8) via Settings updates live.
    let mut cfg8 = hub.snapshot().config;
    cfg8.workspace_count = 8;
    hub.set_config(cfg8);

    wait_for_slots(&ws_slot_count, 8);

    assert_eq!(
        ws_slot_count(),
        8,
        "ServiceSlice::Config workspace_count = 8 must live-update kylver.workspaces to 8 slots"
    );

    // 5. Lowering ShellConfig.workspace_count (8 -> 3) updates live.
    let mut cfg3 = hub.snapshot().config;
    cfg3.workspace_count = 3;
    hub.set_config(cfg3);

    wait_for_slots(&ws_slot_count, 3);

    assert_eq!(
        ws_slot_count(),
        3,
        "ServiceSlice::Config workspace_count = 3 must live-update kylver.workspaces to 3 slots"
    );
}

#[test]
fn wire_service_events_syncs_workspace_count_to_kylver_workspaces_live() {
    let bundled_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions");
    assert!(
        bundled_dir.join("kylver.workspaces/init.luau").is_file(),
        "bundled kylver.workspaces must exist"
    );

    let hub = ServiceHub::offline();
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let bridge = Arc::new(RealHostBridge::new(hub.clone(), dispatcher.clone(), popups));
    let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(bundled_dir),
        None,
    )));

    {
        let mut mgr = ext_mgr.lock().expect("mgr lock");
        let errs = mgr.discover_and_load();
        assert!(errs.is_empty(), "load errors: {errs:?}");
        let _ = sync_shell_config_to_extensions(&mut mgr, &hub.snapshot().config);
    }

    let _guard = wire_service_events_to_extensions(&hub, Arc::clone(&ext_mgr), dispatcher);
    let monitor_ctx = kylver_luau::MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        bar_thickness: 30.0,
        vertical: false,
        ..kylver_luau::MonitorCtx::default()
    };

    let ws_slot_count = || -> usize {
        let mut mgr = ext_mgr.lock().expect("mgr lock");
        let node = mgr
            .render_bar(WORKSPACES_EXTENSION_ID, &monitor_ctx)
            .expect("render kylver.workspaces");

        count_ws(&node)
    };

    assert_eq!(
        ws_slot_count(),
        5,
        "default workspace_count must render 5 slots"
    );

    check_compositor_counts(&hub, ws_slot_count);

    check_config_counts(&hub, ws_slot_count);

    hub.stop();
}
