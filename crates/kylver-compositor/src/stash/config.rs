// SPDX-License-Identifier: MIT

use kylver_core::{
    DEFAULT_MAX_GHOST_CARDS, DEFAULT_OVERVIEW_CELL_SIZE, DEFAULT_WORKSPACE_COUNT,
    MAX_GHOST_CARDS_HARD_CAP, MAX_OVERVIEW_CELL_SIZE, MIN_OVERVIEW_CELL_SIZE,
    clamp_workspace_count,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tracing::warn;

pub const DEFAULT_FREEZE_GRACE_MS: u64 = 250;

pub const DEFAULT_NEVER_FREEZE_APPS: &[&str] = &[
    "foot",
    "footclient",
    "alacritty",
    "kitty",
    "com.mitchellh.ghostty",
    "org.wezfurlong.wezterm",
    "org.kde.konsole",
    "org.gnome.Terminal",
    "xterm",
    "rio",
    "st",
];

const SYSTEM_SHELL_CONFIG_PATH: &str = "/usr/share/kylver/shell.toml";
const USER_SHELL_CONFIG_REL: &str = "kylver/shell.toml";
const FALLBACK_COMPOSITOR_CONFIG_REL: &str = "kylver/kylver.toml";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StashConfig {
    pub enable_freeze: bool,
    pub freeze_grace_ms: u64,
    pub never_suspend: Vec<String>,
    pub never_freeze: Vec<String>,
}

impl Default for StashConfig {
    fn default() -> Self {
        Self {
            enable_freeze: true,
            freeze_grace_ms: DEFAULT_FREEZE_GRACE_MS,
            never_suspend: Vec::new(),
            never_freeze: DEFAULT_NEVER_FREEZE_APPS
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct StashConfigEnvelope {
    stash: Option<PartialStashConfig>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PartialStashConfig {
    enable_freeze: Option<bool>,
    freeze_grace_ms: Option<u64>,
    never_suspend: Option<Vec<String>>,
    never_freeze: Option<Vec<String>>,
}

impl PartialStashConfig {
    fn apply_onto(self, cfg: &mut StashConfig) {
        if let Some(v) = self.enable_freeze {
            cfg.enable_freeze = v;
        }
        if let Some(v) = self.freeze_grace_ms {
            cfg.freeze_grace_ms = v;
        }
        if let Some(v) = self.never_suspend {
            cfg.never_suspend = v;
        }
        if let Some(v) = self.never_freeze {
            cfg.never_freeze = v;
        }
    }
}

impl StashConfig {
    pub fn from_toml_str(raw: &str) -> Result<Self, toml::de::Error> {
        let env: StashConfigEnvelope = toml::from_str(raw)?;
        let mut cfg = Self::default();
        if let Some(partial) = env.stash {
            partial.apply_onto(&mut cfg);
        }
        Ok(cfg)
    }

    #[must_use]
    pub fn load_from_path(path: &Path) -> Self {
        Self::load_layered(&[path.to_path_buf()])
    }

    #[must_use]
    pub fn load_layered(paths: &[PathBuf]) -> Self {
        let mut cfg = Self::default();
        apply_layers(paths, "[stash]", |env: StashConfigEnvelope| {
            if let Some(partial) = env.stash {
                partial.apply_onto(&mut cfg);
            }
        });
        cfg
    }

    #[must_use]
    pub fn load_default() -> Self {
        Self::load_layered(&default_layers())
    }

    #[must_use]
    pub const fn freeze_grace_duration(&self) -> Duration {
        Duration::from_millis(self.freeze_grace_ms)
    }

    #[must_use]
    pub fn is_never_suspend(&self, app_id: &str) -> bool {
        self.never_suspend
            .iter()
            .any(|pat| matches_app_id_pattern(pat, app_id))
    }

    #[must_use]
    pub fn is_never_freeze(&self, app_id: &str) -> bool {
        self.never_freeze
            .iter()
            .any(|pat| matches_app_id_pattern(pat, app_id))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverviewConfig {
    pub cell_size: f32,
    pub max_ghost_cards: usize,
}

impl Default for OverviewConfig {
    fn default() -> Self {
        Self {
            cell_size: DEFAULT_OVERVIEW_CELL_SIZE,
            max_ghost_cards: DEFAULT_MAX_GHOST_CARDS,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct OverviewConfigEnvelope {
    overview: Option<PartialOverviewConfig>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PartialOverviewConfig {
    cell_size: Option<f32>,
    max_ghost_cards: Option<usize>,
}

impl PartialOverviewConfig {
    fn apply_onto(self, cfg: &mut OverviewConfig) {
        if let Some(v) = self.cell_size {
            cfg.cell_size = if v.is_finite() {
                v.clamp(MIN_OVERVIEW_CELL_SIZE, MAX_OVERVIEW_CELL_SIZE)
            } else {
                DEFAULT_OVERVIEW_CELL_SIZE
            };
        }
        if let Some(v) = self.max_ghost_cards {
            cfg.max_ghost_cards = v.min(MAX_GHOST_CARDS_HARD_CAP);
        }
    }
}

impl OverviewConfig {
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            cell_size: if self.cell_size.is_finite() {
                self.cell_size
                    .clamp(MIN_OVERVIEW_CELL_SIZE, MAX_OVERVIEW_CELL_SIZE)
            } else {
                DEFAULT_OVERVIEW_CELL_SIZE
            },
            max_ghost_cards: self.max_ghost_cards.min(MAX_GHOST_CARDS_HARD_CAP),
        }
    }

    pub fn from_toml_str(raw: &str) -> Result<Self, toml::de::Error> {
        let env: OverviewConfigEnvelope = toml::from_str(raw)?;
        let mut cfg = Self::default();
        if let Some(partial) = env.overview {
            partial.apply_onto(&mut cfg);
        }
        Ok(cfg.sanitized())
    }

    #[must_use]
    pub fn load_layered(paths: &[PathBuf]) -> Self {
        let mut cfg = Self::default();
        apply_layers(paths, "[overview]", |env: OverviewConfigEnvelope| {
            if let Some(partial) = env.overview {
                partial.apply_onto(&mut cfg);
            }
        });
        cfg.sanitized()
    }

    #[must_use]
    pub fn load_default() -> Self {
        Self::load_layered(&default_layers())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceConfig {
    pub workspace_count: u32,
    pub workspace_switching: kylver_core::WorkspaceSwitchingMode,
}

impl Default for WorkspaceConfig {
    fn default() -> Self {
        Self {
            workspace_count: DEFAULT_WORKSPACE_COUNT,
            workspace_switching: kylver_core::WorkspaceSwitchingMode::default(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct WorkspaceConfigEnvelope {
    workspace_count: Option<u32>,
    workspace_switching: Option<kylver_core::WorkspaceSwitchingMode>,
}

impl WorkspaceConfig {
    #[must_use]
    pub const fn sanitized(self) -> Self {
        Self {
            workspace_count: clamp_workspace_count(self.workspace_count),
            workspace_switching: self.workspace_switching,
        }
    }

    pub fn from_toml_str(raw: &str) -> Result<Self, toml::de::Error> {
        let env: WorkspaceConfigEnvelope = toml::from_str(raw)?;
        let mut cfg = Self::default();
        if let Some(count) = env.workspace_count {
            cfg.workspace_count = clamp_workspace_count(count);
        }
        if let Some(mode) = env.workspace_switching {
            cfg.workspace_switching = mode;
        }
        Ok(cfg.sanitized())
    }

    #[must_use]
    pub fn load_layered(paths: &[PathBuf]) -> Self {
        let mut cfg = Self::default();
        apply_layers(paths, "workspace_count", |env: WorkspaceConfigEnvelope| {
            if let Some(count) = env.workspace_count {
                cfg.workspace_count = clamp_workspace_count(count);
            }
            if let Some(mode) = env.workspace_switching {
                cfg.workspace_switching = mode;
            }
        });
        cfg.sanitized()
    }

    #[must_use]
    pub fn load_default() -> Self {
        Self::load_layered(&default_layers())
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PerfTelemetryEnvelope {
    bar: Option<PartialBarLayoutEnvelope>,
    extensions: Option<PartialExtensionsEnvelope>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PartialBarLayoutEnvelope {
    layout: Option<PartialBarZones>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PartialBarZones {
    left: Option<Vec<String>>,
    #[serde(alias = "center-begin")]
    center_begin: Option<Vec<String>>,
    center: Option<Vec<String>>,
    #[serde(alias = "center-end")]
    center_end: Option<Vec<String>>,
    right: Option<Vec<String>>,
}

impl PartialBarZones {
    fn merge_from(&mut self, layer: Self) {
        if layer.left.is_some() {
            self.left = layer.left;
        }
        if layer.center_begin.is_some() {
            self.center_begin = layer.center_begin;
        }
        if layer.center.is_some() {
            self.center = layer.center;
        }
        if layer.center_end.is_some() {
            self.center_end = layer.center_end;
        }
        if layer.right.is_some() {
            self.right = layer.right;
        }
    }

    fn contains(&self, widget_id: &str) -> bool {
        [
            self.left.as_deref(),
            self.center_begin.as_deref(),
            self.center.as_deref(),
            self.center_end.as_deref(),
            self.right.as_deref(),
        ]
        .into_iter()
        .flatten()
        .flatten()
        .any(|id| id.trim() == widget_id)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PartialExtensionsEnvelope {
    disabled: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PerfTelemetryConfig {
    pub enabled: bool,
}

impl PerfTelemetryConfig {
    const PERF_EXT_ID: &str = "kylver.perf";

    pub fn from_toml_str(raw: &str) -> Result<Self, toml::de::Error> {
        let env: PerfTelemetryEnvelope = toml::from_str(raw)?;
        let mut layout = PartialBarZones::default();
        let mut has_layout = false;
        let mut disabled = false;
        Self::apply_envelope(env, &mut layout, &mut has_layout, &mut disabled);
        Ok(Self {
            enabled: Self::is_mounted(&layout, has_layout) && !disabled,
        })
    }

    #[must_use]
    pub fn load_layered(paths: &[PathBuf]) -> Self {
        let mut layout = PartialBarZones::default();
        let mut has_layout = false;
        let mut disabled = false;
        apply_layers(paths, "perf telemetry", |env: PerfTelemetryEnvelope| {
            Self::apply_envelope(env, &mut layout, &mut has_layout, &mut disabled);
        });
        Self {
            enabled: Self::is_mounted(&layout, has_layout) && !disabled,
        }
    }

    #[must_use]
    pub fn load_default() -> Self {
        Self::load_layered(&default_layers())
    }

    fn is_mounted(layout: &PartialBarZones, has_layout: bool) -> bool {
        if has_layout {
            layout.contains(Self::PERF_EXT_ID)
        } else {
            true
        }
    }

    fn apply_envelope(
        env: PerfTelemetryEnvelope,
        layout: &mut PartialBarZones,
        has_layout: &mut bool,
        disabled: &mut bool,
    ) {
        if let Some(layer_layout) = env.bar.and_then(|b| b.layout) {
            *has_layout = true;
            layout.merge_from(layer_layout);
        }
        if let Some(list) = env.extensions.and_then(|e| e.disabled) {
            *disabled = list.iter().any(|id| id.trim() == Self::PERF_EXT_ID);
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SystemBellConfig {
    pub system_bell_mode: kylver_tokens::SystemBellMode,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct SystemBellConfigEnvelope {
    audio: Option<PartialAudioBellConfig>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PartialAudioBellConfig {
    system_bell_mode: Option<kylver_tokens::SystemBellMode>,
}

impl SystemBellConfig {
    pub fn from_toml_str(raw: &str) -> Result<Self, toml::de::Error> {
        let env: SystemBellConfigEnvelope = toml::from_str(raw)?;
        let mut cfg = Self::default();
        if let Some(mode) = env.audio.and_then(|audio| audio.system_bell_mode) {
            cfg.system_bell_mode = mode;
        }
        Ok(cfg)
    }

    #[must_use]
    pub fn load_layered(paths: &[PathBuf]) -> Self {
        let mut cfg = Self::default();
        apply_layers(paths, "audio", |env: SystemBellConfigEnvelope| {
            if let Some(mode) = env.audio.and_then(|audio| audio.system_bell_mode) {
                cfg.system_bell_mode = mode;
            }
        });
        cfg
    }

    #[must_use]
    pub fn load_default() -> Self {
        Self::load_layered(&default_layers())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalConfig {
    pub terminal: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct TerminalConfigEnvelope {
    general: Option<PartialGeneralTerminalConfig>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PartialGeneralTerminalConfig {
    terminal: Option<String>,
}

impl TerminalConfig {
    pub fn from_toml_str(raw: &str) -> Result<Self, toml::de::Error> {
        let env: TerminalConfigEnvelope = toml::from_str(raw)?;
        let mut cfg = Self::default();
        apply_terminal_layer(&mut cfg, env);
        Ok(cfg)
    }

    #[must_use]
    pub fn load_layered(paths: &[PathBuf]) -> Self {
        let mut cfg = Self::default();
        apply_layers(paths, "general", |env: TerminalConfigEnvelope| {
            apply_terminal_layer(&mut cfg, env);
        });
        cfg
    }

    #[must_use]
    pub fn load_default() -> Self {
        Self::load_layered(&default_layers())
    }

    #[must_use]
    pub fn resolve(&self) -> Option<kylver_core::ResolvedTerminal> {
        kylver_core::detect_terminal_with_config(self.terminal.as_deref())
    }

    #[must_use]
    pub fn resolve_spec(&self) -> String {
        kylver_core::detect_terminal_spec_with_config(self.terminal.as_deref())
    }
}

fn apply_terminal_layer(cfg: &mut TerminalConfig, env: TerminalConfigEnvelope) {
    if let Some(raw) = env.general.and_then(|general| general.terminal) {
        let trimmed = raw.trim().to_owned();
        cfg.terminal = (!trimmed.is_empty()).then_some(trimmed);
    }
}

fn apply_layers<T: serde::de::DeserializeOwned>(
    paths: &[PathBuf],
    section: &str,
    mut apply: impl FnMut(T),
) {
    for path in paths {
        let Ok(raw) = fs::read_to_string(path) else {
            continue;
        };
        match toml::from_str(&raw) {
            Ok(layer) => apply(layer),
            Err(err) => {
                warn!(path = %path.display(), error = %err, "failed to parse {section} config layer; skipping")
            }
        }
    }
}

fn default_layers() -> Vec<PathBuf> {
    let mut layers = vec![PathBuf::from(SYSTEM_SHELL_CONFIG_PATH)];
    if let Some(cfg_dir) = user_config_root() {
        layers.push(cfg_dir.join(USER_SHELL_CONFIG_REL));
        layers.push(cfg_dir.join(FALLBACK_COMPOSITOR_CONFIG_REL));
    }
    layers
}

fn user_config_root() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg));
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join(".config"))
}

#[must_use]
pub fn matches_app_id_pattern(pattern: &str, app_id: &str) -> bool {
    let pat = pattern.trim().to_ascii_lowercase();
    let candidate = app_id.trim().to_ascii_lowercase();
    if pat.is_empty() || candidate.is_empty() {
        return false;
    }
    glob_match_ascii_bytes(pat.as_bytes(), candidate.as_bytes())
}

fn glob_match_ascii_bytes(pat: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0_usize, 0_usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0_usize;

    while t < text.len() {
        if p < pat.len() && pat[p] == text[t] {
            p += 1;
            t += 1;
        } else if p < pat.len() && pat[p] == b'*' {
            star_idx = Some(p);
            match_idx = t;
            p += 1;
        } else if let Some(star) = star_idx {
            p = star + 1;
            match_idx += 1;
            t = match_idx;
        } else {
            return false;
        }
    }

    pat[p..].iter().all(|&byte| byte == b'*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perf_telemetry_config_defaults_on_and_tracks_layout_and_disabled() {
        assert!(
            PerfTelemetryConfig::from_toml_str("")
                .expect("empty")
                .enabled
        );
        assert!(
            !PerfTelemetryConfig::from_toml_str(
                r#"
[extensions]
disabled = ["kylver.perf"]
"#
            )
            .expect("default layout with disabled perf")
            .enabled
        );
        assert!(
            !PerfTelemetryConfig::from_toml_str(
                r#"
[bar.layout]
right = ["kylver.tray", "kylver.power"]
"#
            )
            .expect("without perf")
            .enabled
        );
        assert!(
            PerfTelemetryConfig::from_toml_str(
                r#"
[bar.layout]
center-end = ["kylver.perf"]
"#
            )
            .expect("with perf")
            .enabled
        );
        assert!(
            !PerfTelemetryConfig::from_toml_str(
                r#"
[bar.layout]
right = ["kylver.perf"]

[extensions]
disabled = ["kylver.perf"]
"#
            )
            .expect("disabled perf")
            .enabled
        );
    }

    #[test]
    fn perf_telemetry_config_merges_partial_bar_layout_zones_across_layers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().join("base.toml");
        let user_left = dir.path().join("user-left.toml");
        let user_right = dir.path().join("user-right.toml");

        fs::write(
            &base,
            r#"
[bar.layout]
left = ["kylver.workspaces"]
right = ["kylver.tray", "kylver.perf"]
"#,
        )
        .expect("write base");
        fs::write(
            &user_left,
            r#"
[bar.layout]
left = ["kylver.launcher", "kylver.workspaces"]
"#,
        )
        .expect("write user left");
        fs::write(
            &user_right,
            r#"
[bar.layout]
right = ["kylver.tray"]
"#,
        )
        .expect("write user right");

        assert!(
            PerfTelemetryConfig::load_layered(&[base.clone(), user_left.clone()]).enabled,
            "overriding only [bar.layout].left must preserve base [bar.layout].right"
        );
        assert!(
            !PerfTelemetryConfig::load_layered(&[base, user_left, user_right]).enabled,
            "overriding [bar.layout].right without kylver.perf must disable telemetry"
        );
    }
}
