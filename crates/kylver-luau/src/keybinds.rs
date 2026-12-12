//! Declarative keybind chord overrides (`~/.config/kylver/keybinds.toml`), validation, conflict
//! detection, and canonical built-in keybind catalog matching `workflows/keybinds/keybinds.luau`.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use kylver_core::KeyChord;
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::error::LuauError;

/// Default window resize step in logical pixels when not overridden in `keybinds.toml`.
pub const DEFAULT_RESIZE_STEP_PX: i32 = 64;
/// Minimum allowed window resize step in logical pixels.
pub const MIN_RESIZE_STEP_PX: i32 = 16;
/// Maximum allowed window resize step in logical pixels.
pub const MAX_RESIZE_STEP_PX: i32 = 160;

/// Settings UI grouping category for standard declarative keybind actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeybindCategory {
    /// Desktop shell surfaces, launcher, wallpaper, capture, and core apps.
    ShellApps,
    /// Window lifecycle, overview, floating/fullscreen, focus, and tiling controls.
    WindowsLayout,
    /// Workspace switching and session exit.
    WorkspacesSession,
}

impl KeybindCategory {
    /// All keybind categories in canonical display order.
    pub const ALL: [Self; 3] = [
        Self::ShellApps,
        Self::WindowsLayout,
        Self::WorkspacesSession,
    ];

    /// Human-readable section title for this category.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ShellApps => "Shell & Apps",
            Self::WindowsLayout => "Windows & Layout",
            Self::WorkspacesSession => "Workspaces & Session",
        }
    }
}

/// Metadata descriptor for a canonical built-in declarative keybind action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeybindSpec {
    /// Stable action identifier passed to `kylver.chord(id, default_chord)` in `keybinds.luau`.
    pub id: &'static str,
    /// Settings UI grouping category.
    pub category: KeybindCategory,
    /// Short human-readable title shown in Settings.
    pub label: &'static str,
    /// Concise secondary description of the action.
    pub description: &'static str,
    /// Default key chord string matching `workflows/keybinds/keybinds.luau`.
    pub default_chord: &'static str,
}

/// Canonical catalog of standard built-in keybinds exposed for declarative chord rebinding.
///
/// Every `id` and `default_chord` mirrors the corresponding `kylver.chord("<id>", "<default>")`
/// registration in `workflows/keybinds/keybinds.luau`.
pub const BUILTIN_KEYBINDS: &[KeybindSpec] = &[
    // Shell & Apps
    KeybindSpec {
        id: "launcher_toggle",
        category: KeybindCategory::ShellApps,
        label: "Toggle Launcher",
        description: "Open or close the application launcher.",
        default_chord: "Mod+Space",
    },
    KeybindSpec {
        id: "terminal_open",
        category: KeybindCategory::ShellApps,
        label: "Open Terminal",
        description: "Launch the configured terminal emulator.",
        default_chord: "Mod+Return",
    },
    KeybindSpec {
        id: "settings_open",
        category: KeybindCategory::ShellApps,
        label: "Open Settings",
        description: "Open the Kylver Desktop Settings window.",
        default_chord: "Mod+Comma",
    },
    KeybindSpec {
        id: "wallpaper_picker",
        category: KeybindCategory::ShellApps,
        label: "Wallpaper Picker",
        description: "Open the wallpaper switcher modal.",
        default_chord: "Mod+Shift+W",
    },
    KeybindSpec {
        id: "wallpaper_next",
        category: KeybindCategory::ShellApps,
        label: "Next Wallpaper",
        description: "Cycle immediately to the next wallpaper.",
        default_chord: "Mod+Ctrl+Space",
    },
    KeybindSpec {
        id: "capture_screenshot",
        category: KeybindCategory::ShellApps,
        label: "Screenshot Overlay",
        description: "Open the interactive screenshot capture overlay.",
        default_chord: "Print",
    },
    KeybindSpec {
        id: "capture_screenshot_alt",
        category: KeybindCategory::ShellApps,
        label: "Screenshot Overlay (Alt)",
        description: "Secondary shortcut for the screenshot capture overlay.",
        default_chord: "Mod+Shift+S",
    },
    KeybindSpec {
        id: "capture_record_toggle",
        category: KeybindCategory::ShellApps,
        label: "Toggle Recording",
        description: "Start or stop native screen recording.",
        default_chord: "Mod+Shift+R",
    },
    // Windows & Layout
    KeybindSpec {
        id: "window_close",
        category: KeybindCategory::WindowsLayout,
        label: "Close Focused Window",
        description: "Request the focused window to close.",
        default_chord: "Mod+W",
    },
    KeybindSpec {
        id: "overview_toggle",
        category: KeybindCategory::WindowsLayout,
        label: "Toggle Overview",
        description: "Open or close the horizontal workspace window overview.",
        default_chord: "Mod+O",
    },
    KeybindSpec {
        id: "window_toggle_float",
        category: KeybindCategory::WindowsLayout,
        label: "Toggle Floating",
        description: "Toggle floating mode (or maximize column on scroll layout).",
        default_chord: "Mod+F",
    },
    KeybindSpec {
        id: "window_toggle_fullscreen",
        category: KeybindCategory::WindowsLayout,
        label: "Toggle Fullscreen",
        description: "Toggle fullscreen state for the focused window.",
        default_chord: "Mod+Shift+F",
    },
    KeybindSpec {
        id: "window_focus_next",
        category: KeybindCategory::WindowsLayout,
        label: "Focus Next Window",
        description: "Move keyboard focus to the next window.",
        default_chord: "Mod+Tab",
    },
    KeybindSpec {
        id: "window_focus_prev",
        category: KeybindCategory::WindowsLayout,
        label: "Focus Previous Window",
        description: "Move keyboard focus to the previous window.",
        default_chord: "Mod+Shift+Tab",
    },
    KeybindSpec {
        id: "window_swap_master",
        category: KeybindCategory::WindowsLayout,
        label: "Swap Master",
        description: "Promote or swap the focused window with the master slot.",
        default_chord: "Mod+Shift+Return",
    },
    KeybindSpec {
        id: "window_switch_float_tile",
        category: KeybindCategory::WindowsLayout,
        label: "Switch Floating / Tiling Focus",
        description: "Jump focus between floating and tiled windows.",
        default_chord: "Mod+Shift+V",
    },
    // Workspaces & Session
    KeybindSpec {
        id: "workspace_prev",
        category: KeybindCategory::WorkspacesSession,
        label: "Previous Workspace",
        description: "Switch back to the previously visited workspace.",
        default_chord: "Mod+Grave",
    },
    KeybindSpec {
        id: "workspace_up",
        category: KeybindCategory::WorkspacesSession,
        label: "Workspace Up",
        description: "Switch to the previous workspace in order.",
        default_chord: "Mod+Prior",
    },
    KeybindSpec {
        id: "workspace_down",
        category: KeybindCategory::WorkspacesSession,
        label: "Workspace Down",
        description: "Switch to the next workspace in order.",
        default_chord: "Mod+Next",
    },
    KeybindSpec {
        id: "session_lock",
        category: KeybindCategory::WorkspacesSession,
        label: "Lock Session",
        description: "Lock the active Kylver desktop session.",
        default_chord: "Mod+Escape",
    },
    KeybindSpec {
        id: "session_quit",
        category: KeybindCategory::WorkspacesSession,
        label: "Quit Session",
        description: "Exit the Kylver compositor session.",
        default_chord: "Mod+Shift+E",
    },
];

/// Looks up a built-in [`KeybindSpec`] by canonical action ID.
#[must_use]
pub fn builtin_keybind_by_id(id: &str) -> Option<&'static KeybindSpec> {
    BUILTIN_KEYBINDS.iter().find(|spec| spec.id == id)
}

/// Sparse declarative keybind chord overrides loaded from `~/.config/kylver/keybinds.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeybindOverrides {
    /// Optional override for the incremental window resize step in logical pixels (`16..=160`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resize_step_px: Option<i32>,
    /// Map of canonical action ID (e.g. `"launcher_toggle"`) to overridden chord string
    /// (e.g. `"Mod+D"`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bindings: BTreeMap<String, String>,
}

impl KeybindOverrides {
    /// Resolves the default user path (`$XDG_CONFIG_HOME/kylver/keybinds.toml` or
    /// `~/.config/kylver/keybinds.toml`).
    #[must_use]
    pub fn default_path() -> Option<PathBuf> {
        default_keybinds_path()
    }

    /// Parses [`KeybindOverrides`] from a TOML string and normalizes fields.
    ///
    /// # Errors
    /// Returns [`LuauError::KeybindsParse`] if the TOML syntax or types are invalid.
    pub fn from_toml_str(raw: &str) -> Result<Self, LuauError> {
        let parsed: Self = toml::from_str(raw).map_err(|source| LuauError::KeybindsParse {
            path: PathBuf::from("<inline>"),
            source,
        })?;
        Ok(parsed.normalized())
    }

    /// Serializes these overrides to pretty-printed TOML with a trailing newline.
    ///
    /// # Errors
    /// Returns [`LuauError::KeybindsSerialize`] if TOML serialization fails.
    pub fn to_toml_string_pretty(&self) -> Result<String, LuauError> {
        let mut text = toml::to_string_pretty(self)?;
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        Ok(text)
    }

    /// Loads `keybinds.toml` from `path`, returning `Ok(KeybindOverrides::default())` when the
    /// file does not exist yet.
    ///
    /// # Errors
    /// Returns [`LuauError::Io`] or [`LuauError::KeybindsParse`] if reading or parsing an
    /// existing file fails.
    pub fn load_from_path(path: &Path) -> Result<Self, LuauError> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path).map_err(|source| LuauError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let parsed: Self = toml::from_str(&raw).map_err(|source| LuauError::KeybindsParse {
            path: path.to_path_buf(),
            source,
        })?;
        Ok(parsed.normalized())
    }

    /// Loads `keybinds.toml` from [`default_keybinds_path`], falling back to defaults if absent
    /// or malformed.
    #[must_use]
    pub fn load_default() -> Self {
        let Some(path) = default_keybinds_path() else {
            return Self::default();
        };
        match Self::load_from_path(&path) {
            Ok(overrides) => overrides,
            Err(err) => {
                warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to load kylver keybinds.toml; falling back to defaults"
                );
                Self::default()
            }
        }
    }

    /// Persists a normalized copy of `self` atomically to `path` via a unique sibling temporary
    /// file + `sync_all` + POSIX rename so live watchers never see partial writes.
    ///
    /// # Errors
    /// Returns [`LuauError::KeybindsSerialize`] or [`LuauError::Io`] if serialization or atomic
    /// disk persistence fails.
    pub fn save_atomic(&self, path: &Path) -> Result<(), LuauError> {
        let normalized = self.clone().normalized();
        let text = normalized.to_toml_string_pretty()?;
        write_file_atomic(path, text.as_bytes())
    }

    /// Returns a normalized copy with `resize_step_px` clamped into `16..=160` and all
    /// `bindings` keys/values trimmed (dropping empty keys or values).
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.resize_step_px = self
            .resize_step_px
            .map(|px| px.clamp(MIN_RESIZE_STEP_PX, MAX_RESIZE_STEP_PX));
        let mut cleaned = BTreeMap::new();
        for (raw_id, raw_chord) in self.bindings {
            let id = raw_id.trim();
            let chord = raw_chord.trim();
            if !id.is_empty() && !chord.is_empty() {
                cleaned.insert(id.to_owned(), chord.to_owned());
            }
        }
        self.bindings = cleaned;
        self
    }

    /// Returns `true` when no resize step override and no chord overrides are present.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.resize_step_px.is_none() && self.bindings.is_empty()
    }

    /// Returns the effective chord string for `action_id`: the trimmed user override when present
    /// and valid under [`validate_chord`], or `default_chord` otherwise.
    #[must_use]
    pub fn effective_chord<'a>(&'a self, action_id: &str, default_chord: &'a str) -> &'a str {
        if let Some(raw) = self.bindings.get(action_id.trim()) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && validate_chord(trimmed).is_ok() {
                return trimmed;
            }
        }
        default_chord
    }
}

/// Resolves the default user `keybinds.toml` path (`$XDG_CONFIG_HOME/kylver/keybinds.toml` or
/// `~/.config/kylver/keybinds.toml`).
#[must_use]
pub fn default_keybinds_path() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("kylver/keybinds.toml"));
    }
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(home).join(".config/kylver/keybinds.toml"))
}

/// Validates and parses a keybind chord string via [`KeyChord::parse`].
///
/// # Errors
/// Returns [`LuauError::InvalidKeyChord`] if `chord` is empty, omits a key name, or contains
/// malformed tokens.
pub fn validate_chord(chord: &str) -> Result<KeyChord, LuauError> {
    let trimmed = chord.trim();
    if trimmed.is_empty() {
        return Err(LuauError::InvalidKeyChord {
            chord: chord.to_owned(),
            message: "key chord must not be empty".to_owned(),
        });
    }
    KeyChord::parse(trimmed).map_err(|message| LuauError::InvalidKeyChord {
        chord: chord.to_owned(),
        message,
    })
}

/// Formats a normalized [`KeyChord`] into a deterministic human-readable canonical string
/// (e.g. `"Mod+Shift+W"`, `"Print"`).
#[must_use]
pub fn format_key_chord(chord: &KeyChord) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(4);
    if chord.modifiers.mod_key {
        parts.push("Mod".to_owned());
    }
    if chord.modifiers.ctrl {
        parts.push("Ctrl".to_owned());
    }
    if chord.modifiers.shift {
        parts.push("Shift".to_owned());
    }
    parts.push(format_key_name(&chord.key));
    parts.join("+")
}

fn format_key_name(canonical: &str) -> String {
    match canonical {
        "return" => "Return".to_owned(),
        "escape" => "Escape".to_owned(),
        "space" => "Space".to_owned(),
        "tab" => "Tab".to_owned(),
        "backspace" => "BackSpace".to_owned(),
        "delete" => "Delete".to_owned(),
        "insert" => "Insert".to_owned(),
        "print" => "Print".to_owned(),
        "pause" => "Pause".to_owned(),
        "menu" => "Menu".to_owned(),
        "comma" => "Comma".to_owned(),
        "period" => "Period".to_owned(),
        "semicolon" => "Semicolon".to_owned(),
        "apostrophe" => "Apostrophe".to_owned(),
        "slash" => "Slash".to_owned(),
        "backslash" => "Backslash".to_owned(),
        "grave" => "Grave".to_owned(),
        "prior" => "Prior".to_owned(),
        "next" => "Next".to_owned(),
        "page_up" => "Page_Up".to_owned(),
        "page_down" => "Page_Down".to_owned(),
        "left" => "Left".to_owned(),
        "right" => "Right".to_owned(),
        "up" => "Up".to_owned(),
        "down" => "Down".to_owned(),
        "minus" => "Minus".to_owned(),
        "equal" => "Equal".to_owned(),
        "bracketleft" => "BracketLeft".to_owned(),
        "bracketright" => "BracketRight".to_owned(),
        "home" => "Home".to_owned(),
        "end" => "End".to_owned(),
        "xf86screensaver" => "XF86ScreenSaver".to_owned(),
        other
            if other.starts_with('f')
                && other.len() >= 2
                && other[1..].bytes().all(|b| b.is_ascii_digit()) =>
        {
            other.to_ascii_uppercase()
        }
        other if other.len() == 1 => other.to_ascii_uppercase(),
        other => other.to_owned(),
    }
}

/// Detects colliding effective chords across `catalog` when `overrides` are applied.
///
/// Chords are compared after canonical [`KeyChord::parse`] normalization (so `"Mod+Enter"` and
/// `"Mod+Return"` or `"mod+d"` and `"Mod+D"` are detected as collisions). Returns a map from the
/// canonical formatted chord string to the list of colliding action IDs (only chords bound to 2 or
/// more actions are included).
#[must_use]
pub fn detect_conflicts(
    catalog: &[KeybindSpec],
    overrides: &KeybindOverrides,
) -> BTreeMap<String, Vec<String>> {
    let mut by_chord: BTreeMap<KeyChord, Vec<String>> = BTreeMap::new();
    for spec in catalog {
        let chord_str = overrides.effective_chord(spec.id, spec.default_chord);
        if let Ok(parsed) = validate_chord(chord_str) {
            by_chord.entry(parsed).or_default().push(spec.id.to_owned());
        }
    }

    let mut conflicts = BTreeMap::new();
    for (chord, ids) in by_chord {
        if ids.len() > 1 {
            conflicts.insert(format_key_chord(&chord), ids);
        }
    }
    conflicts
}

fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), LuauError> {
    static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| LuauError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("keybinds.toml");
    let pid = std::process::id();
    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_file_name(format!(".{file_name}.{pid}.{seq}.tmp"));

    let write_res = (|| -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(source) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(LuauError::Io {
            path: tmp_path,
            source,
        });
    }

    if let Err(source) = fs::rename(&tmp_path, path) {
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
    use super::*;

    #[test]
    fn builtin_catalog_has_unique_valid_default_chords() {
        assert!(!BUILTIN_KEYBINDS.is_empty());
        for spec in BUILTIN_KEYBINDS {
            validate_chord(spec.default_chord)
                .unwrap_or_else(|err| panic!("invalid default chord for {}: {err}", spec.id));
            assert_eq!(builtin_keybind_by_id(spec.id), Some(spec));
        }
        let default_conflicts = detect_conflicts(BUILTIN_KEYBINDS, &KeybindOverrides::default());
        assert!(
            default_conflicts.is_empty(),
            "built-in default keybinds must not conflict: {default_conflicts:?}"
        );
    }

    #[test]
    fn keybind_overrides_atomic_round_trip_and_normalization() {
        let mut overrides = KeybindOverrides {
            resize_step_px: Some(500),
            bindings: BTreeMap::from([
                ("  launcher_toggle ".to_owned(), " Mod+D ".to_owned()),
                ("window_close".to_owned(), "Mod+Q".to_owned()),
                ("blank_chord".to_owned(), "   ".to_owned()),
                ("   ".to_owned(), "Mod+Z".to_owned()),
            ]),
        };
        overrides = overrides.normalized();
        assert_eq!(overrides.resize_step_px, Some(MAX_RESIZE_STEP_PX));
        assert_eq!(overrides.bindings.len(), 2);
        assert_eq!(
            overrides
                .bindings
                .get("launcher_toggle")
                .map(String::as_str),
            Some("Mod+D")
        );

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("kylver/keybinds.toml");
        assert_eq!(
            KeybindOverrides::load_from_path(&path).expect("missing file returns default"),
            KeybindOverrides::default()
        );

        overrides.save_atomic(&path).expect("save atomic");
        let reloaded = KeybindOverrides::load_from_path(&path).expect("reload");
        assert_eq!(reloaded, overrides);
        assert_eq!(
            reloaded.effective_chord("launcher_toggle", "Mod+Space"),
            "Mod+D"
        );
        assert_eq!(
            reloaded.effective_chord("overview_toggle", "Mod+O"),
            "Mod+O"
        );
    }

    #[test]
    fn validates_chords_and_detects_canonical_conflicts() {
        assert!(validate_chord("Mod+D").is_ok());
        assert!(validate_chord("Print").is_ok());
        assert!(validate_chord("").is_err());
        assert!(validate_chord("Mod+").is_err());
        assert!(validate_chord("Mod+Shift").is_err());
        assert!(validate_chord("Mod+A+B").is_err());

        // Rebinding launcher_toggle to "mod+enter" collides canonically with terminal_open ("Mod+Return").
        let overrides = KeybindOverrides {
            resize_step_px: None,
            bindings: BTreeMap::from([("launcher_toggle".to_owned(), "mod+enter".to_owned())]),
        };
        let conflicts = detect_conflicts(BUILTIN_KEYBINDS, &overrides);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(
            conflicts.get("Mod+Return"),
            Some(&vec![
                "launcher_toggle".to_owned(),
                "terminal_open".to_owned()
            ])
        );
    }
}
