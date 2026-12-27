// SPDX-License-Identifier: MIT

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use kylver_core::monitor_selector_specificity;
use kylver_tokens::{MonitorIdentity, MonitorSelector};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::error::LuauError;

const LAYOUTS_CONFIG_REL: &str = "kylver/layouts.toml";
static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct RawOutputWorkspaceLayouts {
    monitor: Option<MonitorSelector>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    workspaces: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct RawWorkspaceLayoutsFile {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    disabled: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    workspaces: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    outputs: Vec<RawOutputWorkspaceLayouts>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputWorkspaceLayoutConfig {
    pub monitor: MonitorSelector,
    pub workspaces: BTreeMap<u32, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceLayoutConfig {
    pub disabled: BTreeSet<String>,
    pub workspaces: BTreeMap<u32, String>,
    pub outputs: Vec<OutputWorkspaceLayoutConfig>,
}

impl WorkspaceLayoutConfig {
    #[must_use]
    pub fn default_path() -> Option<PathBuf> {
        default_layouts_config_path()
    }

    pub fn from_toml_str(raw: &str) -> Result<Self, LuauError> {
        let parsed: RawWorkspaceLayoutsFile =
            toml::from_str(raw).map_err(|source| LuauError::LayoutConfigParse {
                path: PathBuf::from("<inline>"),
                source,
            })?;
        Ok(Self::from_raw(parsed))
    }

    #[must_use]
    pub fn to_toml_string_pretty(&self) -> String {
        let normalized = self.clone().normalized();
        if normalized.is_empty() {
            return String::new();
        }
        let mut out = String::new();
        append_disabled_section(&mut out, &normalized.disabled);
        append_global_workspaces_section(&mut out, &normalized.workspaces);
        append_outputs_section(&mut out, &normalized.outputs);
        out
    }

    pub fn load_from_path(path: &Path) -> Result<Self, LuauError> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path).map_err(|source| LuauError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let parsed: RawWorkspaceLayoutsFile =
            toml::from_str(&raw).map_err(|source| LuauError::LayoutConfigParse {
                path: path.to_path_buf(),
                source,
            })?;
        Ok(Self::from_raw(parsed))
    }

    #[must_use]
    pub fn load_default() -> Self {
        let Some(path) = default_layouts_config_path() else {
            return Self::default();
        };
        match Self::load_from_path(&path) {
            Ok(cfg) => cfg,
            Err(err) => {
                warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to load kylver layouts.toml; falling back to defaults"
                );
                Self::default()
            }
        }
    }

    pub fn save_atomic(&self, path: &Path) -> Result<(), LuauError> {
        let text = self.to_toml_string_pretty();
        write_file_atomic(path, text.as_bytes())
    }

    #[must_use]
    pub fn normalized(self) -> Self {
        let disabled = clean_disabled_set(self.disabled);
        let workspaces = clean_workspace_map(self.workspaces);
        let outputs = self
            .outputs
            .into_iter()
            .filter_map(|entry| {
                let monitor = entry.monitor.normalized();
                let ws = clean_workspace_map(entry.workspaces);
                (!monitor.is_empty() && !ws.is_empty()).then_some(OutputWorkspaceLayoutConfig {
                    monitor,
                    workspaces: ws,
                })
            })
            .collect();
        Self {
            disabled,
            workspaces,
            outputs,
        }
    }

    #[must_use]
    pub fn is_disabled(&self, layout_id: &str) -> bool {
        layout_id_in_set(&self.disabled, layout_id)
    }

    pub fn set_enabled(&mut self, layout_id: &str, enabled: bool) {
        let trimmed = layout_id.trim();
        if trimmed.is_empty() {
            return;
        }
        self.disabled
            .retain(|entry| !layout_ids_match(entry, trimmed));
        if !enabled {
            self.disabled.insert(trimmed.to_owned());
        }
    }

    #[must_use]
    pub fn resolve_against(&self, available_layouts: &[String]) -> BTreeMap<u32, String> {
        resolve_layout_map(&self.workspaces, available_layouts)
    }

    #[must_use]
    pub fn resolve_for_output(
        &self,
        identity: &MonitorIdentity,
        saved_id: Option<&str>,
        available_layouts: &[String],
    ) -> BTreeMap<u32, String> {
        let mut merged = resolve_layout_map(&self.workspaces, available_layouts);
        let mut best: Option<(u8, &OutputWorkspaceLayoutConfig)> = None;
        for entry in &self.outputs {
            let Some(rank) = monitor_selector_specificity(&entry.monitor, identity, saved_id)
            else {
                continue;
            };
            if best.is_none_or(|(best_rank, _)| rank >= best_rank) {
                best = Some((rank, entry));
            }
        }
        if let Some((_, entry)) = best {
            for (ws, layout) in resolve_layout_map(&entry.workspaces, available_layouts) {
                merged.insert(ws, layout);
            }
        }
        merged
    }

    pub fn set_output_workspaces(
        &mut self,
        selector: MonitorSelector,
        workspaces: BTreeMap<u32, String>,
    ) {
        let selector = selector.normalized();
        if selector.is_empty() {
            return;
        }
        let cleaned = clean_workspace_map(workspaces);
        if let Some(pos) = self.outputs.iter().position(|e| e.monitor == selector) {
            if cleaned.is_empty() {
                self.outputs.remove(pos);
            } else {
                self.outputs[pos].workspaces = cleaned;
            }
            return;
        }
        if !cleaned.is_empty() {
            self.outputs.push(OutputWorkspaceLayoutConfig {
                monitor: selector,
                workspaces: cleaned,
            });
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.disabled.is_empty() && self.workspaces.is_empty() && self.outputs.is_empty()
    }

    fn from_raw(raw: RawWorkspaceLayoutsFile) -> Self {
        let disabled = clean_disabled_set(raw.disabled);
        let workspaces = parse_raw_workspace_map(raw.workspaces);
        let outputs = raw
            .outputs
            .into_iter()
            .filter_map(|entry| {
                let monitor = entry.monitor?.normalized();
                let ws = parse_raw_workspace_map(entry.workspaces);
                (!monitor.is_empty() && !ws.is_empty()).then_some(OutputWorkspaceLayoutConfig {
                    monitor,
                    workspaces: ws,
                })
            })
            .collect();
        Self {
            disabled,
            workspaces,
            outputs,
        }
    }
}

fn clean_disabled_set(raw: impl IntoIterator<Item = String>) -> BTreeSet<String> {
    raw.into_iter()
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
        .collect()
}

fn layout_ids_match(a: &str, b: &str) -> bool {
    let a = a.trim();
    let b = b.trim();
    let a_slug = a.strip_prefix("kylver.").unwrap_or(a);
    let b_slug = b.strip_prefix("kylver.").unwrap_or(b);
    a.eq_ignore_ascii_case(b) || a_slug.eq_ignore_ascii_case(b_slug)
}

fn layout_id_in_set(set: &BTreeSet<String>, layout_id: &str) -> bool {
    let needle = layout_id.trim();
    !needle.is_empty() && set.iter().any(|entry| layout_ids_match(entry, needle))
}

fn parse_raw_workspace_map(raw: BTreeMap<String, String>) -> BTreeMap<u32, String> {
    let mut workspaces = BTreeMap::new();
    for (raw_ws, raw_id) in raw {
        let Ok(ws) = raw_ws.trim().parse::<u32>() else {
            continue;
        };
        let id = raw_id.trim();
        if ws >= 1 && !id.is_empty() {
            workspaces.insert(ws, id.to_owned());
        }
    }
    workspaces
}

fn clean_workspace_map(workspaces: BTreeMap<u32, String>) -> BTreeMap<u32, String> {
    let mut cleaned = BTreeMap::new();
    for (ws, raw_id) in workspaces {
        let trimmed = raw_id.trim();
        if ws >= 1 && !trimmed.is_empty() {
            cleaned.insert(ws, trimmed.to_owned());
        }
    }
    cleaned
}

fn resolve_layout_map(
    raw: &BTreeMap<u32, String>,
    available_layouts: &[String],
) -> BTreeMap<u32, String> {
    let mut resolved = BTreeMap::new();
    for (&ws, raw_id) in raw {
        if ws < 1 {
            continue;
        }
        let needle = raw_id.trim();
        if needle.is_empty() {
            continue;
        }
        if let Some(found) = available_layouts
            .iter()
            .find(|id| id.eq_ignore_ascii_case(needle))
            .or_else(|| {
                let prefixed = format!("kylver.{needle}");
                available_layouts
                    .iter()
                    .find(|id| id.eq_ignore_ascii_case(&prefixed))
            })
        {
            resolved.insert(ws, found.clone());
        }
    }
    resolved
}

fn append_disabled_section(out: &mut String, disabled: &BTreeSet<String>) {
    if disabled.is_empty() {
        return;
    }
    let items: Vec<toml::Value> = disabled.iter().cloned().map(toml::Value::String).collect();
    let list = toml::Value::Array(items);
    out.push_str(&format!("disabled = {list}\n"));
}

fn append_global_workspaces_section(out: &mut String, workspaces: &BTreeMap<u32, String>) {
    if workspaces.is_empty() {
        return;
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str("[workspaces]\n");
    append_workspace_entries(out, workspaces);
}

fn append_outputs_section(out: &mut String, outputs: &[OutputWorkspaceLayoutConfig]) {
    for entry in outputs {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str("[[outputs]]\n");
        if let Ok(monitor_val) = toml::Value::try_from(&entry.monitor) {
            out.push_str(&format!("monitor = {monitor_val}\n"));
        }
        out.push_str("[outputs.workspaces]\n");
        append_workspace_entries(out, &entry.workspaces);
    }
}

fn append_workspace_entries(out: &mut String, workspaces: &BTreeMap<u32, String>) {
    for (ws, layout_id) in workspaces {
        let quoted = toml::Value::String(layout_id.clone()).to_string();
        out.push_str(&format!("{ws} = {quoted}\n"));
    }
}

#[must_use]
pub fn default_layouts_config_path() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join(LAYOUTS_CONFIG_REL));
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".config").join(LAYOUTS_CONFIG_REL))
}

fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), LuauError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|source| LuauError::Io {
        path: parent.to_path_buf(),
        source,
    })?;

    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("layouts.toml");
    let tmp_path = parent.join(format!(".{file_name}.tmp.{pid}.{seq}"));

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();

    if let Err(source) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(LuauError::Io {
            path: path.to_path_buf(),
            source,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn workspace_layout_config_round_trips_normalizes_and_resolves() {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("layouts.toml");

        let mut cfg = WorkspaceLayoutConfig::default();
        cfg.workspaces.insert(0, "kylver.master".to_owned());
        cfg.workspaces.insert(1, "  kylver.scroll  ".to_owned());
        cfg.workspaces.insert(2, "floating".to_owned());
        cfg.workspaces.insert(10, "kylver.dwindle".to_owned());
        cfg.workspaces.insert(3, "   ".to_owned());

        cfg.save_atomic(&path).expect("save atomic");
        let raw = fs::read_to_string(&path).expect("read saved toml");
        assert!(raw.contains(
            "[workspaces]\n1 = \"kylver.scroll\"\n2 = \"floating\"\n10 = \"kylver.dwindle\"\n"
        ));

        let loaded = WorkspaceLayoutConfig::load_from_path(&path).expect("load back");
        assert_eq!(loaded.workspaces.len(), 3);
        assert_eq!(
            loaded.workspaces.get(&1).map(String::as_str),
            Some("kylver.scroll")
        );
        assert_eq!(
            loaded.workspaces.get(&2).map(String::as_str),
            Some("floating")
        );
        assert_eq!(
            loaded.workspaces.get(&10).map(String::as_str),
            Some("kylver.dwindle")
        );

        let available = vec![
            "kylver.master".to_owned(),
            "kylver.dwindle".to_owned(),
            "kylver.scroll".to_owned(),
            "kylver.floating".to_owned(),
        ];
        let mut with_unknown = loaded.clone();
        with_unknown.workspaces.insert(4, "nonexistent".to_owned());
        let resolved = with_unknown.resolve_against(&available);
        assert_eq!(resolved.get(&1).map(String::as_str), Some("kylver.scroll"));
        assert_eq!(
            resolved.get(&2).map(String::as_str),
            Some("kylver.floating")
        );
        assert_eq!(
            resolved.get(&10).map(String::as_str),
            Some("kylver.dwindle")
        );
        assert!(!resolved.contains_key(&4));
    }

    #[test]
    fn workspace_layout_config_ignores_invalid_keys_and_missing_file() {
        let tmp = TempDir::new().expect("tempdir");
        let missing = tmp.path().join("does_not_exist.toml");
        assert!(
            WorkspaceLayoutConfig::load_from_path(&missing)
                .expect("missing file defaults")
                .is_empty()
        );

        let parsed = WorkspaceLayoutConfig::from_toml_str(
            r#"
[workspaces]
0 = "kylver.master"
abc = "kylver.scroll"
2 = "kylver.floating"
3 = ""
"#,
        )
        .expect("parse tolerant");
        assert_eq!(parsed.workspaces.len(), 1);
        assert_eq!(
            parsed.workspaces.get(&2).map(String::as_str),
            Some("kylver.floating")
        );
    }

    #[test]
    fn per_output_overrides_round_trip_and_fall_back_to_global_workspaces() {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("layouts.toml");
        let raw = r#"
[workspaces]
1 = "master"
2 = "dwindle"

[[outputs]]
monitor = "dell-u2723qe-a1b2"
[outputs.workspaces]
1 = "scroll"

[[outputs]]
monitor = { connector_name = "DP-2" }
[outputs.workspaces]
2 = "floating"
"#;
        let parsed = WorkspaceLayoutConfig::from_toml_str(raw).expect("parse per-output");
        parsed.save_atomic(&path).expect("save per-output");
        let reloaded = WorkspaceLayoutConfig::load_from_path(&path).expect("reload");
        assert_eq!(reloaded.outputs.len(), 2);

        let available = vec![
            "kylver.master".to_owned(),
            "kylver.dwindle".to_owned(),
            "kylver.scroll".to_owned(),
            "kylver.floating".to_owned(),
        ];
        let dell = MonitorIdentity {
            pnp_id: "DEL".to_owned(),
            product_code: Some(0x41B5),
            serial: "ABC123".to_owned(),
            connector_name: "DP-1".to_owned(),
            edid_valid: true,
            ..MonitorIdentity::default()
        };
        let dell_resolved =
            reloaded.resolve_for_output(&dell, Some("dell-u2723qe-a1b2"), &available);
        assert_eq!(
            dell_resolved.get(&1).map(String::as_str),
            Some("kylver.scroll")
        );
        assert_eq!(
            dell_resolved.get(&2).map(String::as_str),
            Some("kylver.dwindle")
        );

        let other = MonitorIdentity::connector_only("HDMI-A-1");
        let other_resolved = reloaded.resolve_for_output(&other, None, &available);
        assert_eq!(
            other_resolved.get(&1).map(String::as_str),
            Some("kylver.master")
        );
        assert_eq!(
            other_resolved.get(&2).map(String::as_str),
            Some("kylver.dwindle")
        );

        let dp2 = MonitorIdentity::connector_only("DP-2");
        let dp2_resolved = reloaded.resolve_for_output(&dp2, None, &available);
        assert_eq!(
            dp2_resolved.get(&1).map(String::as_str),
            Some("kylver.master")
        );
        assert_eq!(
            dp2_resolved.get(&2).map(String::as_str),
            Some("kylver.floating")
        );
    }

    #[test]
    fn disabled_layouts_round_trip_and_match_short_or_prefixed_ids() {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("layouts.toml");

        let mut cfg = WorkspaceLayoutConfig::default();
        cfg.workspaces.insert(2, "kylver.scroll".to_owned());
        cfg.set_enabled("kylver.scroll", false);
        cfg.set_enabled("  ", false);
        assert!(cfg.is_disabled("kylver.scroll"));
        assert!(cfg.is_disabled("scroll"));
        assert!(!cfg.is_disabled("kylver.master"));
        assert!(!cfg.is_empty());

        cfg.save_atomic(&path).expect("save disabled");
        let reloaded = WorkspaceLayoutConfig::load_from_path(&path).expect("reload disabled");
        assert!(reloaded.is_disabled("kylver.scroll"));
        assert_eq!(
            reloaded.workspaces.get(&2).map(String::as_str),
            Some("kylver.scroll")
        );

        let mut reenabled = reloaded;
        reenabled.set_enabled("scroll", true);
        assert!(!reenabled.is_disabled("kylver.scroll"));
        assert_eq!(
            reenabled.workspaces.get(&2).map(String::as_str),
            Some("kylver.scroll")
        );
    }
}
