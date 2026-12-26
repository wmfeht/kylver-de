// SPDX-License-Identifier: MIT

mod json_budget;

use std::{
    collections::{BTreeMap, HashSet},
    fmt,
    path::{Component, Path},
};

use json_budget::JsonBudget;
use kylver_tokens::{
    DEFAULT_CURSOR_SIZE, InputConfig, Rgba, SemanticTokens, ThemeTone, WallpaperFit,
    normalize_theme_slug,
};
use serde::{Deserialize, Serialize};

use crate::{
    error::LuauError,
    host_bridge::XdgPaths,
    sync_manifest::{
        DbusCall, MAX_COMMAND_ARGS, SyncManifest, SyncSignalKind, is_forbidden_sync_path,
        normalize_sync_logical_path, validate_command_program_str, validate_gsettings_schema_str,
        validate_signal_process_str,
    },
};

pub const MAX_JSON_NODES: usize = 4096;

pub const MAX_SYNC_OPS: usize = 64;

pub const MAX_RELOAD_ACTIONS: usize = 16;

pub const MAX_CONTENT_BYTES: usize = 1024 * 1024;

pub const MAX_TOTAL_PLAN_BYTES: usize = 4 * 1024 * 1024;

pub const MAX_INI_ENTRIES: usize = 1024;

pub const MAX_APPEND_ARRAYS: usize = 32;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ColorSchemePreference {
    #[default]
    PreferDark,
    PreferLight,
}

impl ColorSchemePreference {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreferDark => "prefer-dark",
            Self::PreferLight => "prefer-light",
        }
    }
}

impl fmt::Display for ColorSchemePreference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncWallpaperInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub fit: WallpaperFit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncInputSettings {
    pub cursor_theme: String,
    pub cursor_size: u32,
    pub repeat_delay_ms: i32,
    pub repeat_rate: i32,
}

impl Default for SyncInputSettings {
    fn default() -> Self {
        Self::from(&InputConfig::default())
    }
}

impl From<&InputConfig> for SyncInputSettings {
    fn from(input: &InputConfig) -> Self {
        Self {
            cursor_theme: input.cursor.theme.clone().unwrap_or_default(),
            cursor_size: input.cursor.size.unwrap_or(DEFAULT_CURSOR_SIZE),
            repeat_delay_ms: input.keyboard.repeat_delay,
            repeat_rate: input.keyboard.repeat_rate,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncAppearanceInput {
    pub color_scheme: ColorSchemePreference,
    pub accent: String,
    pub high_contrast: bool,
    pub reduce_motion: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_theme: Option<String>,
    pub font_dpi: f64,
}

impl Default for SyncAppearanceInput {
    fn default() -> Self {
        let tokens = SemanticTokens::default();
        Self::from_tokens(&tokens, ThemeTone::Default)
    }
}

impl SyncAppearanceInput {
    #[must_use]
    pub fn from_tokens(tokens: &SemanticTokens, tone: ThemeTone) -> Self {
        Self {
            color_scheme: if tokens.is_light {
                ColorSchemePreference::PreferLight
            } else {
                ColorSchemePreference::PreferDark
            },
            accent: tokens.surface.accent.to_hex_rgb(),
            high_contrast: tone == ThemeTone::Contrast,
            reduce_motion: !tokens.motion.animations_enabled,
            icon_theme: None,
            font_dpi: 96.0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncPathsInput {
    pub home: String,
    pub config_home: String,
    pub data_home: String,
    pub cache_home: String,
    pub state_home: String,
}

impl From<&XdgPaths> for SyncPathsInput {
    fn from(paths: &XdgPaths) -> Self {
        Self {
            home: paths.home.clone(),
            config_home: paths.config_home.clone(),
            data_home: paths.data_home.clone(),
            cache_home: paths.cache_home.clone(),
            state_home: paths.state_home.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncContextInput {
    pub theme: SemanticTokens,
    pub theme_slug: String,
    pub tone: ThemeTone,
    pub raw: SemanticTokens,
    pub palette: BTreeMap<String, String>,
    pub wallpaper: SyncWallpaperInput,
    pub input: SyncInputSettings,
    pub appearance: SyncAppearanceInput,
    pub paths: SyncPathsInput,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    #[serde(default)]
    pub settings: serde_json::Map<String, serde_json::Value>,
}

impl SyncContextInput {
    #[must_use]
    pub fn from_tokens(
        raw_tokens: SemanticTokens,
        tone: ThemeTone,
        input: &InputConfig,
        paths: SyncPathsInput,
    ) -> Self {
        let toned = raw_tokens.with_tone(tone);
        let theme_slug = normalize_theme_slug(&raw_tokens.name);
        let palette = derive_palette_summary(&toned);
        let wallpaper = SyncWallpaperInput {
            path: raw_tokens.wallpaper.clone(),
            fit: raw_tokens.wallpaper_fit,
        };
        let appearance = SyncAppearanceInput::from_tokens(&toned, tone);
        Self {
            theme: toned,
            theme_slug,
            tone,
            raw: raw_tokens,
            palette,
            wallpaper,
            input: SyncInputSettings::from(input),
            appearance,
            paths,
            files: BTreeMap::new(),
            settings: serde_json::Map::new(),
        }
    }
}

#[must_use]
pub fn derive_palette_summary(tokens: &SemanticTokens) -> BTreeMap<String, String> {
    let base = tokens.surface.base;
    let black = Rgba::from_rgb8(0, 0, 0);

    let dark_bg = if !tokens.is_light && tokens.surface.bar.luminance() < base.luminance() {
        tokens.surface.bar
    } else {
        base.blend(black, if tokens.is_light { 0.08 } else { 0.18 })
    };
    let darker_bg = base.blend(black, if tokens.is_light { 0.16 } else { 0.34 });
    let lighter_bg = if tokens.is_light {
        tokens.surface.raised
    } else {
        tokens.surface.elevated
    };

    let selection = base.blend(tokens.surface.accent, 0.28);
    let red = tokens.text.danger;
    let yellow = tokens.text.warning;
    let orange = red.blend(yellow, 0.55);
    let green = tokens.text.success;
    let blue = tokens.text.accent;
    let cyan = blue.blend(green, 0.45);
    let magenta = blue.blend(red, 0.48);

    BTreeMap::from([
        ("background".to_owned(), base.to_hex_rgb()),
        ("dark_background".to_owned(), dark_bg.to_hex_rgb()),
        ("darker_background".to_owned(), darker_bg.to_hex_rgb()),
        ("lighter_background".to_owned(), lighter_bg.to_hex_rgb()),
        ("foreground".to_owned(), tokens.text.strong.to_hex_rgb()),
        ("accent".to_owned(), tokens.surface.accent.to_hex_rgb()),
        ("selection".to_owned(), selection.to_hex_rgb()),
        ("muted".to_owned(), tokens.text.muted.to_hex_rgb()),
        ("red".to_owned(), red.to_hex_rgb()),
        ("orange".to_owned(), orange.to_hex_rgb()),
        ("yellow".to_owned(), yellow.to_hex_rgb()),
        ("green".to_owned(), green.to_hex_rgb()),
        ("cyan".to_owned(), cyan.to_hex_rgb()),
        ("blue".to_owned(), blue.to_hex_rgb()),
        ("magenta".to_owned(), magenta.to_hex_rgb()),
    ])
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SyncScalar {
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
}

impl SyncScalar {
    #[must_use]
    pub fn to_plain_string(&self) -> String {
        match self {
            Self::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
            Self::Int(i) => i.to_string(),
            Self::Float(f) => f.to_string(),
            Self::String(s) => s.clone(),
        }
    }

    fn estimated_bytes(&self) -> usize {
        match self {
            Self::Bool(_) => 5,
            Self::Int(_) => 20,
            Self::Float(_) => 24,
            Self::String(s) => s.len(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ManagedBlockPlacement {
    #[default]
    Bottom,
    Top,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SyncOp {
    Write {
        path: String,
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<u32>,
    },
    ManagedBlock {
        path: String,
        marker: String,
        comment: String,
        content: String,
        #[serde(default)]
        create_if_missing: bool,
        #[serde(default)]
        placement: ManagedBlockPlacement,
    },
    MergeJson {
        path: String,
        patch: serde_json::Map<String, serde_json::Value>,
        #[serde(default)]
        create_if_missing: bool,
    },
    MergeToml {
        path: String,
        patch: serde_json::Map<String, serde_json::Value>,
        #[serde(default)]
        create_if_missing: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        append_arrays: Vec<String>,
    },
    MergeIni {
        path: String,
        sections: BTreeMap<String, BTreeMap<String, SyncScalar>>,
        #[serde(default)]
        create_if_missing: bool,
    },
    Symlink {
        path: String,
        target: String,
    },
    Remove {
        path: String,
    },
    #[serde(rename = "gsettings")]
    GSettings {
        schema: String,
        key: String,
        value: SyncScalar,
    },
}

impl SyncOp {
    #[must_use]
    pub fn file_path(&self) -> Option<&str> {
        match self {
            Self::Write { path, .. }
            | Self::ManagedBlock { path, .. }
            | Self::MergeJson { path, .. }
            | Self::MergeToml { path, .. }
            | Self::MergeIni { path, .. }
            | Self::Symlink { path, .. }
            | Self::Remove { path } => Some(path.as_str()),
            Self::GSettings { .. } => None,
        }
    }

    fn set_file_path(&mut self, normalized: String) {
        match self {
            Self::Write { path, .. }
            | Self::ManagedBlock { path, .. }
            | Self::MergeJson { path, .. }
            | Self::MergeToml { path, .. }
            | Self::MergeIni { path, .. }
            | Self::Symlink { path, .. }
            | Self::Remove { path } => *path = normalized,
            Self::GSettings { .. } => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReloadAction {
    Signal {
        process: String,
        signal: SyncSignalKind,
    },
    Command {
        program: String,
        #[serde(default)]
        args: Vec<String>,
    },
    Dbus {
        destination: String,
        path: String,
        interface: String,
        method: String,
        #[serde(default)]
        args: Vec<serde_json::Value>,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SyncPlan {
    #[serde(default)]
    pub ops: Vec<SyncOp>,
    #[serde(default)]
    pub reload: Vec<ReloadAction>,
}

impl SyncPlan {
    pub fn validate_against(&self, manifest: &SyncManifest) -> Result<(), LuauError> {
        let _normalized = validate_plan_impl(self, manifest)?;
        Ok(())
    }

    pub fn validate_and_normalize_against(
        &mut self,
        manifest: &SyncManifest,
    ) -> Result<(), LuauError> {
        let normalized_paths = validate_plan_impl(self, manifest)?;
        for (op, norm_opt) in self.ops.iter_mut().zip(normalized_paths) {
            if let Some(norm) = norm_opt {
                op.set_file_path(norm);
            }
        }
        Ok(())
    }
}

fn validate_plan_impl(
    plan: &SyncPlan,
    manifest: &SyncManifest,
) -> Result<Vec<Option<String>>, LuauError> {
    validate_plan_size(plan, manifest)?;
    let allowed_writes = declared_writes(manifest)?;
    let mut total = 0;
    let mut normalized_paths = Vec::with_capacity(plan.ops.len());
    for (idx, op) in plan.ops.iter().enumerate() {
        let entry = PlanEntry { manifest, idx };
        let path = op
            .file_path()
            .map(|raw| entry.write_path(raw, &allowed_writes))
            .transpose()?;
        let bytes = entry.operation_bytes(op, path.as_deref(), &allowed_writes)?;
        add_payload(manifest, &mut total, bytes)?;
        normalized_paths.push(path);
    }
    for (idx, action) in plan.reload.iter().enumerate() {
        let bytes = PlanEntry { manifest, idx }.reload_bytes(action)?;
        add_payload(manifest, &mut total, bytes)?;
    }
    Ok(normalized_paths)
}

fn validate_plan_size(plan: &SyncPlan, manifest: &SyncManifest) -> Result<(), LuauError> {
    if plan.ops.len() > MAX_SYNC_OPS {
        return Err(LuauError::InvalidOutput {
            plugin_id: manifest.id.clone(),
            message: format!(
                "plan contains {} ops, exceeding maximum of {MAX_SYNC_OPS}",
                plan.ops.len()
            ),
        });
    }
    if plan.reload.len() > MAX_RELOAD_ACTIONS {
        return Err(LuauError::InvalidOutput {
            plugin_id: manifest.id.clone(),
            message: format!(
                "plan contains {} reload actions, exceeding maximum of {MAX_RELOAD_ACTIONS}",
                plan.reload.len()
            ),
        });
    }
    Ok(())
}

fn declared_writes(manifest: &SyncManifest) -> Result<HashSet<String>, LuauError> {
    let mut allowed_writes = HashSet::with_capacity(manifest.permissions.writes.len());
    for declared in &manifest.permissions.writes {
        let normalized = normalize_sync_logical_path(declared, false).map_err(|reason| {
            LuauError::InvalidManifest {
                id: manifest.id.clone(),
                message: format!("invalid `permissions.writes` entry: {reason}"),
            }
        })?;
        allowed_writes.insert(normalized);
    }
    Ok(allowed_writes)
}

fn add_payload(manifest: &SyncManifest, total: &mut usize, bytes: usize) -> Result<(), LuauError> {
    *total = total.saturating_add(bytes);
    if *total > MAX_TOTAL_PLAN_BYTES {
        return Err(LuauError::InvalidOutput {
            plugin_id: manifest.id.clone(),
            message: format!(
                "plan cumulative payload size exceeded maximum of {MAX_TOTAL_PLAN_BYTES} bytes"
            ),
        });
    }
    Ok(())
}

struct PlanEntry<'a> {
    manifest: &'a SyncManifest,
    idx: usize,
}

impl PlanEntry<'_> {
    fn op_error(&self, message: impl fmt::Display) -> LuauError {
        LuauError::InvalidOutput {
            plugin_id: self.manifest.id.clone(),
            message: format!("ops[{}] {message}", self.idx),
        }
    }

    fn write_path(
        &self,
        raw_path: &str,
        allowed_writes: &HashSet<String>,
    ) -> Result<String, LuauError> {
        let normalized = normalize_sync_logical_path(raw_path, false)
            .map_err(|reason| self.op_error(format_args!("has invalid target path: {reason}")))?;
        if !allowed_writes.contains(&normalized) {
            return Err(self.op_error(format_args!(
                "targets undeclared write path `{raw_path}` (normalized `{normalized}`)"
            )));
        }
        Ok(normalized)
    }

    fn operation_bytes(
        &self,
        op: &SyncOp,
        path: Option<&str>,
        allowed_writes: &HashSet<String>,
    ) -> Result<usize, LuauError> {
        match op {
            SyncOp::Write { content, mode, .. } => self.write_bytes(content, *mode),
            SyncOp::ManagedBlock {
                marker,
                comment,
                content,
                ..
            } => self.block_bytes(marker, comment, content),
            SyncOp::MergeJson { patch, .. } => self.patch_bytes(patch),
            SyncOp::MergeToml {
                patch,
                append_arrays,
                ..
            } => {
                let append_bytes = self.append_bytes(append_arrays)?;
                Ok(self.patch_bytes(patch)?.saturating_add(append_bytes))
            }
            SyncOp::MergeIni { sections, .. } => self.ini_bytes(sections),
            SyncOp::Symlink { target, .. } => {
                self.validate_symlink_target(path.unwrap_or(""), target, allowed_writes)?;
                Ok(target.len())
            }
            SyncOp::Remove { path } => Ok(path.len()),
            SyncOp::GSettings { schema, key, value } => self.gsettings_bytes(schema, key, value),
        }
    }

    fn write_bytes(&self, content: &str, mode: Option<u32>) -> Result<usize, LuauError> {
        if content.len() > MAX_CONTENT_BYTES {
            return Err(self.op_error(format_args!(
                "write content is {} bytes, exceeding maximum of {MAX_CONTENT_BYTES}",
                content.len()
            )));
        }
        if let Some(bits) = mode.filter(|bits| forbidden_mode(*bits)) {
            return Err(self.op_error(format_args!(
                "file mode `0o{bits:o}` is forbidden (must have owner rw and no execute or group/world write bits)"
            )));
        }
        Ok(content.len())
    }

    fn block_bytes(&self, marker: &str, comment: &str, content: &str) -> Result<usize, LuauError> {
        if invalid_block_field(marker) {
            return Err(
                self.op_error("managed_block `marker` must be a non-empty single-line string")
            );
        }
        if invalid_block_field(comment) {
            return Err(
                self.op_error("managed_block `comment` must be a non-empty single-line string")
            );
        }
        if content.len() > MAX_CONTENT_BYTES {
            return Err(self.op_error(format_args!(
                "managed_block content is {} bytes, exceeding maximum of {MAX_CONTENT_BYTES}",
                content.len()
            )));
        }
        if content.contains('\0') {
            return Err(self.op_error("managed_block content must not contain NUL bytes"));
        }
        if content.lines().any(is_sync_directive) {
            return Err(self
                .op_error("managed_block content must not contain KYLVER SYNC marker directives"));
        }
        Ok(marker.len() + comment.len() + content.len())
    }

    fn patch_bytes(
        &self,
        patch: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<usize, LuauError> {
        JsonBudget::patch(
            &self.manifest.id,
            &format!("ops[{}].patch", self.idx),
            patch,
        )
    }

    fn append_bytes(&self, append_arrays: &[String]) -> Result<usize, LuauError> {
        if append_arrays.len() > MAX_APPEND_ARRAYS {
            return Err(self.op_error(format_args!(
                "merge_toml has {} append_arrays entries, exceeding maximum of {MAX_APPEND_ARRAYS}",
                append_arrays.len()
            )));
        }
        let mut append_bytes: usize = 0;
        for key_path in append_arrays {
            if invalid_key_path(key_path) {
                return Err(self.op_error(format_args!(
                    "merge_toml append_arrays entry `{key_path}` must be a valid non-empty dot-separated key path"
                )));
            }
            append_bytes = append_bytes.saturating_add(key_path.len());
        }
        Ok(append_bytes)
    }

    fn ini_bytes(
        &self,
        sections: &BTreeMap<String, BTreeMap<String, SyncScalar>>,
    ) -> Result<usize, LuauError> {
        let mut entry_count: usize = 0;
        let mut bytes: usize = 0;
        for (section, entries) in sections {
            self.validate_ini_section(section)?;
            bytes = bytes.saturating_add(section.len());
            for (k, v) in entries {
                entry_count = entry_count.saturating_add(1);
                if entry_count > MAX_INI_ENTRIES {
                    return Err(self.op_error(format_args!(
                        "merge_ini exceeded maximum of {MAX_INI_ENTRIES} entries"
                    )));
                }
                self.validate_ini_entry(section, k, v)?;
                bytes = bytes.saturating_add(k.len() + v.estimated_bytes());
                if bytes > MAX_CONTENT_BYTES {
                    return Err(self.op_error(format_args!(
                        "merge_ini payload exceeded maximum of {MAX_CONTENT_BYTES} bytes"
                    )));
                }
            }
        }
        Ok(bytes)
    }

    fn validate_ini_section(&self, section: &str) -> Result<(), LuauError> {
        if section.trim().is_empty() || section.contains(['\n', '\r', '\0', '[', ']']) {
            return Err(self.op_error(format_args!(
                "merge_ini section `{section}` is empty or contains forbidden characters"
            )));
        }
        Ok(())
    }

    fn validate_ini_entry(&self, section: &str, k: &str, v: &SyncScalar) -> Result<(), LuauError> {
        if k.trim().is_empty() || k.contains(['\n', '\r', '\0', '=', '[', ']']) {
            return Err(self.op_error(format_args!(
                "merge_ini key `{k}` in section `{section}` is invalid"
            )));
        }
        match v {
            SyncScalar::String(s) => {
                if s.contains(['\n', '\r', '\0']) {
                    return Err(self.op_error(format_args!(
                        "merge_ini string value for `{section}.{k}` must not contain newlines or NUL bytes"
                    )));
                }
            }
            SyncScalar::Float(f) if !f.is_finite() => {
                return Err(self.op_error(format_args!(
                    "merge_ini value for `{section}.{k}` must be finite"
                )));
            }
            SyncScalar::Bool(_) | SyncScalar::Int(_) | SyncScalar::Float(_) => {}
        }
        Ok(())
    }

    fn gsettings_bytes(
        &self,
        schema: &str,
        key: &str,
        value: &SyncScalar,
    ) -> Result<usize, LuauError> {
        validate_gsettings_schema_str(schema).map_err(|reason| self.op_error(reason))?;
        if !self
            .manifest
            .permissions
            .gsettings_schemas
            .iter()
            .any(|s| s == schema)
        {
            return Err(self.op_error(format_args!(
                "gsettings schema `{schema}` is not declared in permissions.gsettings_schemas"
            )));
        }
        if !is_valid_gsettings_key(key) {
            return Err(self.op_error(format_args!(
                "gsettings key `{key}` must match [a-z0-9][a-z0-9-]*"
            )));
        }
        self.validate_gsettings_value(schema, key, value)?;
        Ok(schema.len() + key.len() + value.estimated_bytes())
    }

    fn validate_gsettings_value(
        &self,
        schema: &str,
        key: &str,
        value: &SyncScalar,
    ) -> Result<(), LuauError> {
        match value {
            SyncScalar::String(s) => {
                if s.contains('\0') {
                    return Err(self.op_error(format_args!(
                        "gsettings string value for `{schema}.{key}` must not contain NUL bytes"
                    )));
                }
                if s.len() > MAX_CONTENT_BYTES {
                    return Err(self.op_error(format_args!(
                        "gsettings value exceeded maximum of {MAX_CONTENT_BYTES} bytes"
                    )));
                }
            }
            SyncScalar::Float(f) if !f.is_finite() => {
                return Err(self.op_error(format_args!(
                    "gsettings float value for `{schema}.{key}` must be finite"
                )));
            }
            SyncScalar::Bool(_) | SyncScalar::Int(_) | SyncScalar::Float(_) => {}
        }
        Ok(())
    }

    fn reload_error(&self, message: impl fmt::Display) -> LuauError {
        LuauError::InvalidOutput {
            plugin_id: self.manifest.id.clone(),
            message: format!("reload[{}] {message}", self.idx),
        }
    }

    fn reload_bytes(&self, action: &ReloadAction) -> Result<usize, LuauError> {
        match action {
            ReloadAction::Signal { process, signal } => self.signal_bytes(process, *signal),
            ReloadAction::Command { program, args } => self.command_bytes(program, args),
            ReloadAction::Dbus {
                destination,
                path,
                interface,
                method,
                args,
            } => self.dbus_bytes(
                DbusCall {
                    destination,
                    path,
                    interface,
                    method,
                },
                args,
            ),
        }
    }

    fn signal_bytes(&self, process: &str, signal: SyncSignalKind) -> Result<usize, LuauError> {
        validate_signal_process_str(process).map_err(|reason| self.reload_error(reason))?;
        let permitted = self
            .manifest
            .permissions
            .signals
            .iter()
            .any(|rule| rule.process == process && rule.signal == signal);
        if !permitted {
            return Err(self.reload_error(format_args!(
                "signal `{signal}` for process `{process}` is not declared in permissions.signals"
            )));
        }
        Ok(process.len())
    }

    fn command_bytes(&self, program: &str, args: &[String]) -> Result<usize, LuauError> {
        validate_command_program_str(program).map_err(|reason| self.reload_error(reason))?;
        if args.len() > MAX_COMMAND_ARGS {
            return Err(self.reload_error(format_args!(
                "command `{program}` has {} args, exceeding maximum of {MAX_COMMAND_ARGS}",
                args.len()
            )));
        }
        if args.iter().any(|arg| arg.contains('\0')) {
            return Err(self.reload_error(format_args!(
                "command `{program}` argument contains NUL byte"
            )));
        }
        let permitted = self
            .manifest
            .permissions
            .commands
            .iter()
            .any(|rule| rule.matches(program, args));
        if !permitted {
            return Err(self.reload_error(format_args!(
                "command `{program}` with args {args:?} does not match any rule in permissions.commands"
            )));
        }
        Ok(program.len() + args.iter().map(String::len).sum::<usize>())
    }

    fn dbus_bytes(
        &self,
        call: DbusCall<'_>,
        args: &[serde_json::Value],
    ) -> Result<usize, LuauError> {
        call.validate()
            .map_err(|reason| self.reload_error(reason))?;
        let permitted = self
            .manifest
            .permissions
            .dbus
            .iter()
            .any(|rule| DbusCall::from(rule) == call);
        let DbusCall {
            destination,
            path,
            interface,
            method,
        } = call;
        if !permitted {
            return Err(self.reload_error(format_args!(
                "dbus call `{destination}` {path} `{interface}.{method}` is not declared in permissions.dbus"
            )));
        }
        if args.len() > MAX_COMMAND_ARGS {
            return Err(self.reload_error(format_args!(
                "dbus call has {} args, exceeding maximum of {MAX_COMMAND_ARGS}",
                args.len()
            )));
        }
        let args_bytes = JsonBudget::args(
            &self.manifest.id,
            &format!("reload[{}].args", self.idx),
            args,
        )?;
        Ok(destination.len() + path.len() + interface.len() + method.len() + args_bytes)
    }

    fn validate_symlink_target(
        &self,
        normalized_link_path: &str,
        target: &str,
        allowed_writes: &HashSet<String>,
    ) -> Result<(), LuauError> {
        self.validate_target_syntax(target)?;
        let resolved_target = self.resolve_target(normalized_link_path, target)?;
        if is_forbidden_sync_path(&resolved_target) {
            return Err(self.op_error(format_args!(
                "symlink target `{target}` resolves to forbidden path `{resolved_target}`"
            )));
        }

        if allowed_writes.contains(&resolved_target) {
            return Ok(());
        }

        if let Some(app_dir_prefix) = logical_app_dir_prefix(normalized_link_path)
            && resolved_target.starts_with(&app_dir_prefix)
        {
            return Ok(());
        }

        Err(self.op_error(format_args!(
            "symlink target `{target}` (resolved `{resolved_target}`) escapes declared write scope of `{normalized_link_path}`"
        )))
    }

    fn validate_target_syntax(&self, target: &str) -> Result<(), LuauError> {
        if target.trim().is_empty() || target.contains(['\0', '\\']) {
            return Err(self.op_error(format_args!(
                "symlink target `{target}` is empty or contains invalid characters"
            )));
        }

        if target.starts_with('/') {
            return Err(self.op_error(format_args!(
                "symlink target `{target}` must not be a raw absolute `/` path"
            )));
        }

        if target.starts_with('~') {
            return Err(self.op_error(format_args!("symlink target `{target}` must not use `~`")));
        }

        if target.split('/').any(|seg| seg == "..")
            || Path::new(target)
                .components()
                .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(self.op_error(format_args!(
                "symlink target `{target}` must not contain `..`"
            )));
        }
        Ok(())
    }

    fn resolve_target(
        &self,
        normalized_link_path: &str,
        target: &str,
    ) -> Result<String, LuauError> {
        if target.starts_with('$') {
            return normalize_sync_logical_path(target, false).map_err(|reason| {
                self.op_error(format_args!("symlink target is invalid: {reason}"))
            });
        }
        let parent = logical_parent_dir(normalized_link_path).ok_or_else(|| {
            self.op_error(format_args!(
                "symlink path `{normalized_link_path}` has no valid parent anchor"
            ))
        })?;
        let joined = format!("{parent}/{target}");
        normalize_sync_logical_path(&joined, false).map_err(|reason| {
            self.op_error(format_args!(
                "relative symlink target `{target}` is invalid: {reason}"
            ))
        })
    }
}

fn forbidden_mode(bits: u32) -> bool {
    (bits & !0o644) != 0 || (bits & 0o600) != 0o600
}

fn invalid_block_field(field: &str) -> bool {
    field.trim().is_empty() || field.contains(['\n', '\r', '\0'])
}

fn is_sync_directive(line: &str) -> bool {
    let upper = line.to_ascii_uppercase();
    upper.contains("BEGIN KYLVER SYNC") || upper.contains("END KYLVER SYNC")
}

fn invalid_key_path(key_path: &str) -> bool {
    let trimmed = key_path.trim();
    trimmed.is_empty()
        || trimmed != key_path
        || key_path.contains(['\0', '\n', '\r'])
        || key_path.split('.').any(|seg| seg.trim().is_empty())
}

fn is_valid_gsettings_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn logical_parent_dir(normalized_path: &str) -> Option<&str> {
    let slash_idx = normalized_path.rfind('/')?;
    Some(&normalized_path[..slash_idx])
}

fn logical_app_dir_prefix(normalized_path: &str) -> Option<String> {
    let first_slash = normalized_path.find('/')?;
    let anchor = &normalized_path[..first_slash];
    let rest = &normalized_path[first_slash + 1..];
    let second_slash = rest.find('/')?;
    let top_dir = &rest[..second_slash];
    Some(format!("{anchor}/{top_dir}/"))
}
