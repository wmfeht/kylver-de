// SPDX-License-Identifier: MIT

use super::*;

fn install_interrupt_peers(bundled: &Path) {
    write_ext(
        &bundled.join("hang"),
        ExtensionFiles {
            manifest: r#"
id = "kylver.hang"
name = "Hang"
version = "0.1.0"
kinds = ["bar"]
"#,
            init_luau: r#"
local M = {}
function M.init()
    return {}
end
function M.render_bar()
    while true do end
end
function M.on_action()
    while true do end
end
return M
"#,
        },
    );

    write_ext(
        &bundled.join("healthy"),
        ExtensionFiles {
            manifest: r#"
id = "kylver.healthy"
name = "Healthy"
version = "0.1.0"
kinds = ["bar"]
"#,
            init_luau: r#"
local M = {}
function M.render_bar()
    return ui.text("ok")
end
return M
"#,
        },
    );
}

#[test]
fn infinite_loop_is_aborted_by_interrupt_budget_and_isolated_from_peers() {
    let tmp = TempDir::new().expect("tempdir");
    let bundled = tmp.path().join("bundled");

    install_interrupt_peers(&bundled);
    let mut mgr = ExtensionManager::with_dirs(Arc::new(NoopHostBridge), Some(bundled), None)
        .with_interrupt_budget(Duration::from_millis(15));
    let errs = mgr.discover_and_load();
    assert!(errs.is_empty());

    // Action infinite loop returns InterruptTimeout and marks extension as Error.
    let err = mgr
        .dispatch_action("kylver.hang", "spin", serde_json::Value::Null)
        .expect_err("infinite loop must abort");
    assert!(matches!(err, LuauError::InterruptTimeout { .. }));
    assert!(matches!(
        mgr.extension_status("kylver.hang"),
        Some(ExtensionStatus::Error { .. })
    ));

    // Rendering the faulted extension yields an isolated urgent error badge.
    let badge = mgr
        .render_bar("kylver.hang", &MonitorCtx::default())
        .expect("error badge");

    assert_error_badge(badge);
    // Sibling extension remains completely unaffected.
    assert_eq!(
        mgr.extension_status("kylver.healthy"),
        Some(&ExtensionStatus::Active)
    );
    let healthy = mgr
        .render_bar("kylver.healthy", &MonitorCtx::default())
        .expect("healthy node");
    assert!(matches!(healthy, ViewNode::Text { text, .. } if text == "ok"));
}

#[test]
fn sandboxed_require_loads_local_modules_and_blocks_traversal() {
    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("modext");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(tmp.path().join("secret.luau"), "return 'escaped'").expect("write secret");
    std::fs::write(ext_dir.join("helper.luau"), "return { greeting = 'hello' }")
        .expect("write helper");
    write_ext(
        &ext_dir,
        ExtensionFiles {
            manifest: r#"
id = "kylver.modext"
name = "ModExt"
version = "0.1.0"
kinds = ["bar"]
"#,
            init_luau: r#"
local helper = require("helper")
local M = {}
function M.render_bar()
    return ui.text(helper.greeting)
end
function M.on_action()
    return require("../secret")
end
return M
"#,
        },
    );

    let mut mgr = load_extension(Arc::new(NoopHostBridge), &ext_dir, ManifestSource::User);

    let node = mgr
        .render_bar("kylver.modext", &MonitorCtx::default())
        .expect("render");
    assert!(matches!(node, ViewNode::Text { text, .. } if text == "hello"));

    let err = mgr
        .dispatch_action("kylver.modext", "escape", serde_json::Value::Null)
        .expect_err("parent traversal in require() must be denied");
    assert!(
        err.to_string().contains("traversal"),
        "unexpected error: {err}"
    );
}

#[test]
fn require_rejects_absolute_paths_and_symlink_escapes_and_pcall_cannot_bypass_timeout() {
    let tmp = TempDir::new().expect("tempdir");
    let outside_secret = tmp.path().join("outside_secret.luau");
    std::fs::write(&outside_secret, "return 'escaped'").expect("write outside secret");

    let ext_dir = tmp.path().join("escape_ext");
    std::fs::create_dir_all(&ext_dir).expect("mkdir ext_dir");
    std::os::unix::fs::symlink(&outside_secret, ext_dir.join("escape_link.luau"))
        .expect("create escape symlink");

    write_ext(
        &ext_dir,
        ExtensionFiles {
            manifest: r#"
id = "kylver.escape"
name = "Escape"
version = "0.1.0"
kinds = ["bar"]
"#,
            init_luau: r#"
local M = {}
function M.on_action(_state, action_id)
    if action_id == "abs" then
        return require("/etc/passwd")
    elseif action_id == "symlink" then
        return require("escape_link")
    elseif action_id == "pcall_spin" then
        pcall(function()
            while true do end
        end)
    end
end
return M
"#,
        },
    );

    let mut mgr = ExtensionManager::new(Arc::new(NoopHostBridge))
        .with_interrupt_budget(Duration::from_millis(15));
    mgr.load_extension_dir(&ext_dir, ManifestSource::User)
        .expect("load escape_ext");

    let abs_err = mgr
        .dispatch_action("kylver.escape", "abs", serde_json::Value::Null)
        .expect_err("absolute path in require() must be denied");
    assert!(
        abs_err.to_string().contains("denied"),
        "unexpected error for absolute require: {abs_err}"
    );

    mgr.reload_extension("kylver.escape")
        .expect("reload after abs");
    let sym_err = mgr
        .dispatch_action("kylver.escape", "symlink", serde_json::Value::Null)
        .expect_err("symlink escaping extension dir must be denied");
    assert!(
        sym_err.to_string().contains("symlink"),
        "unexpected error for symlink escape: {sym_err}"
    );

    mgr.reload_extension("kylver.escape")
        .expect("reload after symlink");
    let timeout_err = mgr
        .dispatch_action("kylver.escape", "pcall_spin", serde_json::Value::Null)
        .expect_err("pcall must not swallow interrupt timeout");
    assert!(
        matches!(timeout_err, LuauError::InterruptTimeout { .. }),
        "expected InterruptTimeout, got {timeout_err:?}"
    );
}

#[test]
fn host_bridge_panic_is_caught_across_luau_ffi_boundary() {
    struct PanickingBridge;
    impl HostBridge for PanickingBridge {
        fn pipewire_call(
            &self,
            _ext_id: &str,
            _method: &str,
            _params: serde_json::Value,
        ) -> HostResult<serde_json::Value> {
            panic!("simulated pipewire host panic");
        }
    }

    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("panic_probe");
    write_ext(
        &ext_dir,
        ExtensionFiles {
            manifest: r#"
id = "kylver.panic-probe"
name = "Panic Probe"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["pipewire"]
"#,
            init_luau: r#"
local M = {}
function M.init()
    return { last_err = "" }
end
function M.on_action(state, action_id)
    if action_id == "boom" then
        local ok, err = pcall(shell.pipewire.set_volume, 42, 0.5)
        state.last_err = if ok then "unexpected-ok" else tostring(err)
    end
end
function M.render_bar(state)
    return ui.text(state.last_err)
end
return M
"#,
        },
    );

    let mut mgr = load_extension(Arc::new(PanickingBridge), &ext_dir, ManifestSource::User);
    mgr.dispatch_action("kylver.panic-probe", "boom", serde_json::Value::Null)
        .expect("panic inside HostBridge must be converted to a Luau error");

    let node = mgr
        .render_bar("kylver.panic-probe", &MonitorCtx::default())
        .expect("render_bar after caught host panic");
    match node {
        ViewNode::Text { text, .. } => {
            assert!(
                text.contains("simulated pipewire host panic"),
                "expected panic message in Luau pcall error, got `{text}`"
            );
        }
        other => panic!("expected ViewNode::Text, got {other:?}"),
    }
}
