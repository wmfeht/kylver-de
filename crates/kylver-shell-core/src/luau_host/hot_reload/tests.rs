// SPDX-License-Identifier: MIT

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};

use kylver_luau::{
    ExtensionManager, ExtensionStatus, HostBridge, HostResult, MonitorCtx, ViewNode,
};
use kylver_services::ExtensionsConfig;
use tempfile::TempDir;

use super::reload_path;
use crate::luau_host::sync_extensions_config;

#[derive(Default)]
struct PerExtInitCounter {
    counts: Mutex<HashMap<String, usize>>,
}

impl PerExtInitCounter {
    fn count(&self, ext_id: &str) -> usize {
        self.counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(ext_id)
            .copied()
            .unwrap_or(0)
    }
}

impl HostBridge for PerExtInitCounter {
    fn compositor_call(
        &self,
        ext_id: &str,
        method: &str,
        _params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        if method == "workspaces" {
            let mut counts = self
                .counts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *counts.entry(ext_id.to_owned()).or_insert(0) += 1;
        }
        Ok(serde_json::json!([]))
    }
}

fn write_ext(root: &Path, dir_name: &str, id: &str, label: &str) -> std::path::PathBuf {
    let dir = root.join(dir_name);
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(
        dir.join("manifest.toml"),
        format!(
            r#"
id = "{id}"
name = "{label}"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["compositor"]
"#
        ),
    )
    .expect("manifest");
    std::fs::write(
        dir.join("init.luau"),
        format!(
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
    )
    .expect("init.luau");
    dir
}

#[test]
fn unknown_path_rediscovery_keeps_disabled_extensions_uninitialized() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("extensions");
    write_ext(&root, "disabled_ext", "test.disabled", "Disabled");

    let host = Arc::new(PerExtInitCounter::default());
    let mut mgr = ExtensionManager::with_dirs(host.clone(), None, Some(root.clone()));

    let disabled = BTreeSet::from(["test.disabled".to_owned()]);
    assert!(mgr.discover_and_load_with_disabled(&disabled).is_empty());
    assert_eq!(host.count("test.disabled"), 0);
    assert_eq!(
        mgr.extension_status("test.disabled"),
        Some(&ExtensionStatus::Disabled)
    );

    let added_dir = write_ext(&root, "added_ext", "test.added", "Added");
    assert!(reload_path(&mut mgr, &added_dir.join("manifest.toml")));

    assert_eq!(host.count("test.disabled"), 0);
    assert_eq!(
        mgr.extension_status("test.disabled"),
        Some(&ExtensionStatus::Disabled)
    );
    assert_eq!(host.count("test.added"), 1);
    assert_eq!(
        mgr.extension_status("test.added"),
        Some(&ExtensionStatus::Active)
    );
    assert!(matches!(
        mgr.render_bar("test.added", &MonitorCtx::default()),
        Some(ViewNode::Text { text, .. }) if text == "Added"
    ));
}

#[test]
fn unknown_path_rediscovery_respects_disabled_ids_synced_before_install() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("extensions");
    write_ext(&root, "active_ext", "test.active", "Active");

    let host = Arc::new(PerExtInitCounter::default());
    let mut mgr = ExtensionManager::with_dirs(host.clone(), None, Some(root.clone()));
    assert!(mgr.discover_and_load().is_empty());

    let mut ext_cfg = ExtensionsConfig::default();
    ext_cfg.set_disabled("test.later", true);
    sync_extensions_config(&mut mgr, &ext_cfg);

    let later_dir = write_ext(&root, "later_ext", "test.later", "Later");
    assert!(reload_path(&mut mgr, &later_dir.join("manifest.toml")));

    assert_eq!(host.count("test.later"), 0);
    assert_eq!(
        mgr.extension_status("test.later"),
        Some(&ExtensionStatus::Disabled)
    );
    assert_eq!(
        mgr.extension_status("test.active"),
        Some(&ExtensionStatus::Active)
    );
}
