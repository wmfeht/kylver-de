// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use kylver_luau::{
    DefaultValue, FocusPolicy, PluginKind, PluginManifest, SettingFieldSchema,
    WorkspaceLayoutConfig,
};
use kylver_protocol::ipc::{ControlRequest, ControlResponse};
use kylver_services::{EditorTarget, prepare_editor_target};
use kylver_tokens::{XdgEnv, kylver_layered_asset_dirs};
use serde_json::Value;

use crate::host::{HostResult, LayoutPluginSummary, LiveSettingsHost, format_theme_display_name};

const CANONICAL_LAYOUT_ORDER: [&str; 4] = [
    "kylver.master",
    "kylver.dwindle",
    "kylver.scroll",
    "kylver.floating",
];
const MAX_WORKSPACE_INDEX: u32 = 10;

#[derive(Default)]
struct DiscoveredLayout {
    bundled: Option<(PathBuf, PluginManifest)>,
    user: Option<(PathBuf, PluginManifest)>,
}

pub(in crate::host) fn list_layouts(host: &LiveSettingsHost) -> Vec<LayoutPluginSummary> {
    let user_root = host.config_root().join("layouts");
    let cfg = workspace_layouts(host);
    let mut map: BTreeMap<String, DiscoveredLayout> = BTreeMap::new();

    for root in bundled_layout_roots(host, &user_root) {
        collect_manifests(&root, false, &mut map);
    }
    collect_manifests(&user_root, true, &mut map);

    let mut summaries: BTreeMap<String, LayoutPluginSummary> = map
        .into_iter()
        .map(|(id, disc)| {
            let mut summary = build_summary(&id, disc, &user_root);
            summary.enabled = !cfg.is_disabled(&summary.id);
            (id, summary)
        })
        .collect();

    merge_ipc_layouts(host, &cfg, &mut summaries, &user_root);
    sort_summaries(summaries.into_values().collect())
}

pub(in crate::host) fn reload_layouts(host: &LiveSettingsHost) -> HostResult {
    match host.send_ipc(&ControlRequest::LayoutReload)? {
        ControlResponse::Ok { .. } => Ok(()),
        ControlResponse::Err { message } => Err(message),
    }
}

pub(in crate::host) fn set_layout_enabled(
    host: &LiveSettingsHost,
    id: &str,
    enabled: bool,
) -> HostResult {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Err("Layout id must not be empty".to_owned());
    }
    let path = layouts_config_path(host);
    let mut cfg = WorkspaceLayoutConfig::load_from_path(&path).unwrap_or_default();
    cfg.set_enabled(trimmed, enabled);
    cfg.save_atomic(&path)
        .map_err(|err| format!("Failed to save layouts.toml: {err}"))
}

pub(in crate::host) fn workspace_layouts(host: &LiveSettingsHost) -> WorkspaceLayoutConfig {
    let path = layouts_config_path(host);
    WorkspaceLayoutConfig::load_from_path(&path).unwrap_or_default()
}

pub(in crate::host) fn set_workspace_layout_assignment(
    host: &LiveSettingsHost,
    workspace: u32,
    layout_id: Option<&str>,
) -> HostResult {
    if !(1..=MAX_WORKSPACE_INDEX).contains(&workspace) {
        return Err(format!(
            "Workspace index {workspace} out of range (expected 1..={MAX_WORKSPACE_INDEX})"
        ));
    }
    let path = layouts_config_path(host);
    let mut cfg = WorkspaceLayoutConfig::load_from_path(&path).unwrap_or_default();
    match layout_id.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) => {
            cfg.workspaces.insert(workspace, id.to_owned());
        }
        None => {
            cfg.workspaces.remove(&workspace);
        }
    }
    cfg.save_atomic(&path)
        .map_err(|err| format!("Failed to save layouts.toml: {err}"))
}

pub(in crate::host) fn update_layout_default(
    host: &LiveSettingsHost,
    id: &str,
    key: &str,
    value: Value,
) -> HostResult {
    let trimmed_key = key.trim();
    if trimmed_key.is_empty() {
        return Err("Layout default key must not be empty".to_owned());
    }
    let toml_val = json_to_toml(&value)?;
    let summary = list_layouts(host)
        .into_iter()
        .find(|entry| entry.id == id)
        .ok_or_else(|| format!("Layout plugin `{id}` not found"))?;
    let (manifest_path, _) = prepare_editor_target(&summary.manifest_target)
        .map_err(|err| format!("Failed to prepare layout manifest: {err}"))?;
    write_manifest_default(&manifest_path, trimmed_key, toml_val)?;
    let _ = reload_layouts(host);
    Ok(())
}

fn layouts_config_path(host: &LiveSettingsHost) -> PathBuf {
    host.layouts_config_path
        .clone()
        .unwrap_or_else(|| host.config_root().join("layouts.toml"))
}

fn bundled_layout_roots(host: &LiveSettingsHost, user_root: &Path) -> Vec<PathBuf> {
    if let Some(xdg) = &host.service_paths.xdg_env {
        bundled_layout_roots_with(xdg, None, !host.isolated_paths, user_root)
    } else if !host.isolated_paths {
        let env = XdgEnv::from_env();
        let env_dir = std::env::var_os("KYLVER_LAYOUTS_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        bundled_layout_roots_with(&env, env_dir.as_deref(), true, user_root)
    } else {
        Vec::new()
    }
}

pub(in crate::host) fn bundled_layout_roots_with(
    env: &XdgEnv,
    env_dir: Option<&Path>,
    include_dev_tree: bool,
    user_root: &Path,
) -> Vec<PathBuf> {
    let canon_user = fs::canonicalize(user_root).unwrap_or_else(|_| user_root.to_path_buf());
    kylver_layered_asset_dirs(env, "layouts", env_dir, None, include_dev_tree)
        .into_iter()
        .filter(|root| {
            let canon_root = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
            canon_root != canon_user
        })
        .collect()
}

fn collect_manifests(root: &Path, is_user: bool, out: &mut BTreeMap<String, DiscoveredLayout>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let manifest_path = dir.join("manifest.toml");
        if !manifest_path.is_file() {
            continue;
        }
        let Ok(manifest) = PluginManifest::from_file(&manifest_path) else {
            continue;
        };
        if manifest.kind != PluginKind::Layout {
            continue;
        }
        let slot = out.entry(manifest.id.clone()).or_default();
        if is_user {
            slot.user = Some((dir, manifest));
        } else {
            slot.bundled = Some((dir, manifest));
        }
    }
}

fn build_summary(id: &str, disc: DiscoveredLayout, user_root: &Path) -> LayoutPluginSummary {
    let slug = id.strip_prefix("kylver.").unwrap_or(id);
    let is_bundled = disc.bundled.is_some();
    let is_override = disc.bundled.is_some() && disc.user.is_some();
    let bundled_dir = disc.bundled.as_ref().map(|(dir, _)| dir.clone());
    let (_, manifest) = disc
        .user
        .as_ref()
        .or(disc.bundled.as_ref())
        .expect("discovered layout always has bundled or user manifest");
    let user_dir = disc
        .user
        .as_ref()
        .map_or_else(|| user_root.join(slug), |(dir, _)| dir.clone());
    let entry_file = if manifest.entry.trim().is_empty() {
        "layout.luau".to_owned()
    } else {
        manifest.entry.clone()
    };

    let manifest_target =
        editor_target_for_file(bundled_dir.as_deref(), &user_dir, "manifest.toml");
    let script_target = editor_target_for_file(bundled_dir.as_deref(), &user_dir, &entry_file);

    LayoutPluginSummary {
        id: manifest.id.clone(),
        name: manifest.name.clone(),
        version: manifest.version.clone(),
        description: manifest.description.clone(),
        icon: manifest.icon.clone(),
        focus_policy: manifest.focus_policy,
        is_bundled,
        is_override,
        enabled: true,
        entry_file,
        manifest_target,
        script_target,
        defaults: manifest.defaults.clone(),
        settings_schema: manifest.settings_schema.clone(),
    }
}

fn editor_target_for_file(
    bundled_dir: Option<&Path>,
    user_dir: &Path,
    entry_file: &str,
) -> EditorTarget {
    let user_file = user_dir.join(entry_file);
    if user_file.is_file() || bundled_dir.is_none() {
        return EditorTarget::File(user_file);
    }
    EditorTarget::BundledPlugin {
        bundled_dir: bundled_dir.expect("checked Some above").to_path_buf(),
        user_dir: user_dir.to_path_buf(),
        entry_file: entry_file.to_owned(),
    }
}

fn merge_ipc_layouts(
    host: &LiveSettingsHost,
    cfg: &WorkspaceLayoutConfig,
    summaries: &mut BTreeMap<String, LayoutPluginSummary>,
    user_root: &Path,
) {
    let Ok(ControlResponse::Ok {
        data: Some(val), ..
    }) = host.send_ipc(&ControlRequest::LayoutList)
    else {
        return;
    };
    merge_ipc_entries(&val, cfg, summaries, user_root);
    merge_ipc_ids(&val, cfg, summaries, user_root);
}

fn merge_ipc_entries(
    val: &Value,
    cfg: &WorkspaceLayoutConfig,
    summaries: &mut BTreeMap<String, LayoutPluginSummary>,
    user_root: &Path,
) {
    let Some(entries) = val.get("entries").and_then(Value::as_array) else {
        return;
    };
    for item in entries {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        let ipc_enabled = item.get("enabled").and_then(Value::as_bool);
        if let Some(existing) = summaries.get_mut(id) {
            if let Some(flag) = ipc_enabled {
                existing.enabled = existing.enabled && flag;
            }
        } else {
            let mut summary = summary_from_ipc_entry(id, item, user_root);
            summary.enabled = !cfg.is_disabled(&summary.id) && ipc_enabled.unwrap_or(true);
            summaries.insert(id.to_owned(), summary);
        }
    }
}

fn merge_ipc_ids(
    val: &Value,
    cfg: &WorkspaceLayoutConfig,
    summaries: &mut BTreeMap<String, LayoutPluginSummary>,
    user_root: &Path,
) {
    let Some(ids) = val.get("layouts").and_then(Value::as_array) else {
        return;
    };
    for id in ids.iter().filter_map(Value::as_str) {
        summaries.entry(id.to_owned()).or_insert_with(|| {
            let mut summary = fallback_summary(id, user_root);
            summary.enabled = !cfg.is_disabled(&summary.id);
            summary
        });
    }
}

fn ipc_editor_targets(
    id: &str,
    item: &Value,
    entry_file: &str,
    user_root: &Path,
) -> (bool, EditorTarget, EditorTarget) {
    let slug = id.strip_prefix("kylver.").unwrap_or(id);
    let is_user_dir = item
        .get("is_user_dir")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let ipc_dir = item
        .get("dir")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .filter(|p| p.is_dir());
    let bundled_dir = if is_user_dir { None } else { ipc_dir.clone() };
    let user_dir = if is_user_dir {
        ipc_dir.unwrap_or_else(|| user_root.join(slug))
    } else {
        user_root.join(slug)
    };
    let manifest_target =
        editor_target_for_file(bundled_dir.as_deref(), &user_dir, "manifest.toml");
    let script_target = editor_target_for_file(bundled_dir.as_deref(), &user_dir, entry_file);
    (bundled_dir.is_some(), manifest_target, script_target)
}

fn summary_from_ipc_entry(id: &str, item: &Value, user_root: &Path) -> LayoutPluginSummary {
    let slug = id.strip_prefix("kylver.").unwrap_or(id);
    let entry_file = item
        .get("entry")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("layout.luau")
        .to_owned();
    let (is_bundled, manifest_target, script_target) =
        ipc_editor_targets(id, item, &entry_file, user_root);
    let focus_policy = item
        .get("focus_policy")
        .and_then(|v| serde_json::from_value::<FocusPolicy>(v.clone()).ok())
        .unwrap_or(if id.ends_with(".floating") || id == "floating" {
            FocusPolicy::Click
        } else {
            FocusPolicy::Hover
        });
    let defaults: BTreeMap<String, DefaultValue> = item
        .get("defaults")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let settings_schema: Vec<SettingFieldSchema> = item
        .get("settings_schema")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    LayoutPluginSummary {
        id: id.to_owned(),
        name: item
            .get("name")
            .and_then(Value::as_str)
            .map_or_else(|| format_theme_display_name(slug), str::to_owned),
        version: item
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        description: item
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        icon: item.get("icon").and_then(Value::as_str).map(str::to_owned),
        focus_policy,
        is_bundled,
        is_override: false,
        enabled: true,
        manifest_target,
        script_target,
        entry_file,
        defaults,
        settings_schema,
    }
}

fn fallback_summary(id: &str, user_root: &Path) -> LayoutPluginSummary {
    let slug = id.strip_prefix("kylver.").unwrap_or(id);
    let user_dir = user_root.join(slug);
    LayoutPluginSummary {
        id: id.to_owned(),
        name: format_theme_display_name(slug),
        version: String::new(),
        description: String::new(),
        icon: None,
        focus_policy: if id.ends_with(".floating") || id == "floating" {
            FocusPolicy::Click
        } else {
            FocusPolicy::Hover
        },
        is_bundled: false,
        is_override: false,
        enabled: true,
        entry_file: "layout.luau".to_owned(),
        manifest_target: EditorTarget::File(user_dir.join("manifest.toml")),
        script_target: EditorTarget::File(user_dir.join("layout.luau")),
        defaults: BTreeMap::new(),
        settings_schema: Vec::new(),
    }
}

fn sort_summaries(mut list: Vec<LayoutPluginSummary>) -> Vec<LayoutPluginSummary> {
    list.sort_by(|a, b| {
        let rank = |id: &str| {
            CANONICAL_LAYOUT_ORDER
                .iter()
                .position(|known| *known == id)
                .unwrap_or(CANONICAL_LAYOUT_ORDER.len())
        };
        rank(&a.id).cmp(&rank(&b.id)).then_with(|| a.id.cmp(&b.id))
    });
    list
}

fn write_manifest_default(path: &Path, key: &str, toml_val: toml::Value) -> HostResult {
    let raw = fs::read_to_string(path)
        .map_err(|err| format!("Failed to read {}: {err}", path.display()))?;
    let mut doc: toml::Value =
        toml::from_str(&raw).map_err(|err| format!("Failed to parse {}: {err}", path.display()))?;
    let Some(root) = doc.as_table_mut() else {
        return Err(format!("Manifest {} is not a TOML table", path.display()));
    };
    let defaults = root
        .entry("defaults")
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
    let Some(defaults_table) = defaults.as_table_mut() else {
        return Err(format!(
            "Manifest {} `[defaults]` is not a TOML table",
            path.display()
        ));
    };
    defaults_table.insert(key.to_owned(), toml_val);
    let rendered = toml::to_string_pretty(&doc)
        .map_err(|err| format!("Failed to serialize {}: {err}", path.display()))?;
    write_atomic(path, rendered.as_bytes())
}

fn json_to_toml(value: &Value) -> HostResult<toml::Value> {
    match value {
        Value::Bool(b) => Ok(toml::Value::Boolean(*b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(toml::Value::Integer(i))
            } else if let Some(f) = n.as_f64() {
                Ok(toml::Value::Float(f))
            } else {
                Err(format!("Unsupported numeric default `{n}`"))
            }
        }
        Value::String(s) => Ok(toml::Value::String(s.clone())),
        other => Err(format!(
            "Layout manifest defaults only support bool, number, or string values (got {other})"
        )),
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> HostResult {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("manifest.toml");
    let tmp = parent.join(format!(".{file_name}.tmp.{}", std::process::id()));
    let mut file = fs::File::create(&tmp)
        .map_err(|err| format!("Failed to create {}: {err}", tmp.display()))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|err| {
            let _ = fs::remove_file(&tmp);
            format!("Failed to write {}: {err}", tmp.display())
        })?;
    fs::rename(&tmp, path).map_err(|err| {
        let _ = fs::remove_file(&tmp);
        format!("Failed to replace {}: {err}", path.display())
    })
}
