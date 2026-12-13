//! Decoupled [`KylverSettingsHost`] bridge connecting the Settings UI to live disk stores and
//! compositor/shell IPC ([`LiveSettingsHost`]) or deterministic in-memory fixtures for headless
//! unit tests ([`InMemorySettingsHost`]).

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use kylver_kit::ShellFonts;
use kylver_luau::{
    BUILTIN_KEYBINDS, DEFAULT_RESIZE_STEP_PX, EnumOption, KeybindCategory, KeybindOverrides,
    LockscreenKeybindPolicy, SettingFieldKind, SettingFieldSchema, default_keybinds_path,
    detect_conflicts, format_key_chord, validate_chord,
};
use kylver_protocol::ipc::{
    BarAction, CompositorSnapshot, ControlRequest, ControlResponse, DecorationCommand,
    LauncherAction, ThemeCommand, WallpaperCommand, default_socket_path as compositor_socket_path,
    send_request,
};
use kylver_services::{
    BarLayoutConfig, EditorTarget, PinEntry, PinStore, ServicePaths, ShellConfig,
    detect_editor_display_name, kylver_config_dir, open_in_editor as services_open_in_editor,
};
use kylver_tokens::{
    DEFAULT_DECORATION_ID, SemanticTokens, ThemeCatalogInfo, ThemeOverride, ThemeSnapshot,
    ThemeStore, WallpaperFit, XdgEnv, bundled_presets, kylver_data_dirs, user_theme_path,
    user_themes_dir,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Canonical base text size stops exposed on the Appearance page.
pub const BASE_FONT_SIZE_STOPS: &[f32] = &[9.0, 10.0, 11.0, 12.0, 14.0, 16.0, 20.0];

/// Metadata and resolved tokens for a single Theme Library entry.
#[derive(Clone, Debug, PartialEq)]
pub struct ThemeCatalogEntry {
    /// Canonical theme slug (e.g. `"kylver-dark"`, `"tokyo-night"`, `"everforest"`).
    pub slug: String,
    /// Human-readable display title (e.g. `"Kylver Dark"`, `"Tokyo Night"`).
    pub name: String,
    /// `true` when authored for light surfaces.
    pub is_light: bool,
    /// `true` when backed by a custom `.toml` file on disk.
    pub is_custom: bool,
    /// Backing `.toml` path for custom themes, or `None` for pure built-in presets.
    pub path: Option<PathBuf>,
    /// Resolved semantic tokens for swatch rendering.
    pub tokens: SemanticTokens,
}

impl From<ThemeCatalogInfo> for ThemeCatalogEntry {
    fn from(info: ThemeCatalogInfo) -> Self {
        let name = format_theme_display_name(&info.slug);
        let is_light = info.tokens.is_light;
        Self {
            slug: info.slug,
            name,
            is_light,
            is_custom: info.is_custom,
            path: info.path,
            tokens: info.tokens,
        }
    }
}

/// Formats a theme slug (`"tokyo-night"`) into a clean display name (`"Tokyo Night"`).
#[must_use]
pub fn format_theme_display_name(slug: &str) -> String {
    slug.split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => {
                    let mut out = first.to_uppercase().to_string();
                    out.push_str(chars.as_str());
                    out
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Summary of a single pinned launcher item from `pins.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedItemSummary {
    /// Stable launcher item identifier (e.g. `"apps.foot"`).
    pub id: String,
    /// Human-readable label shown in Settings.
    pub label: String,
}

/// Summary of a discovered `.luau` window decoration pack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecorationPackSummary {
    /// Stable pack identifier (e.g. `"kylver.default"`, `"kylver.neon"`).
    pub id: String,
    /// Human-readable display label.
    pub name: String,
    /// `true` when overridden or authored under `~/.config/kylver/decorations/`.
    pub is_custom: bool,
    /// Editor handoff target for opening this pack's `decoration.luau`.
    pub editor_target: EditorTarget,
}

/// Runtime health status of a Luau shell extension.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "message", rename_all = "kebab-case")]
pub enum ExtensionHealth {
    /// Extension loaded and running cleanly.
    #[default]
    Active,
    /// Extension explicitly disabled by configuration.
    Disabled,
    /// Extension encountered a load or runtime Luau error.
    Error(String),
}

/// Descriptor for a discovered shell extension and its current settings values.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExtensionSettingsDescriptor {
    /// Stable extension identifier (e.g. `"kylver.clock"`).
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Semver version string.
    #[serde(default)]
    pub version: String,
    /// Short summary of what the extension provides.
    #[serde(default)]
    pub description: String,
    /// Whether the extension is currently enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// `true` when this extension renders a bar widget that can be placed in 5-zone bar layout.
    #[serde(default)]
    pub is_bar_widget: bool,
    /// Current runtime health status.
    #[serde(default)]
    pub health: ExtensionHealth,
    /// Manifest-declared settings schema fields.
    #[serde(default)]
    pub settings_schema: Vec<SettingFieldSchema>,
    /// Current merged setting values as a JSON object.
    #[serde(default)]
    pub values: Value,
    /// Immutable bundled source directory when shipped with Kylver.
    #[serde(default)]
    pub bundled_dir: Option<PathBuf>,
    /// Per-user override directory under `~/.config/kylver/extensions/<id>`.
    #[serde(default)]
    pub user_dir: Option<PathBuf>,
    /// Entry script filename (typically `"init.luau"`).
    #[serde(default = "default_ext_entry")]
    pub entry_file: String,
}

const fn default_true() -> bool {
    true
}

fn default_ext_entry() -> String {
    "init.luau".to_owned()
}

/// Live `org.freedesktop.Notifications` daemon status returned by `kylver-shell`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationsRuntimeStatus {
    /// `true` when `kylver-shell` currently owns `org.freedesktop.Notifications` on D-Bus.
    #[serde(default)]
    pub dbus_owned: bool,
    /// External daemon name holding `org.freedesktop.Notifications` when in standby.
    #[serde(default)]
    pub owner_name: Option<String>,
    /// Whether Do Not Disturb mode is currently active.
    #[serde(default)]
    pub dnd: bool,
    /// Count of currently visible toast cards.
    #[serde(default)]
    pub active_count: usize,
    /// Count of retained Notification Center history records.
    #[serde(default)]
    pub history_count: usize,
}

/// Resolved declarative keybind row combining built-in catalog metadata with `keybinds.toml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeybindEntry {
    /// Stable action identifier matching `kylver.chord(id, default)`.
    pub id: String,
    /// Settings UI grouping category.
    pub category: KeybindCategory,
    /// Short human-readable title.
    pub label: String,
    /// Secondary action description.
    pub description: String,
    /// Default chord from `workflows/keybinds/keybinds.luau`.
    pub default_chord: String,
    /// Currently active chord (override if present, else default).
    pub current_chord: String,
    /// `true` when overridden from `default_chord` in `keybinds.toml`.
    pub overridden: bool,
    /// Other action IDs sharing the exact same active chord.
    pub conflict_with: Vec<String>,
}

/// Programmatic `.luau` configuration artifact exposed for 1-click editor handoff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LuauConfigEntry {
    /// Stable identifier (e.g. `"kylver.keybinds"`, `"kylver.master"`).
    pub id: String,
    /// Human-readable display label.
    pub name: String,
    /// Category label (`"workflow"`, `"layout"`, `"decoration"`, `"extension"`).
    pub kind: String,
    /// `true` when a user override already exists under `~/.config/kylver/`.
    pub is_user_override: bool,
    /// Editor handoff target (performs copy-on-edit for bundled plugins).
    pub target: EditorTarget,
}

/// Aggregate runtime and configuration path diagnostics displayed across System & About pages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsDiagnostics {
    /// `true` when `kylver` compositor IPC responded cleanly.
    pub compositor_connected: bool,
    /// Active compositor control socket path.
    pub socket_path: String,
    /// Active workspace layout plugin ID.
    pub active_layout: String,
    /// Registered layout plugin IDs.
    pub available_layouts: Vec<String>,
    /// Active window decoration pack ID.
    pub active_decoration: String,
    /// `true` when the status bar is currently hidden.
    pub bar_hidden: bool,
    /// `true` when `IdleService` stay-awake inhibition is active.
    pub stay_awake: bool,
    /// Active XDG Desktop Portal polarity (`true` = light, `false` = dark).
    pub portal_is_light: bool,
    /// Active accent color hex mirrored to XDG Desktop Portal.
    pub portal_accent_hex: String,
    /// Display name of the resolved native text editor (e.g. `"nvim (foot)"`, `"zed"`).
    pub detected_editor: String,
    /// Live notification daemon status.
    pub notifications_status: NotificationsRuntimeStatus,
    /// Root user configuration directory (`~/.config/kylver`).
    pub config_dir: PathBuf,
    /// Path to `theme.toml`.
    pub theme_path: PathBuf,
    /// Path to `themes/`.
    pub themes_dir: PathBuf,
    /// Path to `shell.toml`.
    pub shell_config_path: PathBuf,
    /// Path to `keybinds.toml`.
    pub keybinds_path: PathBuf,
    /// Path to `pins.toml`.
    pub pins_path: PathBuf,
    /// Path to `workflows/`.
    pub workflows_dir: PathBuf,
    /// Path to `layouts/`.
    pub layouts_dir: PathBuf,
    /// Path to `decorations/`.
    pub decorations_dir: PathBuf,
    /// Path to `extensions/`.
    pub extensions_dir: PathBuf,
}

/// Decoupled host interface backing all 8 Kylver Settings pages.
pub trait KylverSettingsHost: Send + Sync {
    // ── Theme & Appearance ────────────────────────────────────────────────────

    /// Returns the current merged [`ThemeSnapshot`].
    fn theme_snapshot(&self) -> ThemeSnapshot;

    /// Returns all available built-in and custom themes for the Theme Library.
    fn theme_catalog(&self) -> Vec<ThemeCatalogEntry>;

    /// Switches the active theme preset to `slug`, persisting to `theme.toml` and notifying `kylver`.
    ///
    /// # Errors
    /// Returns a human-readable error string if switching or persisting fails.
    fn set_theme_preset(&self, slug: &str) -> Result<(), String>;

    /// Atomically merges sparse overrides from `patch` into `theme.toml` and reloads live tokens.
    ///
    /// # Errors
    /// Returns a human-readable error string on persistence failure.
    fn patch_theme(&self, patch: &ThemeOverride) -> Result<(), String>;

    /// Clears all sparse overrides in `theme.toml` while preserving the active preset.
    ///
    /// # Errors
    /// Returns a human-readable error string on persistence failure.
    fn reset_theme_overrides(&self) -> Result<(), String>;

    /// Updates wallpaper scaling/alignment fit mode for the active theme.
    ///
    /// # Errors
    /// Returns a human-readable error string if persisting or notifying the compositor fails.
    fn set_wallpaper_fit(&self, fit: WallpaperFit) -> Result<(), String>;

    /// Clears the active theme's wallpaper back to the solid `surface.base` backdrop.
    ///
    /// # Errors
    /// Returns a human-readable error string if clearing fails.
    fn clear_wallpaper(&self) -> Result<(), String>;

    /// Opens the interactive `kylver-shell` wallpaper picker modal.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC dispatch fails.
    fn open_wallpaper_picker(&self) -> Result<(), String>;

    // ── ShellConfig, Bar & Launcher ───────────────────────────────────────────

    /// Returns the current [`ShellConfig`] snapshot.
    fn shell_config(&self) -> ShellConfig;

    /// Atomically persists `cfg` to `shell.toml` and requests shell reload where needed.
    ///
    /// # Errors
    /// Returns a human-readable error string if saving fails.
    fn save_shell_config(&self, cfg: &ShellConfig) -> Result<(), String>;

    /// Returns live pinned launcher items from `pins.toml`.
    fn pinned_items(&self) -> Vec<PinnedItemSummary>;

    /// Removes `id` from `pins.toml` and refreshes launcher providers.
    ///
    /// # Errors
    /// Returns a human-readable error string if updating `pins.toml` fails.
    fn unpin_item(&self, id: &str) -> Result<(), String>;

    /// Requests `kylver-shell` to refresh launcher `.desktop` apps, pins, and recent files.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC fails.
    fn reload_launcher(&self) -> Result<(), String>;

    /// Shows or hides the status bar via compositor IPC.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC fails.
    fn set_bar_visible(&self, visible: bool) -> Result<(), String>;

    // ── Decorations & Layouts ─────────────────────────────────────────────────

    /// Lists discovered `.luau` window decoration packs.
    fn list_decorations(&self) -> Vec<DecorationPackSummary>;

    /// Activates window decoration pack `id`.
    ///
    /// # Errors
    /// Returns a human-readable error string if switching fails.
    fn set_decoration(&self, id: &str) -> Result<(), String>;

    /// Reloads `.luau` window decoration packs on the compositor.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC fails.
    fn reload_decorations(&self) -> Result<(), String>;

    /// Activates workspace layout plugin `id` on the compositor.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC fails.
    fn set_layout(&self, id: &str) -> Result<(), String>;

    // ── Keybinds ──────────────────────────────────────────────────────────────

    /// Lists all declarative built-in keybinds resolved against `keybinds.toml` with conflicts.
    fn keybinds(&self) -> Vec<KeybindEntry>;

    /// Returns the active window resize step in logical pixels (`16..=160`).
    fn resize_step_px(&self) -> i32;

    /// Returns the active lock-screen hardware keybind allowlist policy (`[lockscreen]`).
    fn lockscreen_keybind_policy(&self) -> LockscreenKeybindPolicy;

    /// Validates and persists a chord override for `id` in `keybinds.toml`.
    ///
    /// # Errors
    /// Returns a human-readable error string if `chord` is invalid or persistence fails.
    fn set_keybind(&self, id: &str, chord: &str) -> Result<(), String>;

    /// Restores `id` back to its built-in default chord in `keybinds.toml`.
    ///
    /// # Errors
    /// Returns a human-readable error string if persistence fails.
    fn reset_keybind(&self, id: &str) -> Result<(), String>;

    /// Persists `resize_step_px` in `keybinds.toml`.
    ///
    /// # Errors
    /// Returns a human-readable error string if persistence fails.
    fn set_resize_step_px(&self, px: i32) -> Result<(), String>;

    /// Persists the `[lockscreen]` hardware keybind allowlist policy in `keybinds.toml`.
    ///
    /// # Errors
    /// Returns a human-readable error string if persistence fails.
    fn set_lockscreen_keybind_policy(&self, policy: LockscreenKeybindPolicy) -> Result<(), String>;

    /// Clears all overrides in `keybinds.toml`.
    ///
    /// # Errors
    /// Returns a human-readable error string if persistence fails.
    fn reset_all_keybinds(&self) -> Result<(), String>;

    /// Triggers compositor workflow reload after `keybinds.toml` or `keybinds.luau` edits.
    ///
    /// # Errors
    /// Returns a human-readable error string if reload signaling fails.
    fn reload_workflows(&self) -> Result<(), String>;

    // ── Shell Extensions ──────────────────────────────────────────────────────

    /// Lists discovered `.luau` shell extensions and their runtime health & setting values.
    fn list_extensions(&self) -> Vec<ExtensionSettingsDescriptor>;

    /// Enables or disables extension `id` both in `shell.toml` and live via shell IPC.
    ///
    /// # Errors
    /// Returns a human-readable error string on failure.
    fn set_extension_enabled(&self, id: &str, enabled: bool) -> Result<(), String>;

    /// Hot-reloads extension `id` via shell IPC.
    ///
    /// # Errors
    /// Returns a human-readable error string on failure.
    fn reload_extension(&self, id: &str) -> Result<(), String>;

    /// Updates setting `key` for extension `id` in `shell.toml` and pushes live via shell IPC.
    ///
    /// # Errors
    /// Returns a human-readable error string on failure.
    fn update_extension_setting(&self, id: &str, key: &str, value: Value) -> Result<(), String>;

    // ── Notifications & Idle ──────────────────────────────────────────────────

    /// Queries live `org.freedesktop.Notifications` daemon status.
    fn notifications_status(&self) -> NotificationsRuntimeStatus;

    /// Toggles Do Not Disturb mode on the live notification daemon.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC fails.
    fn set_dnd(&self, enabled: bool) -> Result<(), String>;

    /// Sends a sample test toast notification through `kylver-shell`.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC fails.
    fn send_test_notification(&self) -> Result<(), String>;

    /// Toggles stay-awake idle inhibition.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC fails.
    fn set_stay_awake(&self, enabled: bool) -> Result<(), String>;

    // ── Luau Editor Handoff & Maintenance ─────────────────────────────────────

    /// Lists discovered programmatic `.luau` artifacts (workflows, layouts, decorations).
    fn luau_configs(&self) -> Vec<LuauConfigEntry>;

    /// Opens `target` in the resolved native text editor (performing safe copy-on-edit for
    /// bundled plugins), returning a short status banner message on success.
    ///
    /// # Errors
    /// Returns a human-readable error string if opening the editor fails.
    fn open_in_editor(&self, target: &EditorTarget) -> Result<String, String>;

    /// Opens a theme `.toml` file in the resolved native text editor, performing non-destructive
    /// copy-on-edit into the user's `themes/` directory whenever `source_path` resides outside it
    /// (for example under `/usr/share/kylver/themes/`).
    ///
    /// # Errors
    /// Returns a human-readable error string if copy-on-edit or opening the editor fails.
    fn open_theme_in_editor(&self, source_path: &Path) -> Result<String, String>;

    /// Returns aggregate runtime & filesystem path diagnostics.
    fn diagnostics(&self) -> SettingsDiagnostics;

    /// Reloads theme, shell config, extensions, decorations, and workflows across the desktop.
    ///
    /// # Errors
    /// Returns a human-readable error string if reloading fails.
    fn reload_all(&self) -> Result<(), String>;

    /// Resets defaults for `scope` (`Some("appearance" | "bar" | "launcher" | "notifications" |
    /// "keybinds")` or `None` for all settings).
    ///
    /// # Errors
    /// Returns a human-readable error string if resetting fails.
    fn reset_defaults(&self, scope: Option<&str>) -> Result<(), String>;

    /// Requests compositor focus for the running `org.kylver.Settings` window.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC fails.
    fn focus_settings_window(&self) -> Result<(), String>;

    /// Resolves `(sans, mono)` CSS font family stacks preserving any registered Nerd Font
    /// fallback.
    fn resolve_font_families(
        &self,
        sans: Option<&str>,
        mono: Option<&str>,
    ) -> Option<(String, String)>;
}

// ─────────────────────────────────────────────────────────────────────────────
// Helpers shared between LiveSettingsHost and InMemorySettingsHost
// ─────────────────────────────────────────────────────────────────────────────

/// Performs non-destructive copy-on-edit for a theme `.toml` file.
///
/// - If `source_path` is already located inside `user_themes_dir`, returns `(source_path, false)`
///   without touching disk.
/// - Otherwise (for example a system theme under `/usr/share/kylver/themes/<name>.toml`), ensures
///   `user_themes_dir` exists and copies `source_path` to `user_themes_dir/<filename>` **only** if
///   the user copy does not already exist, returning `(dest, true)` when a new copy was created or
///   `(dest, false)` when an existing user file was preserved untouched.
///
/// # Errors
/// Returns a human-readable error if `source_path` is not a regular `.toml` file, `user_themes_dir`
/// is invalid or a symlink, or filesystem I/O fails.
pub fn copy_theme_file_on_edit(
    source_path: &Path,
    user_themes_dir: &Path,
) -> Result<(PathBuf, bool), String> {
    static COPY_COUNTER: AtomicU64 = AtomicU64::new(0);

    if user_themes_dir.as_os_str().is_empty() {
        return Err("User themes directory path is empty".to_owned());
    }

    let file_name = source_path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| {
            !name.is_empty()
                && *name != "."
                && *name != ".."
                && !name.contains('/')
                && !name.contains('\\')
                && name.to_ascii_lowercase().ends_with(".toml")
        })
        .ok_or_else(|| {
            format!(
                "Theme path must refer to a `.toml` file: {}",
                source_path.display()
            )
        })?;

    match fs::symlink_metadata(user_themes_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(format!(
                    "User themes path is not a regular directory: {}",
                    user_themes_dir.display()
                ));
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => {
            return Err(format!(
                "Could not inspect user themes directory {}: {err}",
                user_themes_dir.display()
            ));
        }
    }

    let already_in_user_dir = source_path.parent().is_some_and(|parent| {
        parent == user_themes_dir
            || matches!(
                (fs::canonicalize(parent), fs::canonicalize(user_themes_dir)),
                (Ok(a), Ok(b)) if a == b
            )
    });
    if already_in_user_dir {
        return Ok((source_path.to_path_buf(), false));
    }

    let src_meta = fs::symlink_metadata(source_path).map_err(|err| {
        format!(
            "Could not inspect source theme {}: {err}",
            source_path.display()
        )
    })?;
    if !src_meta.file_type().is_file() {
        return Err(format!(
            "Source theme is not a regular file: {}",
            source_path.display()
        ));
    }

    fs::create_dir_all(user_themes_dir).map_err(|err| {
        format!(
            "Could not create user themes directory {}: {err}",
            user_themes_dir.display()
        )
    })?;

    let dest = user_themes_dir.join(file_name);
    match fs::symlink_metadata(&dest) {
        Ok(meta) if meta.file_type().is_file() => return Ok((dest, false)),
        Ok(_) => {
            return Err(format!(
                "Refusing to overwrite non-regular path at {}",
                dest.display()
            ));
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => {
            return Err(format!(
                "Could not inspect destination theme {}: {err}",
                dest.display()
            ));
        }
    }

    let bytes = fs::read(source_path).map_err(|err| {
        format!(
            "Could not read source theme {}: {err}",
            source_path.display()
        )
    })?;

    let seq = COPY_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = user_themes_dir.join(format!(".{file_name}.tmp-{}-{seq}", std::process::id()));
    let write_res = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut file| {
            file.write_all(&bytes)?;
            file.sync_all()
        });
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "Could not write temporary theme copy {}: {err}",
            tmp.display()
        ));
    }

    match fs::hard_link(&tmp, &dest) {
        Ok(()) => {
            let _ = fs::remove_file(&tmp);
            Ok((dest, true))
        }
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(&tmp);
            match fs::symlink_metadata(&dest) {
                Ok(meta) if meta.file_type().is_file() => Ok((dest, false)),
                _ => Err(format!(
                    "Refusing to use non-regular path at {}",
                    dest.display()
                )),
            }
        }
        Err(_) => match fs::rename(&tmp, &dest) {
            Ok(()) => Ok((dest, true)),
            Err(err) => {
                let _ = fs::remove_file(&tmp);
                Err(format!(
                    "Could not install user theme copy {}: {err}",
                    dest.display()
                ))
            }
        },
    }
}

/// Builds resolved [`KeybindEntry`] rows with active conflict annotations from `overrides`.
#[must_use]
pub fn resolve_keybind_entries(overrides: &KeybindOverrides) -> Vec<KeybindEntry> {
    let conflicts_by_chord = detect_conflicts(BUILTIN_KEYBINDS, overrides);
    BUILTIN_KEYBINDS
        .iter()
        .map(|spec| {
            let effective = overrides
                .effective_chord(spec.id, spec.default_chord)
                .to_owned();
            let overridden = overrides
                .bindings
                .get(spec.id)
                .is_some_and(|raw| !raw.trim().is_empty() && effective != spec.default_chord);
            let canonical_chord = validate_chord(&effective)
                .map(|c| format_key_chord(&c))
                .unwrap_or_else(|_| effective.clone());
            let conflict_with = conflicts_by_chord
                .get(&canonical_chord)
                .map(|ids| {
                    ids.iter()
                        .filter(|other| other.as_str() != spec.id)
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            KeybindEntry {
                id: spec.id.to_owned(),
                category: spec.category,
                label: spec.label.to_owned(),
                description: spec.description.to_owned(),
                default_chord: spec.default_chord.to_owned(),
                current_chord: effective,
                overridden,
                conflict_with,
            }
        })
        .collect()
}

/// Default 5-zone bar layout mirroring Kylver's bundled bar extensions.
#[must_use]
pub fn default_bar_layout() -> BarLayoutConfig {
    BarLayoutConfig {
        left: vec!["kylver.workspaces".to_owned()],
        center_begin: vec!["kylver.media".to_owned()],
        center: vec!["kylver.clock".to_owned()],
        center_end: vec!["kylver.indicators".to_owned()],
        right: vec![
            "kylver.tray".to_owned(),
            "kylver.keyboard-layout".to_owned(),
            "kylver.bluetooth".to_owned(),
            "kylver.audio".to_owned(),
            "kylver.network".to_owned(),
            "kylver.notifications".to_owned(),
            "kylver.power".to_owned(),
        ],
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// LiveSettingsHost
// ─────────────────────────────────────────────────────────────────────────────

/// Production [`KylverSettingsHost`] wired to `~/.config/kylver/` atomic TOML stores,
/// `kylver_services::editor::open_in_editor`, and `kylver` compositor + `kylver-shell` IPC.
pub struct LiveSettingsHost {
    theme_store: ThemeStore,
    service_paths: ServicePaths,
    keybinds_path: Option<PathBuf>,
    socket_path: PathBuf,
    shell_fonts: Option<&'static ShellFonts>,
    cached_bar_hidden: Mutex<bool>,
    cached_stay_awake: Mutex<bool>,
}

impl LiveSettingsHost {
    /// Creates a new [`LiveSettingsHost`] using default XDG paths ([`ServicePaths::live`]) and
    /// compositor control socket.
    #[must_use]
    pub fn new(shell_fonts: Option<&'static ShellFonts>) -> Self {
        let service_paths = ServicePaths::live();
        Self {
            theme_store: ThemeStore::load_default(),
            service_paths,
            keybinds_path: default_keybinds_path(),
            socket_path: compositor_socket_path(),
            shell_fonts,
            cached_bar_hidden: Mutex::new(false),
            cached_stay_awake: Mutex::new(false),
        }
    }

    /// Creates a [`LiveSettingsHost`] pinned to explicit [`ServicePaths`] and `socket_path`
    /// (ideal for isolated `TempDir` integration tests).
    #[must_use]
    pub fn with_service_paths(
        service_paths: ServicePaths,
        keybinds_path: Option<PathBuf>,
        socket_path: PathBuf,
        shell_fonts: Option<&'static ShellFonts>,
    ) -> Self {
        let system_themes = if service_paths.system_themes.is_empty() {
            service_paths.system_theme.clone().into_iter().collect()
        } else {
            service_paths.system_themes.clone()
        };
        let themes_dirs = if service_paths.themes_dirs.is_empty() {
            kylver_tokens::loader::themes_dirs_for_layers(
                &system_themes,
                service_paths.user_theme.as_deref(),
            )
        } else {
            service_paths.themes_dirs.clone()
        };
        let wallpaper_state_path = service_paths
            .state_dir
            .as_ref()
            .map(|dir| dir.join("wallpapers.toml"));
        let theme_store = ThemeStore::load_from_layers_full(
            system_themes,
            service_paths.user_theme.clone(),
            themes_dirs,
            wallpaper_state_path,
            service_paths.wallpaper_dirs.clone(),
        );
        Self {
            theme_store,
            service_paths,
            keybinds_path,
            socket_path,
            shell_fonts,
            cached_bar_hidden: Mutex::new(false),
            cached_stay_awake: Mutex::new(false),
        }
    }

    fn send_ipc(&self, req: &ControlRequest) -> Result<ControlResponse, String> {
        send_request(&self.socket_path, req).map_err(|err| err.to_string())
    }

    fn dispatch_shell_settings(
        &self,
        action: &str,
        args: Vec<String>,
    ) -> Result<Option<Value>, String> {
        let resp = self.send_ipc(&ControlRequest::ShellDispatch {
            target: "settings".to_owned(),
            action: action.to_owned(),
            args,
        })?;
        match resp {
            ControlResponse::Ok { data, .. } => Ok(data),
            ControlResponse::Err { message } => Err(message),
        }
    }

    fn load_keybind_overrides(&self) -> KeybindOverrides {
        self.keybinds_path
            .as_deref()
            .and_then(|p| KeybindOverrides::load_from_path(p).ok())
            .unwrap_or_default()
    }

    fn save_keybind_overrides(&self, overrides: &KeybindOverrides) -> Result<(), String> {
        let Some(path) = self.keybinds_path.as_deref() else {
            return Err("Could not determine keybinds.toml path".to_owned());
        };
        overrides
            .save_atomic(path)
            .map_err(|err| format!("Failed to save keybinds.toml: {err}"))
    }

    fn query_compositor_status(&self) -> Option<CompositorSnapshot> {
        let Ok(ControlResponse::Ok {
            data: Some(value), ..
        }) = self.send_ipc(&ControlRequest::Status)
        else {
            return None;
        };
        serde_json::from_value(value).ok()
    }

    fn config_root(&self) -> PathBuf {
        self.service_paths
            .shell_config
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .or_else(kylver_config_dir)
            .unwrap_or_else(|| PathBuf::from(".config/kylver"))
    }

    fn find_bundled_subdir(sub: &str, name: &str) -> PathBuf {
        let env = XdgEnv::from_env();
        let env_var = match sub {
            "extensions" => Some("KYLVER_EXTENSIONS_DIR"),
            "layouts" => Some("KYLVER_LAYOUTS_DIR"),
            "decorations" => Some("KYLVER_DECORATIONS_DIR"),
            "workflows" => Some("KYLVER_WORKFLOWS_DIR"),
            _ => None,
        };
        let env_override = env_var
            .and_then(std::env::var_os)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self::find_bundled_subdir_with(&env, env_override.as_deref(), sub, name)
    }

    /// Resolves a bundled plugin/asset subdirectory `<sub_root>/<name>` across `env_override`,
    /// [`kylver_data_dirs`] (highest data priority first: `$XDG_DATA_HOME`, prefix share,
    /// `$XDG_DATA_DIRS`), and development checkout fallbacks (`<cwd>/<sub>`, `<exe_dir>/../../<sub>`).
    #[must_use]
    pub fn find_bundled_subdir_with(
        env: &XdgEnv,
        env_override: Option<&Path>,
        sub: &str,
        name: &str,
    ) -> PathBuf {
        let mut candidates = Vec::new();
        if let Some(dir) = env_override.filter(|p| !p.as_os_str().is_empty()) {
            candidates.push(dir.join(name));
        }
        let data_dirs = kylver_data_dirs(env, sub);
        for root in data_dirs.iter().rev() {
            let candidate = root.join(name);
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
        if let Some(cwd) = env.cwd.as_deref().filter(|p| !p.as_os_str().is_empty()) {
            let candidate = cwd.join(sub).join(name);
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
        if let Some(exe_dir) = env.exe_dir.as_deref().filter(|p| !p.as_os_str().is_empty()) {
            let candidate = exe_dir.join("../..").join(sub).join(name);
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
        if let Some(existing) = candidates.into_iter().find(|path| path.is_dir()) {
            return existing;
        }
        data_dirs
            .into_iter()
            .next()
            .unwrap_or_else(|| PathBuf::from("/usr/share/kylver").join(sub))
            .join(name)
    }
}

impl KylverSettingsHost for LiveSettingsHost {
    fn theme_snapshot(&self) -> ThemeSnapshot {
        (*self.theme_store.reload()).clone()
    }

    fn theme_catalog(&self) -> Vec<ThemeCatalogEntry> {
        self.theme_store
            .available_theme_catalog()
            .into_iter()
            .map(ThemeCatalogEntry::from)
            .collect()
    }

    fn set_theme_preset(&self, slug: &str) -> Result<(), String> {
        self.theme_store
            .persist_user_preset(slug)
            .map_err(|err| format!("Failed to persist theme preset `{slug}`: {err}"))?;
        let _ = self.theme_store.reload();
        let _ = self.send_ipc(&ControlRequest::Theme {
            command: ThemeCommand::Set {
                name: slug.to_owned(),
            },
        });
        Ok(())
    }

    fn patch_theme(&self, patch: &ThemeOverride) -> Result<(), String> {
        self.theme_store
            .persist_user_override(patch)
            .map_err(|err| format!("Failed to save theme override: {err}"))?;
        let _ = self.theme_store.reload();
        let _ = self.send_ipc(&ControlRequest::Theme {
            command: ThemeCommand::Reload,
        });
        Ok(())
    }

    fn reset_theme_overrides(&self) -> Result<(), String> {
        self.theme_store
            .reset_user_overrides()
            .map_err(|err| format!("Failed to reset theme overrides: {err}"))?;
        let _ = self.theme_store.reload();
        let _ = self.send_ipc(&ControlRequest::Theme {
            command: ThemeCommand::Reload,
        });
        Ok(())
    }

    fn set_wallpaper_fit(&self, fit: WallpaperFit) -> Result<(), String> {
        let snap = self.theme_snapshot();
        if let Some(path) = snap.tokens.wallpaper.as_deref() {
            self.theme_store
                .persist_user_wallpaper(&snap.active_preset, Some(path), Some(fit))
                .map_err(|err| format!("Failed to save wallpaper fit: {err}"))?;
            let _ = self.send_ipc(&ControlRequest::Wallpaper {
                command: WallpaperCommand::Set {
                    path: path.to_owned(),
                    fit: Some(fit.as_str().to_owned()),
                },
            });
        } else {
            self.patch_theme(&ThemeOverride {
                wallpaper_fit: Some(fit),
                ..ThemeOverride::default()
            })?;
        }
        let _ = self.theme_store.reload();
        Ok(())
    }

    fn clear_wallpaper(&self) -> Result<(), String> {
        let snap = self.theme_snapshot();
        self.theme_store
            .persist_user_wallpaper(&snap.active_preset, None, None)
            .map_err(|err| format!("Failed to clear wallpaper: {err}"))?;
        let _ = self.theme_store.reload();
        let _ = self.send_ipc(&ControlRequest::Wallpaper {
            command: WallpaperCommand::Clear,
        });
        Ok(())
    }

    fn open_wallpaper_picker(&self) -> Result<(), String> {
        match self.send_ipc(&ControlRequest::Wallpaper {
            command: WallpaperCommand::Picker,
        })? {
            ControlResponse::Ok { .. } => Ok(()),
            ControlResponse::Err { message } => Err(message),
        }
    }

    fn shell_config(&self) -> ShellConfig {
        let layers = self.service_paths.shell_config_layers();
        if layers.is_empty() {
            ShellConfig::default()
        } else {
            ShellConfig::load_layered(&layers).unwrap_or_default()
        }
    }

    fn save_shell_config(&self, cfg: &ShellConfig) -> Result<(), String> {
        let Some(path) = self.service_paths.shell_config.as_deref() else {
            return Err("Could not determine shell.toml path".to_owned());
        };
        cfg.save_atomic(path)
            .map_err(|err| format!("Failed to save shell.toml: {err}"))?;
        let _ = self.send_ipc(&ControlRequest::ShellReload);
        Ok(())
    }

    fn pinned_items(&self) -> Vec<PinnedItemSummary> {
        let store = self
            .service_paths
            .pins
            .as_deref()
            .map(PinStore::load_or_default)
            .unwrap_or_default();
        let mut out = Vec::new();
        for entry in store.entries() {
            match entry {
                PinEntry::Item { id, label } => {
                    let display = label
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| format_pin_label(id));
                    out.push(PinnedItemSummary {
                        id: id.clone(),
                        label: display,
                    });
                }
                PinEntry::Folder { name, items, .. } => {
                    for child in items {
                        let display = child
                            .label
                            .clone()
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| {
                                format!("{} / {}", name, format_pin_label(&child.id))
                            });
                        out.push(PinnedItemSummary {
                            id: child.id.clone(),
                            label: display,
                        });
                    }
                }
            }
        }
        out
    }

    fn unpin_item(&self, id: &str) -> Result<(), String> {
        let Some(path) = self.service_paths.pins.as_deref() else {
            return Err("Could not determine pins.toml path".to_owned());
        };
        let mut store = PinStore::load_or_default(path);
        if store.unpin(id) {
            store
                .save(path)
                .map_err(|err| format!("Failed to save pins.toml: {err}"))?;
            let _ = self.send_ipc(&ControlRequest::Launcher {
                action: LauncherAction::Refresh,
                route: None,
                item_id: None,
            });
        }
        Ok(())
    }

    fn reload_launcher(&self) -> Result<(), String> {
        match self.send_ipc(&ControlRequest::Launcher {
            action: LauncherAction::Refresh,
            route: None,
            item_id: None,
        })? {
            ControlResponse::Ok { .. } => Ok(()),
            ControlResponse::Err { message } => Err(message),
        }
    }

    fn set_bar_visible(&self, visible: bool) -> Result<(), String> {
        let action = if visible {
            BarAction::Show
        } else {
            BarAction::Hide
        };
        match self.send_ipc(&ControlRequest::Bar { action })? {
            ControlResponse::Ok { .. } => {
                if let Ok(mut guard) = self.cached_bar_hidden.lock() {
                    *guard = !visible;
                }
                Ok(())
            }
            ControlResponse::Err { message } => Err(message),
        }
    }

    fn list_decorations(&self) -> Vec<DecorationPackSummary> {
        let cfg_root = self.config_root();
        let user_deco_root = cfg_root.join("decorations");

        let mut ids: Vec<String> = Vec::new();
        if let Ok(ControlResponse::Ok {
            data: Some(val), ..
        }) = self.send_ipc(&ControlRequest::Decoration {
            command: DecorationCommand::List,
        }) && let Some(arr) = val
            .as_array()
            .or_else(|| val.get("packs").and_then(Value::as_array))
            .or_else(|| val.get("decorations").and_then(Value::as_array))
        {
            for item in arr {
                if let Some(id) = item
                    .as_str()
                    .or_else(|| item.get("id").and_then(Value::as_str))
                    && !ids.iter().any(|existing| existing == id)
                {
                    ids.push(id.to_owned());
                }
            }
        }

        for builtin in [DEFAULT_DECORATION_ID, "kylver.neon", "kylver.minimal"] {
            if !ids.iter().any(|existing| existing == builtin) {
                ids.push(builtin.to_owned());
            }
        }

        for data_deco_root in kylver_data_dirs(&XdgEnv::from_env(), "decorations") {
            if let Ok(entries) = fs::read_dir(&data_deco_root) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir()
                        && (path.join("manifest.toml").is_file()
                            || path.join("decoration.luau").is_file())
                        && let Some(dir_name) = entry.file_name().to_str()
                        && !ids.iter().any(|existing| {
                            existing == dir_name
                                || existing.strip_prefix("kylver.") == Some(dir_name)
                        })
                    {
                        ids.push(dir_name.to_owned());
                    }
                }
            }
        }

        if let Ok(entries) = fs::read_dir(&user_deco_root) {
            for entry in entries.flatten() {
                if entry.path().is_dir()
                    && let Some(dir_name) = entry.file_name().to_str()
                    && !ids.iter().any(|existing| existing == dir_name)
                {
                    ids.push(dir_name.to_owned());
                }
            }
        }

        ids.into_iter()
            .map(|id| {
                let dir_slug = id.strip_prefix("kylver.").unwrap_or(&id);
                let user_dir = user_deco_root.join(dir_slug);
                let is_custom = user_dir.join("decoration.luau").is_file();
                let bundled_dir = Self::find_bundled_subdir("decorations", dir_slug);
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
            })
            .collect()
    }

    fn set_decoration(&self, id: &str) -> Result<(), String> {
        self.theme_store
            .persist_user_decoration(id)
            .map_err(|err| format!("Failed to persist decoration pack `{id}`: {err}"))?;
        let _ = self.theme_store.reload();
        let _ = self.send_ipc(&ControlRequest::Decoration {
            command: DecorationCommand::Set { id: id.to_owned() },
        });
        Ok(())
    }

    fn reload_decorations(&self) -> Result<(), String> {
        match self.send_ipc(&ControlRequest::Decoration {
            command: DecorationCommand::Reload,
        })? {
            ControlResponse::Ok { .. } => Ok(()),
            ControlResponse::Err { message } => Err(message),
        }
    }

    fn set_layout(&self, id: &str) -> Result<(), String> {
        match self.send_ipc(&ControlRequest::LayoutSet { id: id.to_owned() })? {
            ControlResponse::Ok { .. } => Ok(()),
            ControlResponse::Err { message } => Err(message),
        }
    }

    fn keybinds(&self) -> Vec<KeybindEntry> {
        resolve_keybind_entries(&self.load_keybind_overrides())
    }

    fn resize_step_px(&self) -> i32 {
        self.load_keybind_overrides()
            .resize_step_px
            .unwrap_or(DEFAULT_RESIZE_STEP_PX)
    }

    fn lockscreen_keybind_policy(&self) -> LockscreenKeybindPolicy {
        self.load_keybind_overrides().lockscreen
    }

    fn set_keybind(&self, id: &str, chord: &str) -> Result<(), String> {
        let parsed = validate_chord(chord).map_err(|err| err.to_string())?;
        let canonical = format_key_chord(&parsed);
        let mut overrides = self.load_keybind_overrides();
        overrides.bindings.insert(id.to_owned(), canonical);
        self.save_keybind_overrides(&overrides)?;
        let _ = self.reload_workflows();
        Ok(())
    }

    fn reset_keybind(&self, id: &str) -> Result<(), String> {
        let mut overrides = self.load_keybind_overrides();
        overrides.bindings.remove(id);
        self.save_keybind_overrides(&overrides)?;
        let _ = self.reload_workflows();
        Ok(())
    }

    fn set_resize_step_px(&self, px: i32) -> Result<(), String> {
        let mut overrides = self.load_keybind_overrides();
        overrides.resize_step_px = Some(px);
        self.save_keybind_overrides(&overrides)?;
        let _ = self.reload_workflows();
        Ok(())
    }

    fn set_lockscreen_keybind_policy(&self, policy: LockscreenKeybindPolicy) -> Result<(), String> {
        let mut overrides = self.load_keybind_overrides();
        overrides.lockscreen = policy;
        self.save_keybind_overrides(&overrides)?;
        let _ = self.reload_workflows();
        Ok(())
    }

    fn reset_all_keybinds(&self) -> Result<(), String> {
        self.save_keybind_overrides(&KeybindOverrides::default())?;
        let _ = self.reload_workflows();
        Ok(())
    }

    fn reload_workflows(&self) -> Result<(), String> {
        match self.send_ipc(&ControlRequest::WorkflowReload)? {
            ControlResponse::Ok { .. } => Ok(()),
            ControlResponse::Err { message } => Err(message),
        }
    }

    fn list_extensions(&self) -> Vec<ExtensionSettingsDescriptor> {
        if let Ok(Some(data)) = self.dispatch_shell_settings("list-extensions", Vec::new())
            && let Some(parsed) = parse_shell_extensions_payload(&data, &self.config_root())
        {
            return parsed;
        }
        // Fallback: synthesize lightweight descriptors from shell.toml so the Bar zone builder
        // stays useful even if `kylver-shell` IPC is offline.
        let cfg = self.shell_config();
        let layout = cfg.bar.layout.unwrap_or_else(default_bar_layout);
        let mut ids = Vec::new();
        for zone in kylver_services::BarZone::ALL {
            for id in layout.zone(zone) {
                if !ids.contains(id) {
                    ids.push(id.clone());
                }
            }
        }
        ids.into_iter()
            .map(|id| {
                let enabled = !cfg.extensions.is_disabled(&id);
                let short = id.strip_prefix("kylver.").unwrap_or(&id);
                ExtensionSettingsDescriptor {
                    name: format_theme_display_name(short),
                    version: "0.1.0".to_owned(),
                    description: "Kylver shell extension".to_owned(),
                    enabled,
                    is_bar_widget: true,
                    health: if enabled {
                        ExtensionHealth::Active
                    } else {
                        ExtensionHealth::Disabled
                    },
                    settings_schema: Vec::new(),
                    values: cfg.extensions.extension_settings_json(&id),
                    bundled_dir: Some(Self::find_bundled_subdir("extensions", &id)),
                    user_dir: Some(self.config_root().join("extensions").join(&id)),
                    entry_file: "init.luau".to_owned(),
                    id,
                }
            })
            .collect()
    }

    fn set_extension_enabled(&self, id: &str, enabled: bool) -> Result<(), String> {
        let mut cfg = self.shell_config();
        cfg.extensions.set_disabled(id, !enabled);
        self.save_shell_config(&cfg)?;
        let _ = self.dispatch_shell_settings(
            "set-extension-enabled",
            vec![id.to_owned(), enabled.to_string()],
        );
        Ok(())
    }

    fn reload_extension(&self, id: &str) -> Result<(), String> {
        let _ = self.dispatch_shell_settings("reload-extension", vec![id.to_owned()])?;
        Ok(())
    }

    fn update_extension_setting(&self, id: &str, key: &str, value: Value) -> Result<(), String> {
        let mut cfg = self.shell_config();
        let _ = cfg.extensions.set_extension_setting(id, key, value.clone());
        self.save_shell_config(&cfg)?;
        let encoded = serde_json::to_string(&value).unwrap_or_else(|_| "null".to_owned());
        let _ = self.dispatch_shell_settings(
            "update-extension-setting",
            vec![id.to_owned(), key.to_owned(), encoded],
        );
        Ok(())
    }

    fn notifications_status(&self) -> NotificationsRuntimeStatus {
        if let Ok(Some(data)) = self.dispatch_shell_settings("notifications-status", Vec::new())
            && let Ok(parsed) = serde_json::from_value::<NotificationsRuntimeStatus>(data)
        {
            return parsed;
        }
        NotificationsRuntimeStatus::default()
    }

    fn set_dnd(&self, enabled: bool) -> Result<(), String> {
        let _ = self.dispatch_shell_settings("set-dnd", vec![enabled.to_string()])?;
        Ok(())
    }

    fn send_test_notification(&self) -> Result<(), String> {
        let _ = self.dispatch_shell_settings("send-test-notification", Vec::new())?;
        Ok(())
    }

    fn set_stay_awake(&self, enabled: bool) -> Result<(), String> {
        let _ = self.dispatch_shell_settings("set-stay-awake", vec![enabled.to_string()])?;
        if let Ok(mut guard) = self.cached_stay_awake.lock() {
            *guard = enabled;
        }
        Ok(())
    }

    fn luau_configs(&self) -> Vec<LuauConfigEntry> {
        let cfg_root = self.config_root();
        let mut entries = Vec::new();

        // Keybinds workflow
        let user_wf = cfg_root.join("workflows/keybinds");
        let wf_custom = user_wf.join("keybinds.luau").is_file();
        entries.push(LuauConfigEntry {
            id: "kylver.keybinds".to_owned(),
            name: "Keybinds Workflow".to_owned(),
            kind: "workflow".to_owned(),
            is_user_override: wf_custom,
            target: EditorTarget::BundledPlugin {
                bundled_dir: Self::find_bundled_subdir("workflows", "keybinds"),
                user_dir: user_wf,
                entry_file: "keybinds.luau".to_owned(),
            },
        });

        // Bundled layouts
        for slug in ["master", "dwindle", "scroll", "floating"] {
            let user_dir = cfg_root.join("layouts").join(slug);
            let is_override = user_dir.join("layout.luau").is_file();
            entries.push(LuauConfigEntry {
                id: format!("kylver.{slug}"),
                name: format_theme_display_name(slug),
                kind: "layout".to_owned(),
                is_user_override: is_override,
                target: EditorTarget::BundledPlugin {
                    bundled_dir: Self::find_bundled_subdir("layouts", slug),
                    user_dir,
                    entry_file: "layout.luau".to_owned(),
                },
            });
        }

        // Decorations
        for deco in self.list_decorations() {
            entries.push(LuauConfigEntry {
                id: deco.id,
                name: deco.name,
                kind: "decoration".to_owned(),
                is_user_override: deco.is_custom,
                target: deco.editor_target,
            });
        }

        entries
    }

    fn open_in_editor(&self, target: &EditorTarget) -> Result<String, String> {
        let configured = self.shell_config().general.editor;
        let outcome = services_open_in_editor(target, configured.as_deref())
            .map_err(|err| format!("Could not open editor: {err}"))?;
        if outcome.created_user_copy {
            Ok(format!(
                "Created user override at {} (opened in {})",
                outcome.path.display(),
                outcome.editor.display_name
            ))
        } else {
            Ok(format!(
                "Opened {} in {}",
                outcome.path.display(),
                outcome.editor.display_name
            ))
        }
    }

    fn open_theme_in_editor(&self, source_path: &Path) -> Result<String, String> {
        let user_dir = user_themes_dir().unwrap_or_else(|| self.config_root().join("themes"));
        let (dest, created) = copy_theme_file_on_edit(source_path, &user_dir)?;
        let configured = self.shell_config().general.editor;
        let outcome = services_open_in_editor(&EditorTarget::File(dest), configured.as_deref())
            .map_err(|err| format!("Could not open editor: {err}"))?;
        if created {
            Ok(format!(
                "Created user theme override at {} (opened in {})",
                outcome.path.display(),
                outcome.editor.display_name
            ))
        } else {
            Ok(format!(
                "Opened {} in {}",
                outcome.path.display(),
                outcome.editor.display_name
            ))
        }
    }

    fn diagnostics(&self) -> SettingsDiagnostics {
        let snap = self.theme_snapshot();
        let cfg = self.shell_config();
        let comp = self.query_compositor_status();
        let notifications_status = self.notifications_status();

        let bar_hidden = self
            .dispatch_shell_settings("bar-state", Vec::new())
            .ok()
            .flatten()
            .and_then(|v| v.get("hidden").and_then(Value::as_bool))
            .unwrap_or_else(|| self.cached_bar_hidden.lock().map(|g| *g).unwrap_or(false));

        let stay_awake = self
            .dispatch_shell_settings("idle-status", Vec::new())
            .ok()
            .flatten()
            .and_then(|v| {
                v.get("stay_awake")
                    .or_else(|| v.get("stayAwake"))
                    .and_then(Value::as_bool)
            })
            .unwrap_or_else(|| self.cached_stay_awake.lock().map(|g| *g).unwrap_or(false));

        let config_dir = self.config_root();
        let theme_path = self
            .service_paths
            .user_theme
            .clone()
            .or_else(user_theme_path)
            .unwrap_or_else(|| config_dir.join("theme.toml"));
        let themes_dir = user_themes_dir().unwrap_or_else(|| config_dir.join("themes"));
        let shell_config_path = self
            .service_paths
            .shell_config
            .clone()
            .unwrap_or_else(|| config_dir.join("shell.toml"));
        let keybinds_path = self
            .keybinds_path
            .clone()
            .unwrap_or_else(|| config_dir.join("keybinds.toml"));
        let pins_path = self
            .service_paths
            .pins
            .clone()
            .unwrap_or_else(|| config_dir.join("pins.toml"));

        let (compositor_connected, active_layout, available_layouts) = match comp {
            Some(status) => (true, status.active_layout, status.available_layouts),
            None => (
                false,
                "kylver.master".to_owned(),
                vec![
                    "kylver.master".to_owned(),
                    "kylver.dwindle".to_owned(),
                    "kylver.scroll".to_owned(),
                    "kylver.floating".to_owned(),
                ],
            ),
        };

        SettingsDiagnostics {
            compositor_connected,
            socket_path: self.socket_path.display().to_string(),
            active_layout,
            available_layouts,
            active_decoration: snap.tokens.decoration.clone(),
            bar_hidden,
            stay_awake,
            portal_is_light: snap.tokens.is_light,
            portal_accent_hex: snap.tokens.surface.accent.to_hex_rgb(),
            detected_editor: detect_editor_display_name(cfg.general.editor.as_deref()),
            notifications_status,
            workflows_dir: config_dir.join("workflows"),
            layouts_dir: config_dir.join("layouts"),
            decorations_dir: config_dir.join("decorations"),
            extensions_dir: config_dir.join("extensions"),
            config_dir,
            theme_path,
            themes_dir,
            shell_config_path,
            keybinds_path,
            pins_path,
        }
    }

    fn reload_all(&self) -> Result<(), String> {
        let _ = self.theme_store.reload();
        let _ = self.send_ipc(&ControlRequest::Theme {
            command: ThemeCommand::Reload,
        });
        let _ = self.send_ipc(&ControlRequest::Decoration {
            command: DecorationCommand::Reload,
        });
        let _ = self.send_ipc(&ControlRequest::WorkflowReload);
        let _ = self.send_ipc(&ControlRequest::ShellReload);
        Ok(())
    }

    fn reset_defaults(&self, scope: Option<&str>) -> Result<(), String> {
        match scope {
            Some("appearance") => self.reset_theme_overrides(),
            Some("bar") => {
                let mut cfg = self.shell_config();
                cfg.bar = kylver_services::BarConfig::default();
                self.save_shell_config(&cfg)
            }
            Some("launcher") => {
                let mut cfg = self.shell_config();
                cfg.launcher = kylver_services::LauncherConfig::default();
                self.save_shell_config(&cfg)
            }
            Some("notifications") => {
                let mut cfg = self.shell_config();
                cfg.notifications = kylver_services::NotificationsConfig::default();
                self.save_shell_config(&cfg)
            }
            Some("keybinds") => self.reset_all_keybinds(),
            None => {
                self.reset_theme_overrides()?;
                self.save_shell_config(&ShellConfig::default())?;
                self.reset_all_keybinds()?;
                Ok(())
            }
            Some(other) => Err(format!("Unknown reset scope `{other}`")),
        }
    }

    fn focus_settings_window(&self) -> Result<(), String> {
        if let Some(status) = self.query_compositor_status()
            && let Some(win) = status.windows.iter().find(|w| w.app_id == crate::APP_ID)
        {
            let _ = self.send_ipc(&ControlRequest::WindowFocus { id: win.id });
        }
        Ok(())
    }

    fn resolve_font_families(
        &self,
        sans: Option<&str>,
        mono: Option<&str>,
    ) -> Option<(String, String)> {
        let fonts = self.shell_fonts?;
        let families = kylver_kit::Families::new(
            sans.unwrap_or(kylver_kit::DEFAULT_UI_FONT_FAMILY),
            mono.unwrap_or(kylver_kit::DEFAULT_MONO_FONT_FAMILY),
        );
        Some(fonts.families_for_look(&families))
    }
}

fn format_pin_label(id: &str) -> String {
    let tail = id.rsplit('.').next().unwrap_or(id);
    format_theme_display_name(tail)
}

/// Wire payload emitted by `kylver-shell-core`'s `"settings"` `"list-extensions"` command.
#[derive(Debug, Deserialize)]
struct ShellExtensionWire {
    id: String,
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    description: String,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    is_bar_widget: bool,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    error_message: Option<String>,
    #[serde(default)]
    error_traceback: Option<String>,
    #[serde(default)]
    health: Option<ExtensionHealth>,
    #[serde(default, alias = "settings_schema")]
    schema: Vec<SettingFieldSchema>,
    #[serde(default)]
    values: Value,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    dir_path: Option<PathBuf>,
    #[serde(default)]
    bundled_dir: Option<PathBuf>,
    #[serde(default)]
    user_dir: Option<PathBuf>,
    #[serde(default = "default_ext_entry")]
    entry_file: String,
}

/// Parses the JSON payload returned by `kylver-shell-core`'s `"settings"` `"list-extensions"`
/// command into typed [`ExtensionSettingsDescriptor`] entries.
#[must_use]
pub fn parse_shell_extensions_payload(
    data: &Value,
    config_root: &Path,
) -> Option<Vec<ExtensionSettingsDescriptor>> {
    let array = data
        .as_array()
        .or_else(|| data.get("extensions").and_then(Value::as_array))?;
    let mut out = Vec::with_capacity(array.len());
    for item in array {
        let wire: ShellExtensionWire = serde_json::from_value(item.clone()).ok()?;
        let health = if let Some(explicit) = wire.health {
            explicit
        } else {
            match wire.status.as_deref() {
                Some("error") => {
                    let msg = match (wire.error_message, wire.error_traceback) {
                        (Some(m), Some(tb)) if !tb.trim().is_empty() => format!("{m}\n\n{tb}"),
                        (Some(m), _) => m,
                        (None, Some(tb)) if !tb.trim().is_empty() => tb,
                        _ => "Extension failed to load".to_owned(),
                    };
                    ExtensionHealth::Error(msg)
                }
                Some("disabled") => ExtensionHealth::Disabled,
                Some("active") => ExtensionHealth::Active,
                _ if !wire.enabled => ExtensionHealth::Disabled,
                _ => ExtensionHealth::Active,
            }
        };

        let (bundled_dir, user_dir) = match wire.source.as_deref() {
            Some("user") => (
                wire.bundled_dir,
                wire.user_dir
                    .or(wire.dir_path)
                    .or_else(|| Some(config_root.join("extensions").join(&wire.id))),
            ),
            Some("bundled") => (
                wire.bundled_dir.or(wire.dir_path),
                wire.user_dir
                    .or_else(|| Some(config_root.join("extensions").join(&wire.id))),
            ),
            _ => (
                wire.bundled_dir,
                wire.user_dir
                    .or(wire.dir_path)
                    .or_else(|| Some(config_root.join("extensions").join(&wire.id))),
            ),
        };

        let values = if wire.values.is_object() {
            wire.values
        } else {
            Value::Object(serde_json::Map::new())
        };

        out.push(ExtensionSettingsDescriptor {
            id: wire.id,
            name: wire.name,
            version: wire.version,
            description: wire.description,
            enabled: wire.enabled,
            is_bar_widget: wire.is_bar_widget,
            health,
            settings_schema: wire.schema,
            values,
            bundled_dir,
            user_dir,
            entry_file: wire.entry_file,
        });
    }
    Some(out)
}

// ─────────────────────────────────────────────────────────────────────────────
// InMemorySettingsHost (Deterministic Headless Test Host)
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct InMemoryInner {
    theme_snapshot: ThemeSnapshot,
    catalog: Vec<ThemeCatalogEntry>,
    shell_config: ShellConfig,
    pinned_items: Vec<PinnedItemSummary>,
    keybinds: KeybindOverrides,
    extensions: Vec<ExtensionSettingsDescriptor>,
    decorations: Vec<DecorationPackSummary>,
    active_layout: String,
    bar_hidden: bool,
    stay_awake: bool,
    notifications_status: NotificationsRuntimeStatus,
    test_notifications_sent: u32,
    wallpaper_picker_opened: u32,
    launcher_reloads: u32,
    workflow_reloads: u32,
    decoration_reloads: u32,
    reload_all_calls: u32,
    extension_reloads: Vec<String>,
    reset_defaults_calls: Vec<Option<String>>,
    editor_opens: Vec<EditorTarget>,
}

/// Deterministic in-memory [`KylverSettingsHost`] pre-populated with realistic fixtures for
/// isolated headless UI tests (never touches disk, Wayland, D-Bus, or host `$HOME`).
pub struct InMemorySettingsHost {
    inner: Mutex<InMemoryInner>,
}

impl Default for InMemorySettingsHost {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemorySettingsHost {
    /// Creates a pre-populated [`InMemorySettingsHost`] with all 6 bundled presets, a sample
    /// custom theme, realistic bar widgets, pinned items, muted apps, and keybinds.
    #[must_use]
    pub fn new() -> Self {
        let mut catalog: Vec<ThemeCatalogEntry> = bundled_presets()
            .into_iter()
            .map(|tokens| {
                let slug = tokens.name.clone();
                let name = format_theme_display_name(&slug);
                let is_light = tokens.is_light;
                ThemeCatalogEntry {
                    slug,
                    name,
                    is_light,
                    is_custom: false,
                    path: None,
                    tokens,
                }
            })
            .collect();

        // Add one custom theme entry to exercise "Custom" badge & edit icon in Appearance.
        let mut custom_tokens = SemanticTokens::dark_default();
        custom_tokens.name = "everforest".to_owned();
        custom_tokens.surface.base = kylver_tokens::Rgba::from_rgb8(45, 53, 59);
        custom_tokens.surface.accent = kylver_tokens::Rgba::from_rgb8(127, 187, 179);
        catalog.push(ThemeCatalogEntry {
            slug: "everforest".to_owned(),
            name: "Everforest".to_owned(),
            is_light: false,
            is_custom: true,
            path: Some(PathBuf::from(
                "/virtual/config/kylver/themes/everforest.toml",
            )),
            tokens: custom_tokens,
        });

        let mut shell_config = ShellConfig::default();
        shell_config.bar.layout = Some(default_bar_layout());
        shell_config.notifications.muted_apps = vec!["Discord".to_owned(), "Slack".to_owned()];

        let mut clock_ext = make_fixture_ext("kylver.clock", "Clock", true, true);
        clock_ext.settings_schema = vec![
            SettingFieldSchema {
                key: "show_seconds".to_owned(),
                label: "Show seconds".to_owned(),
                description: Some("Display seconds in the bar clock.".to_owned()),
                section: None,
                kind: SettingFieldKind::Bool,
            },
            SettingFieldSchema {
                key: "refresh_interval".to_owned(),
                label: "Refresh interval".to_owned(),
                description: Some("Polling interval in seconds.".to_owned()),
                section: None,
                kind: SettingFieldKind::Int {
                    min: Some(1),
                    max: Some(60),
                    step: Some(1),
                    unit: Some("s".to_owned()),
                },
            },
            SettingFieldSchema {
                key: "scale".to_owned(),
                label: "Clock scale".to_owned(),
                description: Some("Relative text scale multiplier.".to_owned()),
                section: None,
                kind: SettingFieldKind::Float {
                    min: Some(0.5),
                    max: Some(2.0),
                    step: Some(0.1),
                    unit: Some("x".to_owned()),
                },
            },
            SettingFieldSchema {
                key: "format".to_owned(),
                label: "Time format".to_owned(),
                description: Some("Choose 12-hour or 24-hour clock format.".to_owned()),
                section: None,
                kind: SettingFieldKind::Enum {
                    options: vec![
                        EnumOption {
                            value: "24h".to_owned(),
                            label: "24-hour".to_owned(),
                            description: None,
                        },
                        EnumOption {
                            value: "12h".to_owned(),
                            label: "12-hour".to_owned(),
                            description: None,
                        },
                    ],
                },
            },
            SettingFieldSchema {
                key: "timezone".to_owned(),
                label: "Timezone".to_owned(),
                description: Some("Select primary display timezone.".to_owned()),
                section: None,
                kind: SettingFieldKind::Enum {
                    options: vec![
                        EnumOption {
                            value: "local".to_owned(),
                            label: "System Local".to_owned(),
                            description: None,
                        },
                        EnumOption {
                            value: "UTC".to_owned(),
                            label: "UTC".to_owned(),
                            description: None,
                        },
                        EnumOption {
                            value: "America/New_York".to_owned(),
                            label: "New York".to_owned(),
                            description: None,
                        },
                        EnumOption {
                            value: "Asia/Tokyo".to_owned(),
                            label: "Tokyo".to_owned(),
                            description: None,
                        },
                    ],
                },
            },
            SettingFieldSchema {
                key: "custom_prefix".to_owned(),
                label: "Custom prefix".to_owned(),
                description: Some("Optional prefix rendered before the clock.".to_owned()),
                section: None,
                kind: SettingFieldKind::String {
                    placeholder: Some("e.g. UTC".to_owned()),
                    secret: false,
                },
            },
            SettingFieldSchema {
                key: "world_clocks".to_owned(),
                label: "World clocks".to_owned(),
                description: Some("Additional timezones shown in the calendar popup.".to_owned()),
                section: None,
                kind: SettingFieldKind::StringList,
            },
            SettingFieldSchema {
                key: "custom_rules".to_owned(),
                label: "Custom formatting rules".to_owned(),
                description: Some("Structured formatting rules edited in Luau.".to_owned()),
                section: None,
                kind: SettingFieldKind::ObjectList {
                    item_fields: vec![SettingFieldSchema {
                        key: "pattern".to_owned(),
                        label: "Pattern".to_owned(),
                        description: None,
                        section: None,
                        kind: SettingFieldKind::String {
                            placeholder: None,
                            secret: false,
                        },
                    }],
                },
            },
        ];
        clock_ext.values = serde_json::json!({
            "show_seconds": false,
            "refresh_interval": 1,
            "scale": 1.0,
            "format": "24h",
            "timezone": "local",
            "custom_prefix": "",
            "world_clocks": ["UTC", "Tokyo"],
            "custom_rules": [{ "pattern": "%H:%M" }],
        });

        let mut broken_ext = make_fixture_ext("kylver.broken", "Broken Script", true, false);
        broken_ext.health = ExtensionHealth::Error(
            "runtime error: attempt to index nil with 'render'\nstack traceback:\n  init.luau:42: in function 'render'".to_owned(),
        );

        let extensions = vec![
            make_fixture_ext("kylver.workspaces", "Workspaces", true, true),
            make_fixture_ext("kylver.media", "Media Player", true, true),
            clock_ext,
            make_fixture_ext("kylver.indicators", "Status Indicators", true, true),
            make_fixture_ext("kylver.tray", "System Tray", true, true),
            make_fixture_ext("kylver.keyboard-layout", "Keyboard Layout", true, true),
            make_fixture_ext("kylver.bluetooth", "Bluetooth", true, true),
            make_fixture_ext("kylver.audio", "Audio", true, true),
            make_fixture_ext("kylver.network", "Network", true, true),
            make_fixture_ext("kylver.notifications", "Notifications", true, true),
            make_fixture_ext("kylver.power", "Power", true, true),
            make_fixture_ext("kylver.perf", "Performance", true, true),
            make_fixture_ext("kylver.osd", "On-Screen Display", true, false),
            broken_ext,
        ];

        let pinned_items = vec![
            PinnedItemSummary {
                id: "apps.foot".to_owned(),
                label: "Foot Terminal".to_owned(),
            },
            PinnedItemSummary {
                id: "apps.firefox".to_owned(),
                label: "Firefox".to_owned(),
            },
        ];

        let decorations = vec![
            DecorationPackSummary {
                id: DEFAULT_DECORATION_ID.to_owned(),
                name: "Default".to_owned(),
                is_custom: false,
                editor_target: EditorTarget::File(PathBuf::from(
                    "/virtual/config/kylver/decorations/default/decoration.luau",
                )),
            },
            DecorationPackSummary {
                id: "kylver.neon".to_owned(),
                name: "Neon".to_owned(),
                is_custom: false,
                editor_target: EditorTarget::File(PathBuf::from(
                    "/virtual/config/kylver/decorations/neon/decoration.luau",
                )),
            },
            DecorationPackSummary {
                id: "kylver.minimal".to_owned(),
                name: "Minimal".to_owned(),
                is_custom: false,
                editor_target: EditorTarget::File(PathBuf::from(
                    "/virtual/config/kylver/decorations/minimal/decoration.luau",
                )),
            },
        ];

        let initial_tokens = SemanticTokens::dark_default();
        Self {
            inner: Mutex::new(InMemoryInner {
                theme_snapshot: ThemeSnapshot {
                    tokens: initial_tokens,
                    revision: 1,
                    active_preset: "kylver-dark".to_owned(),
                },
                catalog,
                shell_config,
                pinned_items,
                keybinds: KeybindOverrides::default(),
                extensions,
                decorations,
                active_layout: "kylver.master".to_owned(),
                bar_hidden: false,
                stay_awake: false,
                notifications_status: NotificationsRuntimeStatus {
                    dbus_owned: true,
                    owner_name: None,
                    dnd: false,
                    active_count: 0,
                    history_count: 3,
                },
                test_notifications_sent: 0,
                wallpaper_picker_opened: 0,
                launcher_reloads: 0,
                workflow_reloads: 0,
                decoration_reloads: 0,
                reload_all_calls: 0,
                extension_reloads: Vec::new(),
                reset_defaults_calls: Vec::new(),
                editor_opens: Vec::new(),
            }),
        }
    }

    /// Returns how many times `send_test_notification` was called in tests.
    #[must_use]
    pub fn test_notifications_sent(&self) -> u32 {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .test_notifications_sent
    }

    /// Returns how many times `open_wallpaper_picker` was called in tests.
    #[must_use]
    pub fn wallpaper_picker_opened(&self) -> u32 {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .wallpaper_picker_opened
    }

    /// Returns how many times `reload_launcher` was called in tests.
    #[must_use]
    pub fn launcher_reloads(&self) -> u32 {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .launcher_reloads
    }

    /// Returns how many times `reload_workflows` was called in tests.
    #[must_use]
    pub fn workflow_reloads(&self) -> u32 {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .workflow_reloads
    }

    /// Returns how many times `reload_decorations` was called in tests.
    #[must_use]
    pub fn decoration_reloads(&self) -> u32 {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .decoration_reloads
    }

    /// Returns how many times `reload_all` was called in tests.
    #[must_use]
    pub fn reload_all_calls(&self) -> u32 {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reload_all_calls
    }

    /// Returns extension IDs passed to `reload_extension` in tests.
    #[must_use]
    pub fn reloaded_extensions(&self) -> Vec<String> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extension_reloads
            .clone()
    }

    /// Returns reset scopes passed to `reset_defaults` in tests.
    #[must_use]
    pub fn reset_defaults_calls(&self) -> Vec<Option<String>> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reset_defaults_calls
            .clone()
    }

    /// Returns recorded [`EditorTarget`]s opened via `open_in_editor`.
    #[must_use]
    pub fn recorded_editor_opens(&self) -> Vec<EditorTarget> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .editor_opens
            .clone()
    }
}

fn make_fixture_ext(
    id: &str,
    name: &str,
    enabled: bool,
    is_bar_widget: bool,
) -> ExtensionSettingsDescriptor {
    ExtensionSettingsDescriptor {
        id: id.to_owned(),
        name: name.to_owned(),
        version: "0.1.0".to_owned(),
        description: format!("{name} built-in Kylver extension"),
        enabled,
        is_bar_widget,
        health: if enabled {
            ExtensionHealth::Active
        } else {
            ExtensionHealth::Disabled
        },
        settings_schema: Vec::new(),
        values: Value::Object(serde_json::Map::new()),
        bundled_dir: Some(PathBuf::from(format!("/usr/share/kylver/extensions/{id}"))),
        user_dir: Some(PathBuf::from(format!(
            "/virtual/config/kylver/extensions/{id}"
        ))),
        entry_file: "init.luau".to_owned(),
    }
}

impl KylverSettingsHost for InMemorySettingsHost {
    fn theme_snapshot(&self) -> ThemeSnapshot {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .theme_snapshot
            .clone()
    }

    fn theme_catalog(&self) -> Vec<ThemeCatalogEntry> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .catalog
            .clone()
    }

    fn set_theme_preset(&self, slug: &str) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = g.catalog.iter().find(|e| e.slug == slug).cloned() else {
            return Err(format!("Unknown theme `{slug}`"));
        };
        g.theme_snapshot.tokens = entry.tokens;
        g.theme_snapshot.active_preset = entry.slug;
        g.theme_snapshot.revision = g.theme_snapshot.revision.saturating_add(1);
        Ok(())
    }

    fn patch_theme(&self, patch: &ThemeOverride) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut tokens = g.theme_snapshot.tokens.clone();
        if let Some(preset) = patch.apply_to(&mut tokens) {
            g.theme_snapshot.active_preset = preset;
        }
        g.theme_snapshot.tokens = tokens.normalized();
        g.theme_snapshot.revision = g.theme_snapshot.revision.saturating_add(1);
        Ok(())
    }

    fn reset_theme_overrides(&self) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let active = g.theme_snapshot.active_preset.clone();
        if let Some(entry) = g.catalog.iter().find(|e| e.slug == active).cloned() {
            g.theme_snapshot.tokens = entry.tokens;
        } else {
            g.theme_snapshot.tokens = SemanticTokens::dark_default();
        }
        g.theme_snapshot.revision = g.theme_snapshot.revision.saturating_add(1);
        Ok(())
    }

    fn set_wallpaper_fit(&self, fit: WallpaperFit) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.theme_snapshot.tokens.wallpaper_fit = fit;
        g.theme_snapshot.revision = g.theme_snapshot.revision.saturating_add(1);
        Ok(())
    }

    fn clear_wallpaper(&self) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.theme_snapshot.tokens.wallpaper = None;
        g.theme_snapshot.revision = g.theme_snapshot.revision.saturating_add(1);
        Ok(())
    }

    fn open_wallpaper_picker(&self) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.wallpaper_picker_opened = g.wallpaper_picker_opened.saturating_add(1);
        Ok(())
    }

    fn shell_config(&self) -> ShellConfig {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .shell_config
            .clone()
    }

    fn save_shell_config(&self, cfg: &ShellConfig) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.shell_config = cfg.clone().normalized();
        Ok(())
    }

    fn pinned_items(&self) -> Vec<PinnedItemSummary> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pinned_items
            .clone()
    }

    fn unpin_item(&self, id: &str) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.pinned_items.retain(|item| item.id != id);
        Ok(())
    }

    fn reload_launcher(&self) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.launcher_reloads = g.launcher_reloads.saturating_add(1);
        Ok(())
    }

    fn set_bar_visible(&self, visible: bool) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.bar_hidden = !visible;
        Ok(())
    }

    fn list_decorations(&self) -> Vec<DecorationPackSummary> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .decorations
            .clone()
    }

    fn set_decoration(&self, id: &str) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.theme_snapshot.tokens.decoration = id.to_owned();
        g.theme_snapshot.revision = g.theme_snapshot.revision.saturating_add(1);
        Ok(())
    }

    fn reload_decorations(&self) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.decoration_reloads = g.decoration_reloads.saturating_add(1);
        Ok(())
    }

    fn set_layout(&self, id: &str) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.active_layout = id.to_owned();
        Ok(())
    }

    fn keybinds(&self) -> Vec<KeybindEntry> {
        let g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        resolve_keybind_entries(&g.keybinds)
    }

    fn resize_step_px(&self) -> i32 {
        let g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.keybinds.resize_step_px.unwrap_or(DEFAULT_RESIZE_STEP_PX)
    }

    fn lockscreen_keybind_policy(&self) -> LockscreenKeybindPolicy {
        let g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.keybinds.lockscreen
    }

    fn set_keybind(&self, id: &str, chord: &str) -> Result<(), String> {
        let parsed = validate_chord(chord).map_err(|err| err.to_string())?;
        let canonical = format_key_chord(&parsed);
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.keybinds.bindings.insert(id.to_owned(), canonical);
        Ok(())
    }

    fn reset_keybind(&self, id: &str) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.keybinds.bindings.remove(id);
        Ok(())
    }

    fn set_resize_step_px(&self, px: i32) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.keybinds.resize_step_px = Some(px);
        Ok(())
    }

    fn set_lockscreen_keybind_policy(&self, policy: LockscreenKeybindPolicy) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.keybinds.lockscreen = policy;
        Ok(())
    }

    fn reset_all_keybinds(&self) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.keybinds = KeybindOverrides {
            resize_step_px: Some(DEFAULT_RESIZE_STEP_PX),
            bindings: BTreeMap::new(),
            ..KeybindOverrides::default()
        };
        Ok(())
    }

    fn reload_workflows(&self) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.workflow_reloads = g.workflow_reloads.saturating_add(1);
        Ok(())
    }

    fn list_extensions(&self) -> Vec<ExtensionSettingsDescriptor> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extensions
            .clone()
    }

    fn set_extension_enabled(&self, id: &str, enabled: bool) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.shell_config.extensions.set_disabled(id, !enabled);
        if let Some(ext) = g.extensions.iter_mut().find(|e| e.id == id) {
            ext.enabled = enabled;
            ext.health = if enabled {
                ExtensionHealth::Active
            } else {
                ExtensionHealth::Disabled
            };
        }
        Ok(())
    }

    fn reload_extension(&self, id: &str) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.extension_reloads.push(id.to_owned());
        Ok(())
    }

    fn update_extension_setting(&self, id: &str, key: &str, value: Value) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = g
            .shell_config
            .extensions
            .set_extension_setting(id, key, value.clone());
        if let Some(ext) = g.extensions.iter_mut().find(|e| e.id == id) {
            if !ext.values.is_object() {
                ext.values = Value::Object(serde_json::Map::new());
            }
            if let Some(map) = ext.values.as_object_mut() {
                map.insert(key.to_owned(), value);
            }
        }
        Ok(())
    }

    fn notifications_status(&self) -> NotificationsRuntimeStatus {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .notifications_status
            .clone()
    }

    fn set_dnd(&self, enabled: bool) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.notifications_status.dnd = enabled;
        Ok(())
    }

    fn send_test_notification(&self) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.test_notifications_sent = g.test_notifications_sent.saturating_add(1);
        Ok(())
    }

    fn set_stay_awake(&self, enabled: bool) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.stay_awake = enabled;
        Ok(())
    }

    fn luau_configs(&self) -> Vec<LuauConfigEntry> {
        vec![
            LuauConfigEntry {
                id: "kylver.keybinds".to_owned(),
                name: "Keybinds Workflow".to_owned(),
                kind: "workflow".to_owned(),
                is_user_override: false,
                target: EditorTarget::BundledPlugin {
                    bundled_dir: PathBuf::from("/usr/share/kylver/workflows/keybinds"),
                    user_dir: PathBuf::from("/virtual/config/kylver/workflows/keybinds"),
                    entry_file: "keybinds.luau".to_owned(),
                },
            },
            LuauConfigEntry {
                id: "kylver.master".to_owned(),
                name: "Master".to_owned(),
                kind: "layout".to_owned(),
                is_user_override: false,
                target: EditorTarget::BundledPlugin {
                    bundled_dir: PathBuf::from("/usr/share/kylver/layouts/master"),
                    user_dir: PathBuf::from("/virtual/config/kylver/layouts/master"),
                    entry_file: "layout.luau".to_owned(),
                },
            },
            LuauConfigEntry {
                id: "kylver.dwindle".to_owned(),
                name: "Dwindle".to_owned(),
                kind: "layout".to_owned(),
                is_user_override: false,
                target: EditorTarget::BundledPlugin {
                    bundled_dir: PathBuf::from("/usr/share/kylver/layouts/dwindle"),
                    user_dir: PathBuf::from("/virtual/config/kylver/layouts/dwindle"),
                    entry_file: "layout.luau".to_owned(),
                },
            },
            LuauConfigEntry {
                id: "kylver.scroll".to_owned(),
                name: "Scroll".to_owned(),
                kind: "layout".to_owned(),
                is_user_override: false,
                target: EditorTarget::BundledPlugin {
                    bundled_dir: PathBuf::from("/usr/share/kylver/layouts/scroll"),
                    user_dir: PathBuf::from("/virtual/config/kylver/layouts/scroll"),
                    entry_file: "layout.luau".to_owned(),
                },
            },
            LuauConfigEntry {
                id: "kylver.floating".to_owned(),
                name: "Floating".to_owned(),
                kind: "layout".to_owned(),
                is_user_override: false,
                target: EditorTarget::BundledPlugin {
                    bundled_dir: PathBuf::from("/usr/share/kylver/layouts/floating"),
                    user_dir: PathBuf::from("/virtual/config/kylver/layouts/floating"),
                    entry_file: "layout.luau".to_owned(),
                },
            },
        ]
    }

    fn open_in_editor(&self, target: &EditorTarget) -> Result<String, String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.editor_opens.push(target.clone());
        Ok("Opened in test editor".to_owned())
    }

    fn open_theme_in_editor(&self, source_path: &Path) -> Result<String, String> {
        let virtual_user_dir = PathBuf::from("/virtual/config/kylver/themes");
        let file_name = source_path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| n.to_ascii_lowercase().ends_with(".toml"))
            .ok_or_else(|| format!("Invalid theme path: {}", source_path.display()))?;
        let already_in_user = source_path
            .parent()
            .is_some_and(|parent| parent == virtual_user_dir);
        let (dest, created) = if already_in_user {
            (source_path.to_path_buf(), false)
        } else {
            (virtual_user_dir.join(file_name), true)
        };
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.editor_opens.push(EditorTarget::File(dest.clone()));
        if created {
            Ok(format!(
                "Created user theme override at {} (opened in test editor)",
                dest.display()
            ))
        } else {
            Ok(format!("Opened {} in test editor", dest.display()))
        }
    }

    fn diagnostics(&self) -> SettingsDiagnostics {
        let g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let root = PathBuf::from("/virtual/config/kylver");
        SettingsDiagnostics {
            compositor_connected: true,
            socket_path: "/virtual/runtime/kylver-wayland-0.sock".to_owned(),
            active_layout: g.active_layout.clone(),
            available_layouts: vec![
                "kylver.master".to_owned(),
                "kylver.dwindle".to_owned(),
                "kylver.scroll".to_owned(),
                "kylver.floating".to_owned(),
            ],
            active_decoration: g.theme_snapshot.tokens.decoration.clone(),
            bar_hidden: g.bar_hidden,
            stay_awake: g.stay_awake,
            portal_is_light: g.theme_snapshot.tokens.is_light,
            portal_accent_hex: g.theme_snapshot.tokens.surface.accent.to_hex_rgb(),
            detected_editor: g
                .shell_config
                .general
                .editor
                .clone()
                .unwrap_or_else(|| "nvim (foot)".to_owned()),
            notifications_status: g.notifications_status.clone(),
            theme_path: root.join("theme.toml"),
            themes_dir: root.join("themes"),
            shell_config_path: root.join("shell.toml"),
            keybinds_path: root.join("keybinds.toml"),
            pins_path: root.join("pins.toml"),
            workflows_dir: root.join("workflows"),
            layouts_dir: root.join("layouts"),
            decorations_dir: root.join("decorations"),
            extensions_dir: root.join("extensions"),
            config_dir: root,
        }
    }

    fn reload_all(&self) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.reload_all_calls = g.reload_all_calls.saturating_add(1);
        Ok(())
    }

    fn reset_defaults(&self, scope: Option<&str>) -> Result<(), String> {
        {
            let mut g = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            g.reset_defaults_calls.push(scope.map(str::to_owned));
        }
        match scope {
            Some("appearance") => self.reset_theme_overrides(),
            Some("bar") => {
                let mut g = self
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                g.shell_config.bar = kylver_services::BarConfig::default();
                g.shell_config.bar.layout = Some(default_bar_layout());
                Ok(())
            }
            Some("launcher") => {
                let mut g = self
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                g.shell_config.launcher = kylver_services::LauncherConfig::default();
                Ok(())
            }
            Some("notifications") => {
                let mut g = self
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                g.shell_config.notifications = kylver_services::NotificationsConfig::default();
                Ok(())
            }
            Some("keybinds") => self.reset_all_keybinds(),
            None => {
                self.reset_theme_overrides()?;
                let mut g = self
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                g.shell_config = ShellConfig::default();
                g.shell_config.bar.layout = Some(default_bar_layout());
                g.keybinds = KeybindOverrides::default();
                Ok(())
            }
            Some(other) => Err(format!("Unknown reset scope `{other}`")),
        }
    }

    fn focus_settings_window(&self) -> Result<(), String> {
        Ok(())
    }

    fn resolve_font_families(
        &self,
        sans: Option<&str>,
        mono: Option<&str>,
    ) -> Option<(String, String)> {
        Some((
            sans.unwrap_or(kylver_kit::DEFAULT_UI_FONT_FAMILY)
                .to_owned(),
            mono.unwrap_or(kylver_kit::DEFAULT_MONO_FONT_FAMILY)
                .to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_theme_file_on_edit_copies_system_theme_without_clobbering_user_override() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let sys_themes = tmp.path().join("usr/share/kylver/themes");
        let user_themes = tmp.path().join("config/kylver/themes");
        fs::create_dir_all(&sys_themes).expect("create sys themes dir");

        let sys_theme = sys_themes.join("everforest.toml");
        let original = "preset = \"kylver-dark\"\n[surface]\naccent = \"#a7c080\"\n";
        fs::write(&sys_theme, original).expect("write system theme");

        // First edit of a system theme creates a user override copy in user_themes.
        let (dest, created) =
            copy_theme_file_on_edit(&sys_theme, &user_themes).expect("copy system theme");
        let expected_dest = user_themes.join("everforest.toml");
        assert_eq!(dest, expected_dest);
        assert!(created, "first edit must report created=true");
        assert_eq!(
            fs::read_to_string(&expected_dest).expect("read copied theme"),
            original
        );
        assert_eq!(
            fs::read_to_string(&sys_theme).expect("system theme remains untouched"),
            original
        );

        // User customizes their override; clicking edit on the system theme again must NEVER
        // overwrite their edits.
        let customized = "preset = \"kylver-dark\"\n[surface]\naccent = \"#83c092\"\n";
        fs::write(&expected_dest, customized).expect("customize user override");

        let (dest_again, created_again) =
            copy_theme_file_on_edit(&sys_theme, &user_themes).expect("re-edit system theme");
        assert_eq!(dest_again, expected_dest);
        assert!(
            !created_again,
            "existing user override must report created=false"
        );
        assert_eq!(
            fs::read_to_string(&expected_dest).expect("read preserved user override"),
            customized
        );
        assert_eq!(
            fs::read_to_string(&sys_theme).expect("system theme still untouched"),
            original
        );

        // Editing a file already inside user_themes returns it directly without copying.
        let (user_dest, user_created) =
            copy_theme_file_on_edit(&expected_dest, &user_themes).expect("edit user theme");
        assert_eq!(user_dest, expected_dest);
        assert!(!user_created);
    }

    #[test]
    fn copy_theme_file_on_edit_rejects_non_toml_paths() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let bad_file = tmp.path().join("README.md");
        fs::write(&bad_file, "hello").expect("write bad file");
        let user_themes = tmp.path().join("themes");

        let err = copy_theme_file_on_edit(&bad_file, &user_themes)
            .expect_err("non-.toml paths must be rejected");
        assert!(err.contains(".toml"));
    }

    #[test]
    fn parse_shell_extensions_payload_matches_shell_core_wire_contract() {
        let wire = serde_json::json!([
            {
                "id": "kylver.clock",
                "name": "Clock",
                "version": "1.2.0",
                "description": "Bar clock widget",
                "is_bar_widget": true,
                "source": "bundled",
                "dir_path": "/usr/share/kylver/extensions/kylver.clock",
                "entry_file": "init.luau",
                "enabled": true,
                "status": "active",
                "error_message": null,
                "error_traceback": null,
                "schema": [
                    {
                        "key": "format",
                        "label": "Format",
                        "type": "string",
                        "placeholder": "%H:%M"
                    }
                ],
                "values": {
                    "format": "%H:%M"
                }
            },
            {
                "id": "user.broken",
                "name": "Broken",
                "version": "0.1.0",
                "description": "Fails on load",
                "is_bar_widget": false,
                "source": "user",
                "dir_path": "/home/test/.config/kylver/extensions/user.broken",
                "entry_file": "main.luau",
                "enabled": true,
                "status": "error",
                "error_message": "syntax error",
                "error_traceback": "main.luau:3: expected '='",
                "schema": [],
                "values": {}
            },
            {
                "id": "kylver.perf",
                "name": "Perf",
                "version": "0.1.0",
                "description": "Performance overlay",
                "is_bar_widget": true,
                "source": "bundled",
                "dir_path": "/usr/share/kylver/extensions/kylver.perf",
                "entry_file": "init.luau",
                "enabled": false,
                "status": "disabled",
                "error_message": null,
                "error_traceback": null,
                "schema": [],
                "values": {}
            }
        ]);

        let parsed = parse_shell_extensions_payload(&wire, Path::new("/home/test/.config/kylver"))
            .expect("must parse shell-core list-extensions payload");
        assert_eq!(parsed.len(), 3);

        assert_eq!(parsed[0].id, "kylver.clock");
        assert_eq!(parsed[0].health, ExtensionHealth::Active);
        assert_eq!(parsed[0].settings_schema.len(), 1);
        assert_eq!(parsed[0].settings_schema[0].key, "format");
        assert_eq!(parsed[0].values["format"], "%H:%M");
        assert_eq!(
            parsed[0].bundled_dir.as_deref(),
            Some(Path::new("/usr/share/kylver/extensions/kylver.clock"))
        );
        assert_eq!(
            parsed[0].user_dir.as_deref(),
            Some(Path::new(
                "/home/test/.config/kylver/extensions/kylver.clock"
            ))
        );

        assert_eq!(parsed[1].id, "user.broken");
        assert_eq!(
            parsed[1].health,
            ExtensionHealth::Error("syntax error\n\nmain.luau:3: expected '='".to_owned())
        );
        assert!(parsed[1].bundled_dir.is_none());
        assert_eq!(
            parsed[1].user_dir.as_deref(),
            Some(Path::new(
                "/home/test/.config/kylver/extensions/user.broken"
            ))
        );
        assert_eq!(parsed[1].entry_file, "main.luau");

        assert_eq!(parsed[2].id, "kylver.perf");
        assert!(!parsed[2].enabled);
        assert_eq!(parsed[2].health, ExtensionHealth::Disabled);
    }

    #[test]
    fn live_settings_host_loads_layered_shell_config_and_saves_only_user_path() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let paths = ServicePaths::in_dir(tmp.path());
        let sys_cfg = tmp.path().join("system/shell.toml");
        let user_cfg = tmp.path().join("config/shell.toml");
        fs::create_dir_all(sys_cfg.parent().expect("sys parent")).expect("mkdir sys");
        fs::create_dir_all(user_cfg.parent().expect("user parent")).expect("mkdir user");

        let sys_raw = "[bar]\nfloating = true\n\n[idle]\nlock_secs = 600\n";
        fs::write(&sys_cfg, sys_raw).expect("write sys shell.toml");
        fs::write(&user_cfg, "[bar]\nposition = \"bottom\"\n").expect("write user shell.toml");

        let host = LiveSettingsHost::with_service_paths(
            paths,
            Some(tmp.path().join("config/keybinds.toml")),
            tmp.path().join("missing.sock"),
            None,
        );

        let loaded = host.shell_config();
        assert!(loaded.bar.floating);
        assert_eq!(loaded.idle.lock_secs, 600);
        assert_eq!(loaded.bar.position, kylver_services::BarPosition::Bottom);

        let mut updated = loaded;
        updated.bar.position = kylver_services::BarPosition::Right;
        host.save_shell_config(&updated)
            .expect("save_shell_config must succeed");

        assert_eq!(
            fs::read_to_string(&sys_cfg).expect("read sys shell.toml"),
            sys_raw
        );
        assert!(
            fs::read_to_string(&user_cfg)
                .expect("read user shell.toml")
                .contains("position = \"right\"")
        );
    }

    #[test]
    fn find_bundled_subdir_with_resolves_xdg_data_home_xdg_data_dirs_and_dev_fallbacks() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let home = tmp.path().join("home/alice");
        let data_home_ext = home.join(".local/share/kylver/extensions/kylver.clock");
        let xdg_hi = tmp.path().join("opt/hi/share");
        let xdg_lo = tmp.path().join("opt/lo/share");
        let hi_deco = xdg_hi.join("kylver/decorations/neon");
        let lo_deco = xdg_lo.join("kylver/decorations/neon");
        let cwd_repo = tmp.path().join("repo");
        let cwd_layout = cwd_repo.join("layouts/master");

        fs::create_dir_all(&data_home_ext).expect("mkdir data_home ext");
        fs::create_dir_all(&hi_deco).expect("mkdir hi deco");
        fs::create_dir_all(&lo_deco).expect("mkdir lo deco");
        fs::create_dir_all(&cwd_layout).expect("mkdir cwd layout");

        let env = XdgEnv {
            home: Some(home),
            xdg_data_dirs: Some(format!("{}:{}", xdg_hi.display(), xdg_lo.display())),
            cwd: Some(cwd_repo),
            ..XdgEnv::default()
        };

        // ~/.local/share/kylver/extensions wins over lower data dirs.
        assert_eq!(
            LiveSettingsHost::find_bundled_subdir_with(&env, None, "extensions", "kylver.clock"),
            data_home_ext
        );
        // Higher-priority $XDG_DATA_DIRS entry wins over lower entry.
        assert_eq!(
            LiveSettingsHost::find_bundled_subdir_with(&env, None, "decorations", "neon"),
            hi_deco
        );
        // Dev checkout fallback resolves when data dirs don't contain the layout.
        assert_eq!(
            LiveSettingsHost::find_bundled_subdir_with(&env, None, "layouts", "master"),
            cwd_layout
        );
    }

    #[test]
    fn default_bar_layout_matches_five_zone_bundled_bar_spec() {
        let layout = default_bar_layout();
        assert_eq!(layout.left, vec!["kylver.workspaces"]);
        assert_eq!(layout.center_begin, vec!["kylver.media"]);
        assert_eq!(layout.center, vec!["kylver.clock"]);
        assert_eq!(layout.center_end, vec!["kylver.indicators"]);
        assert_eq!(
            layout.right,
            vec![
                "kylver.tray",
                "kylver.keyboard-layout",
                "kylver.bluetooth",
                "kylver.audio",
                "kylver.network",
                "kylver.notifications",
                "kylver.power",
            ]
        );
        // Normalized layout must preserve exact membership with zero duplicates.
        assert_eq!(layout.clone().normalized(), layout);
    }
}
