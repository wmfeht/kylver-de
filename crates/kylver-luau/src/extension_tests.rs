// SPDX-License-Identifier: MIT

use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use tempfile::TempDir;

use crate::*;

mod isolation;
mod lifecycle;
mod lock;
mod rendering;
mod sandbox;
mod security;
mod view_nodes;

fn assert_error_badge(badge: ViewNode) {
    assert!(matches!(
        badge,
        ViewNode::BarIconButton {
            slot: BarSlotKind::Status,
            color: Some(c),
            ..
        } if c == "urgent"
    ));
}

struct ExtensionFiles {
    manifest: &'static str,
    init_luau: &'static str,
}

fn write_ext(dir: &Path, files: ExtensionFiles) {
    std::fs::create_dir_all(dir).expect("create extension directory");
    std::fs::write(dir.join("manifest.toml"), files.manifest).expect("write manifest.toml");
    std::fs::write(dir.join("init.luau"), files.init_luau).expect("write init.luau");
}

fn load_extension(
    host: Arc<dyn HostBridge>,
    dir: &Path,
    source: ManifestSource,
) -> ExtensionManager {
    let mut mgr = ExtensionManager::new(host);
    mgr.load_extension_dir(dir, source)
        .unwrap_or_else(|err| panic!("load {}: {err}", dir.display()));
    mgr
}

struct ServiceCall {
    ext_id: String,
    domain: ServiceDomain,
    method: String,
    params: serde_json::Value,
}

type ServiceLog = Arc<Mutex<Vec<ServiceCall>>>;
type ServiceReply = fn(ServiceDomain, &str) -> HostResult<serde_json::Value>;

// Record at the generic dispatcher so the tests exercise HostBridge's domain routing.
fn recording_host(reply: ServiceReply) -> (Arc<dyn HostBridge>, ServiceLog) {
    struct Recorder {
        calls: ServiceLog,
        reply: ServiceReply,
    }
    impl HostBridge for Recorder {
        fn service_call(
            &self,
            ext_id: &str,
            domain: ServiceDomain,
            method: &str,
            params: serde_json::Value,
        ) -> HostResult<serde_json::Value> {
            self.calls
                .lock()
                .expect("lock service calls")
                .push(ServiceCall {
                    ext_id: ext_id.to_owned(),
                    domain,
                    method: method.to_owned(),
                    params,
                });
            (self.reply)(domain, method)
        }
    }
    let calls = ServiceLog::default();
    let host = Recorder {
        calls: Arc::clone(&calls),
        reply,
    };
    (Arc::new(host), calls)
}

fn recorded_methods<'a>(
    calls: &'a [ServiceCall],
    expected_id: &str,
) -> Vec<(ServiceDomain, &'a str)> {
    calls
        .iter()
        .map(|call| {
            assert_eq!(call.ext_id, expected_id);
            (call.domain, call.method.as_str())
        })
        .collect()
}

#[derive(Default)]
struct MockHostBridge {
    compositor_calls: Mutex<Vec<(String, String, serde_json::Value)>>,
    ui_commands: Mutex<Vec<(String, UiCommand)>>,
    fs_files: Mutex<std::collections::BTreeMap<String, String>>,
}

impl HostBridge for MockHostBridge {
    fn compositor_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.compositor_calls
            .lock()
            .expect("lock compositor_calls")
            .push((ext_id.to_owned(), method.to_owned(), params));
        match method {
            "workspaces" => Ok(serde_json::json!([
                { "id": 1, "active": true },
                { "id": 2, "active": false }
            ])),
            _ => Ok(serde_json::json!({ "ok": true })),
        }
    }

    fn ui_command(&self, ext_id: &str, command: UiCommand) -> HostResult<serde_json::Value> {
        self.ui_commands
            .lock()
            .expect("lock ui_commands")
            .push((ext_id.to_owned(), command));
        Ok(serde_json::json!({ "handled": true }))
    }

    fn fs_read(&self, _ext_id: &str, path: &str) -> HostResult<String> {
        self.fs_files
            .lock()
            .expect("lock fs_files")
            .get(path)
            .cloned()
            .ok_or_else(|| HostError::NotFound(path.to_owned()))
    }
}

#[test]
fn capability_gating_denies_undeclared_host_apis_and_topics() {
    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("restricted");
    write_ext(
        &ext_dir,
        ExtensionFiles {
            manifest: r#"
id = "kylver.restricted"
name = "Restricted"
version = "0.1.0"
kinds = ["bar"]
capabilities = []
"#,
            init_luau: r#"
local M = {}

function M.init()
    return {}
end

function M.on_action(_state, action_id)
    if action_id == "read_fs" then
        shell.fs.read("/etc/hosts")
    elseif action_id == "call_compositor" then
        shell.compositor.workspaces()
    elseif action_id == "sub_pipewire" then
        shell.on("pipewire.changed")
    end
end

function M.render_bar()
    return ui.text("safe")
end

return M
"#,
        },
    );

    let host = Arc::new(MockHostBridge::default());
    let mut mgr = load_extension(host, &ext_dir, ManifestSource::User);

    let err = mgr
        .dispatch_action("kylver.restricted", "read_fs", serde_json::Value::Null)
        .expect_err("fs.read without capability must fail");
    assert!(
        err.to_string().contains("capability denied"),
        "unexpected error: {err}"
    );

    // Reload to reset status from Error -> Active before checking next capability gate.
    mgr.reload_extension("kylver.restricted")
        .expect("reload restricted");
    let err = mgr
        .dispatch_action(
            "kylver.restricted",
            "call_compositor",
            serde_json::Value::Null,
        )
        .expect_err("compositor call without capability must fail");
    assert!(err.to_string().contains("compositor"), "got: {err}");

    mgr.reload_extension("kylver.restricted")
        .expect("reload restricted again");
    let err = mgr
        .dispatch_action("kylver.restricted", "sub_pipewire", serde_json::Value::Null)
        .expect_err("pipewire topic subscription without capability must fail");
    assert!(err.to_string().contains("pipewire"), "got: {err}");
}

#[test]
fn capability_gating_denies_config_write_and_sensitive_host_apis() {
    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("no_caps");
    write_ext(
        &ext_dir,
        ExtensionFiles {
            manifest: r#"
id = "kylver.no-caps"
name = "No Caps"
version = "0.1.0"
kinds = ["bar"]
capabilities = []
"#,
            init_luau: r#"
local M = {}
function M.on_action(_state, action_id)
    if action_id == "config_update" then
        shell.config.update_self({ foo = "bar" })
    elseif action_id == "http_get" then
        shell.http.get("https://example.com")
    elseif action_id == "process_run" then
        shell.process.run("echo", { "hi" })
    elseif action_id == "timer_after" then
        shell.timer.after_ms(50, "t")
    elseif action_id == "clipboard_copy" then
        shell.clipboard.copy("secret")
    elseif action_id == "notifications_status" then
        shell.notifications.status()
    elseif action_id == "ui_toggle" then
        shell.ui.toggle_panel("kylver.no-caps")
    end
end
return M
"#,
        },
    );

    let mut mgr = load_extension(
        Arc::new(MockHostBridge::default()),
        &ext_dir,
        ManifestSource::User,
    );

    for (action_id, expected_cap) in [
        ("config_update", "config"),
        ("http_get", "http"),
        ("process_run", "process"),
        ("timer_after", "timer"),
        ("clipboard_copy", "clipboard"),
        ("notifications_status", "notifications"),
        ("ui_toggle", "ui"),
    ] {
        let err = mgr
            .dispatch_action("kylver.no-caps", action_id, serde_json::Value::Null)
            .expect_err("undeclared capability must be denied");
        let msg = err.to_string();
        assert!(
            msg.contains("capability denied") && msg.contains(expected_cap),
            "action `{action_id}` expected capability `{expected_cap}` denial, got: {msg}"
        );
        mgr.reload_extension("kylver.no-caps")
            .expect("reload to reset Active status");
    }
}
