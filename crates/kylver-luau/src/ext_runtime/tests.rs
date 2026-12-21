// SPDX-License-Identifier: MIT

use std::sync::atomic::{AtomicUsize, Ordering};

use tempfile::TempDir;

use super::*;
use crate::host_bridge::{HostResult, NoopHostBridge};

fn write_ext(dir: &Path, manifest: &str, init_luau: &str) {
    std::fs::create_dir_all(dir).expect("create extension directory");
    std::fs::write(dir.join("manifest.toml"), manifest).expect("write manifest.toml");
    std::fs::write(dir.join("init.luau"), init_luau).expect("write init.luau");
}

#[derive(Default)]
struct InitCountingHostBridge {
    init_calls: AtomicUsize,
}

impl InitCountingHostBridge {
    fn init_calls(&self) -> usize {
        self.init_calls.load(Ordering::SeqCst)
    }
}

impl HostBridge for InitCountingHostBridge {
    fn compositor_call(
        &self,
        _ext_id: &str,
        method: &str,
        _params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        if method == "workspaces" {
            self.init_calls.fetch_add(1, Ordering::SeqCst);
        }
        Ok(serde_json::json!([]))
    }
}

fn write_perf(dir: &Path, label: &str, revision: u8) {
    write_ext(
        dir,
        &format!(
            r#"
id = "kylver.perf"
name = "Perf {label}"
version = "0.{revision}.0"
kinds = ["bar"]
capabilities = ["compositor", "timer", "ipc"]
"#
        ),
        &format!(
            r#"
local M = {{}}
function M.init(ctx)
    shell.compositor.workspaces()
    shell.timer.every_ms(10, "perf.tick")
    shell.ipc.register("perf-ctl", function(_action, _args, _state)
        return "v{revision}"
    end)
    return {{ label = "v{revision}:" .. ctx.version, ticks = 0 }}
end
function M.on_event(state, topic)
    if topic == "perf.tick" then
        state.ticks += 1
        return true
    end
    return false
end
function M.render_bar(state)
    return ui.text(state.label)
end
return M
"#
        ),
    );
}

fn write_pair(active_dir: &Path, disabled_dir: &Path, revision: u8, disabled_name: &str) {
    write_ext(
        active_dir,
        &format!(
            r#"
id = "kylver.active"
name = "Active"
version = "{revision}.0.0"
kinds = ["bar"]
"#
        ),
        &format!(
            r#"
local M = {{}}
function M.render_bar()
    return ui.text("active-v{revision}")
end
return M
"#
        ),
    );
    write_ext(
        disabled_dir,
        &format!(
            r#"
id = "kylver.disabled"
name = "{disabled_name}"
version = "{revision}.0.0"
kinds = ["bar"]
capabilities = ["compositor", "timer"]
"#
        ),
        &format!(
            r#"
local M = {{}}
function M.init()
    shell.compositor.workspaces()
    shell.timer.every_ms(10, "disabled.tick")
    return {{}}
end
function M.render_bar()
    return ui.text("disabled-v{revision}")
end
return M
"#
        ),
    );
}

fn write_repair_fixture(dir: &Path, name: &str, revision: u8, text: &str) {
    write_ext(
        dir,
        &format!(
            r#"
id = "kylver.broken"
name = "{name}"
version = "0.{revision}.0"
kinds = ["bar"]
"#
        ),
        &format!(
            r#"
local M = {{}}
function M.render_bar()
    return ui.text("{text}")
end
return M
"#
        ),
    );
}

#[test]
fn reload_extension_preserves_disabled_status_and_updates_metadata_until_reenabled() {
    let tmp = TempDir::new().expect("tempdir");
    let bundled_dir = tmp.path().join("bundled");
    let user_dir = tmp.path().join("user");
    let bundled_ext_dir = bundled_dir.join("perf");

    write_perf(&bundled_ext_dir, "Bundled", 1);
    let host = Arc::new(InitCountingHostBridge::default());
    let mut mgr =
        ExtensionManager::with_dirs(host.clone(), Some(bundled_dir), Some(user_dir.clone()));
    load_and_disable_perf(&mut mgr, &host);
    // Add a user override with a newer manifest and script while disabled.
    let user_ext_dir = user_dir.join("perf");
    write_perf(&user_ext_dir, "Override", 2);
    check_disabled_reload(&mut mgr, &host, &user_ext_dir);
    reenable_perf(&mut mgr, &host);
}

fn check_disabled_reload(
    mgr: &mut ExtensionManager,
    host: &InitCountingHostBridge,
    user_ext_dir: &Path,
) {
    let rev_before = mgr.state_revision();
    mgr.reload_extension("kylver.perf")
        .expect("reload disabled extension");

    assert_eq!(
        mgr.extension_status("kylver.perf"),
        Some(&ExtensionStatus::Disabled)
    );
    assert!(
        !mgr.extensions
            .get("kylver.perf")
            .expect("ext")
            .handle
            .has_lua(),
        "disabled reload must not instantiate a Luau VM"
    );
    assert_eq!(host.init_calls(), 1, "disabled reload must not run M.init");
    check_override_metadata(mgr, user_ext_dir, rev_before);
    assert!(
        mgr.render_bar("kylver.perf", &MonitorCtx::default())
            .is_none()
    );
    assert!(
        mgr.tick_timers(Instant::now() + Duration::from_secs(60))
            .is_empty()
    );
    assert!(matches!(
        mgr.on_ipc("perf-ctl", "ping", Vec::new()),
        Err(LuauError::IpcTargetNotFound(_))
    ));
}

#[test]
fn reload_all_preserves_disabled_extensions_while_reloading_active_ones() {
    let tmp = TempDir::new().expect("tempdir");
    let active_dir = tmp.path().join("active_ext");
    let disabled_dir = tmp.path().join("disabled_ext");

    write_pair(&active_dir, &disabled_dir, 1, "Disabled");
    let host = Arc::new(InitCountingHostBridge::default());
    let mut mgr = ExtensionManager::new(host.clone());
    mgr.load_extension_dir(&active_dir, ManifestSource::User)
        .expect("load active");
    mgr.load_extension_dir(&disabled_dir, ManifestSource::User)
        .expect("load disabled");
    assert_eq!(host.init_calls(), 1);

    mgr.set_enabled("kylver.disabled", false)
        .expect("disable kylver.disabled");

    // Update both extensions on disk.
    write_pair(&active_dir, &disabled_dir, 2, "Disabled Updated");
    let errs = mgr.reload_all();
    assert!(errs.is_empty(), "unexpected reload_all errors: {errs:?}");

    // Active extension reloaded and renders new output.
    assert_eq!(
        mgr.extension_status("kylver.active"),
        Some(&ExtensionStatus::Active)
    );
    check_single_reload(&mgr, "kylver.active");
    let active_node = mgr
        .render_bar("kylver.active", &MonitorCtx::default())
        .expect("active render");
    assert!(matches!(active_node, ViewNode::Text { text, .. } if text == "active-v2"));

    check_disabled_metadata(&mut mgr, &host);
    // Re-enabling loads the updated v2 script.
    mgr.set_enabled("kylver.disabled", true)
        .expect("re-enable disabled");
    assert_eq!(
        mgr.extension_status("kylver.disabled"),
        Some(&ExtensionStatus::Active)
    );
    assert_eq!(host.init_calls(), 2);
    let disabled_node = mgr
        .render_bar("kylver.disabled", &MonitorCtx::default())
        .expect("disabled render after re-enable");
    assert!(matches!(disabled_node, ViewNode::Text { text, .. } if text == "disabled-v2"));
}

fn check_disabled_metadata(mgr: &mut ExtensionManager, host: &InitCountingHostBridge) {
    // Disabled extension stayed Disabled, did not run M.init or timers, and refreshed manifest.
    assert_eq!(
        mgr.extension_status("kylver.disabled"),
        Some(&ExtensionStatus::Disabled)
    );
    assert!(
        !mgr.extensions
            .get("kylver.disabled")
            .expect("ext")
            .handle
            .has_lua()
    );
    assert_eq!(host.init_calls(), 1);
    check_updated_disabled(mgr);
}

#[test]
fn reload_extension_keeps_disabled_status_on_invalid_manifest() {
    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("broken_manifest_ext");

    write_repair_fixture(&ext_dir, "Broken", 1, "ok");
    let mut mgr = ExtensionManager::new(Arc::new(NoopHostBridge));
    mgr.load_extension_dir(&ext_dir, ManifestSource::User)
        .expect("load");
    mgr.set_enabled("kylver.broken", false).expect("disable");

    // Break manifest.toml while disabled.
    std::fs::write(ext_dir.join("manifest.toml"), "not = [valid toml")
        .expect("write invalid manifest");

    check_broken_reload(&mut mgr);
    // Fix manifest.toml, reload, then re-enable.
    write_repair_fixture(&ext_dir, "Fixed", 2, "fixed");
    mgr.reload_extension("kylver.broken")
        .expect("reload fixed manifest");
    assert_eq!(
        mgr.extension_status("kylver.broken"),
        Some(&ExtensionStatus::Disabled)
    );
    assert_eq!(
        mgr.extension_manifest("kylver.broken")
            .expect("manifest")
            .version,
        "0.2.0"
    );

    mgr.set_enabled("kylver.broken", true)
        .expect("re-enable fixed extension");
    assert_eq!(
        mgr.extension_status("kylver.broken"),
        Some(&ExtensionStatus::Active)
    );
    let node = mgr
        .render_bar("kylver.broken", &MonitorCtx::default())
        .expect("render fixed");
    assert!(matches!(node, ViewNode::Text { text, .. } if text == "fixed"));
}

fn load_and_disable_perf(mgr: &mut ExtensionManager, host: &InitCountingHostBridge) {
    let errs = mgr.discover_and_load();
    assert!(errs.is_empty(), "unexpected load errors: {errs:?}");
    assert_eq!(host.init_calls(), 1);
    assert_eq!(
        mgr.extension_status("kylver.perf"),
        Some(&ExtensionStatus::Active)
    );
    let reply = mgr
        .on_ipc("perf-ctl", "ping", Vec::new())
        .expect("ipc active");
    assert_eq!(reply, serde_json::json!("v1"));

    mgr.set_enabled("kylver.perf", false)
        .expect("disable extension");
    assert_eq!(
        mgr.extension_status("kylver.perf"),
        Some(&ExtensionStatus::Disabled)
    );
    assert!(
        !mgr.extensions
            .get("kylver.perf")
            .expect("ext")
            .handle
            .has_lua()
    );
}

fn reenable_perf(mgr: &mut ExtensionManager, host: &InitCountingHostBridge) {
    // Re-enabling activates the reloaded user override manifest and script.
    mgr.set_enabled("kylver.perf", true)
        .expect("re-enable reloaded extension");
    assert_eq!(
        mgr.extension_status("kylver.perf"),
        Some(&ExtensionStatus::Active)
    );
    assert_eq!(host.init_calls(), 2);
    check_single_reload(mgr, "kylver.perf");
    let node = mgr
        .render_bar("kylver.perf", &MonitorCtx::default())
        .expect("render after re-enable");
    assert!(matches!(node, ViewNode::Text { text, .. } if text == "v2:0.2.0"));
    assert_eq!(
        mgr.on_ipc("perf-ctl", "ping", Vec::new())
            .expect("ipc after re-enable"),
        serde_json::json!("v2")
    );
    let ticked = mgr.tick_timers(Instant::now() + Duration::from_secs(60));
    assert_eq!(ticked, vec!["kylver.perf".to_owned()]);
}

fn check_override_metadata(mgr: &ExtensionManager, user_ext_dir: &Path, rev_before: u64) {
    assert_eq!(
        mgr.extension_source("kylver.perf"),
        Some(ManifestSource::User)
    );
    assert_eq!(
        mgr.extensions.get("kylver.perf").expect("ext").handle.dir(),
        user_ext_dir
    );
    let manifest = mgr
        .extension_manifest("kylver.perf")
        .expect("reloaded manifest");
    assert_eq!(manifest.name, "Perf Override");
    assert_eq!(manifest.version, "0.2.0");
    check_single_reload(mgr, "kylver.perf");
    assert!(mgr.state_revision() > rev_before);
}

fn check_updated_disabled(mgr: &mut ExtensionManager) {
    assert_eq!(
        mgr.extension_manifest("kylver.disabled")
            .expect("manifest")
            .version,
        "2.0.0"
    );
    check_single_reload(mgr, "kylver.disabled");
    assert!(
        mgr.render_bar("kylver.disabled", &MonitorCtx::default())
            .is_none()
    );
    assert!(
        mgr.tick_timers(Instant::now() + Duration::from_secs(60))
            .is_empty()
    );
}

fn check_broken_reload(mgr: &mut ExtensionManager) {
    let rev_before = mgr.state_revision();
    assert!(mgr.reload_extension("kylver.broken").is_err());
    assert_eq!(
        mgr.extension_status("kylver.broken"),
        Some(&ExtensionStatus::Disabled),
        "invalid manifest reload while disabled must keep Disabled status"
    );
    assert!(
        !mgr.extensions
            .get("kylver.broken")
            .expect("ext")
            .handle
            .has_lua()
    );
    let rendered = mgr.render_bar("kylver.broken", &MonitorCtx::default());
    assert!(
        rendered.is_none(),
        "disabled extension must not render an error badge"
    );
    assert_eq!(mgr.diagnostics("kylver.broken").expect("diag").errors, 1);
    assert!(mgr.state_revision() > rev_before);
}

fn check_single_reload(mgr: &ExtensionManager, id: &str) {
    assert_eq!(mgr.diagnostics(id).expect("diag").reloads, 1);
}

#[test]
fn on_event_explicit_false_overrides_topic_callback() {
    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("quiet_ext");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.quiet"
name = "Quiet"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["compositor"]
"#,
    )
    .expect("manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local M = {}
function M.init()
    local state = { last = nil }
    shell.compositor.on_change(function() end)
    return state
end
function M.on_event(state, topic, payload)
    if topic ~= "compositor.changed" then return false end
    if payload.value == state.last then return false end
    state.last = payload.value
    return true
end
function M.render_bar(state)
    return ui.text(tostring(state.last or "none"))
end
return M
"#,
    )
    .expect("init.luau");

    let mut mgr = ExtensionManager::new(Arc::new(NoopHostBridge));
    mgr.load_extension_dir(&ext_dir, ManifestSource::User)
        .expect("load");
    let _ = mgr.render_bar("test.quiet", &MonitorCtx::default());

    let changed = mgr.deliver_event("compositor.changed", serde_json::json!({ "value": 1 }));
    assert_eq!(changed, vec!["test.quiet".to_owned()]);

    let unchanged = mgr.deliver_event("compositor.changed", serde_json::json!({ "value": 1 }));
    assert!(unchanged.is_empty());
}

#[test]
fn discover_and_load_with_disabled_skips_vm_creation_until_enabled() {
    let tmp = TempDir::new().expect("tempdir");
    let bundled = tmp.path().join("bundled");
    write_counting_bar_ext(&bundled, "lazy_ext", "test.lazy", "ready");

    let host = Arc::new(InitCountingHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(host.clone(), Some(bundled), None);
    let disabled = BTreeSet::from(["test.lazy".to_owned()]);

    let errors = mgr.discover_and_load_with_disabled(&disabled);
    assert!(errors.is_empty());
    assert_disabled_without_vm(&mgr, "test.lazy");
    assert_eq!(host.init_calls(), 0);
    assert!(
        mgr.render_bar("test.lazy", &MonitorCtx::default())
            .is_none()
    );

    mgr.set_enabled("test.lazy", true).expect("enable lazy ext");
    assert_eq!(host.init_calls(), 1);
    assert_eq!(
        mgr.extension_status("test.lazy"),
        Some(&ExtensionStatus::Active)
    );
    assert!(
        mgr.extensions
            .get("test.lazy")
            .expect("ext")
            .handle
            .has_lua()
    );
    assert!(matches!(
        mgr.render_bar("test.lazy", &MonitorCtx::default()),
        Some(ViewNode::Text { text, .. }) if text == "ready"
    ));
}

fn write_counting_bar_ext(root: &Path, dir_name: &str, id: &str, label: &str) {
    write_ext(
        &root.join(dir_name),
        &format!(
            r#"
id = "{id}"
name = "{label}"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["compositor"]
"#
        ),
        &format!(
            r#"
local M = {{}}
function M.init()
    shell.compositor.workspaces()
    return {{}}
end
function M.render_bar()
    return ui.text("{label}")
end
return M
"#
        ),
    );
}

fn assert_disabled_without_vm(mgr: &ExtensionManager, id: &str) {
    assert_eq!(mgr.extension_status(id), Some(&ExtensionStatus::Disabled));
    assert!(!mgr.extensions.get(id).expect("ext").handle.has_lua());
}

#[test]
fn discover_and_load_reuses_disabled_set_when_new_extension_is_added() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("extensions");
    write_counting_bar_ext(&root, "disabled_at_boot", "test.disabled", "Disabled");

    let host = Arc::new(InitCountingHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(host.clone(), None, Some(root.clone()));
    let disabled = BTreeSet::from([
        " test.disabled ".to_owned(),
        "test.future_disabled".to_owned(),
    ]);

    assert!(mgr.discover_and_load_with_disabled(&disabled).is_empty());
    assert_eq!(host.init_calls(), 0);
    assert_disabled_without_vm(&mgr, "test.disabled");

    write_counting_bar_ext(&root, "installed_later", "test.added", "Added");
    write_counting_bar_ext(
        &root,
        "future_disabled",
        "test.future_disabled",
        "FutureDisabled",
    );

    assert!(mgr.discover_and_load().is_empty());
    assert_eq!(host.init_calls(), 1);
    assert_disabled_without_vm(&mgr, "test.disabled");
    assert_disabled_without_vm(&mgr, "test.future_disabled");
    assert_eq!(
        mgr.extension_status("test.added"),
        Some(&ExtensionStatus::Active)
    );
}

#[test]
fn discover_and_load_tracks_runtime_enable_and_disable_changes() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("extensions");
    write_counting_bar_ext(&root, "disabled_ext", "test.disabled", "Disabled");
    write_counting_bar_ext(&root, "active_ext", "test.active", "Active");

    let host = Arc::new(InitCountingHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(host.clone(), None, Some(root));
    let disabled = BTreeSet::from(["test.disabled".to_owned()]);

    assert!(mgr.discover_and_load_with_disabled(&disabled).is_empty());
    assert_eq!(host.init_calls(), 1);

    mgr.set_enabled("test.active", false)
        .expect("disable active ext");
    mgr.set_enabled("test.disabled", true)
        .expect("enable disabled ext");
    assert_eq!(host.init_calls(), 2);

    assert!(mgr.discover_and_load().is_empty());
    assert_eq!(host.init_calls(), 3);
    assert_disabled_without_vm(&mgr, "test.active");
    assert_eq!(
        mgr.extension_status("test.disabled"),
        Some(&ExtensionStatus::Active)
    );
}
