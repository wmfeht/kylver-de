// SPDX-License-Identifier: MIT

use super::*;

const TIMER_SCRIPT: &str = r#"
local M = {}

function M.init()
    local state = { once_hits = 0, repeat_hits = 0, cancelled_hits = 0 }
    shell.timer.after_ms(50, "once.tick")
    state.repeat_id = shell.timer.every_ms(1000, "repeat.tick")
    local doomed = shell.timer.after_ms(50, "cancelled.tick")
    shell.timer.cancel(doomed)
    return state
end

function M.on_event(state, topic, _payload)
    if topic == "once.tick" then
        state.once_hits = state.once_hits + 1
    elseif topic == "repeat.tick" then
        state.repeat_hits = state.repeat_hits + 1
    elseif topic == "cancelled.tick" then
        state.cancelled_hits = state.cancelled_hits + 1
    end
end

function M.on_action(state, action_id)
    if action_id == "flood_timers" then
        for i = 1, 12 do
            shell.timer.every_ms(1000, "flood." .. tostring(i))
        end
    end
end

function M.render_bar(state)
    return ui.text(
        tostring(state.once_hits) .. ":" .. tostring(state.repeat_hits) .. ":" .. tostring(state.cancelled_hits)
    )
end

return M
"#;

#[test]
fn timers_fire_deterministically_and_enforce_per_extension_limits() {
    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("timer_ext");
    write_ext(
        &ext_dir,
        ExtensionFiles {
            manifest: r#"
id = "kylver.timer-test"
name = "Timer Test"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["timer"]
"#,
            init_luau: TIMER_SCRIPT,
        },
    );

    let mut mgr = load_extension(Arc::new(NoopHostBridge), &ext_dir, ManifestSource::Bundled);

    let base = Instant::now();
    // Before 50ms: nothing fires yet (schedule happened at ~base)
    assert!(mgr.tick_timers(base).is_empty());

    // The one-shot fires once; the repeating timer fires twice. The cancelled timer never fires.
    for (ms, expected) in [(60, "1:0:0"), (1100, "1:1:0"), (2200, "1:2:0")] {
        let fired = mgr.tick_timers(base + Duration::from_millis(ms));
        assert_eq!(fired, vec!["kylver.timer-test".to_owned()]);
        let node = mgr
            .render_bar("kylver.timer-test", &MonitorCtx::default())
            .expect("render timer");
        assert!(
            matches!(node, ViewNode::Text { text, .. } if text == expected),
            "at +{ms}ms"
        );
    }

    // Exceeding MAX_TIMERS_PER_EXT errors cleanly.
    let err = mgr
        .dispatch_action("kylver.timer-test", "flood_timers", serde_json::Value::Null)
        .expect_err("flooding timers must fail");
    assert!(matches!(err, LuauError::ExtensionRuntime { .. }));
}

fn install_clocks(bundled: &Path, user: &Path) {
    let manifest = r#"
id = "kylver.clock"
name = "Clock"
version = "0.1.0"
kinds = ["bar"]
"#;

    write_ext(
        &bundled.join("clock"),
        ExtensionFiles {
            manifest,
            init_luau: r#"
local M = {}
function M.render_bar()
    return ui.text("bundled-v1")
end
return M
"#,
        },
    );
    write_ext(
        &user.join("my-clock"),
        ExtensionFiles {
            manifest,
            init_luau: r#"
local M = {}
function M.render_bar()
    return ui.text("user-v1")
end
return M
"#,
        },
    );
}

#[test]
fn user_dir_shadows_bundled_extension_by_id_and_hot_reloads_on_edit() {
    let tmp = TempDir::new().expect("tempdir");
    let bundled = tmp.path().join("bundled");
    let user = tmp.path().join("user");

    install_clocks(&bundled, &user);
    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(bundled.clone()),
        Some(user.clone()),
    );
    let errs = mgr.discover_and_load();
    assert!(errs.is_empty());

    assert_eq!(
        mgr.extension_source("kylver.clock"),
        Some(ManifestSource::User)
    );
    let n1 = mgr
        .render_bar("kylver.clock", &MonitorCtx::default())
        .expect("user render");
    assert!(matches!(n1, ViewNode::Text { text, .. } if text == "user-v1"));

    // Watch user dir and edit init.luau to verify live hot-reload.
    let watcher = ExtensionWatcher::new([bundled, user.clone()]).expect("create watcher");
    std::fs::write(
        user.join("my-clock/init.luau"),
        r#"
local M = {}
function M.render_bar()
    return ui.text("user-v2")
end
return M
"#,
    )
    .expect("update user init.luau");

    wait_for_clock_reload(&watcher, &mut mgr);
    let n2 = mgr
        .render_bar("kylver.clock", &MonitorCtx::default())
        .expect("reloaded render");
    assert!(matches!(n2, ViewNode::Text { text, .. } if text == "user-v2"));
    assert_eq!(mgr.diagnostics("kylver.clock").expect("diag").reloads, 1);
}

fn wait_for_clock_reload(watcher: &ExtensionWatcher, mgr: &mut ExtensionManager) {
    // Wait briefly for inotify event and apply pending reloads.
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut reloaded = false;
    while Instant::now() < deadline {
        let results = watcher.apply_pending_reloads(mgr);
        if !results.is_empty() {
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].as_ref().expect("reload ok"), "kylver.clock");
            reloaded = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        reloaded,
        "ExtensionWatcher should detect modified .luau file"
    );
}

const IPC_SCRIPT: &str = r#"
local M = {}

function M.init(ctx)
    local state = { prefix = ctx.config.prefix, last_ws = 1, updates = 0 }
    shell.compositor.on_event("workspace", function(payload, _topic, st)
        if payload and payload.id then
            st.last_ws = payload.id
        end
    end)
    shell.on("custom.noop")
    shell.ipc.register("ws-ctl", function(action, args, st)
        if action == "get" then
            return { prefix = st.prefix, ws = st.last_ws }
        elseif action == "set" and args and args[1] then
            st.last_ws = args[1]
            return { ok = true }
        end
        return nil
    end)
    return state
end

function M.on_event(state, topic, _payload)
    if topic == "custom.noop" then
        return false
    end
    state.updates = state.updates + 1
    return true
end

function M.on_config_changed(state, cfg)
    state.prefix = cfg.prefix or state.prefix
end

function M.render_bar(state)
    return ui.text(state.prefix .. ":" .. tostring(state.last_ws) .. ":" .. tostring(state.updates))
end

return M
"#;

#[test]
fn event_delivery_ipc_config_changed_and_enable_toggle_work_end_to_end() {
    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("ipc_ext");
    write_ext(
        &ext_dir,
        ExtensionFiles {
            manifest: r#"
id = "kylver.ipc-demo"
name = "IPC Demo"
version = "0.1.0"
kinds = ["bar", "service"]
capabilities = ["compositor", "ipc", "timer"]

[defaults]
prefix = "ws"
"#,
            init_luau: IPC_SCRIPT,
        },
    );

    let mut mgr = load_extension(Arc::new(NoopHostBridge), &ext_dir, ManifestSource::Bundled);

    // Initial render + cache warm
    let ctx = MonitorCtx::default();
    let n0 = mgr.render_bar("kylver.ipc-demo", &ctx).expect("bar 0");
    assert!(matches!(n0, ViewNode::Text { text, .. } if text == "ws:1:0"));

    // `custom.noop` returns false -> suppresses cache busting & notification
    let noop = mgr.deliver_event("custom.noop", serde_json::Value::Null);
    assert!(noop.is_empty());
    let _ = mgr.render_bar("kylver.ipc-demo", &ctx).expect("bar hit");
    assert_eq!(
        mgr.diagnostics("kylver.ipc-demo")
            .expect("diag")
            .bar_cache_hits,
        1
    );

    // `compositor.workspace` notifies subscriber and mutates state
    let notified = mgr.deliver_event("compositor.workspace", serde_json::json!({ "id": 4 }));
    assert_eq!(notified, vec!["kylver.ipc-demo".to_owned()]);
    let n1 = mgr.render_bar("kylver.ipc-demo", &ctx).expect("bar 1");
    assert!(matches!(n1, ViewNode::Text { text, .. } if text == "ws:4:1"));

    // IPC get & set
    let reply = mgr.on_ipc("ws-ctl", "get", Vec::new()).expect("ipc get");
    assert_eq!(reply, serde_json::json!({ "prefix": "ws", "ws": 4 }));

    mgr.on_ipc("ws-ctl", "set", vec![serde_json::json!(7)])
        .expect("ipc set");
    mgr.on_config_changed("kylver.ipc-demo", serde_json::json!({ "prefix": "desk" }))
        .expect("config changed");
    let n2 = mgr.render_bar("kylver.ipc-demo", &ctx).expect("bar 2");
    assert!(matches!(n2, ViewNode::Text { text, .. } if text == "desk:7:1"));

    // Disable -> render returns None and IPC target is unavailable; re-enable -> fresh state
    mgr.set_enabled("kylver.ipc-demo", false).expect("disable");
    assert!(mgr.render_bar("kylver.ipc-demo", &ctx).is_none());
    assert!(matches!(
        mgr.on_ipc("ws-ctl", "get", Vec::new()),
        Err(LuauError::IpcTargetNotFound(_))
    ));

    mgr.set_enabled("kylver.ipc-demo", true).expect("re-enable");
    assert_eq!(
        mgr.extension_status("kylver.ipc-demo"),
        Some(&ExtensionStatus::Active)
    );
    let n3 = mgr.render_bar("kylver.ipc-demo", &ctx).expect("bar 3");
    assert!(matches!(n3, ViewNode::Text { text, .. } if text == "ws:1:0"));
}

#[test]
fn manifest_validation_rejects_bad_entries_and_colliding_modal_commands() {
    let bad_entry = ExtensionManifest::from_toml_str(
        r#"
id = "kylver.bad"
name = "Bad"
version = "0.1.0"
entry = "../escape.luau"
"#,
        Path::new("manifest.toml"),
    );
    assert!(matches!(
        bad_entry,
        Err(LuauError::ManifestValidation { .. })
    ));

    let tmp = TempDir::new().expect("tempdir");
    let modal_a = tmp.path().join("modal_a");
    let modal_b = tmp.path().join("modal_b");
    write_ext(
        &modal_a,
        ExtensionFiles {
            manifest: r#"
id = "kylver.modal-a"
name = "Modal A"
version = "0.1.0"
kinds = ["modal"]

[modal]
commands = ["picker"]
"#,
            init_luau: "return {}",
        },
    );
    write_ext(
        &modal_b,
        ExtensionFiles {
            manifest: r#"
id = "kylver.modal-b"
name = "Modal B"
version = "0.1.0"
kinds = ["modal"]

[modal]
commands = ["picker"]
"#,
            init_luau: "return {}",
        },
    );

    let mut mgr = load_extension(Arc::new(NoopHostBridge), &modal_a, ManifestSource::Bundled);
    let collision = mgr
        .load_extension_dir(&modal_b, ManifestSource::User)
        .expect_err("duplicate modal command must be rejected");
    assert!(matches!(collision, LuauError::ManifestValidation { .. }));
}

#[test]
fn manifest_core_flag_defaults_false_and_parses_explicit_booleans() {
    let omitted = ExtensionManifest::from_toml_str(
        r#"
id = "user.sample"
name = "Sample"
version = "0.1.0"
"#,
        Path::new("manifest.toml"),
    )
    .expect("omitted core flag must parse");
    assert!(!omitted.core);

    let explicit_true = ExtensionManifest::from_toml_str(
        r#"
id = "kylver.sample"
name = "Sample"
version = "0.1.0"
core = true
"#,
        Path::new("manifest.toml"),
    )
    .expect("core = true must parse");
    assert!(explicit_true.core);

    let explicit_false = ExtensionManifest::from_toml_str(
        r#"
id = "kylver.optional"
name = "Optional"
version = "0.1.0"
core = false
"#,
        Path::new("manifest.toml"),
    )
    .expect("core = false must parse");
    assert!(!explicit_false.core);
}
