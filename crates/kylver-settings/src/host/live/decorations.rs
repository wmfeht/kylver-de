// SPDX-License-Identifier: MIT

use crate::host::{DecorationPackSummary, HostResult, LiveSettingsHost, format_theme_display_name};
use kylver_protocol::ipc::{ControlRequest, ControlResponse, DecorationCommand};
use kylver_services::{EditorTarget, ThemeService};
use kylver_tokens::{DEFAULT_DECORATION_ID, ThemeOverride, XdgEnv, kylver_data_dirs};
use serde_json::Value;
use std::fs;
use std::path::Path;

pub(in crate::host) fn list_decorations(host: &LiveSettingsHost) -> Vec<DecorationPackSummary> {
    let cfg_root = host.config_root();
    let user_deco_root = cfg_root.join("decorations");

    let mut ids = compositor_packs(host);
    for builtin in [DEFAULT_DECORATION_ID, "kylver.compact", "kylver.left"] {
        add_pack(&mut ids, builtin);
    }
    for root in kylver_data_dirs(&XdgEnv::from_env(), "decorations") {
        collect_packs(&mut ids, &root, PackSource::Bundled);
    }
    collect_packs(&mut ids, &user_deco_root, PackSource::User);
    ids.into_iter()
        .map(|id| pack_summary(id, &user_deco_root))
        .collect()
}

pub(in crate::host) fn set_decoration(host: &LiveSettingsHost, id: &str) -> HostResult {
    let service = ThemeService::from_store_direct(host.theme_store.clone());
    service
        .save_theme_patch(&ThemeOverride {
            decoration: Some(id.to_owned()),
            ..ThemeOverride::default()
        })
        .map_err(|err| format!("Failed to persist decoration pack `{id}`: {err}"))?;
    host.reload_theme();
    Ok(())
}

pub(in crate::host) fn reload_decorations(host: &LiveSettingsHost) -> HostResult {
    match host.send_ipc(&ControlRequest::Decoration {
        command: DecorationCommand::Reload,
    })? {
        ControlResponse::Ok { .. } => Ok(()),
        ControlResponse::Err { message } => Err(message),
    }
}

pub(in crate::host) fn set_layout(host: &LiveSettingsHost, id: &str) -> HostResult {
    match host.send_ipc(&ControlRequest::LayoutSet {
        id: id.to_owned(),
        output: None,
    })? {
        ControlResponse::Ok { .. } => Ok(()),
        ControlResponse::Err { message } => Err(message),
    }
}

fn add_pack(ids: &mut Vec<String>, id: &str) {
    if !ids.iter().any(|existing| existing == id) {
        ids.push(id.to_owned());
    }
}

fn compositor_packs(host: &LiveSettingsHost) -> Vec<String> {
    let mut ids = Vec::new();
    let Ok(ControlResponse::Ok {
        data: Some(val), ..
    }) = host.send_ipc(&ControlRequest::Decoration {
        command: DecorationCommand::List,
    })
    else {
        return ids;
    };
    let Some(packs) = val
        .as_array()
        .or_else(|| val.get("packs").and_then(Value::as_array))
        .or_else(|| val.get("decorations").and_then(Value::as_array))
    else {
        return ids;
    };
    for item in packs {
        if let Some(id) = item
            .as_str()
            .or_else(|| item.get("id").and_then(Value::as_str))
        {
            add_pack(&mut ids, id);
        }
    }
    ids
}

enum PackSource {
    Bundled,
    User,
}

impl PackSource {
    fn accepts(&self, path: &Path) -> bool {
        if !path.is_dir() {
            return false;
        }
        match self {
            Self::Bundled => {
                path.join("manifest.toml").is_file() || path.join("decoration.luau").is_file()
            }
            Self::User => true,
        }
    }
}

fn collect_packs(ids: &mut Vec<String>, root: &Path, source: PackSource) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        if !source.accepts(&entry.path()) {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        // Only bundled directories can alias an existing namespaced pack.
        if matches!(source, PackSource::Bundled)
            && ids
                .iter()
                .any(|id| id.strip_prefix("kylver.") == Some(&name))
        {
            continue;
        }
        add_pack(ids, &name);
    }
}

fn pack_summary(id: String, user_deco_root: &Path) -> DecorationPackSummary {
    let dir_slug = id.strip_prefix("kylver.").unwrap_or(&id);
    let user_dir = user_deco_root.join(dir_slug);
    let is_custom = user_dir.join("decoration.luau").is_file();
    let bundled_dir = LiveSettingsHost::find_bundled_subdir("decorations", dir_slug);
    let target = if is_custom || !bundled_dir.is_dir() {
        EditorTarget::File(user_dir.join("decoration.luau"))
    } else {
        EditorTarget::BundledPlugin {
            bundled_dir,
            user_dir,
            entry_file: "decoration.luau".to_owned(),
        }
    };
    DecorationPackSummary {
        name: format_theme_display_name(dir_slug),
        id,
        is_custom,
        editor_target: target,
    }
}
