//! Pure Rust intermediate representation (`SyncContextInput`, `SyncPlan`, `SyncOp`, `ReloadAction`)
//! and manifest-capability validation for sandboxed `.luau` external sync reducers.

use std::{
    collections::{BTreeMap, HashSet},
    fmt,
    path::{Component, Path},
};

use kylver_tokens::{
    DEFAULT_CURSOR_SIZE, InputConfig, Rgba, SemanticTokens, ThemeTone, WallpaperFit,
    normalize_theme_slug,
};
use serde::{Deserialize, Serialize};

use crate::{
    error::LuauError,
    host_bridge::XdgPaths,
    sync_manifest::{
        MAX_COMMAND_ARGS, SyncManifest, SyncSignalKind, is_forbidden_sync_path,
        normalize_sync_logical_path, validate_command_program_str, validate_dbus_identifiers,
        validate_gsettings_schema_str, validate_signal_process_str,
    },
};

/// Maximum total JSON/TOML/D-Bus value nodes permitted within a single patch or argument list.
pub const MAX_JSON_NODES: usize = 4096;

/// Maximum number of operations permitted in a single [`SyncPlan`].
pub const MAX_SYNC_OPS: usize = 64;

/// Maximum number of reload actions permitted in a single [`SyncPlan`].
pub const MAX_RELOAD_ACTIONS: usize = 16;

/// Maximum byte size permitted for a single file operation payload (1 MiB).
pub const MAX_CONTENT_BYTES: usize = 1024 * 1024;

/// Maximum cumulative payload bytes across an entire [`SyncPlan`] (4 MiB).
pub const MAX_TOTAL_PLAN_BYTES: usize = 4 * 1024 * 1024;

/// Maximum total key-value entries permitted across all sections of a single [`SyncOp::MergeIni`].
pub const MAX_INI_ENTRIES: usize = 1024;

/// Maximum number of dot-separated key paths permitted in [`SyncOp::MergeToml::append_arrays`].
pub const MAX_APPEND_ARRAYS: usize = 32;

/// Desktop color-scheme preference exposed as `ctx.appearance.color_scheme`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ColorSchemePreference {
    /// Prefer dark application appearance (`"prefer-dark"`).
    #[default]
    PreferDark,
    /// Prefer light application appearance (`"prefer-light"`).
    PreferLight,
}

impl ColorSchemePreference {
    /// Returns the canonical kebab-case wire/Luau representation.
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

/// Wallpaper metadata exposed as `ctx.wallpaper`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncWallpaperInput {
    /// Active wallpaper image path, when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Wallpaper fit mode (`"cover"`, `"contain"`, `"stretch"`, or `"center"`).
    pub fit: WallpaperFit,
}

/// Cursor and keyboard repeat settings exposed as `ctx.input`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncInputSettings {
    /// Active XCursor theme name (empty when system default).
    pub cursor_theme: String,
    /// Cursor logical size in pixels.
    pub cursor_size: u32,
    /// Keyboard repeat delay in milliseconds.
    pub repeat_delay_ms: i32,
    /// Keyboard repeat rate in characters per second.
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

/// Desktop appearance preferences exposed as `ctx.appearance`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncAppearanceInput {
    /// Portal color-scheme preference (`"prefer-dark"` or `"prefer-light"`).
    pub color_scheme: ColorSchemePreference,
    /// Primary accent hex color (`#rrggbb`).
    pub accent: String,
    /// Whether high-contrast appearance is active.
    pub high_contrast: bool,
    /// Whether reduced-motion preference is active.
    pub reduce_motion: bool,
    /// Optional freedesktop icon theme name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_theme: Option<String>,
    /// Logical font DPI (typically `96.0`).
    pub font_dpi: f64,
}

impl Default for SyncAppearanceInput {
    fn default() -> Self {
        let tokens = SemanticTokens::default();
        Self::from_tokens(&tokens, ThemeTone::Default)
    }
}

impl SyncAppearanceInput {
    /// Derives default appearance preferences from tone-adjusted `tokens` and `tone`.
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

/// Resolved user XDG directory paths exposed as `ctx.paths`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncPathsInput {
    /// User home directory (`$HOME`).
    pub home: String,
    /// User config directory (`$XDG_CONFIG_HOME`).
    pub config_home: String,
    /// User data directory (`$XDG_DATA_HOME`).
    pub data_home: String,
    /// User cache directory (`$XDG_CACHE_HOME`).
    pub cache_home: String,
    /// User state directory (`$XDG_STATE_HOME`).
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

/// Immutable host state passed into `SyncPlugin::reduce` to build the Luau `SyncContext`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncContextInput {
    /// Tone-adjusted semantic tokens exposed as `ctx.theme.*`.
    pub theme: SemanticTokens,
    /// Canonical theme slug exposed as `ctx.theme.slug`.
    pub theme_slug: String,
    /// Active Strata-style tone/contrast modifier exposed as `ctx.theme.tone`.
    pub tone: ThemeTone,
    /// Unshifted base semantic tokens before `tone` transformation (`ctx.theme.raw`).
    pub raw: SemanticTokens,
    /// 15-color semantic palette summary (`ctx.theme.palette`).
    pub palette: BTreeMap<String, String>,
    /// Active wallpaper selection (`ctx.wallpaper`).
    pub wallpaper: SyncWallpaperInput,
    /// Cursor and keyboard repeat settings (`ctx.input`).
    pub input: SyncInputSettings,
    /// Desktop appearance preferences (`ctx.appearance`).
    pub appearance: SyncAppearanceInput,
    /// Resolved user XDG directory paths (`ctx.paths`).
    pub paths: SyncPathsInput,
    /// Read-only contents of manifest-declared `permissions.reads` files (`ctx.files`).
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    /// Per-target user setting overrides merged over manifest `[defaults]` (`ctx.settings`).
    #[serde(default)]
    pub settings: serde_json::Map<String, serde_json::Value>,
}

impl SyncContextInput {
    /// Constructs a [`SyncContextInput`] from unshifted `raw_tokens`, applying `tone` and deriving
    /// `theme_slug`, `palette`, `wallpaper`, and `appearance` deterministically.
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

/// Derives the 15-color semantic palette summary (`ctx.theme.palette`) from resolved tokens,
/// matching `ThemePaletteSummary` in `kylver-services`.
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

/// Scalar value permitted in INI entries (`MergeIni`) and GSettings mutations (`GSettings`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SyncScalar {
    /// Boolean scalar.
    Bool(bool),
    /// Signed 64-bit integer scalar.
    Int(i64),
    /// Finite floating-point scalar.
    Float(f64),
    /// UTF-8 string scalar.
    String(String),
}

impl SyncScalar {
    /// Formats this scalar as a plain INI / CLI string representation.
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

/// Insertion position when a [`SyncOp::ManagedBlock`] inserts a new delimited block into an
/// existing file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ManagedBlockPlacement {
    /// Append the managed block at the end of the file (default).
    #[default]
    Bottom,
    /// Prepend the managed block at the top of the file (e.g. CSS `@import` directives).
    Top,
}

/// Single declarative mutation emitted by a sync reducer inside [`SyncPlan::ops`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SyncOp {
    /// Atomically writes a complete Kylver-owned file.
    Write {
        /// Anchored logical destination path (must appear in `manifest.permissions.writes`).
        path: String,
        /// Complete UTF-8 file contents.
        content: String,
        /// Optional POSIX file permission bits (must satisfy `0o600 <= mode <= 0o644` with no
        /// execute or group/world write bits).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<u32>,
    },
    /// Inserts or updates a delimited managed block inside a user-owned config file.
    ManagedBlock {
        /// Anchored logical destination path (must appear in `manifest.permissions.writes`).
        path: String,
        /// Stable marker identifier placed in `BEGIN/END KYLVER SYNC <marker>` comments.
        marker: String,
        /// Comment prefix (e.g. `"#"`, `"//"`, `"--"`, or `"/*"` for CSS block comments).
        comment: String,
        /// Body lines placed inside the delimited managed block.
        content: String,
        /// When `true`, creates the file if it does not yet exist (defaults to `false`).
        #[serde(default)]
        create_if_missing: bool,
        /// Insertion position when creating a new managed block (defaults to [`ManagedBlockPlacement::Bottom`]).
        #[serde(default)]
        placement: ManagedBlockPlacement,
    },
    /// Deep-merges keys into a JSON or JSONC file while preserving unrelated user keys.
    MergeJson {
        /// Anchored logical destination path (must appear in `manifest.permissions.writes`).
        path: String,
        /// JSON object patch merged into the target file.
        patch: serde_json::Map<String, serde_json::Value>,
        /// When `true`, creates the file if it does not yet exist (defaults to `false`).
        #[serde(default)]
        create_if_missing: bool,
    },
    /// Deep-merges keys and tables into a TOML file while preserving unrelated user sections.
    MergeToml {
        /// Anchored logical destination path (must appear in `manifest.permissions.writes`).
        path: String,
        /// Structured table patch merged into the target TOML file.
        patch: serde_json::Map<String, serde_json::Value>,
        /// When `true`, creates the file if it does not yet exist (defaults to `false`).
        #[serde(default)]
        create_if_missing: bool,
        /// Optional dot-separated TOML key paths (e.g. `"general.import"`) whose array values
        /// should union-append unique items into existing user arrays instead of replacing them.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        append_arrays: Vec<String>,
    },
    /// Updates `[section] key = value` entries in an INI/desktop file while preserving comments.
    MergeIni {
        /// Anchored logical destination path (must appear in `manifest.permissions.writes`).
        path: String,
        /// Map of INI section names to key-value updates.
        sections: BTreeMap<String, BTreeMap<String, SyncScalar>>,
        /// When `true`, creates the file if it does not yet exist (defaults to `false`).
        #[serde(default)]
        create_if_missing: bool,
    },
    /// Creates or updates a symlink at `path` pointing to `target`.
    Symlink {
        /// Anchored logical symlink location (must appear in `manifest.permissions.writes`).
        path: String,
        /// Safe symlink destination (relative within the same app config directory or a declared
        /// `permissions.writes` anchored path; never absolute `/` or `..`).
        target: String,
    },
    /// Removes a previously Kylver-owned file recorded in the sync state ledger.
    Remove {
        /// Anchored logical file path to remove (must appear in `manifest.permissions.writes`).
        path: String,
    },
    /// Sets a GSettings key under a manifest-allowlisted schema.
    #[serde(rename = "gsettings")]
    GSettings {
        /// GSettings schema ID (must appear in `manifest.permissions.gsettings_schemas`).
        schema: String,
        /// GSettings key name within `schema` (matching `[a-z0-9][a-z0-9-]*`).
        key: String,
        /// Typed scalar value to apply.
        value: SyncScalar,
    },
}

impl SyncOp {
    /// Returns the anchored target file path for filesystem operations, or `None` for non-file
    /// operations such as [`SyncOp::GSettings`].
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

/// Declarative post-write reload action emitted inside [`SyncPlan::reload`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReloadAction {
    /// Sends an allowlisted POSIX signal to matching same-UID processes via `/proc`.
    Signal {
        /// Exact `/proc/<pid>/comm` process name.
        process: String,
        /// Allowlisted signal kind (`USR1`, `USR2`, or `HUP`).
        signal: SyncSignalKind,
    },
    /// Executes an allowlisted non-shell reload command directly via argv (no `sh -c`).
    Command {
        /// Bare executable name (must match an entry in `manifest.permissions.commands`).
        program: String,
        /// Positional CLI arguments (must start with the matched rule's `args_prefix`).
        #[serde(default)]
        args: Vec<String>,
    },
    /// Invokes a manifest-allowlisted session D-Bus reload method.
    Dbus {
        /// D-Bus destination bus name (must match `manifest.permissions.dbus` and not be
        /// denylisted).
        destination: String,
        /// D-Bus object path (must start with `/` and match `manifest.permissions.dbus`).
        path: String,
        /// D-Bus interface name (must match `manifest.permissions.dbus`).
        interface: String,
        /// D-Bus method name (must match `manifest.permissions.dbus`).
        method: String,
        /// Positional D-Bus arguments.
        #[serde(default)]
        args: Vec<serde_json::Value>,
    },
}

/// Pure declarative output returned by a sandboxed sync reducer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SyncPlan {
    /// Ordered list of file and GSettings mutations to apply.
    #[serde(default)]
    pub ops: Vec<SyncOp>,
    /// Optional reload notifications triggered only when at least one op mutated state.
    #[serde(default)]
    pub reload: Vec<ReloadAction>,
}

impl SyncPlan {
    /// Validates every operation, resource bound, and reload action in this plan against the
    /// static capabilities declared in `manifest.permissions`.
    ///
    /// # Errors
    /// Returns [`LuauError::InvalidOutput`] (or [`LuauError::InvalidManifest`] if the supplied
    /// manifest contains invalid paths) on any capability, injection, or resource-limit violation.
    pub fn validate_against(&self, manifest: &SyncManifest) -> Result<(), LuauError> {
        let _normalized = validate_plan_impl(self, manifest)?;
        Ok(())
    }

    /// Validates this plan against `manifest` (identical to [`Self::validate_against`]) and
    /// rewrites every filesystem op's `path` to its canonical normalized logical anchor form.
    ///
    /// # Errors
    /// Returns [`LuauError::InvalidOutput`] or [`LuauError::InvalidManifest`] on violation.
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

    let mut total_plan_bytes: usize = 0;
    let mut normalized_paths = Vec::with_capacity(plan.ops.len());

    for (idx, op) in plan.ops.iter().enumerate() {
        let normalized_path = if let Some(raw_path) = op.file_path() {
            let normalized = normalize_sync_logical_path(raw_path, false).map_err(|reason| {
                LuauError::InvalidOutput {
                    plugin_id: manifest.id.clone(),
                    message: format!("ops[{idx}] has invalid target path: {reason}"),
                }
            })?;
            if !allowed_writes.contains(&normalized) {
                return Err(LuauError::InvalidOutput {
                    plugin_id: manifest.id.clone(),
                    message: format!(
                        "ops[{idx}] targets undeclared write path `{raw_path}` (normalized `{normalized}`)"
                    ),
                });
            }
            Some(normalized)
        } else {
            None
        };

        let op_bytes = match op {
            SyncOp::Write { content, mode, .. } => {
                if content.len() > MAX_CONTENT_BYTES {
                    return Err(LuauError::InvalidOutput {
                        plugin_id: manifest.id.clone(),
                        message: format!(
                            "ops[{idx}] write content is {} bytes, exceeding maximum of {MAX_CONTENT_BYTES}",
                            content.len()
                        ),
                    });
                }
                if let Some(bits) = mode
                    && ((*bits & !0o644) != 0 || (*bits & 0o600) != 0o600)
                {
                    return Err(LuauError::InvalidOutput {
                        plugin_id: manifest.id.clone(),
                        message: format!(
                            "ops[{idx}] file mode `0o{bits:o}` is forbidden (must have owner rw and no execute or group/world write bits)"
                        ),
                    });
                }
                content.len()
            }
            SyncOp::ManagedBlock {
                marker,
                comment,
                content,
                ..
            } => {
                if marker.trim().is_empty()
                    || marker.contains('\n')
                    || marker.contains('\r')
                    || marker.contains('\0')
                {
                    return Err(LuauError::InvalidOutput {
                        plugin_id: manifest.id.clone(),
                        message: format!(
                            "ops[{idx}] managed_block `marker` must be a non-empty single-line string"
                        ),
                    });
                }
                if comment.trim().is_empty()
                    || comment.contains('\n')
                    || comment.contains('\r')
                    || comment.contains('\0')
                {
                    return Err(LuauError::InvalidOutput {
                        plugin_id: manifest.id.clone(),
                        message: format!(
                            "ops[{idx}] managed_block `comment` must be a non-empty single-line string"
                        ),
                    });
                }
                if content.len() > MAX_CONTENT_BYTES {
                    return Err(LuauError::InvalidOutput {
                        plugin_id: manifest.id.clone(),
                        message: format!(
                            "ops[{idx}] managed_block content is {} bytes, exceeding maximum of {MAX_CONTENT_BYTES}",
                            content.len()
                        ),
                    });
                }
                if content.contains('\0') {
                    return Err(LuauError::InvalidOutput {
                        plugin_id: manifest.id.clone(),
                        message: format!(
                            "ops[{idx}] managed_block content must not contain NUL bytes"
                        ),
                    });
                }
                for line in content.lines() {
                    let upper = line.to_ascii_uppercase();
                    if upper.contains("BEGIN KYLVER SYNC") || upper.contains("END KYLVER SYNC") {
                        return Err(LuauError::InvalidOutput {
                            plugin_id: manifest.id.clone(),
                            message: format!(
                                "ops[{idx}] managed_block content must not contain KYLVER SYNC marker directives"
                            ),
                        });
                    }
                }
                marker.len() + comment.len() + content.len()
            }
            SyncOp::MergeJson { patch, .. } => {
                validate_json_object_budget(&manifest.id, &format!("ops[{idx}].patch"), patch)?
            }
            SyncOp::MergeToml {
                patch,
                append_arrays,
                ..
            } => {
                if append_arrays.len() > MAX_APPEND_ARRAYS {
                    return Err(LuauError::InvalidOutput {
                        plugin_id: manifest.id.clone(),
                        message: format!(
                            "ops[{idx}] merge_toml has {} append_arrays entries, exceeding maximum of {MAX_APPEND_ARRAYS}",
                            append_arrays.len()
                        ),
                    });
                }
                let mut append_bytes: usize = 0;
                for key_path in append_arrays {
                    let trimmed = key_path.trim();
                    if trimmed.is_empty()
                        || trimmed != key_path
                        || key_path.contains(['\0', '\n', '\r'])
                        || key_path.split('.').any(|seg| seg.trim().is_empty())
                    {
                        return Err(LuauError::InvalidOutput {
                            plugin_id: manifest.id.clone(),
                            message: format!(
                                "ops[{idx}] merge_toml append_arrays entry `{key_path}` must be a valid non-empty dot-separated key path"
                            ),
                        });
                    }
                    append_bytes = append_bytes.saturating_add(key_path.len());
                }
                let patch_bytes = validate_json_object_budget(
                    &manifest.id,
                    &format!("ops[{idx}].patch"),
                    patch,
                )?;
                patch_bytes.saturating_add(append_bytes)
            }
            SyncOp::MergeIni { sections, .. } => {
                let mut entry_count: usize = 0;
                let mut bytes: usize = 0;
                for (section, entries) in sections {
                    if section.trim().is_empty()
                        || section.contains(['\n', '\r', '\0', '[', ']'])
                    {
                        return Err(LuauError::InvalidOutput {
                            plugin_id: manifest.id.clone(),
                            message: format!(
                                "ops[{idx}] merge_ini section `{section}` is empty or contains forbidden characters"
                            ),
                        });
                    }
                    bytes = bytes.saturating_add(section.len());
                    for (k, v) in entries {
                        entry_count = entry_count.saturating_add(1);
                        if entry_count > MAX_INI_ENTRIES {
                            return Err(LuauError::InvalidOutput {
                                plugin_id: manifest.id.clone(),
                                message: format!(
                                    "ops[{idx}] merge_ini exceeded maximum of {MAX_INI_ENTRIES} entries"
                                ),
                            });
                        }
                        if k.trim().is_empty()
                            || k.contains(['\n', '\r', '\0', '=', '[', ']'])
                        {
                            return Err(LuauError::InvalidOutput {
                                plugin_id: manifest.id.clone(),
                                message: format!(
                                    "ops[{idx}] merge_ini key `{k}` in section `{section}` is invalid"
                                ),
                            });
                        }
                        match v {
                            SyncScalar::String(s) => {
                                if s.contains(['\n', '\r', '\0']) {
                                    return Err(LuauError::InvalidOutput {
                                        plugin_id: manifest.id.clone(),
                                        message: format!(
                                            "ops[{idx}] merge_ini string value for `{section}.{k}` must not contain newlines or NUL bytes"
                                        ),
                                    });
                                }
                            }
                            SyncScalar::Float(f) if !f.is_finite() => {
                                return Err(LuauError::InvalidOutput {
                                    plugin_id: manifest.id.clone(),
                                    message: format!(
                                        "ops[{idx}] merge_ini value for `{section}.{k}` must be finite"
                                    ),
                                });
                            }
                            SyncScalar::Bool(_) | SyncScalar::Int(_) | SyncScalar::Float(_) => {}
                        }
                        bytes = bytes.saturating_add(k.len() + v.estimated_bytes());
                        if bytes > MAX_CONTENT_BYTES {
                            return Err(LuauError::InvalidOutput {
                                plugin_id: manifest.id.clone(),
                                message: format!(
                                    "ops[{idx}] merge_ini payload exceeded maximum of {MAX_CONTENT_BYTES} bytes"
                                ),
                            });
                        }
                    }
                }
                bytes
            }
            SyncOp::Symlink { target, .. } => {
                let link_norm = normalized_path.as_deref().unwrap_or("");
                validate_symlink_target(&manifest.id, idx, link_norm, target, &allowed_writes)?;
                target.len()
            }
            SyncOp::Remove { path } => path.len(),
            SyncOp::GSettings { schema, key, value } => {
                validate_gsettings_schema_str(schema).map_err(|reason| {
                    LuauError::InvalidOutput {
                        plugin_id: manifest.id.clone(),
                        message: format!("ops[{idx}] {reason}"),
                    }
                })?;
                if !manifest.permissions.gsettings_schemas.contains(schema) {
                    return Err(LuauError::InvalidOutput {
                        plugin_id: manifest.id.clone(),
                        message: format!(
                            "ops[{idx}] gsettings schema `{schema}` is not declared in permissions.gsettings_schemas"
                        ),
                    });
                }
                if !is_valid_gsettings_key(key) {
                    return Err(LuauError::InvalidOutput {
                        plugin_id: manifest.id.clone(),
                        message: format!(
                            "ops[{idx}] gsettings key `{key}` must match [a-z0-9][a-z0-9-]*"
                        ),
                    });
                }
                match value {
                    SyncScalar::String(s) => {
                        if s.contains('\0') {
                            return Err(LuauError::InvalidOutput {
                                plugin_id: manifest.id.clone(),
                                message: format!(
                                    "ops[{idx}] gsettings string value for `{schema}.{key}` must not contain NUL bytes"
                                ),
                            });
                        }
                        if s.len() > MAX_CONTENT_BYTES {
                            return Err(LuauError::InvalidOutput {
                                plugin_id: manifest.id.clone(),
                                message: format!(
                                    "ops[{idx}] gsettings value exceeded maximum of {MAX_CONTENT_BYTES} bytes"
                                ),
                            });
                        }
                    }
                    SyncScalar::Float(f) if !f.is_finite() => {
                        return Err(LuauError::InvalidOutput {
                            plugin_id: manifest.id.clone(),
                            message: format!(
                                "ops[{idx}] gsettings float value for `{schema}.{key}` must be finite"
                            ),
                        });
                    }
                    SyncScalar::Bool(_) | SyncScalar::Int(_) | SyncScalar::Float(_) => {}
                }
                schema.len() + key.len() + value.estimated_bytes()
            }
        };

        total_plan_bytes = total_plan_bytes.saturating_add(op_bytes);
        if total_plan_bytes > MAX_TOTAL_PLAN_BYTES {
            return Err(LuauError::InvalidOutput {
                plugin_id: manifest.id.clone(),
                message: format!(
                    "plan cumulative payload size exceeded maximum of {MAX_TOTAL_PLAN_BYTES} bytes"
                ),
            });
        }

        normalized_paths.push(normalized_path);
    }

    for (idx, action) in plan.reload.iter().enumerate() {
        let action_bytes = match action {
            ReloadAction::Signal { process, signal } => {
                validate_signal_process_str(process).map_err(|reason| {
                    LuauError::InvalidOutput {
                        plugin_id: manifest.id.clone(),
                        message: format!("reload[{idx}] {reason}"),
                    }
                })?;
                let permitted = manifest
                    .permissions
                    .signals
                    .iter()
                    .any(|rule| rule.process == *process && rule.signal == *signal);
                if !permitted {
                    return Err(LuauError::InvalidOutput {
                        plugin_id: manifest.id.clone(),
                        message: format!(
                            "reload[{idx}] signal `{signal}` for process `{process}` is not declared in permissions.signals"
                        ),
                    });
                }
                process.len()
            }
            ReloadAction::Command { program, args } => {
                validate_command_program_str(program).map_err(|reason| {
                    LuauError::InvalidOutput {
                        plugin_id: manifest.id.clone(),
                        message: format!("reload[{idx}] {reason}"),
                    }
                })?;
                if args.len() > MAX_COMMAND_ARGS {
                    return Err(LuauError::InvalidOutput {
                        plugin_id: manifest.id.clone(),
                        message: format!(
                            "reload[{idx}] command `{program}` has {} args, exceeding maximum of {MAX_COMMAND_ARGS}",
                            args.len()
                        ),
                    });
                }
                if args.iter().any(|arg| arg.contains('\0')) {
                    return Err(LuauError::InvalidOutput {
                        plugin_id: manifest.id.clone(),
                        message: format!(
                            "reload[{idx}] command `{program}` argument contains NUL byte"
                        ),
                    });
                }
                let permitted = manifest
                    .permissions
                    .commands
                    .iter()
                    .any(|rule| rule.matches(program, args));
                if !permitted {
                    return Err(LuauError::InvalidOutput {
                        plugin_id: manifest.id.clone(),
                        message: format!(
                            "reload[{idx}] command `{program}` with args {args:?} does not match any rule in permissions.commands"
                        ),
                    });
                }
                program.len() + args.iter().map(String::len).sum::<usize>()
            }
            ReloadAction::Dbus {
                destination,
                path,
                interface,
                method,
                args,
            } => {
                validate_dbus_identifiers(destination, path, interface, method).map_err(
                    |reason| LuauError::InvalidOutput {
                        plugin_id: manifest.id.clone(),
                        message: format!("reload[{idx}] {reason}"),
                    },
                )?;
                let permitted = manifest.permissions.dbus.iter().any(|rule| {
                    rule.destination == *destination
                        && rule.path == *path
                        && rule.interface == *interface
                        && rule.method == *method
                });
                if !permitted {
                    return Err(LuauError::InvalidOutput {
                        plugin_id: manifest.id.clone(),
                        message: format!(
                            "reload[{idx}] dbus call `{destination}` {path} `{interface}.{method}` is not declared in permissions.dbus"
                        ),
                    });
                }
                if args.len() > MAX_COMMAND_ARGS {
                    return Err(LuauError::InvalidOutput {
                        plugin_id: manifest.id.clone(),
                        message: format!(
                            "reload[{idx}] dbus call has {} args, exceeding maximum of {MAX_COMMAND_ARGS}",
                            args.len()
                        ),
                    });
                }
                let args_bytes =
                    validate_json_slice_budget(&manifest.id, &format!("reload[{idx}].args"), args)?;
                destination.len() + path.len() + interface.len() + method.len() + args_bytes
            }
        };

        total_plan_bytes = total_plan_bytes.saturating_add(action_bytes);
        if total_plan_bytes > MAX_TOTAL_PLAN_BYTES {
            return Err(LuauError::InvalidOutput {
                plugin_id: manifest.id.clone(),
                message: format!(
                    "plan cumulative payload size exceeded maximum of {MAX_TOTAL_PLAN_BYTES} bytes"
                ),
            });
        }
    }

    Ok(normalized_paths)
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

fn validate_json_object_budget(
    plugin_id: &str,
    loc: &str,
    map: &serde_json::Map<String, serde_json::Value>,
) -> Result<usize, LuauError> {
    let mut nodes: usize = 1;
    let mut bytes: usize = 0;
    for (k, v) in map {
        if k.contains('\0') {
            return Err(LuauError::InvalidOutput {
                plugin_id: plugin_id.to_owned(),
                message: format!("{loc} key must not contain NUL bytes"),
            });
        }
        bytes = bytes.saturating_add(k.len());
        walk_json_value(plugin_id, loc, v, &mut nodes, &mut bytes)?;
    }
    Ok(bytes)
}

fn validate_json_slice_budget(
    plugin_id: &str,
    loc: &str,
    values: &[serde_json::Value],
) -> Result<usize, LuauError> {
    let mut nodes: usize = 0;
    let mut bytes: usize = 0;
    for v in values {
        walk_json_value(plugin_id, loc, v, &mut nodes, &mut bytes)?;
    }
    Ok(bytes)
}

fn walk_json_value(
    plugin_id: &str,
    loc: &str,
    value: &serde_json::Value,
    nodes: &mut usize,
    bytes: &mut usize,
) -> Result<(), LuauError> {
    *nodes = nodes.saturating_add(1);
    if *nodes > MAX_JSON_NODES {
        return Err(LuauError::InvalidOutput {
            plugin_id: plugin_id.to_owned(),
            message: format!("{loc} exceeded maximum of {MAX_JSON_NODES} JSON nodes"),
        });
    }
    match value {
        serde_json::Value::Null => *bytes = bytes.saturating_add(4),
        serde_json::Value::Bool(_) => *bytes = bytes.saturating_add(5),
        serde_json::Value::Number(n) => *bytes = bytes.saturating_add(n.to_string().len()),
        serde_json::Value::String(s) => {
            if s.contains('\0') {
                return Err(LuauError::InvalidOutput {
                    plugin_id: plugin_id.to_owned(),
                    message: format!("{loc} string value must not contain NUL bytes"),
                });
            }
            *bytes = bytes.saturating_add(s.len());
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                walk_json_value(plugin_id, loc, item, nodes, bytes)?;
            }
        }
        serde_json::Value::Object(obj) => {
            for (k, v) in obj {
                if k.contains('\0') {
                    return Err(LuauError::InvalidOutput {
                        plugin_id: plugin_id.to_owned(),
                        message: format!("{loc} key must not contain NUL bytes"),
                    });
                }
                *bytes = bytes.saturating_add(k.len());
                walk_json_value(plugin_id, loc, v, nodes, bytes)?;
            }
        }
    }
    if *bytes > MAX_CONTENT_BYTES {
        return Err(LuauError::InvalidOutput {
            plugin_id: plugin_id.to_owned(),
            message: format!("{loc} exceeded maximum of {MAX_CONTENT_BYTES} bytes"),
        });
    }
    Ok(())
}

fn validate_symlink_target(
    plugin_id: &str,
    idx: usize,
    normalized_link_path: &str,
    target: &str,
    allowed_writes: &HashSet<String>,
) -> Result<(), LuauError> {
    if target.trim().is_empty() || target.contains('\0') || target.contains('\\') {
        return Err(LuauError::InvalidOutput {
            plugin_id: plugin_id.to_owned(),
            message: format!(
                "ops[{idx}] symlink target `{target}` is empty or contains invalid characters"
            ),
        });
    }

    if target.starts_with('/') {
        return Err(LuauError::InvalidOutput {
            plugin_id: plugin_id.to_owned(),
            message: format!(
                "ops[{idx}] symlink target `{target}` must not be a raw absolute `/` path"
            ),
        });
    }

    if target.starts_with('~') {
        return Err(LuauError::InvalidOutput {
            plugin_id: plugin_id.to_owned(),
            message: format!("ops[{idx}] symlink target `{target}` must not use `~`"),
        });
    }

    if target.split('/').any(|seg| seg == "..")
        || Path::new(target)
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(LuauError::InvalidOutput {
            plugin_id: plugin_id.to_owned(),
            message: format!("ops[{idx}] symlink target `{target}` must not contain `..`"),
        });
    }

    let resolved_target = if target.starts_with('$') {
        normalize_sync_logical_path(target, false).map_err(|reason| LuauError::InvalidOutput {
            plugin_id: plugin_id.to_owned(),
            message: format!("ops[{idx}] symlink target is invalid: {reason}"),
        })?
    } else {
        let parent = logical_parent_dir(normalized_link_path).ok_or_else(|| {
            LuauError::InvalidOutput {
                plugin_id: plugin_id.to_owned(),
                message: format!(
                    "ops[{idx}] symlink path `{normalized_link_path}` has no valid parent anchor"
                ),
            }
        })?;
        let joined = format!("{parent}/{target}");
        normalize_sync_logical_path(&joined, false).map_err(|reason| LuauError::InvalidOutput {
            plugin_id: plugin_id.to_owned(),
            message: format!("ops[{idx}] relative symlink target `{target}` is invalid: {reason}"),
        })?
    };

    if is_forbidden_sync_path(&resolved_target) {
        return Err(LuauError::InvalidOutput {
            plugin_id: plugin_id.to_owned(),
            message: format!(
                "ops[{idx}] symlink target `{target}` resolves to forbidden path `{resolved_target}`"
            ),
        });
    }

    if allowed_writes.contains(&resolved_target) {
        return Ok(());
    }

    if let Some(app_dir_prefix) = logical_app_dir_prefix(normalized_link_path)
        && resolved_target.starts_with(&app_dir_prefix)
    {
        return Ok(());
    }

    Err(LuauError::InvalidOutput {
        plugin_id: plugin_id.to_owned(),
        message: format!(
            "ops[{idx}] symlink target `{target}` (resolved `{resolved_target}`) escapes declared write scope of `{normalized_link_path}`"
        ),
    })
}

fn logical_parent_dir(normalized_path: &str) -> Option<&str> {
    let slash_idx = normalized_path.rfind('/')?;
    Some(&normalized_path[..slash_idx])
}

/// Extracts the `$ANCHOR/<top-dir>/` app-directory scope prefix when `normalized_path` resides
/// inside a subdirectory beneath its anchor (e.g. `$XDG_CONFIG_HOME/kitty/current` ->
/// `Some("$XDG_CONFIG_HOME/kitty/")`). Returns `None` for top-level dotfiles directly under
/// `$HOME/.foo` so they cannot symlink to arbitrary sibling dotfiles without an explicit
/// `permissions.writes` entry.
fn logical_app_dir_prefix(normalized_path: &str) -> Option<String> {
    let first_slash = normalized_path.find('/')?;
    let anchor = &normalized_path[..first_slash];
    let rest = &normalized_path[first_slash + 1..];
    let second_slash = rest.find('/')?;
    let top_dir = &rest[..second_slash];
    Some(format!("{anchor}/{top_dir}/"))
}
