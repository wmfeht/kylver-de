// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use kylver_core::ChromeMode;
use kylver_protocol::ipc::CompositorSnapshot;
use kylver_services::{
    BluetoothSnapshot, CaptureServiceSnapshot, ClipboardEntry, ClockSnapshot, Fcitx5Snapshot,
    IdleSnapshot, MediaSnapshot, MonitorSnapshot, NetworkSnapshot, NotificationSnapshot,
    PipeWireSnapshot, PolkitSnapshot, PortalPickerSnapshot, PowerSnapshot, ServiceHub,
    ServiceSlice, ShellConfig, TraySnapshot,
};
use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_tokens::{SemanticTokens, ThemeTone};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::str::FromStr;

const MAX_OVERLAY_BYTES: u64 = 2 * 1024 * 1024;
const MAX_MERGE_DEPTH: usize = 32;

const VALID_SLICE_KEYS: &[&str] = &[
    "brightness_by_connector",
    "bluetooth",
    "capture",
    "clipboard",
    "clock",
    "compositor",
    "config",
    "fcitx5",
    "idle",
    "media",
    "monitor",
    "network",
    "notifications",
    "pipewire",
    "polkit",
    "portal_picker",
    "power",
    "theme",
    "tray",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyntheticEvent {
    pub name: String,
    pub topic: String,
    #[serde(default = "default_event_payload")]
    pub payload: Value,
}

fn default_event_payload() -> Value {
    Value::Object(Map::new())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChromeTabOverlay {
    pub title: String,
    #[serde(default = "default_tab_app_id")]
    pub app_id: String,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub urgent: bool,
}

fn default_tab_app_id() -> String {
    "org.kylver.preview".to_owned()
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChromeOverlay {
    pub title: Option<String>,
    pub app_id: Option<String>,
    pub chrome_mode: Option<String>,
    pub state: Option<String>,
    pub width: Option<f32>,
    pub height: Option<f32>,
    pub is_floating: Option<bool>,
    pub is_maximized: Option<bool>,
    pub tabs: Option<Vec<ChromeTabOverlay>>,
}

impl ChromeOverlay {
    #[must_use]
    pub fn parsed_chrome_mode(&self) -> Option<ChromeMode> {
        match self
            .chrome_mode
            .as_deref()?
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "titlebar" => Some(ChromeMode::Titlebar),
            "tab_strip" | "tab-strip" | "tabs" => Some(ChromeMode::TabStrip),
            "none" | "border" => Some(ChromeMode::None),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PreviewOverlay {
    pub source_path: Option<PathBuf>,
    pub fixture: Option<FixtureProfile>,
    pub events: Vec<SyntheticEvent>,
    pub chrome: Option<ChromeOverlay>,
    pub snapshot_slices: Map<String, Value>,
}

impl PreviewOverlay {
    #[must_use]
    pub fn has_non_setter_slices(&self) -> bool {
        self.snapshot_slices.keys().any(|k| {
            matches!(
                k.as_str(),
                "idle"
                    | "notifications"
                    | "capture"
                    | "polkit"
                    | "portal_picker"
                    | "clipboard"
                    | "monitor"
            )
        })
    }
}

pub fn deep_merge_json(base: &mut Value, patch: &Value) {
    deep_merge_json_depth(base, patch, 0);
}

fn deep_merge_json_depth(base: &mut Value, patch: &Value, depth: usize) {
    if depth >= MAX_MERGE_DEPTH {
        *base = patch.clone();
        return;
    }
    match (base, patch) {
        (Value::Object(base_map), Value::Object(patch_map)) => {
            for (key, value) in patch_map {
                match base_map.get_mut(key) {
                    Some(existing) => deep_merge_json_depth(existing, value, depth + 1),
                    None => {
                        base_map.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        (target, replacement) => {
            *target = replacement.clone();
        }
    }
}

fn validate_json_depth(value: &Value, depth: usize) -> Result<()> {
    if depth > MAX_MERGE_DEPTH {
        bail!("overlay nesting depth exceeds maximum of {MAX_MERGE_DEPTH}");
    }
    match value {
        Value::Array(items) => {
            for item in items {
                validate_json_depth(item, depth + 1)?;
            }
        }
        Value::Object(map) => {
            for v in map.values() {
                validate_json_depth(v, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn is_regular_non_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file())
}

#[must_use]
pub fn auto_detect_overlay_path(plugin_dir: &Path) -> Option<PathBuf> {
    let json = plugin_dir.join("preview.json");
    if is_regular_non_symlink(&json) {
        return Some(json);
    }
    let toml = plugin_dir.join("preview.toml");
    if is_regular_non_symlink(&toml) {
        return Some(toml);
    }
    None
}

pub fn load_overlay(
    plugin_dir: &Path,
    explicit_path: Option<&Path>,
) -> Result<Option<PreviewOverlay>> {
    let target = match explicit_path {
        Some(path) => path.to_path_buf(),
        None => match auto_detect_overlay_path(plugin_dir) {
            Some(path) => path,
            None => return Ok(None),
        },
    };
    let overlay = parse_overlay_file(&target)?;
    Ok(Some(overlay))
}

pub fn parse_overlay_file(path: &Path) -> Result<PreviewOverlay> {
    let raw = kylver_services::io_host::read_regular_file_utf8(path, MAX_OVERLAY_BYTES)
        .map_err(|err| anyhow::anyhow!("failed to read overlay file {}: {err}", path.display()))?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    let root = match ext.as_deref() {
        Some("json") => serde_json::from_str::<Value>(&raw)
            .with_context(|| format!("invalid JSON overlay in {}", path.display()))?,
        Some("toml") => {
            let doc: toml::Value = toml::from_str(&raw)
                .with_context(|| format!("invalid TOML overlay in {}", path.display()))?;
            serde_json::to_value(doc)
                .with_context(|| format!("failed to convert TOML overlay {}", path.display()))?
        }
        Some(other) => bail!(
            "unsupported overlay file extension `.{other}` in {} (expected .json or .toml)",
            path.display()
        ),
        None => bail!(
            "overlay file {} must end with .json or .toml",
            path.display()
        ),
    };
    parse_overlay_value(root, Some(path.to_path_buf()))
}

pub fn parse_overlay_value(root: Value, source_path: Option<PathBuf>) -> Result<PreviewOverlay> {
    validate_json_depth(&root, 0)?;
    let Value::Object(mut map) = root else {
        bail!("preview overlay root must be a JSON/TOML object");
    };

    let fixture = match map.remove("fixture") {
        Some(Value::String(s)) => Some(FixtureProfile::from_str(&s).map_err(anyhow::Error::msg)?),
        Some(other) => bail!("overlay `fixture` must be a string, got {other}"),
        None => None,
    };

    let events = match map.remove("events") {
        Some(val) => parse_events(val)?,
        None => Vec::new(),
    };

    let chrome = match map.remove("chrome") {
        Some(val) => Some(parse_chrome_overlay(val)?),
        None => None,
    };

    if let Some(snapshot_val) = map.remove("snapshot") {
        let Value::Object(nested) = snapshot_val else {
            bail!("overlay `snapshot` must be a JSON/TOML object");
        };
        for (k, v) in nested {
            if let Some(existing) = map.get_mut(&k) {
                deep_merge_json(existing, &v);
            } else {
                map.insert(k, v);
            }
        }
    }

    for key in map.keys() {
        if !VALID_SLICE_KEYS.contains(&key.as_str()) {
            bail!(
                "unknown overlay key `{key}` (valid snapshot slices: {})",
                VALID_SLICE_KEYS.join(", ")
            );
        }
    }

    Ok(PreviewOverlay {
        source_path,
        fixture,
        events,
        chrome,
        snapshot_slices: map,
    })
}

fn parse_events(val: Value) -> Result<Vec<SyntheticEvent>> {
    let raw_events: Vec<SyntheticEvent> = serde_json::from_value(val)
        .context("overlay `events` must be an array of { name, topic, payload } objects")?;
    for ev in &raw_events {
        if ev.name.trim().is_empty() {
            bail!("overlay synthetic event `name` must not be empty");
        }
        if ev.topic.trim().is_empty() {
            bail!(
                "overlay synthetic event `{}` must define a non-empty `topic`",
                ev.name
            );
        }
    }
    Ok(raw_events)
}

fn parse_chrome_overlay(val: Value) -> Result<ChromeOverlay> {
    let overlay: ChromeOverlay =
        serde_json::from_value(val).context("invalid overlay `chrome` section")?;
    if overlay.chrome_mode.is_some() && overlay.parsed_chrome_mode().is_none() {
        bail!(
            "invalid overlay `chrome.chrome_mode` `{}` (expected: titlebar, tab_strip, none)",
            overlay.chrome_mode.as_deref().unwrap_or("")
        );
    }
    if let Some(w) = overlay.width
        && (!w.is_finite() || w < 120.0)
    {
        bail!("overlay `chrome.width` must be a finite number >= 120");
    }
    if let Some(h) = overlay.height
        && (!h.is_finite() || h < 80.0)
    {
        bail!("overlay `chrome.height` must be a finite number >= 80");
    }
    Ok(overlay)
}

fn merge_typed<T>(slice_name: &str, current: &T, patch: &Value) -> Result<T>
where
    T: Serialize + DeserializeOwned,
{
    let mut base = serde_json::to_value(current)
        .with_context(|| format!("failed to serialize base `{slice_name}` slice"))?;
    deep_merge_json(&mut base, patch);
    serde_json::from_value(base)
        .with_context(|| format!("failed to apply overlay to `{slice_name}` slice"))
}

fn merge_clock(current: &ClockSnapshot, patch: &Value) -> Result<ClockSnapshot> {
    let mut base = serde_json::json!({
        "time_short": current.time_short,
        "time_seconds": current.time_seconds,
        "date_short": current.date_short,
        "date_iso": current.date_iso,
        "unix_seconds": current.unix_seconds,
    });
    deep_merge_json(&mut base, patch);
    let obj = base
        .as_object()
        .context("merged `clock` slice must be an object")?;
    Ok(ClockSnapshot {
        time_short: obj
            .get("time_short")
            .and_then(Value::as_str)
            .context("`clock.time_short` must be a string")?
            .to_owned(),
        time_seconds: obj
            .get("time_seconds")
            .and_then(Value::as_str)
            .context("`clock.time_seconds` must be a string")?
            .to_owned(),
        date_short: obj
            .get("date_short")
            .and_then(Value::as_str)
            .context("`clock.date_short` must be a string")?
            .to_owned(),
        date_iso: obj
            .get("date_iso")
            .and_then(Value::as_str)
            .context("`clock.date_iso` must be a string")?
            .to_owned(),
        unix_seconds: obj
            .get("unix_seconds")
            .and_then(Value::as_i64)
            .context("`clock.unix_seconds` must be an integer")?,
    })
}

pub fn apply_overlay_to_hub(hub: &ServiceHub, overlay: &PreviewOverlay) -> Result<Vec<String>> {
    let mut applied = Vec::new();
    let snap = hub.snapshot();

    for (key, patch) in &overlay.snapshot_slices {
        match key.as_str() {
            "pipewire" => {
                let next: PipeWireSnapshot = merge_typed("pipewire", &snap.pipewire, patch)?;
                hub.pipewire().set_snapshot(next);
            }
            "network" => {
                let next: NetworkSnapshot = merge_typed("network", &snap.network, patch)?;
                hub.network().set_snapshot(next);
            }
            "power" => {
                let next: PowerSnapshot = merge_typed("power", &snap.power, patch)?;
                hub.power().set_snapshot(next);
            }
            "bluetooth" => {
                let next: BluetoothSnapshot = merge_typed("bluetooth", &snap.bluetooth, patch)?;
                hub.bluetooth().set_snapshot(next);
            }
            "tray" => {
                let next: TraySnapshot = merge_typed("tray", &snap.tray, patch)?;
                hub.tray().set_snapshot(next);
            }
            "media" => {
                let next: MediaSnapshot = merge_typed("media", &snap.media, patch)?;
                let _ = hub.media().set_players(next.players, next.available);
            }
            "fcitx5" => {
                let next: Fcitx5Snapshot = merge_typed("fcitx5", &snap.fcitx5, patch)?;
                hub.fcitx5().set_snapshot(next);
            }
            "clock" => {
                let next = merge_clock(&snap.clock, patch)?;
                hub.set_clock_snapshot(next);
            }
            "config" => {
                let next: ShellConfig = merge_typed("config", &snap.config, patch)?;
                hub.set_config(next);
            }
            "compositor" => {
                let next: CompositorSnapshot =
                    merge_typed("compositor", snap.compositor.raw(), patch)?;
                hub.update_compositor_snapshot(next);
            }
            "brightness_by_connector" => {
                let patch_map = patch
                    .as_object()
                    .context("overlay `brightness_by_connector` slice must be an object")?;
                let mut next = BTreeMap::new();
                for (connector, entry_patch) in patch_map {
                    let info = if let Some(existing) = snap.brightness_by_connector.get(connector) {
                        merge_typed("brightness_by_connector", existing, entry_patch)?
                    } else {
                        serde_json::from_value(entry_patch.clone())
                            .context("failed to apply overlay to `brightness_by_connector` entry")?
                    };
                    next.insert(connector.clone(), info);
                }
                hub.monitors().replace_connectors(next);
            }
            "theme" => apply_theme_overlay(hub, patch)?,
            "idle" | "notifications" | "capture" | "polkit" | "portal_picker" | "clipboard"
            | "monitor" => {}
            other => bail!("unknown overlay slice `{other}`"),
        }
        applied.push(key.clone());
    }

    hub.sync_service_snapshots();
    apply_non_setter_slices(hub, overlay)?;
    Ok(applied)
}

pub fn apply_non_setter_slices(hub: &ServiceHub, overlay: &PreviewOverlay) -> Result<()> {
    if !overlay.has_non_setter_slices() {
        return Ok(());
    }
    let snap = hub.snapshot();
    let mut idle_next: Option<IdleSnapshot> = None;
    let mut notif_next: Option<NotificationSnapshot> = None;
    let mut capture_next: Option<CaptureServiceSnapshot> = None;
    let mut polkit_next: Option<PolkitSnapshot> = None;
    let mut portal_next: Option<PortalPickerSnapshot> = None;
    let mut clipboard_next: Option<Vec<ClipboardEntry>> = None;
    let mut monitor_next: Option<MonitorSnapshot> = None;

    for (key, patch) in &overlay.snapshot_slices {
        match key.as_str() {
            "idle" => idle_next = Some(merge_typed("idle", &snap.idle, patch)?),
            "notifications" => {
                notif_next = Some(merge_typed("notifications", &*snap.notifications, patch)?);
            }
            "capture" => capture_next = Some(merge_typed("capture", &snap.capture, patch)?),
            "polkit" => polkit_next = Some(merge_typed("polkit", &snap.polkit, patch)?),
            "portal_picker" => {
                portal_next = Some(merge_typed("portal_picker", &snap.portal_picker, patch)?);
            }
            "clipboard" => {
                clipboard_next = Some(merge_typed("clipboard", &*snap.clipboard, patch)?);
            }
            "monitor" => monitor_next = Some(merge_typed("monitor", &snap.monitor, patch)?),
            _ => {}
        }
    }

    hub.patch_snapshot_slices(|s| {
        let mut changed = Vec::new();
        if let Some(v) = idle_next {
            s.idle = v;
            changed.push(ServiceSlice::Idle);
        }
        if let Some(v) = notif_next {
            s.notifications = std::sync::Arc::new(v);
            changed.push(ServiceSlice::Notifications);
        }
        if let Some(v) = capture_next {
            s.capture = v;
            changed.push(ServiceSlice::Capture);
        }
        if let Some(v) = polkit_next {
            s.polkit = v;
            changed.push(ServiceSlice::Polkit);
        }
        if let Some(v) = portal_next {
            s.portal_picker = v;
            changed.push(ServiceSlice::PortalPicker);
        }
        if let Some(v) = clipboard_next {
            s.clipboard = std::sync::Arc::new(v);
            changed.push(ServiceSlice::Clipboard);
        }
        if let Some(v) = monitor_next {
            s.monitor = v;
            changed.push(ServiceSlice::Monitors);
        }
        changed
    });
    Ok(())
}

fn apply_theme_overlay(hub: &ServiceHub, patch: &Value) -> Result<()> {
    let obj = patch
        .as_object()
        .context("overlay `theme` section must be an object")?;
    if let Some(preset) = obj.get("preset").and_then(Value::as_str) {
        hub.apply_theme_preset(preset)
            .map_err(|e| anyhow::anyhow!("overlay theme preset `{preset}` failed: {e}"))?;
    }
    let current = hub.snapshot().theme;
    let mut tokens = current.tokens.clone();
    let mut tokens_changed = false;
    if let Some(tokens_patch) = obj.get("tokens") {
        tokens = merge_typed::<SemanticTokens>("theme.tokens", &tokens, tokens_patch)?;
        tokens_changed = true;
    }
    if let Some(tone_str) = obj.get("tone").and_then(Value::as_str) {
        let tone = ThemeTone::from_str(tone_str)
            .map_err(|_| anyhow::anyhow!("unknown overlay theme tone `{tone_str}`"))?;
        tokens = tokens.with_tone(tone);
        tokens_changed = true;
    }
    if tokens_changed {
        let preset_name = current.active_preset;
        hub.patch_snapshot_slices(|s| {
            s.theme.tokens = tokens;
            s.theme.active_preset = preset_name;
            s.theme.revision = s.theme.revision.saturating_add(1);
            vec![ServiceSlice::Theme]
        });
    }
    Ok(())
}
