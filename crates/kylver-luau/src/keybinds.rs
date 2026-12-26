// SPDX-License-Identifier: MIT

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
use crate::universal_copy_paste::UniversalCopyPastePolicy;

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
    /// Audio volume/mute, MPRIS2 media transport, and display/keyboard brightness keys.
    HardwareMedia,
    /// System utility modals, notifications, bar visibility, and keybind cheatsheet.
    SystemOverlays,
}

impl KeybindCategory {
    /// All keybind categories in canonical display order.
    pub const ALL: [Self; 5] = [
        Self::ShellApps,
        Self::WindowsLayout,
        Self::WorkspacesSession,
        Self::HardwareMedia,
        Self::SystemOverlays,
    ];

    /// Human-readable section title for this category.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ShellApps => "Shell & Apps",
            Self::WindowsLayout => "Windows & Layout",
            Self::WorkspacesSession => "Workspaces & Session",
            Self::HardwareMedia => "Hardware & Media",
            Self::SystemOverlays => "System & Overlays",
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
    /// Additional default alias chords bound in `workflows/keybinds/keybinds.luau`.
    pub default_aliases: &'static [&'static str],
    /// Whether this binding may fire while `ext-session-lock-v1` is active (subject to user
    /// `[lockscreen]` configuration in `keybinds.toml`).
    pub allow_when_locked: bool,
    /// Whether holding the key repeats this action continuously.
    pub repeatable: bool,
}

const fn window_key(
    id: &'static str,
    label: &'static str,
    default_chord: &'static str,
    description: &'static str,
) -> KeybindSpec {
    KeybindSpec {
        id,
        category: KeybindCategory::WindowsLayout,
        label,
        description,
        default_chord,
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    }
}

const fn resize_key(
    id: &'static str,
    label: &'static str,
    chord: &'static str,
    default_aliases: &'static [&'static str],
) -> KeybindSpec {
    KeybindSpec {
        repeatable: true,
        default_aliases,
        ..window_key(
            id,
            label,
            chord,
            "Resize the focused window or its tiled split.",
        )
    }
}

/// Canonical catalog of standard built-in keybinds exposed for declarative chord rebinding.
///
/// Each primary chord mirrors the bundled workflow across all layouts.
pub const BUILTIN_KEYBINDS: &[KeybindSpec] = &[
    // Shell & Apps
    KeybindSpec {
        id: "launcher_toggle",
        category: KeybindCategory::ShellApps,
        label: "Toggle Launcher",
        description: "Open or close the application launcher.",
        default_chord: "Mod+Space",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "terminal_open",
        category: KeybindCategory::ShellApps,
        label: "Open Terminal",
        description: "Launch the configured terminal emulator.",
        default_chord: "Mod+Return",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "settings_open",
        category: KeybindCategory::ShellApps,
        label: "Open Settings",
        description: "Open the Kylver Desktop Settings window.",
        default_chord: "Mod+Comma",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "wallpaper_picker",
        category: KeybindCategory::ShellApps,
        label: "Wallpaper Picker",
        description: "Open the wallpaper switcher modal.",
        default_chord: "Mod+Shift+W",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "wallpaper_next",
        category: KeybindCategory::ShellApps,
        label: "Next Wallpaper",
        description: "Cycle immediately to the next wallpaper.",
        default_chord: "Mod+Ctrl+Space",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "capture_screenshot",
        category: KeybindCategory::ShellApps,
        label: "Screenshot Overlay",
        description: "Open the interactive screenshot capture overlay.",
        default_chord: "Print",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "capture_screenshot_alt",
        category: KeybindCategory::ShellApps,
        label: "Screenshot Overlay (Secondary)",
        description: "Secondary shortcut for the screenshot capture overlay.",
        default_chord: "Mod+Shift+S",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "capture_record_toggle",
        category: KeybindCategory::ShellApps,
        label: "Toggle Recording",
        description: "Start or stop native screen recording.",
        default_chord: "Mod+Shift+R",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    // Windows & Layout
    KeybindSpec {
        id: "window_close",
        category: KeybindCategory::WindowsLayout,
        label: "Close Focused Window",
        description: "Request the focused window to close.",
        default_chord: "Mod+W",
        default_aliases: &["Mod+Q"],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "overview_toggle",
        category: KeybindCategory::WindowsLayout,
        label: "Toggle Overview",
        description: "Open or close the horizontal workspace window overview.",
        default_chord: "Mod+O",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "window_stash_toggle",
        category: KeybindCategory::WindowsLayout,
        label: "Stash Window",
        description: "Hide the focused window into the Stash (accessible via Overview).",
        default_chord: "Mod+S",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "window_toggle_float",
        category: KeybindCategory::WindowsLayout,
        label: "Toggle Floating",
        description: "Toggle floating mode for the focused window.",
        default_chord: "Mod+T",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "window_toggle_fullscreen",
        category: KeybindCategory::WindowsLayout,
        label: "Toggle Fullscreen",
        description: "Toggle fullscreen state for the focused window.",
        default_chord: "Mod+F",
        default_aliases: &["Mod+Shift+F"],
        allow_when_locked: false,
        repeatable: false,
    },
    window_key(
        "window_focus_left",
        "Focus Left",
        "Mod+Left",
        "Focus the window to the left.",
    ),
    window_key(
        "window_focus_right",
        "Focus Right",
        "Mod+Right",
        "Focus the window to the right.",
    ),
    window_key(
        "window_focus_up",
        "Focus Up",
        "Mod+Up",
        "Focus the window above.",
    ),
    window_key(
        "window_focus_down",
        "Focus Down",
        "Mod+Down",
        "Focus the window below.",
    ),
    KeybindSpec {
        default_aliases: &["Mod+Ctrl+H"],
        ..window_key(
            "window_move_left",
            "Move Left",
            "Mod+Shift+Left",
            "Move the tile or column left.",
        )
    },
    KeybindSpec {
        default_aliases: &["Mod+Ctrl+L"],
        ..window_key(
            "window_move_right",
            "Move Right",
            "Mod+Shift+Right",
            "Move the tile or column right.",
        )
    },
    KeybindSpec {
        default_aliases: &["Mod+Ctrl+K"],
        ..window_key(
            "window_move_up",
            "Move Up",
            "Mod+Shift+Up",
            "Move the tile up.",
        )
    },
    KeybindSpec {
        default_aliases: &["Mod+Ctrl+J"],
        ..window_key(
            "window_move_down",
            "Move Down",
            "Mod+Shift+Down",
            "Move the tile down.",
        )
    },
    resize_key(
        "window_resize_width_down",
        "Reduce Width",
        "Mod+Minus",
        &["Mod+Shift+H"],
    ),
    resize_key(
        "window_resize_width_up",
        "Increase Width",
        "Mod+Equal",
        &["Mod+Shift+L"],
    ),
    resize_key(
        "window_resize_height_down",
        "Reduce Height",
        "Mod+Shift+Minus",
        &["Mod+Shift+K"],
    ),
    resize_key(
        "window_resize_height_up",
        "Increase Height",
        "Mod+Shift+Equal",
        &["Mod+Shift+J"],
    ),
    resize_key(
        "window_resize_width_down_large",
        "Reduce Width (3×)",
        "Mod+Ctrl+Minus",
        &[],
    ),
    resize_key(
        "window_resize_width_up_large",
        "Increase Width (3×)",
        "Mod+Ctrl+Equal",
        &[],
    ),
    resize_key(
        "window_resize_height_down_large",
        "Reduce Height (3×)",
        "Mod+Ctrl+Shift+Minus",
        &[],
    ),
    resize_key(
        "window_resize_height_up_large",
        "Increase Height (3×)",
        "Mod+Ctrl+Shift+Equal",
        &[],
    ),
    KeybindSpec {
        id: "window_focus_next",
        category: KeybindCategory::WindowsLayout,
        label: "Focus Next Window",
        description: "Move keyboard focus to the next window.",
        default_chord: "Mod+BackSpace",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "window_focus_prev",
        category: KeybindCategory::WindowsLayout,
        label: "Focus Previous Window",
        description: "Move keyboard focus to the previous window.",
        default_chord: "Mod+Shift+BackSpace",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "window_swap_master",
        category: KeybindCategory::WindowsLayout,
        label: "Swap Master",
        description: "Promote or swap the focused window with the master slot.",
        default_chord: "Mod+Shift+Return",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "window_switch_float_tile",
        category: KeybindCategory::WindowsLayout,
        label: "Switch Floating / Tiling Focus",
        description: "Jump focus between floating and tiled windows.",
        default_chord: "Mod+Ctrl+V",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "workspace_cycle_layout",
        category: KeybindCategory::WindowsLayout,
        label: "Cycle Workspace Layout",
        description: "Switch the current workspace to the next layout.",
        default_chord: "Mod+L",
        default_aliases: &["XF86Display"],
        allow_when_locked: false,
        repeatable: false,
    },
    // Workspaces & Session
    KeybindSpec {
        id: "workspace_prev",
        category: KeybindCategory::WorkspacesSession,
        label: "Previous Workspace",
        description: "Switch back to the previously visited workspace.",
        default_chord: "Mod+Ctrl+Tab",
        default_aliases: &["Mod+Grave"],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "workspace_up",
        category: KeybindCategory::WorkspacesSession,
        label: "Workspace Up",
        description: "Switch to the previous workspace in order.",
        default_chord: "Mod+Shift+Tab",
        default_aliases: &["Mod+Prior", "Mod+Page_Up", "Mod+U"],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "workspace_down",
        category: KeybindCategory::WorkspacesSession,
        label: "Workspace Down",
        description: "Switch to the next workspace in order.",
        default_chord: "Mod+Tab",
        default_aliases: &["Mod+Next", "Mod+Page_Down", "Mod+I"],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "session_lock",
        category: KeybindCategory::WorkspacesSession,
        label: "Lock Session",
        description: "Lock the active Kylver desktop session.",
        default_chord: "Mod+Escape",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "session_lock_hw",
        category: KeybindCategory::WorkspacesSession,
        label: "Lock Session (Hardware Key)",
        description: "Lock the active Kylver desktop session via the hardware screensaver key.",
        default_chord: "XF86ScreenSaver",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "session_quit",
        category: KeybindCategory::WorkspacesSession,
        label: "Quit Session",
        description: "Exit the Kylver compositor session.",
        default_chord: "Mod+Shift+E",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    // Hardware & Media
    KeybindSpec {
        id: "audio_volume_up",
        category: KeybindCategory::HardwareMedia,
        label: "Volume Up",
        description: "Increase default audio output volume.",
        default_chord: "XF86AudioRaiseVolume",
        default_aliases: &[],
        allow_when_locked: true,
        repeatable: true,
    },
    KeybindSpec {
        id: "audio_volume_down",
        category: KeybindCategory::HardwareMedia,
        label: "Volume Down",
        description: "Decrease default audio output volume.",
        default_chord: "XF86AudioLowerVolume",
        default_aliases: &[],
        allow_when_locked: true,
        repeatable: true,
    },
    KeybindSpec {
        id: "audio_mute_toggle",
        category: KeybindCategory::HardwareMedia,
        label: "Toggle Output Mute",
        description: "Mute or unmute the default audio output sink.",
        default_chord: "XF86AudioMute",
        default_aliases: &[],
        allow_when_locked: true,
        repeatable: false,
    },
    KeybindSpec {
        id: "audio_mic_mute_toggle",
        category: KeybindCategory::HardwareMedia,
        label: "Toggle Microphone Mute",
        description: "Mute or unmute the default microphone input source.",
        default_chord: "XF86AudioMicMute",
        default_aliases: &[],
        allow_when_locked: true,
        repeatable: false,
    },
    KeybindSpec {
        id: "media_play_pause",
        category: KeybindCategory::HardwareMedia,
        label: "Media Play / Pause",
        description: "Toggle playback on the active MPRIS2 media player.",
        default_chord: "XF86AudioPlay",
        default_aliases: &[],
        allow_when_locked: true,
        repeatable: false,
    },
    KeybindSpec {
        id: "media_pause",
        category: KeybindCategory::HardwareMedia,
        label: "Media Pause",
        description: "Pause playback on the active MPRIS2 media player.",
        default_chord: "XF86AudioPause",
        default_aliases: &[],
        allow_when_locked: true,
        repeatable: false,
    },
    KeybindSpec {
        id: "media_next",
        category: KeybindCategory::HardwareMedia,
        label: "Next Track",
        description: "Skip to the next track on the active MPRIS2 media player.",
        default_chord: "XF86AudioNext",
        default_aliases: &[],
        allow_when_locked: true,
        repeatable: false,
    },
    KeybindSpec {
        id: "media_prev",
        category: KeybindCategory::HardwareMedia,
        label: "Previous Track",
        description: "Return to the previous track on the active MPRIS2 media player.",
        default_chord: "XF86AudioPrev",
        default_aliases: &[],
        allow_when_locked: true,
        repeatable: false,
    },
    KeybindSpec {
        id: "brightness_up",
        category: KeybindCategory::HardwareMedia,
        label: "Brightness Up",
        description: "Increase display backlight brightness.",
        default_chord: "XF86MonBrightnessUp",
        default_aliases: &[],
        allow_when_locked: true,
        repeatable: true,
    },
    KeybindSpec {
        id: "brightness_down",
        category: KeybindCategory::HardwareMedia,
        label: "Brightness Down",
        description: "Decrease display backlight brightness.",
        default_chord: "XF86MonBrightnessDown",
        default_aliases: &[],
        allow_when_locked: true,
        repeatable: true,
    },
    KeybindSpec {
        id: "kbd_brightness_up",
        category: KeybindCategory::HardwareMedia,
        label: "Keyboard Brightness Up",
        description: "Increase keyboard LED backlight brightness.",
        default_chord: "XF86KbdBrightnessUp",
        default_aliases: &[],
        allow_when_locked: true,
        repeatable: true,
    },
    KeybindSpec {
        id: "kbd_brightness_down",
        category: KeybindCategory::HardwareMedia,
        label: "Keyboard Brightness Down",
        description: "Decrease keyboard LED backlight brightness.",
        default_chord: "XF86KbdBrightnessDown",
        default_aliases: &[],
        allow_when_locked: true,
        repeatable: true,
    },
    // System & Overlays
    KeybindSpec {
        id: "clipboard_open",
        category: KeybindCategory::SystemOverlays,
        label: "Clipboard History",
        description: "Open the clipboard history picker modal.",
        default_chord: "Mod+Shift+V",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "emoji_picker",
        category: KeybindCategory::SystemOverlays,
        label: "Emoji Picker",
        description: "Open the emoji picker modal.",
        default_chord: "Mod+Period",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "theme_picker",
        category: KeybindCategory::SystemOverlays,
        label: "Theme Picker",
        description: "Open the theme preset switcher modal.",
        default_chord: "Mod+Shift+T",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "notifications_dnd_toggle",
        category: KeybindCategory::SystemOverlays,
        label: "Toggle Do Not Disturb",
        description: "Mute or unmute desktop notification popups.",
        default_chord: "Mod+Shift+N",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "notifications_dismiss",
        category: KeybindCategory::SystemOverlays,
        label: "Dismiss Notification",
        description: "Dismiss the most recent active notification toast.",
        default_chord: "Mod+Ctrl+N",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "power_menu",
        category: KeybindCategory::SystemOverlays,
        label: "Power Menu",
        description: "Open the unified session power and logout menu.",
        default_chord: "Mod+Shift+P",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "bar_toggle",
        category: KeybindCategory::SystemOverlays,
        label: "Toggle Status Bar",
        description: "Show or hide the desktop status bar.",
        default_chord: "Mod+Shift+B",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "keybinds_cheatsheet",
        category: KeybindCategory::SystemOverlays,
        label: "Keybindings Cheatsheet",
        description: "Open the searchable keyboard shortcuts cheatsheet modal.",
        default_chord: "Mod+Slash",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "hdr_popover_toggle",
        category: KeybindCategory::SystemOverlays,
        label: "Toggle Live HDR Controls",
        description: "Open or close the live per-window and display HDR controls popover.",
        default_chord: "Mod+H",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
    KeybindSpec {
        id: "hdr_output_toggle",
        category: KeybindCategory::SystemOverlays,
        label: "Toggle Display HDR",
        description: "Toggle binary HDR mode on the focused display output.",
        default_chord: "Mod+Ctrl+Shift+H",
        default_aliases: &[],
        allow_when_locked: false,
        repeatable: false,
    },
];

/// Looks up a built-in [`KeybindSpec`] by canonical action ID.
#[must_use]
pub fn builtin_keybind_by_id(id: &str) -> Option<&'static KeybindSpec> {
    BUILTIN_KEYBINDS.iter().find(|spec| spec.id == id)
}

/// User policy controlling which hardware keybind groups remain active while `ext-session-lock-v1`
/// is engaged (`[lockscreen]` in `~/.config/kylver/keybinds.toml`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LockscreenKeybindPolicy {
    /// Permit audio volume and mute keys while locked (default: `true`).
    pub allow_audio_keys: bool,
    /// Permit MPRIS2 media transport keys while locked (default: `true`).
    pub allow_media_keys: bool,
    /// Permit display and keyboard brightness keys while locked (default: `true`).
    pub allow_brightness_keys: bool,
}

impl Default for LockscreenKeybindPolicy {
    fn default() -> Self {
        Self {
            allow_audio_keys: true,
            allow_media_keys: true,
            allow_brightness_keys: true,
        }
    }
}

impl LockscreenKeybindPolicy {
    /// Returns `true` when all lock-screen keybind policy flags match their defaults.
    #[must_use]
    pub const fn is_default(&self) -> bool {
        self.allow_audio_keys && self.allow_media_keys && self.allow_brightness_keys
    }

    #[must_use]
    pub const fn allowed_count(&self) -> usize {
        self.allow_audio_keys as usize
            + self.allow_media_keys as usize
            + self.allow_brightness_keys as usize
    }
}

/// Sparse declarative keybind chord overrides loaded from `~/.config/kylver/keybinds.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeybindOverrides {
    /// Optional override for the incremental window resize step in logical pixels (`16..=160`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resize_step_px: Option<i32>,
    /// Lock-screen hardware keybind allowlist policy (`[lockscreen]`).
    #[serde(default, skip_serializing_if = "LockscreenKeybindPolicy::is_default")]
    pub lockscreen: LockscreenKeybindPolicy,
    #[serde(default, skip_serializing_if = "UniversalCopyPastePolicy::is_default")]
    pub universal_copy_paste: UniversalCopyPastePolicy,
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
        self.universal_copy_paste = self.universal_copy_paste.normalized();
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

    /// Returns `true` when no resize step override, lockscreen override, or chord overrides are
    /// present.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.resize_step_px.is_none()
            && self.lockscreen.is_default()
            && self.universal_copy_paste.is_default()
            && self.bindings.is_empty()
    }

    #[must_use]
    pub fn valid_override<'a>(&'a self, action_id: &str) -> Option<&'a str> {
        let raw = self.bindings.get(action_id.trim())?;
        let trimmed = raw.trim();
        (!trimmed.is_empty() && validate_chord(trimmed).is_ok()).then_some(trimmed)
    }

    /// Returns the effective chord string for `action_id`: the trimmed user override when present
    /// and valid under [`validate_chord`], or `default_chord` otherwise.
    #[must_use]
    pub fn effective_chord<'a>(&'a self, action_id: &str, default_chord: &'a str) -> &'a str {
        self.valid_override(action_id).unwrap_or(default_chord)
    }

    #[must_use]
    pub fn active_aliases<'a>(&'a self, spec: &'a KeybindSpec) -> &'a [&'a str] {
        if self.valid_override(spec.id).is_some() {
            &[]
        } else {
            spec.default_aliases
        }
    }

    #[must_use]
    pub fn effective_chords<'a>(&'a self, spec: &'a KeybindSpec) -> Vec<&'a str> {
        if let Some(override_chord) = self.valid_override(spec.id) {
            return vec![override_chord];
        }
        let mut chords = Vec::with_capacity(1 + spec.default_aliases.len());
        chords.push(spec.default_chord);
        chords.extend_from_slice(spec.default_aliases);
        chords
    }

    #[must_use]
    pub fn is_spec_overridden(&self, spec: &KeybindSpec) -> bool {
        let Some(override_chord) = self.valid_override(spec.id) else {
            return false;
        };
        if !spec.default_aliases.is_empty() {
            return true;
        }
        match (
            validate_chord(spec.default_chord),
            validate_chord(override_chord),
        ) {
            (Ok(default_kc), Ok(active_kc)) => default_kc != active_kc,
            _ => override_chord != spec.default_chord,
        }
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
        "xf86audioraisevolume" => "XF86AudioRaiseVolume".to_owned(),
        "xf86audiolowervolume" => "XF86AudioLowerVolume".to_owned(),
        "xf86audiomute" => "XF86AudioMute".to_owned(),
        "xf86audiomicmute" => "XF86AudioMicMute".to_owned(),
        "xf86audioplay" => "XF86AudioPlay".to_owned(),
        "xf86audiopause" => "XF86AudioPause".to_owned(),
        "xf86audionext" => "XF86AudioNext".to_owned(),
        "xf86audioprev" => "XF86AudioPrev".to_owned(),
        "xf86audiostop" => "XF86AudioStop".to_owned(),
        "xf86monbrightnessup" => "XF86MonBrightnessUp".to_owned(),
        "xf86monbrightnessdown" => "XF86MonBrightnessDown".to_owned(),
        "xf86kbdbrightnessup" => "XF86KbdBrightnessUp".to_owned(),
        "xf86kbdbrightnessdown" => "XF86KbdBrightnessDown".to_owned(),
        "xf86screensaver" => "XF86ScreenSaver".to_owned(),
        "xf86display" => "XF86Display".to_owned(),
        "xf86sleep" => "XF86Sleep".to_owned(),
        "xf86poweroff" => "XF86PowerOff".to_owned(),
        other if is_function_key(other) || other.len() == 1 => other.to_ascii_uppercase(),
        other => other.to_owned(),
    }
}

fn is_function_key(name: &str) -> bool {
    name.strip_prefix('f')
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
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
        record_spec_chords(&mut by_chord, spec, overrides);
    }

    by_chord
        .into_iter()
        .filter(|(_, ids)| ids.len() > 1)
        .map(|(chord, ids)| (format_key_chord(&chord), ids))
        .collect()
}

fn record_spec_chords(
    by_chord: &mut BTreeMap<KeyChord, Vec<String>>,
    spec: &KeybindSpec,
    overrides: &KeybindOverrides,
) {
    for chord_str in overrides.effective_chords(spec) {
        let Ok(parsed) = validate_chord(chord_str) else {
            continue;
        };
        let ids = by_chord.entry(parsed).or_default();
        if !ids.iter().any(|existing| existing == spec.id) {
            ids.push(spec.id.to_owned());
        }
    }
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
            let parsed = validate_chord(spec.default_chord)
                .unwrap_or_else(|err| panic!("invalid default chord for {}: {err}", spec.id));
            assert_eq!(
                format_key_chord(&parsed),
                spec.default_chord,
                "default chord for {} must use canonical formatting",
                spec.id
            );
            for alias in spec.default_aliases {
                let parsed_alias = validate_chord(alias).unwrap_or_else(|err| {
                    panic!("invalid default alias `{alias}` for {}: {err}", spec.id)
                });
                assert_eq!(
                    format_key_chord(&parsed_alias),
                    *alias,
                    "default alias `{alias}` for {} must use canonical formatting",
                    spec.id
                );
                assert_ne!(
                    parsed_alias, parsed,
                    "default alias `{alias}` duplicates primary chord for {}",
                    spec.id
                );
            }
            assert_eq!(builtin_keybind_by_id(spec.id), Some(spec));
        }
        // Every category in KeybindCategory::ALL must have at least one built-in keybind.
        for category in KeybindCategory::ALL {
            assert!(
                BUILTIN_KEYBINDS
                    .iter()
                    .any(|spec| spec.category == category),
                "category {category:?} has no built-in keybind entries"
            );
        }
        // Verify conflict resolution: window_switch_float_tile moved to Mod+Ctrl+V, clipboard_open owns Mod+Shift+V.
        assert_eq!(
            builtin_keybind_by_id("window_switch_float_tile").map(|s| s.default_chord),
            Some("Mod+Ctrl+V")
        );
        assert_eq!(
            builtin_keybind_by_id("clipboard_open").map(|s| s.default_chord),
            Some("Mod+Shift+V")
        );
        let default_conflicts = detect_conflicts(BUILTIN_KEYBINDS, &KeybindOverrides::default());
        assert!(
            default_conflicts.is_empty(),
            "built-in default keybinds must not conflict: {default_conflicts:?}"
        );
    }

    #[test]
    fn xf86_key_chords_parse_and_format_round_trip() {
        let canonical_keys = [
            (
                "XF86AudioRaiseVolume",
                &["VolumeUp", "xf86audioraisevolume"][..],
            ),
            (
                "XF86AudioLowerVolume",
                &["VolumeDown", "xf86audiolowervolume"][..],
            ),
            ("XF86AudioMute", &["Mute", "xf86audiomute"][..]),
            ("XF86AudioMicMute", &["MicMute", "xf86audiomicmute"][..]),
            ("XF86AudioPlay", &["xf86audioplay"][..]),
            ("XF86AudioPause", &["xf86audiopause"][..]),
            ("XF86AudioNext", &["xf86audionext"][..]),
            ("XF86AudioPrev", &["xf86audioprev"][..]),
            ("XF86AudioStop", &["xf86audiostop"][..]),
            ("XF86MonBrightnessUp", &["xf86monbrightnessup"][..]),
            ("XF86MonBrightnessDown", &["xf86monbrightnessdown"][..]),
            ("XF86KbdBrightnessUp", &["xf86kbdbrightnessup"][..]),
            ("XF86KbdBrightnessDown", &["xf86kbdbrightnessdown"][..]),
            ("XF86ScreenSaver", &["xf86screensaver"][..]),
            ("XF86Sleep", &["xf86sleep"][..]),
            ("XF86PowerOff", &["xf86poweroff"][..]),
        ];

        for (canonical, aliases) in canonical_keys {
            let parsed = validate_chord(canonical)
                .unwrap_or_else(|err| panic!("failed to parse `{canonical}`: {err}"));
            assert_eq!(format_key_chord(&parsed), canonical);
            for alias in aliases {
                let parsed_alias = validate_chord(alias)
                    .unwrap_or_else(|err| panic!("failed to parse alias `{alias}`: {err}"));
                assert_eq!(parsed_alias, parsed);
                assert_eq!(format_key_chord(&parsed_alias), canonical);
            }
        }
    }

    #[test]
    fn lockscreen_policy_defaults_and_toml_round_trip() {
        let default_overrides = KeybindOverrides::default();
        assert!(default_overrides.is_empty());
        assert_eq!(
            (
                default_overrides.lockscreen.allow_audio_keys,
                default_overrides.lockscreen.allow_media_keys,
                default_overrides.lockscreen.allow_brightness_keys,
            ),
            (true, true, true)
        );

        let parsed = KeybindOverrides::from_toml_str(
            r#"
[lockscreen]
allow_media_keys = false
"#,
        )
        .expect("parse partial [lockscreen] table");
        assert!(!parsed.is_empty());
        assert_eq!(
            (
                parsed.lockscreen.allow_audio_keys,
                parsed.lockscreen.allow_media_keys,
                parsed.lockscreen.allow_brightness_keys,
            ),
            (true, false, true)
        );

        let serialized = parsed.to_toml_string_pretty().expect("serialize");
        let reparsed = KeybindOverrides::from_toml_str(&serialized).expect("reparse");
        assert_eq!(reparsed, parsed);
    }

    #[test]
    fn universal_copy_paste_defaults_and_toml_round_trip() {
        let default_overrides = KeybindOverrides::default();
        assert!(default_overrides.universal_copy_paste.is_default());
        assert!(!default_overrides.universal_copy_paste.enabled);

        let parsed = KeybindOverrides::from_toml_str(
            r#"
[universal_copy_paste]
enabled = true
terminals = [{ mode = "exact", value = "my-term" }]
exclusions = [{ mode = "glob", value = "vm-*" }]
"#,
        )
        .expect("parse [universal_copy_paste]");
        let policy = &parsed.universal_copy_paste;
        assert_eq!(
            (
                parsed.is_empty(),
                policy.enabled,
                policy.terminals.len(),
                policy.exclusions.len()
            ),
            (false, true, 1, 1)
        );

        let serialized = parsed.to_toml_string_pretty().expect("serialize");
        let reparsed = KeybindOverrides::from_toml_str(&serialized).expect("reparse");
        assert_eq!(reparsed, parsed);
    }

    #[test]
    fn keybind_overrides_atomic_round_trip_and_normalization() {
        let mut overrides = KeybindOverrides {
            resize_step_px: Some(500),
            lockscreen: LockscreenKeybindPolicy::default(),
            universal_copy_paste: UniversalCopyPastePolicy::default(),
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
            lockscreen: LockscreenKeybindPolicy::default(),
            universal_copy_paste: UniversalCopyPastePolicy::default(),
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

    #[test]
    fn explicit_default_chord_disables_aliases_and_tracks_conflicts() {
        let window_close = builtin_keybind_by_id("window_close").expect("window_close");
        let cheatsheet = builtin_keybind_by_id("keybinds_cheatsheet").expect("keybinds_cheatsheet");

        let default_overrides = KeybindOverrides::default();
        assert!(!default_overrides.is_spec_overridden(window_close));
        assert_eq!(default_overrides.active_aliases(window_close), &["Mod+Q"]);
        assert_eq!(
            default_overrides.effective_chords(window_close),
            vec!["Mod+W", "Mod+Q"]
        );

        let alias_collision = KeybindOverrides {
            bindings: BTreeMap::from([("launcher_toggle".to_owned(), "Mod+Q".to_owned())]),
            ..KeybindOverrides::default()
        };
        let conflicts = detect_conflicts(BUILTIN_KEYBINDS, &alias_collision);
        assert_eq!(
            conflicts.get("Mod+Q"),
            Some(&vec![
                "launcher_toggle".to_owned(),
                "window_close".to_owned()
            ])
        );

        let explicit_default = KeybindOverrides {
            bindings: BTreeMap::from([
                ("window_close".to_owned(), "Mod+W".to_owned()),
                ("launcher_toggle".to_owned(), "Mod+Q".to_owned()),
                ("keybinds_cheatsheet".to_owned(), "Mod+Slash".to_owned()),
            ]),
            ..KeybindOverrides::default()
        };
        assert!(explicit_default.is_spec_overridden(window_close));
        assert!(explicit_default.active_aliases(window_close).is_empty());
        assert_eq!(
            explicit_default.effective_chords(window_close),
            vec!["Mod+W"]
        );
        assert!(!explicit_default.is_spec_overridden(cheatsheet));
        assert!(detect_conflicts(BUILTIN_KEYBINDS, &explicit_default).is_empty());
    }
}
