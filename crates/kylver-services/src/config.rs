//! Kylver shell configuration (`~/.config/kylver/shell.toml`) with atomic persistence and safe
//! defaults.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub use kylver_core::{
    DEFAULT_WORKSPACE_COUNT, LidCloseAction, MAX_WORKSPACE_COUNT, MIN_WORKSPACE_COUNT,
    PowerButtonAction, clamp_workspace_count,
};
use kylver_tokens::{XdgEnv, kylver_data_file_candidates};
use serde::{Deserialize, Serialize};

use crate::ServiceError;
use crate::idle::{DEFAULT_LOCK_SECS, DEFAULT_SCREENSAVER_SECS};
use crate::notifications::NotificationsConfig;

/// Immutable distribution-level default shell configuration path.
pub const SYSTEM_SHELL_CONFIG_PATH: &str = "/usr/share/kylver/shell.toml";

/// Default maximum number of recent files displayed in the launcher.
pub const DEFAULT_MAX_RECENT: usize = 8;
/// Upper bound on recent files shown in the launcher.
pub const MAX_RECENT_LIMIT: usize = 50;
/// Minimum allowed bar height scale multiplier.
pub const MIN_BAR_HEIGHT_SCALE: f32 = 0.5;
/// Maximum allowed bar height scale multiplier.
pub const MAX_BAR_HEIGHT_SCALE: f32 = 2.0;
/// Default horizontal floating bar margin in logical pixels.
pub const DEFAULT_FLOATING_MARGIN_X: f32 = 10.0;
/// Default vertical floating bar margin in logical pixels.
pub const DEFAULT_FLOATING_MARGIN_Y: f32 = 8.0;
/// Maximum allowed floating bar margin in logical pixels.
pub const MAX_FLOATING_MARGIN: f32 = 64.0;
/// Default custom launcher top inset in logical pixels.
pub const DEFAULT_LAUNCHER_TOP_INSET_PX: f32 = 36.0;
/// Maximum allowed custom launcher top inset in logical pixels.
pub const MAX_LAUNCHER_TOP_INSET_PX: f32 = 240.0;
/// Default launcher backdrop dim percentage (`0..=100`).
pub const DEFAULT_LAUNCHER_BACKDROP_DIM: u8 = 36;
/// Maximum launcher backdrop dim percentage (`0..=100`).
pub const MAX_LAUNCHER_BACKDROP_DIM: u8 = 100;
/// Default expanded overlay scrollbar width on hover in logical pixels.
pub const DEFAULT_SCROLLBAR_HOVER_WIDTH: u32 = 8;
/// Minimum allowed expanded overlay scrollbar width in logical pixels.
pub const MIN_SCROLLBAR_HOVER_WIDTH: u32 = 6;
/// Maximum allowed expanded overlay scrollbar width in logical pixels.
pub const MAX_SCROLLBAR_HOVER_WIDTH: u32 = 24;
/// Maximum configurable idle timeout in seconds (24 hours).
pub const MAX_IDLE_TIMEOUT_SECS: u64 = 86_400;
/// Default dimmed screen brightness percentage during idle dimming (`1..=100`).
pub const DEFAULT_IDLE_DIM_PERCENT: u32 = 20;
/// Minimum allowed idle dim brightness percentage (`1..=100`).
pub const MIN_IDLE_DIM_PERCENT: u32 = 1;
/// Maximum allowed idle dim brightness percentage (`1..=100`).
pub const MAX_IDLE_DIM_PERCENT: u32 = 100;
/// Default DPMS output power-off timeout in seconds (`0` disables).
pub const DEFAULT_DPMS_SECS: u64 = 300;
/// Default automatic system suspend timeout in seconds (`0` disables).
pub const DEFAULT_SUSPEND_SECS: u64 = 0;
/// Default battery charge threshold percentage (`50..=100`).
pub const DEFAULT_POWER_CHARGE_LIMIT_PCT: u8 = 80;
/// Minimum allowed battery charge threshold percentage (`50..=100`).
pub const MIN_POWER_CHARGE_LIMIT_PCT: u8 = 50;
/// Maximum allowed battery charge threshold percentage (`50..=100`).
pub const MAX_POWER_CHARGE_LIMIT_PCT: u8 = 100;

/// `[general]` section of `~/.config/kylver/shell.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    /// Optional user-preferred text editor command (e.g. `"zed"`, `"nvim"`, `"code --wait"`).
    /// Blank strings normalize to `None` so editor resolution falls back to `$VISUAL`, `$EDITOR`,
    /// common GUI editors on `$PATH`, and finally `xdg-open`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor: Option<String>,
}

impl GeneralConfig {
    /// Returns a normalized copy with leading/trailing whitespace trimmed and blank editor
    /// strings collapsed to `None`.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.editor = self
            .editor
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        self
    }
}

/// Screen edge where the shell bar is anchored (`bar.position`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BarPosition {
    /// Docked along the top screen edge.
    #[default]
    Top,
    /// Docked along the bottom screen edge.
    Bottom,
    /// Docked along the left screen edge.
    Left,
    /// Docked along the right screen edge.
    Right,
}

/// Alias for [`BarPosition`] matching screen-edge terminology.
pub type BarEdge = BarPosition;

impl BarPosition {
    /// Returns `true` when the bar runs vertically along the left or right edge.
    #[must_use]
    pub const fn is_vertical(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    /// Returns `true` when the bar runs horizontally along the top or bottom edge.
    #[must_use]
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }
}

/// Visual backdrop mode for the shell bar (`bar.background`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BarBackgroundMode {
    /// Solid opaque surface fill.
    #[default]
    Opaque,
    /// Translucent frosted-glass backdrop.
    Glassy,
    /// Fully transparent bar background (only widgets/pills carry chrome).
    #[serde(alias = "none")]
    Transparent,
}

/// Monitor targeting mode for the shell status bar (`bar.display_mode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BarDisplayMode {
    /// Display the status bar on every connected monitor (default).
    #[default]
    All,
    /// Display the status bar only on the primary monitor.
    Primary,
    /// Display the status bar only on the specific output connector configured in
    /// [`BarConfig::display_output`], falling back to the primary monitor when unset or
    /// disconnected.
    Output,
}

impl BarDisplayMode {
    /// Returns the canonical kebab-case config/wire representation (`"all"`, `"primary"`, or
    /// `"output"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Primary => "primary",
            Self::Output => "output",
        }
    }
}

/// Named 5-zone bar layout slot (`[bar.layout]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BarZone {
    /// Leading edge zone (`left`).
    Left,
    /// Center-adjacent leading zone (`center_begin`).
    #[serde(alias = "center_begin")]
    CenterBegin,
    /// Primary center zone (`center`).
    Center,
    /// Center-adjacent trailing zone (`center_end`).
    #[serde(alias = "center_end")]
    CenterEnd,
    /// Trailing edge zone (`right`).
    Right,
}

impl BarZone {
    /// All five bar layout zones in canonical display order.
    pub const ALL: [Self; 5] = [
        Self::Left,
        Self::CenterBegin,
        Self::Center,
        Self::CenterEnd,
        Self::Right,
    ];

    /// Stable TOML/config key for this zone (`"left"`, `"center_begin"`, `"center"`,
    /// `"center_end"`, `"right"`).
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::CenterBegin => "center_begin",
            Self::Center => "center",
            Self::CenterEnd => "center_end",
            Self::Right => "right",
        }
    }

    /// Human-readable display label for this zone.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Left => "Left",
            Self::CenterBegin => "Center Begin",
            Self::Center => "Center",
            Self::CenterEnd => "Center End",
            Self::Right => "Right",
        }
    }

    /// Parses a zone key in snake_case or kebab-case (case-insensitive).
    #[must_use]
    pub fn from_key(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "left" => Some(Self::Left),
            "center_begin" | "center-begin" => Some(Self::CenterBegin),
            "center" => Some(Self::Center),
            "center_end" | "center-end" => Some(Self::CenterEnd),
            "right" => Some(Self::Right),
            _ => None,
        }
    }
}

/// Explicit 5-zone widget ordering for `[bar.layout]`.
///
/// When [`BarConfig::layout`] is `None`, the shell resolves bundled `kylver.*` bar widgets using
/// [`BarLayoutConfig::default_bundled`] while preserving any user-installed or non-bundled custom
/// bar extensions in their manifest-declared sections.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BarLayoutConfig {
    /// Widget extension IDs placed in the left zone.
    pub left: Vec<String>,
    /// Widget extension IDs placed immediately before the center zone.
    #[serde(alias = "center-begin")]
    pub center_begin: Vec<String>,
    /// Widget extension IDs placed in the center zone.
    pub center: Vec<String>,
    /// Widget extension IDs placed immediately after the center zone.
    #[serde(alias = "center-end")]
    pub center_end: Vec<String>,
    /// Widget extension IDs placed in the right zone.
    pub right: Vec<String>,
}

impl BarLayoutConfig {
    /// Returns the canonical 11-widget, 5-zone default bundled bar layout used when
    /// [`BarConfig::layout`] is `None`.
    #[must_use]
    pub fn default_bundled() -> Self {
        Self {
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

    /// Returns the ordered slice of widget IDs assigned to `zone`.
    #[must_use]
    pub fn zone(&self, zone: BarZone) -> &[String] {
        match zone {
            BarZone::Left => &self.left,
            BarZone::CenterBegin => &self.center_begin,
            BarZone::Center => &self.center,
            BarZone::CenterEnd => &self.center_end,
            BarZone::Right => &self.right,
        }
    }

    /// Returns a mutable reference to the ordered widget ID list for `zone`.
    pub fn zone_mut(&mut self, zone: BarZone) -> &mut Vec<String> {
        match zone {
            BarZone::Left => &mut self.left,
            BarZone::CenterBegin => &mut self.center_begin,
            BarZone::Center => &mut self.center,
            BarZone::CenterEnd => &mut self.center_end,
            BarZone::Right => &mut self.right,
        }
    }

    /// Returns the [`BarZone`] currently containing `widget_id`, if any.
    #[must_use]
    pub fn contains(&self, widget_id: &str) -> Option<BarZone> {
        let needle = widget_id.trim();
        if needle.is_empty() {
            return None;
        }
        BarZone::ALL
            .into_iter()
            .find(|&zone| self.zone(zone).iter().any(|id| id == needle))
    }

    /// Appends `widget_id` to `zone` if it is non-empty and not already present in any zone.
    ///
    /// Returns `true` when the widget was added, or `false` if blank or already placed.
    pub fn add_to_zone(&mut self, zone: BarZone, widget_id: impl Into<String>) -> bool {
        let id = widget_id.into().trim().to_owned();
        if id.is_empty() || self.contains(&id).is_some() {
            return false;
        }
        self.zone_mut(zone).push(id);
        true
    }

    /// Removes `widget_id` from `zone`, returning `true` if an entry was removed.
    pub fn remove_from_zone(&mut self, zone: BarZone, widget_id: &str) -> bool {
        let needle = widget_id.trim();
        let list = self.zone_mut(zone);
        let before = list.len();
        list.retain(|id| id != needle);
        list.len() != before
    }

    /// Shifts `widget_id` inside `zone` by `delta` positions (negative moves earlier, positive
    /// moves later), clamping to the zone's bounds. Returns `true` if its position changed.
    pub fn move_in_zone(&mut self, zone: BarZone, widget_id: &str, delta: isize) -> bool {
        if delta == 0 {
            return false;
        }
        let needle = widget_id.trim();
        let list = self.zone_mut(zone);
        let Some(idx) = list.iter().position(|id| id == needle) else {
            return false;
        };
        let max_idx = list.len().saturating_sub(1);
        let target = idx.saturating_add_signed(delta).min(max_idx);
        if target == idx {
            return false;
        }
        let item = list.remove(idx);
        list.insert(target, item);
        true
    }

    /// Moves an existing `widget_id` from its current zone to the end of `target`.
    ///
    /// Returns `true` if `widget_id` was present in a different zone and moved, or `false` if it
    /// is absent or already in `target`.
    pub fn move_to_zone(&mut self, widget_id: &str, target: BarZone) -> bool {
        let needle = widget_id.trim();
        let Some(current) = self.contains(needle) else {
            return false;
        };
        if current == target {
            return false;
        }
        let id = needle.to_owned();
        self.remove_from_zone(current, &id);
        self.zone_mut(target).push(id);
        true
    }

    /// Moves an existing `widget_id` to `target_zone` at insertion slot `target_slot` (`0..=len`
    /// in the target zone's pre-move ordering, clamped to bounds).
    ///
    /// - Within the same zone, dropping on the item's own slot (`source_idx`) or the immediately
    ///   following slot (`source_idx + 1`) is a no-op returning `false`; dropping at a later slot
    ///   adjusts cleanly for removing the source entry.
    /// - Across different zones (including empty target zones), removes `widget_id` from its
    ///   source zone and inserts it at `target_slot.min(target_len)` in `target_zone`.
    /// - Returns `false` if `widget_id` is blank or not currently placed in any zone.
    pub fn move_to_zone_at(
        &mut self,
        widget_id: &str,
        target_zone: BarZone,
        target_slot: usize,
    ) -> bool {
        let needle = widget_id.trim();
        if needle.is_empty() {
            return false;
        }
        let Some(source_zone) = self.contains(needle) else {
            return false;
        };
        if source_zone == target_zone {
            let list = self.zone_mut(source_zone);
            let Some(source_idx) = list.iter().position(|id| id == needle) else {
                return false;
            };
            let clamped_slot = target_slot.min(list.len());
            if clamped_slot == source_idx || clamped_slot == source_idx + 1 {
                return false;
            }
            let insert_idx = if clamped_slot > source_idx {
                clamped_slot - 1
            } else {
                clamped_slot
            };
            let item = list.remove(source_idx);
            list.insert(insert_idx, item);
            true
        } else {
            let id = needle.to_owned();
            if !self.remove_from_zone(source_zone, &id) {
                return false;
            }
            let list = self.zone_mut(target_zone);
            let insert_idx = target_slot.min(list.len());
            list.insert(insert_idx, id);
            true
        }
    }

    /// Returns a normalized copy with whitespace trimmed, empty IDs dropped, and duplicate widget
    /// IDs deduplicated across all five zones in [`BarZone::ALL`] order.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        let mut seen = HashSet::new();
        for zone in BarZone::ALL {
            let list = self.zone_mut(zone);
            let mut cleaned = Vec::with_capacity(list.len());
            for raw in list.drain(..) {
                let id = raw.trim().to_owned();
                if !id.is_empty() && seen.insert(id.clone()) {
                    cleaned.push(id);
                }
            }
            *list = cleaned;
        }
        self
    }
}

/// Launcher presentation layout (`launcher.layout`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LauncherLayout {
    /// Two-column Start Menu layout (menu/apps + pinned grid).
    #[default]
    #[serde(alias = "start_menu", alias = "startmenu")]
    StartMenu,
    /// Wide single-column command-palette layout.
    Omacast,
}

/// Presentation style for pinned items inside the launcher (`launcher.pinned_layout`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PinnedLayout {
    /// Compact grid of pinned tiles.
    #[default]
    Tiles,
    /// Single-column vertical list rows.
    List,
}

/// `[bar]` section of `~/.config/kylver/shell.toml`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BarConfig {
    /// Screen edge where the bar is anchored.
    pub position: BarPosition,
    /// Visual backdrop rendering mode.
    pub background: BarBackgroundMode,
    /// Whether the bar floats inset from the screen edges instead of spanning edge-to-edge.
    pub floating: bool,
    /// Horizontal outer inset when `floating == true` (`0.0..=64.0`, default `10.0`).
    pub floating_margin_x: f32,
    /// Vertical outer inset when `floating == true` (`0.0..=64.0`, default `8.0`).
    pub floating_margin_y: f32,
    /// Whether to display the center clock widget.
    pub show_clock: bool,
    /// Whether to display the focused window title in the bar.
    pub show_window_title: bool,
    /// Scale multiplier applied to the semantic token `space.bar_height` (`0.5..=2.0`).
    pub bar_height_scale: f32,
    /// Whether pointer clicks pass through the bar region while a fullscreen window is active.
    pub fullscreen_passthrough: bool,
    /// Whether bar layout adapts automatically around display cutouts/notches.
    pub display_cutouts_enabled: bool,
    /// Which monitor(s) display the status bar (`"all"`, `"primary"`, or `"output"`).
    pub display_mode: BarDisplayMode,
    /// Specific output connector name used when [`Self::display_mode`] is
    /// [`BarDisplayMode::Output`] (e.g. `"DP-1"`). Blank strings normalize to `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_output: Option<String>,
    /// Optional explicit 5-zone bar widget layout; when `None`, bar extensions use manifest
    /// default sections and priorities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<BarLayoutConfig>,
}

impl Default for BarConfig {
    fn default() -> Self {
        Self {
            position: BarPosition::Top,
            background: BarBackgroundMode::Opaque,
            floating: false,
            floating_margin_x: DEFAULT_FLOATING_MARGIN_X,
            floating_margin_y: DEFAULT_FLOATING_MARGIN_Y,
            show_clock: true,
            show_window_title: true,
            bar_height_scale: 1.0,
            fullscreen_passthrough: true,
            display_cutouts_enabled: true,
            display_mode: BarDisplayMode::All,
            display_output: None,
            layout: None,
        }
    }
}

impl BarConfig {
    /// Returns a normalized copy with numeric values clamped into safe finite bounds, optional
    /// target output trimmed, and optional layout widget IDs deduplicated.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.bar_height_scale = clamp_finite(
            self.bar_height_scale,
            1.0,
            MIN_BAR_HEIGHT_SCALE,
            MAX_BAR_HEIGHT_SCALE,
        );
        self.floating_margin_x = clamp_finite(
            self.floating_margin_x,
            DEFAULT_FLOATING_MARGIN_X,
            0.0,
            MAX_FLOATING_MARGIN,
        );
        self.floating_margin_y = clamp_finite(
            self.floating_margin_y,
            DEFAULT_FLOATING_MARGIN_Y,
            0.0,
            MAX_FLOATING_MARGIN,
        );
        self.display_output = self
            .display_output
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        self.layout = self.layout.map(BarLayoutConfig::normalized);
        self
    }
}

/// `[launcher]` section of `~/.config/kylver/shell.toml`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LauncherConfig {
    /// Visual layout mode for the launcher surface.
    pub layout: LauncherLayout,
    /// Presentation style for pinned items (`tiles` or `list`).
    pub pinned_layout: PinnedLayout,
    /// Maximum number of recent files included in the launcher.
    pub max_recent: usize,
    /// Whether open compositor windows are surfaced in launcher search and views.
    pub show_open_windows: bool,
    /// Whether the launcher automatically computes its top inset from the active bar height.
    pub top_inset_auto: bool,
    /// Custom top inset in logical pixels when `top_inset_auto == false` (`0.0..=240.0`).
    pub top_inset_px: f32,
    /// Backdrop dimming percentage behind the launcher overlay (`0..=100`, default `36`).
    pub backdrop_dim: u8,
    /// Whether inline calculator evaluation is enabled in launcher search (default `true`).
    pub enable_calculator: bool,
    /// Whether the `>` command runner mode is enabled in the launcher (default `true`).
    pub enable_command_runner: bool,
    /// Whether destructive session/power actions (`Logout`, `Reboot`, `Shutdown`) prompt for
    /// confirmation before executing (default `true`).
    pub confirm_power_actions: bool,
}

impl Default for LauncherConfig {
    fn default() -> Self {
        Self {
            layout: LauncherLayout::StartMenu,
            pinned_layout: PinnedLayout::Tiles,
            max_recent: DEFAULT_MAX_RECENT,
            show_open_windows: true,
            top_inset_auto: true,
            top_inset_px: DEFAULT_LAUNCHER_TOP_INSET_PX,
            backdrop_dim: DEFAULT_LAUNCHER_BACKDROP_DIM,
            enable_calculator: true,
            enable_command_runner: true,
            confirm_power_actions: true,
        }
    }
}

impl LauncherConfig {
    /// Returns a normalized copy with numeric bounds clamped safely.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.max_recent = self.max_recent.min(MAX_RECENT_LIMIT);
        self.top_inset_px = clamp_finite(
            self.top_inset_px,
            DEFAULT_LAUNCHER_TOP_INSET_PX,
            0.0,
            MAX_LAUNCHER_TOP_INSET_PX,
        );
        self.backdrop_dim = self.backdrop_dim.min(MAX_LAUNCHER_BACKDROP_DIM);
        self
    }
}

/// `[scrollbars]` section of `~/.config/kylver/shell.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScrollbarsConfig {
    /// Whether overlay scrollbars expand smoothly on pointer hover.
    pub expand_on_hover: bool,
    /// Expanded scrollbar width in logical pixels (`6..=24`, default `8`).
    pub hover_width: u32,
}

impl Default for ScrollbarsConfig {
    fn default() -> Self {
        Self {
            expand_on_hover: true,
            hover_width: DEFAULT_SCROLLBAR_HOVER_WIDTH,
        }
    }
}

impl ScrollbarsConfig {
    /// Returns a normalized copy with `hover_width` clamped into `6..=24`.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.hover_width = self
            .hover_width
            .clamp(MIN_SCROLLBAR_HOVER_WIDTH, MAX_SCROLLBAR_HOVER_WIDTH);
        self
    }
}

/// `[idle]` section of `~/.config/kylver/shell.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IdleConfig {
    /// Screensaver/dim timeout in seconds (`0` disables, clamped `0..=86400`; accepts `dim_secs`
    /// alias).
    #[serde(alias = "dim_secs")]
    pub screensaver_secs: u64,
    /// Target screen brightness percentage during idle dimming (`1..=100`, default `20`).
    pub dim_percent: u32,
    /// Display power-off (DPMS) timeout in seconds (`0` disables, clamped `0..=86400`, default
    /// `300`; accepts `dpms_off_secs` alias).
    #[serde(alias = "dpms_off_secs")]
    pub dpms_secs: u64,
    /// Screen lock timeout in seconds (`0` disables, clamped `0..=86400`, default `300`).
    pub lock_secs: u64,
    /// Automatic system suspend timeout in seconds (`0` disables, clamped `0..=86400`, default
    /// `0`).
    pub suspend_secs: u64,
    /// Restrict automatic idle suspend to battery power only (default `true`).
    pub suspend_on_battery_only: bool,
}

impl Default for IdleConfig {
    fn default() -> Self {
        Self {
            screensaver_secs: DEFAULT_SCREENSAVER_SECS,
            dim_percent: DEFAULT_IDLE_DIM_PERCENT,
            dpms_secs: DEFAULT_DPMS_SECS,
            lock_secs: DEFAULT_LOCK_SECS,
            suspend_secs: DEFAULT_SUSPEND_SECS,
            suspend_on_battery_only: true,
        }
    }
}

impl IdleConfig {
    /// Returns the dim/screensaver stage timeout in seconds (`0` disables).
    #[must_use]
    pub const fn dim_secs(&self) -> u64 {
        self.screensaver_secs
    }

    /// Updates the dim/screensaver stage timeout in seconds (`0` disables).
    pub const fn set_dim_secs(&mut self, secs: u64) {
        self.screensaver_secs = secs;
    }

    /// Returns the legacy screensaver stage timeout in seconds (alias for [`Self::dim_secs`]).
    #[must_use]
    pub const fn screensaver_secs(&self) -> u64 {
        self.screensaver_secs
    }

    /// Returns the DPMS output power-off stage timeout in seconds (`0` disables).
    #[must_use]
    pub const fn dpms_off_secs(&self) -> u64 {
        self.dpms_secs
    }

    /// Updates the DPMS output power-off stage timeout in seconds (`0` disables).
    pub const fn set_dpms_off_secs(&mut self, secs: u64) {
        self.dpms_secs = secs;
    }

    /// Returns a normalized copy with timeouts clamped to `0..=86400` seconds and `dim_percent`
    /// clamped to `1..=100`.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.screensaver_secs = self.screensaver_secs.min(MAX_IDLE_TIMEOUT_SECS);
        self.dim_percent = self
            .dim_percent
            .clamp(MIN_IDLE_DIM_PERCENT, MAX_IDLE_DIM_PERCENT);
        self.dpms_secs = self.dpms_secs.min(MAX_IDLE_TIMEOUT_SECS);
        self.lock_secs = self.lock_secs.min(MAX_IDLE_TIMEOUT_SECS);
        self.suspend_secs = self.suspend_secs.min(MAX_IDLE_TIMEOUT_SECS);
        self
    }
}

/// Action triggered by a hardware power event (lid close or power button) under `[power]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PowerTriggerAction {
    /// Take no action.
    Nothing,
    /// Lock the active desktop session.
    Lock,
    /// Suspend the machine to RAM.
    Suspend,
    /// Hibernate the machine to disk.
    Hibernate,
    /// Shut down the machine cleanly.
    Shutdown,
    /// Prompt the user with the interactive power menu.
    #[default]
    Ask,
}

impl PowerTriggerAction {
    /// Returns the canonical kebab-case config/wire representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nothing => "nothing",
            Self::Lock => "lock",
            Self::Suspend => "suspend",
            Self::Hibernate => "hibernate",
            Self::Shutdown => "shutdown",
            Self::Ask => "ask",
        }
    }
}

/// `[power]` section of `~/.config/kylver/shell.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PowerPolicyConfig {
    /// Action triggered when the laptop lid closes on battery power (default
    /// [`PowerTriggerAction::Suspend`]).
    pub lid_close_battery: PowerTriggerAction,
    /// Action triggered when the laptop lid closes on AC power (default
    /// [`PowerTriggerAction::Lock`]).
    pub lid_close_ac: PowerTriggerAction,
    /// Action triggered when the hardware power button is pressed (default
    /// [`PowerTriggerAction::Ask`]).
    pub power_button: PowerTriggerAction,
    /// Whether battery charge threshold limiting is enabled (default `false`).
    pub charge_limit_enabled: bool,
    /// Battery charge threshold percentage (`50..=100`, default `80`).
    pub charge_limit_pct: u8,
}

impl Default for PowerPolicyConfig {
    fn default() -> Self {
        Self {
            lid_close_battery: PowerTriggerAction::Suspend,
            lid_close_ac: PowerTriggerAction::Lock,
            power_button: PowerTriggerAction::Ask,
            charge_limit_enabled: false,
            charge_limit_pct: DEFAULT_POWER_CHARGE_LIMIT_PCT,
        }
    }
}

impl PowerPolicyConfig {
    /// Returns a normalized copy with `charge_limit_pct` clamped into `50..=100`.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.charge_limit_pct = self
            .charge_limit_pct
            .clamp(MIN_POWER_CHARGE_LIMIT_PCT, MAX_POWER_CHARGE_LIMIT_PCT);
        self
    }
}

/// `[lock]` section of `~/.config/kylver/shell.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LockConfig {
    /// Optional explicit Linux-PAM service name override (defaults to `None`, which auto-resolves
    /// `kylver-lock` then `login`). Blank strings normalize to `None`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pam_service: Option<String>,
    /// Lock the session automatically before system suspend (`PrepareForSleep`, default `true`;
    /// accepts `lock_before_suspend` alias).
    #[serde(alias = "lock_before_suspend")]
    pub lock_on_sleep: bool,
    /// Lock the session immediately when returning from another Linux VT (default `false`).
    pub lock_on_vt_return: bool,
    /// Allow hardware media and brightness keys (`XF86Audio*`, `XF86MonBrightness*`) while locked
    /// (default `true`).
    pub allow_media_keys: bool,
    /// Allow `Ctrl+Alt+F1..F12` VT switching while locked (default `true`).
    pub allow_vt_switch_while_locked: bool,
    /// Show the clock widget on the built-in lock screen (default `true`).
    pub show_clock: bool,
    /// Show the MPRIS now-playing media widget on the built-in lock screen (default `true`;
    /// accepts `show_media` alias).
    #[serde(alias = "show_media")]
    pub show_media_widget: bool,
    /// Blur the desktop wallpaper behind the built-in lock screen (default `true`).
    pub blur_wallpaper: bool,
    /// Show suspend/reboot/shutdown action pills on the built-in lock screen (default `true`).
    pub show_power_pills: bool,
    /// Action triggered when a laptop lid is closed (default [`LidCloseAction::LockAndSuspend`]).
    pub lid_close_action: LidCloseAction,
    /// Action triggered when the hardware power button is pressed (default
    /// [`PowerButtonAction::ShowPowerMenu`]).
    pub power_button_action: PowerButtonAction,
}

/// Alias for [`LockConfig`] matching Component 09 lock-screen settings terminology.
pub type LockScreenConfig = LockConfig;

impl Default for LockConfig {
    fn default() -> Self {
        Self {
            pam_service: None,
            lock_on_sleep: true,
            lock_on_vt_return: false,
            allow_media_keys: true,
            allow_vt_switch_while_locked: true,
            show_clock: true,
            show_media_widget: true,
            blur_wallpaper: true,
            show_power_pills: true,
            lid_close_action: LidCloseAction::LockAndSuspend,
            power_button_action: PowerButtonAction::ShowPowerMenu,
        }
    }
}

impl LockConfig {
    /// Returns whether the lock screen shows the MPRIS media widget (alias for
    /// [`Self::show_media_widget`]).
    #[must_use]
    pub const fn show_media(&self) -> bool {
        self.show_media_widget
    }

    /// Returns whether the session locks automatically before suspend (alias for
    /// [`Self::lock_on_sleep`]).
    #[must_use]
    pub const fn lock_before_suspend(&self) -> bool {
        self.lock_on_sleep
    }

    /// Returns a normalized copy with `pam_service` trimmed and blank strings collapsed to `None`.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.pam_service = self
            .pam_service
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        self
    }
}

/// Feedback mode for terminal/system bell alerts (`audio.system_bell_mode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SystemBellMode {
    /// Play an audible system bell sound.
    #[default]
    Sound,
    /// Flash a visual bell indicator without audio.
    Visual,
    /// Trigger both audible and visual bell feedback.
    Both,
    /// Disable system bell feedback completely.
    Off,
}

impl SystemBellMode {
    /// Returns the canonical kebab-case config/wire representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sound => "sound",
            Self::Visual => "visual",
            Self::Both => "both",
            Self::Off => "off",
        }
    }
}

/// `[audio]` section of `~/.config/kylver/shell.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioPreferencesConfig {
    /// System bell feedback mode (default [`SystemBellMode::Sound`]).
    pub system_bell_mode: SystemBellMode,
}

impl AudioPreferencesConfig {
    /// Returns a normalized copy of audio preferences.
    #[must_use]
    pub const fn normalized(self) -> Self {
        self
    }
}

/// `[extensions]` section of `~/.config/kylver/shell.toml`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtensionsConfig {
    /// Extension IDs explicitly disabled by the user.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled: Vec<String>,
    /// Per-extension TOML setting overrides (`[extensions.settings."<ext-id>"]`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, toml::Table>,
}

impl ExtensionsConfig {
    /// Returns `true` if `id` is listed in [`Self::disabled`].
    #[must_use]
    pub fn is_disabled(&self, id: &str) -> bool {
        let needle = id.trim();
        !needle.is_empty() && self.disabled.iter().any(|entry| entry == needle)
    }

    /// Enables or disables `id`, maintaining a trimmed, deduplicated [`Self::disabled`] list.
    pub fn set_disabled(&mut self, id: &str, disabled: bool) {
        let needle = id.trim();
        if needle.is_empty() {
            return;
        }
        if disabled {
            if !self.disabled.iter().any(|entry| entry == needle) {
                self.disabled.push(needle.to_owned());
            }
        } else {
            self.disabled.retain(|entry| entry != needle);
        }
    }

    /// Returns the persisted TOML settings table for extension `id`, if any.
    #[must_use]
    pub fn extension_settings(&self, id: &str) -> Option<&toml::Table> {
        let needle = id.trim();
        if needle.is_empty() {
            return None;
        }
        self.settings.get(needle)
    }

    /// Returns the persisted settings for extension `id` converted into a JSON object
    /// (empty `{}` when no overrides are stored).
    #[must_use]
    pub fn extension_settings_json(&self, id: &str) -> serde_json::Value {
        let Some(table) = self.extension_settings(id) else {
            return serde_json::Value::Object(serde_json::Map::new());
        };
        toml_table_to_json(table)
    }

    /// Updates a single setting `key` for extension `id` from a JSON value.
    ///
    /// Passing [`serde_json::Value::Null`] removes `key` (cleaning up empty extension tables)
    /// because TOML cannot represent `null`. Non-finite numbers or empty `id`/`key` are ignored
    /// and return `false`.
    pub fn set_extension_setting(&mut self, id: &str, key: &str, val: serde_json::Value) -> bool {
        let ext_id = id.trim();
        let setting_key = key.trim();
        if ext_id.is_empty() || setting_key.is_empty() {
            return false;
        }
        if val.is_null() {
            let removed = if let Some(table) = self.settings.get_mut(ext_id) {
                let existed = table.remove(setting_key).is_some();
                if table.is_empty() {
                    self.settings.remove(ext_id);
                }
                existed
            } else {
                false
            };
            return removed;
        }
        let Some(toml_val) = json_to_toml_value(val) else {
            return false;
        };
        self.settings
            .entry(ext_id.to_owned())
            .or_default()
            .insert(setting_key.to_owned(), toml_val);
        true
    }

    /// Returns a normalized copy with `disabled` trimmed & deduplicated and empty extension
    /// setting tables pruned.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        let mut seen = HashSet::new();
        let mut cleaned = Vec::with_capacity(self.disabled.len());
        for raw in self.disabled.drain(..) {
            let id = raw.trim().to_owned();
            if !id.is_empty() && seen.insert(id.clone()) {
                cleaned.push(id);
            }
        }
        self.disabled = cleaned;

        let mut cleaned_settings = BTreeMap::new();
        for (raw_id, table) in self.settings {
            let id = raw_id.trim().to_owned();
            if !id.is_empty() && !table.is_empty() {
                cleaned_settings.insert(id, table);
            }
        }
        self.settings = cleaned_settings;
        self
    }
}

fn json_to_toml_value(val: serde_json::Value) -> Option<toml::Value> {
    match val {
        serde_json::Value::Null => None,
        serde_json::Value::Bool(b) => Some(toml::Value::Boolean(b)),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(toml::Value::Integer(i))
            } else if let Some(u) = n.as_u64() {
                i64::try_from(u)
                    .ok()
                    .map(toml::Value::Integer)
                    .or(Some(toml::Value::Float(u as f64)))
            } else {
                n.as_f64().filter(|f| f.is_finite()).map(toml::Value::Float)
            }
        }
        serde_json::Value::String(s) => Some(toml::Value::String(s)),
        serde_json::Value::Array(items) => Some(toml::Value::Array(
            items.into_iter().filter_map(json_to_toml_value).collect(),
        )),
        serde_json::Value::Object(map) => {
            let mut tbl = toml::Table::new();
            for (k, v) in map {
                if let Some(tv) = json_to_toml_value(v) {
                    tbl.insert(k, tv);
                }
            }
            Some(toml::Value::Table(tbl))
        }
    }
}

fn toml_table_to_json(table: &toml::Table) -> serde_json::Value {
    let mut map = serde_json::Map::with_capacity(table.len());
    for (k, v) in table {
        map.insert(k.clone(), toml_to_json_value(v));
    }
    serde_json::Value::Object(map)
}

fn toml_to_json_value(val: &toml::Value) -> serde_json::Value {
    match val {
        toml::Value::Boolean(b) => serde_json::Value::Bool(*b),
        toml::Value::Integer(i) => serde_json::Value::Number((*i).into()),
        toml::Value::Float(f) => serde_json::Number::from_f64(*f)
            .map_or(serde_json::Value::Null, serde_json::Value::Number),
        toml::Value::String(s) => serde_json::Value::String(s.clone()),
        toml::Value::Datetime(dt) => serde_json::Value::String(dt.to_string()),
        toml::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(toml_to_json_value).collect())
        }
        toml::Value::Table(table) => toml_table_to_json(table),
    }
}

fn clamp_finite(value: f32, default: f32, min: f32, max: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        default
    }
}

const fn default_workspace_count() -> u32 {
    DEFAULT_WORKSPACE_COUNT
}

/// Top-level Kylver shell configuration loaded from `~/.config/kylver/shell.toml`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShellConfig {
    /// Configured minimum number of workspace slots (`1..=10`, default `5`).
    ///
    /// Synchronized across the compositor, overview, built-in status bar, and
    /// `kylver.workspaces` bar widget.
    #[serde(default = "default_workspace_count")]
    pub workspace_count: u32,
    /// General shell preferences (such as preferred text editor).
    pub general: GeneralConfig,
    /// Status bar behavior and visual configuration.
    pub bar: BarConfig,
    /// Launcher layout and provider settings.
    pub launcher: LauncherConfig,
    /// Overlay scrollbar behavior and hover width.
    pub scrollbars: ScrollbarsConfig,
    /// Native desktop notification daemon and toast configuration.
    pub notifications: NotificationsConfig,
    /// Screensaver, dim, DPMS, lock, and suspend timeout configuration.
    pub idle: IdleConfig,
    /// Power trigger policies (lid close, power button) and battery charge limit configuration.
    pub power: PowerPolicyConfig,
    /// Session lock screen, PAM service, and hardware switch policy configuration.
    pub lock: LockConfig,
    /// Audio and system bell preferences.
    pub audio: AudioPreferencesConfig,
    /// Luau shell extension enablement and per-extension setting overrides.
    pub extensions: ExtensionsConfig,
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            workspace_count: DEFAULT_WORKSPACE_COUNT,
            general: GeneralConfig::default(),
            bar: BarConfig::default(),
            launcher: LauncherConfig::default(),
            scrollbars: ScrollbarsConfig::default(),
            notifications: NotificationsConfig::default(),
            idle: IdleConfig::default(),
            power: PowerPolicyConfig::default(),
            lock: LockConfig::default(),
            audio: AudioPreferencesConfig::default(),
            extensions: ExtensionsConfig::default(),
        }
    }
}

impl ShellConfig {
    /// Resolves the default user configuration path: `$XDG_CONFIG_HOME/kylver/shell.toml` or
    /// `~/.config/kylver/shell.toml`.
    #[must_use]
    pub fn default_path() -> Option<PathBuf> {
        default_shell_config_path()
    }

    /// Parses a [`ShellConfig`] from a TOML string and normalizes numeric ranges.
    ///
    /// # Errors
    /// Returns [`ServiceError::Toml`] if the TOML syntax or field types are invalid.
    pub fn from_toml_str(raw: &str) -> Result<Self, ServiceError> {
        let parsed: Self = toml::from_str(raw)?;
        Ok(parsed.normalized())
    }

    /// Serializes this configuration to pretty-printed TOML with a trailing newline.
    ///
    /// # Errors
    /// Returns [`ServiceError::TomlSerialize`] if TOML serialization fails.
    pub fn to_toml_string_pretty(&self) -> Result<String, ServiceError> {
        let mut text = toml::to_string_pretty(self)?;
        if !text.ends_with('\n') {
            text.push('\n');
        }
        Ok(text)
    }

    /// Loads `shell.toml` from `path`, returning `Ok(ShellConfig::default())` when the file does
    /// not exist yet.
    ///
    /// # Errors
    /// Returns [`ServiceError::Io`] or [`ServiceError::Toml`] if reading or parsing an existing
    /// file fails.
    pub fn load_from_path(path: &Path) -> Result<Self, ServiceError> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        Self::from_toml_str(&raw)
    }

    /// Loads and recursively merges ascending-precedence `shell.toml` layers.
    ///
    /// Later entries in `layer_paths` override earlier entries key-by-key via
    /// [`merge_toml_tables`]. Missing files are skipped silently; unreadable, syntactically
    /// malformed, or schema-invalid individual layers emit a warning and are skipped so valid
    /// distribution/system defaults are never dropped.
    ///
    /// # Errors
    /// Returns [`ServiceError::Toml`] if the final merged table cannot be deserialized into
    /// [`ShellConfig`].
    pub fn load_layered(layer_paths: &[PathBuf]) -> Result<Self, ServiceError> {
        let mut merged = toml::Table::new();
        for path in layer_paths {
            if !path.is_file() {
                continue;
            }
            let raw = match fs::read_to_string(path) {
                Ok(raw) => raw,
                Err(err) => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %err,
                        "failed to read shell.toml layer; skipping"
                    );
                    continue;
                }
            };
            let mut table = match toml::from_str::<toml::Table>(&raw) {
                Ok(table) => table,
                Err(err) => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %err,
                        "ignoring malformed shell.toml layer"
                    );
                    continue;
                }
            };
            canonicalize_shell_toml_aliases(&mut table);
            let mut candidate = merged.clone();
            merge_toml_tables(&mut candidate, table);
            match toml::Value::Table(candidate.clone()).try_into::<Self>() {
                Ok(_) => {
                    merged = candidate;
                }
                Err(err) => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %err,
                        "ignoring invalid shell.toml layer"
                    );
                }
            }
        }
        let parsed: Self = toml::Value::Table(merged).try_into()?;
        Ok(parsed.normalized())
    }

    /// Loads layered `shell.toml` from `$XDG_DATA_DIRS` / `$XDG_DATA_HOME` (`kylver/shell.toml`,
    /// covering `/usr/share/kylver/shell.toml`, `/usr/local/share/kylver/shell.toml`, and
    /// `~/.local/share/kylver/shell.toml`) overlaid by [`Self::default_path`]
    /// (`~/.config/kylver/shell.toml`), skipping missing files and warning without aborting if an
    /// individual layer is malformed.
    #[must_use]
    pub fn load_default() -> Self {
        let env = XdgEnv::from_env();
        let layers = shell_config_layers_for_env(&env);
        match Self::load_layered(&layers) {
            Ok(cfg) => cfg,
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "failed to parse layered kylver shell.toml; falling back to defaults"
                );
                Self::default()
            }
        }
    }

    /// Persists `self` atomically to `path` via a sibling temporary file + POSIX rename so
    /// concurrent watchers never observe a partially written file.
    ///
    /// Refuses to write into immutable system/data layers (such as `/usr/share/kylver/shell.toml`
    /// or `~/.local/share/kylver/shell.toml`); callers must persist only to the per-user config
    /// path (`~/.config/kylver/shell.toml`).
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if `path` targets an immutable system/data layer, or
    /// [`ServiceError`] if serialization, temp-file creation, sync, or rename fails.
    pub fn save_atomic(&self, path: &Path) -> Result<(), ServiceError> {
        if is_immutable_data_config_path(path) {
            return Err(ServiceError::Config(format!(
                "refusing to write shell.toml to immutable data layer `{}`; persist only to user config path",
                path.display()
            )));
        }
        let toml_text = self.clone().normalized().to_toml_string_pretty()?;
        write_file_atomic(path, toml_text.as_bytes())
    }

    /// Returns a normalized copy with all numeric bounds clamped and collections cleaned.
    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            workspace_count: clamp_workspace_count(self.workspace_count),
            general: self.general.normalized(),
            bar: self.bar.normalized(),
            launcher: self.launcher.normalized(),
            scrollbars: self.scrollbars.normalized(),
            notifications: self.notifications.clamped(),
            idle: self.idle.normalized(),
            power: self.power.normalized(),
            lock: self.lock.normalized(),
            audio: self.audio.normalized(),
            extensions: self.extensions.normalized(),
        }
    }
}

/// Recursively merges `overlay` into `base`.
///
/// Nested TOML tables are merged key-by-key recursively; scalars, arrays, and values whose types
/// differ between `base` and `overlay` are replaced wholesale by `overlay`.
pub fn merge_toml_tables(base: &mut toml::Table, overlay: toml::Table) {
    for (key, value) in overlay {
        match value {
            toml::Value::Table(overlay_sub) => match base.get_mut(&key) {
                Some(toml::Value::Table(base_sub)) => {
                    merge_toml_tables(base_sub, overlay_sub);
                }
                _ => {
                    base.insert(key, toml::Value::Table(overlay_sub));
                }
            },
            other => {
                base.insert(key, other);
            }
        }
    }
}

fn canonicalize_shell_toml_aliases(table: &mut toml::Table) {
    if let Some(toml::Value::Table(idle)) = table.get_mut("idle") {
        rename_alias_key(idle, "dim_secs", "screensaver_secs");
        rename_alias_key(idle, "dpms_off_secs", "dpms_secs");
    }
    if let Some(toml::Value::Table(lock)) = table.get_mut("lock") {
        rename_alias_key(lock, "show_media", "show_media_widget");
        rename_alias_key(lock, "lock_before_suspend", "lock_on_sleep");
    }
}

fn rename_alias_key(section: &mut toml::Table, alias: &str, canonical: &str) {
    if !section.contains_key(canonical)
        && let Some(val) = section.remove(alias)
    {
        section.insert(canonical.to_owned(), val);
    }
}

/// Resolves ascending-precedence `shell.toml` layer paths for `env`:
/// data layers from [`kylver_data_file_candidates`] (e.g. `/usr/share/kylver/shell.toml`,
/// `/usr/local/share/kylver/shell.toml`, `~/.local/share/kylver/shell.toml`) followed by the
/// per-user `$XDG_CONFIG_HOME/kylver/shell.toml` (or `~/.config/kylver/shell.toml`).
#[must_use]
pub fn shell_config_layers_for_env(env: &XdgEnv) -> Vec<PathBuf> {
    let mut layers = kylver_data_file_candidates(env, "shell.toml");
    if let Some(user_path) = env.kylver_config_dir().map(|dir| dir.join("shell.toml")) {
        if let Some(pos) = layers.iter().position(|existing| existing == &user_path) {
            layers.remove(pos);
        }
        layers.push(user_path);
    }
    layers
}

fn is_immutable_data_config_path(path: &Path) -> bool {
    let env = XdgEnv::from_env();
    let user_config_path = env.kylver_config_dir().map(|dir| dir.join("shell.toml"));
    if user_config_path.as_deref() == Some(path) {
        return false;
    }
    path == Path::new(SYSTEM_SHELL_CONFIG_PATH)
        || kylver_data_file_candidates(&env, "shell.toml")
            .iter()
            .any(|candidate| candidate == path)
}

/// Resolves the per-user Kylver config directory (`$XDG_CONFIG_HOME/kylver` or
/// `~/.config/kylver`).
#[must_use]
pub fn kylver_config_dir() -> Option<PathBuf> {
    XdgEnv::from_env().kylver_config_dir()
}

/// Resolves the per-user Kylver state directory (`$XDG_STATE_HOME/kylver` or
/// `~/.local/state/kylver`).
#[must_use]
pub fn kylver_state_dir() -> Option<PathBuf> {
    XdgEnv::from_env().kylver_state_dir()
}

/// Resolves the per-user Kylver cache directory (`$XDG_CACHE_HOME/kylver` or
/// `~/.cache/kylver`).
#[must_use]
pub fn kylver_cache_dir() -> Option<PathBuf> {
    XdgEnv::from_env().kylver_cache_dir()
}

/// Resolves the default `shell.toml` path (`$XDG_CONFIG_HOME/kylver/shell.toml` or
/// `~/.config/kylver/shell.toml`).
#[must_use]
pub fn default_shell_config_path() -> Option<PathBuf> {
    kylver_config_dir().map(|dir| dir.join("shell.toml"))
}

/// Writes `bytes` atomically to `path` via a unique sibling temporary file + `sync_all` + rename.
///
/// # Errors
/// Returns [`ServiceError::Io`] if directory creation, file writing, syncing, or renaming fails.
pub(crate) fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), ServiceError> {
    write_file_atomic_inner(path, bytes, false)
}

/// Writes `bytes` atomically to `path` with strict owner-only permissions (`0600` file, `0700`
/// parent directory on Unix) so sensitive state such as clipboard history or notification records
/// is never world-readable.
///
/// # Errors
/// Returns [`ServiceError::Io`] if directory creation, file writing, syncing, or renaming fails.
pub(crate) fn write_file_atomic_private(path: &Path, bytes: &[u8]) -> Result<(), ServiceError> {
    write_file_atomic_inner(path, bytes, true)
}

fn write_file_atomic_inner(path: &Path, bytes: &[u8], private: bool) -> Result<(), ServiceError> {
    static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::PermissionsExt;
            let needs_chmod = fs::metadata(parent)
                .map(|m| (m.permissions().mode() & 0o777) != 0o700)
                .unwrap_or(true);
            if needs_chmod {
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.toml");
    let pid = std::process::id();
    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_file_name(format!(".{file_name}.{pid}.{seq}.tmp"));

    let write_res = (|| -> std::io::Result<()> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(ServiceError::Io(err));
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(ServiceError::Io(err));
    }
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::PermissionsExt;
        let needs_chmod = fs::metadata(path)
            .map(|m| (m.permissions().mode() & 0o777) != 0o600)
            .unwrap_or(true);
        if needs_chmod {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::notifications::{
        MAX_NOTIFICATION_HISTORY_LIMIT, MAX_NOTIFICATION_MAX_VISIBLE, MAX_NOTIFICATION_TIMEOUT_MS,
        MAX_NOTIFICATION_WIDTH, NotificationAnchor,
    };

    use super::*;

    #[test]
    fn parses_defaults_and_partial_toml_overrides() {
        let defaults = ShellConfig::from_toml_str("").expect("empty toml parses");
        assert_eq!(defaults, ShellConfig::default());
        assert_eq!(defaults.general.editor, None);
        assert_eq!(defaults.bar.position, BarPosition::Top);
        assert!(defaults.bar.position.is_horizontal());
        assert!(!defaults.bar.position.is_vertical());
        assert_eq!(defaults.bar.background, BarBackgroundMode::Opaque);
        assert!(!defaults.bar.floating);
        assert_eq!(defaults.bar.floating_margin_x, DEFAULT_FLOATING_MARGIN_X);
        assert_eq!(defaults.bar.floating_margin_y, DEFAULT_FLOATING_MARGIN_Y);
        assert!(defaults.bar.show_clock);
        assert!(defaults.bar.show_window_title);
        assert_eq!(defaults.bar.bar_height_scale, 1.0);
        assert!(defaults.bar.fullscreen_passthrough);
        assert!(defaults.bar.display_cutouts_enabled);
        assert_eq!(defaults.bar.display_mode, BarDisplayMode::All);
        assert_eq!(defaults.bar.display_output, None);
        assert!(defaults.bar.layout.is_none());
        assert_eq!(defaults.launcher.layout, LauncherLayout::StartMenu);
        assert_eq!(defaults.launcher.pinned_layout, PinnedLayout::Tiles);
        assert_eq!(defaults.launcher.max_recent, DEFAULT_MAX_RECENT);
        assert!(defaults.launcher.show_open_windows);
        assert!(defaults.launcher.top_inset_auto);
        assert_eq!(
            defaults.launcher.top_inset_px,
            DEFAULT_LAUNCHER_TOP_INSET_PX
        );
        assert_eq!(
            defaults.launcher.backdrop_dim,
            DEFAULT_LAUNCHER_BACKDROP_DIM
        );
        assert!(defaults.scrollbars.expand_on_hover);
        assert_eq!(
            defaults.scrollbars.hover_width,
            DEFAULT_SCROLLBAR_HOVER_WIDTH
        );
        assert_eq!(defaults.notifications, NotificationsConfig::default());
        assert_eq!(defaults.idle.screensaver_secs, DEFAULT_SCREENSAVER_SECS);
        assert_eq!(defaults.idle.lock_secs, DEFAULT_LOCK_SECS);
        assert!(defaults.extensions.disabled.is_empty());
        assert!(defaults.extensions.settings.is_empty());

        let custom = ShellConfig::from_toml_str(
            r#"
[general]
editor = "  zed --wait  "

[bar]
position = "left"
background = "glassy"
floating = true
floating_margin_x = 16.0
floating_margin_y = 12.0
show_clock = false
bar_height_scale = 1.25
fullscreen_passthrough = false
display_cutouts_enabled = false

[bar.layout]
left = ["kylver.workspaces"]
center_begin = ["kylver.perf"]
center = ["kylver.clock"]
center_end = ["kylver.capture"]
right = ["kylver.audio", "kylver.power"]

[launcher]
layout = "omacast"
pinned_layout = "list"
max_recent = 12
show_open_windows = false
top_inset_auto = false
top_inset_px = 48.0
backdrop_dim = 55

[scrollbars]
expand_on_hover = false
hover_width = 14

[notifications]
anchor = "bottom-left"
max_visible = 6
width = 380
default_timeout_ms = 6000
group_by_app = false
sound_enabled = true
muted_apps = ["Slack", "Discord"]

[idle]
screensaver_secs = 240
lock_secs = 600

[extensions]
disabled = ["kylver.perf", " kylver.perf ", ""]

[extensions.settings."kylver.clock"]
format_24h = true
show_seconds = false
"#,
        )
        .expect("custom toml parses");

        assert_eq!(custom.general.editor.as_deref(), Some("zed --wait"));
        assert_eq!(custom.bar.position, BarPosition::Left);
        assert!(custom.bar.position.is_vertical());
        assert_eq!(custom.bar.background, BarBackgroundMode::Glassy);
        assert!(custom.bar.floating);
        assert_eq!(custom.bar.floating_margin_x, 16.0);
        assert_eq!(custom.bar.floating_margin_y, 12.0);
        assert!(!custom.bar.show_clock);
        assert!(custom.bar.show_window_title);
        assert_eq!(custom.bar.bar_height_scale, 1.25);
        assert!(!custom.bar.fullscreen_passthrough);
        assert!(!custom.bar.display_cutouts_enabled);
        let layout = custom.bar.layout.as_ref().expect("bar layout parsed");
        assert_eq!(layout.contains("kylver.clock"), Some(BarZone::Center));
        assert_eq!(layout.contains("kylver.power"), Some(BarZone::Right));
        assert_eq!(custom.launcher.layout, LauncherLayout::Omacast);
        assert_eq!(custom.launcher.pinned_layout, PinnedLayout::List);
        assert_eq!(custom.launcher.max_recent, 12);
        assert!(!custom.launcher.show_open_windows);
        assert!(!custom.launcher.top_inset_auto);
        assert_eq!(custom.launcher.top_inset_px, 48.0);
        assert_eq!(custom.launcher.backdrop_dim, 55);
        assert!(!custom.scrollbars.expand_on_hover);
        assert_eq!(custom.scrollbars.hover_width, 14);
        assert_eq!(custom.notifications.anchor, NotificationAnchor::BottomLeft);
        assert_eq!(custom.notifications.max_visible, 6);
        assert_eq!(custom.notifications.width, 380);
        assert_eq!(custom.notifications.default_timeout_ms, 6000);
        assert!(!custom.notifications.group_by_app);
        assert!(custom.notifications.sound_enabled);
        assert_eq!(custom.notifications.muted_apps, vec!["Slack", "Discord"]);
        assert_eq!(custom.idle.screensaver_secs, 240);
        assert_eq!(custom.idle.lock_secs, 600);
        assert_eq!(custom.extensions.disabled, vec!["kylver.perf"]);
        assert!(custom.extensions.is_disabled("kylver.perf"));
        assert_eq!(
            custom.extensions.extension_settings_json("kylver.clock"),
            serde_json::json!({ "format_24h": true, "show_seconds": false })
        );
    }

    #[test]
    fn clamps_numeric_bounds_and_round_trips_atomically() {
        let clamped = ShellConfig::from_toml_str(
            r#"
[general]
editor = "   "

[bar]
bar_height_scale = 9.0
floating_margin_x = 120.0
floating_margin_y = -4.0
background = "transparent"

[launcher]
max_recent = 999
top_inset_px = 500.0
backdrop_dim = 200

[scrollbars]
hover_width = 99

[notifications]
width = 999
maxVisible = 50
defaultTimeoutMs = 999999
historyLimit = 9999

[idle]
screensaver_secs = 999999
lock_secs = 999999
"#,
        )
        .expect("clamped parse");

        assert_eq!(clamped.general.editor, None);
        assert_eq!(clamped.bar.bar_height_scale, MAX_BAR_HEIGHT_SCALE);
        assert_eq!(clamped.bar.floating_margin_x, MAX_FLOATING_MARGIN);
        assert_eq!(clamped.bar.floating_margin_y, 0.0);
        assert_eq!(clamped.bar.background, BarBackgroundMode::Transparent);
        assert_eq!(clamped.launcher.max_recent, MAX_RECENT_LIMIT);
        assert_eq!(clamped.launcher.top_inset_px, MAX_LAUNCHER_TOP_INSET_PX);
        assert_eq!(clamped.launcher.backdrop_dim, MAX_LAUNCHER_BACKDROP_DIM);
        assert_eq!(clamped.scrollbars.hover_width, MAX_SCROLLBAR_HOVER_WIDTH);
        assert_eq!(clamped.notifications.width, MAX_NOTIFICATION_WIDTH);
        assert_eq!(
            clamped.notifications.max_visible,
            MAX_NOTIFICATION_MAX_VISIBLE
        );
        assert_eq!(
            clamped.notifications.default_timeout_ms,
            MAX_NOTIFICATION_TIMEOUT_MS
        );
        assert_eq!(
            clamped.notifications.history_limit,
            MAX_NOTIFICATION_HISTORY_LIMIT
        );
        assert_eq!(clamped.idle.screensaver_secs, MAX_IDLE_TIMEOUT_SECS);
        assert_eq!(clamped.idle.lock_secs, MAX_IDLE_TIMEOUT_SECS);

        let mut full = clamped;
        full.bar.layout = Some(BarLayoutConfig {
            left: vec!["kylver.workspaces".to_owned()],
            center_begin: Vec::new(),
            center: vec!["kylver.clock".to_owned()],
            center_end: Vec::new(),
            right: vec!["kylver.audio".to_owned(), "kylver.power".to_owned()],
        });
        full.extensions.set_disabled("kylver.tray", true);
        assert!(full.extensions.set_extension_setting(
            "kylver.clock",
            "format",
            serde_json::json!("%H:%M"),
        ));
        // Null strips the key instead of failing TOML serialization.
        assert!(full.extensions.set_extension_setting(
            "kylver.clock",
            "nested",
            serde_json::json!({ "keep": 1, "drop": null }),
        ));
        assert!(!full.extensions.set_extension_setting(
            "kylver.clock",
            "missing",
            serde_json::Value::Null,
        ));

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("kylver/shell.toml");
        assert_eq!(
            ShellConfig::load_from_path(&path).expect("missing returns default"),
            ShellConfig::default()
        );

        full.save_atomic(&path).expect("save atomic");
        let reloaded = ShellConfig::load_from_path(&path).expect("reload saved");
        assert_eq!(reloaded, full);
        assert_eq!(
            reloaded.extensions.extension_settings_json("kylver.clock"),
            serde_json::json!({ "format": "%H:%M", "nested": { "keep": 1 } })
        );
    }

    #[test]
    fn bar_display_mode_round_trips_defaults_and_normalizes_connector() {
        // Legacy shell.toml without display_mode / display_output defaults cleanly to All + None.
        let legacy = ShellConfig::from_toml_str(
            r#"
[bar]
position = "top"
floating = false
"#,
        )
        .expect("legacy bar section parses");
        assert_eq!(legacy.bar.display_mode, BarDisplayMode::All);
        assert_eq!(legacy.bar.display_output, None);
        assert_eq!(BarDisplayMode::All.as_str(), "all");
        assert_eq!(BarDisplayMode::Primary.as_str(), "primary");
        assert_eq!(BarDisplayMode::Output.as_str(), "output");

        // Primary mode round-trips cleanly and omits None display_output.
        let mut primary = ShellConfig::default();
        primary.bar.display_mode = BarDisplayMode::Primary;
        let primary_toml = primary.to_toml_string_pretty().expect("serialize primary");
        assert!(primary_toml.contains("display_mode = \"primary\""));
        assert!(!primary_toml.contains("display_output"));
        let parsed_primary = ShellConfig::from_toml_str(&primary_toml).expect("parse primary");
        assert_eq!(parsed_primary.bar.display_mode, BarDisplayMode::Primary);
        assert_eq!(parsed_primary.bar.display_output, None);

        // Output mode trims surrounding whitespace and round-trips through atomic persistence.
        let parsed_output = ShellConfig::from_toml_str(
            r#"
[bar]
display_mode = "output"
display_output = "  HDMI-A-1  "
"#,
        )
        .expect("parse output mode");
        assert_eq!(parsed_output.bar.display_mode, BarDisplayMode::Output);
        assert_eq!(
            parsed_output.bar.display_output.as_deref(),
            Some("HDMI-A-1")
        );

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("shell.toml");
        parsed_output.save_atomic(&path).expect("save atomic");
        let reloaded = ShellConfig::load_from_path(&path).expect("reload");
        assert_eq!(reloaded.bar.display_mode, BarDisplayMode::Output);
        assert_eq!(reloaded.bar.display_output.as_deref(), Some("HDMI-A-1"));

        // Blank display_output collapses to None during normalization.
        let blank_output = ShellConfig::from_toml_str(
            r#"
[bar]
display_mode = "output"
display_output = "   "
"#,
        )
        .expect("parse blank display_output");
        assert_eq!(blank_output.bar.display_mode, BarDisplayMode::Output);
        assert_eq!(blank_output.bar.display_output, None);
    }

    #[test]
    fn bar_layout_config_zone_helpers_prevent_duplicates_and_reorder_cleanly() {
        assert_eq!(BarZone::ALL.len(), 5);
        for zone in BarZone::ALL {
            assert_eq!(BarZone::from_key(zone.key()), Some(zone));
            assert!(!zone.label().is_empty());
        }

        let mut layout = BarLayoutConfig::default();
        assert!(layout.add_to_zone(BarZone::Left, "kylver.workspaces"));
        assert!(layout.add_to_zone(BarZone::Left, "kylver.perf"));
        // Duplicate prevention across zones.
        assert!(!layout.add_to_zone(BarZone::Right, "kylver.workspaces"));
        assert!(!layout.add_to_zone(BarZone::Left, "   "));

        assert_eq!(
            layout.zone(BarZone::Left),
            &["kylver.workspaces", "kylver.perf"]
        );
        assert!(layout.move_in_zone(BarZone::Left, "kylver.perf", -1));
        assert_eq!(
            layout.zone(BarZone::Left),
            &["kylver.perf", "kylver.workspaces"]
        );
        // Out-of-bounds move is a no-op returning false.
        assert!(!layout.move_in_zone(BarZone::Left, "kylver.perf", -1));

        assert!(layout.move_to_zone("kylver.perf", BarZone::CenterBegin));
        assert_eq!(layout.contains("kylver.perf"), Some(BarZone::CenterBegin));
        assert!(!layout.move_to_zone("kylver.perf", BarZone::CenterBegin));
        assert!(!layout.move_to_zone("kylver.missing", BarZone::Right));

        assert!(layout.remove_from_zone(BarZone::CenterBegin, "kylver.perf"));
        assert_eq!(layout.contains("kylver.perf"), None);
    }

    #[test]
    fn bar_layout_config_move_to_zone_at_handles_intra_zone_cross_zone_empty_and_noops() {
        let mut layout = BarLayoutConfig {
            left: vec![
                "w.a".to_owned(),
                "w.b".to_owned(),
                "w.c".to_owned(),
                "w.d".to_owned(),
            ],
            center_begin: Vec::new(),
            center: vec!["w.clock".to_owned()],
            center_end: Vec::new(),
            right: vec!["w.tray".to_owned(), "w.power".to_owned()],
        };

        // Same-zone no-op slots (own index and index + 1) do not mutate ordering.
        assert!(!layout.move_to_zone_at("w.b", BarZone::Left, 1));
        assert!(!layout.move_to_zone_at("w.b", BarZone::Left, 2));
        assert_eq!(layout.zone(BarZone::Left), &["w.a", "w.b", "w.c", "w.d"]);

        // Intra-zone move earlier -> later (slot 3 means between c and d -> index 2 after removal).
        assert!(layout.move_to_zone_at("w.b", BarZone::Left, 3));
        assert_eq!(layout.zone(BarZone::Left), &["w.a", "w.c", "w.b", "w.d"]);

        // Intra-zone move earlier -> end (clamped past len).
        assert!(layout.move_to_zone_at("w.a", BarZone::Left, 99));
        assert_eq!(layout.zone(BarZone::Left), &["w.c", "w.b", "w.d", "w.a"]);

        // Intra-zone move later -> earlier (slot 0 -> front).
        assert!(layout.move_to_zone_at("w.a", BarZone::Left, 0));
        assert_eq!(layout.zone(BarZone::Left), &["w.a", "w.c", "w.b", "w.d"]);

        // Cross-zone drop into an empty zone.
        assert!(layout.move_to_zone_at("w.c", BarZone::CenterBegin, 0));
        assert_eq!(layout.zone(BarZone::Left), &["w.a", "w.b", "w.d"]);
        assert_eq!(layout.zone(BarZone::CenterBegin), &["w.c"]);

        // Cross-zone drop into the middle of another populated zone.
        assert!(layout.move_to_zone_at("w.c", BarZone::Right, 1));
        assert!(layout.zone(BarZone::CenterBegin).is_empty());
        assert_eq!(layout.zone(BarZone::Right), &["w.tray", "w.c", "w.power"]);

        // Unknown and blank IDs return false cleanly.
        assert!(!layout.move_to_zone_at("w.missing", BarZone::CenterEnd, 0));
        assert!(!layout.move_to_zone_at("   ", BarZone::CenterEnd, 0));
    }

    #[test]
    fn bar_layout_config_default_bundled_matches_five_zone_spec() {
        let layout = BarLayoutConfig::default_bundled();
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
        assert_eq!(
            BarZone::ALL
                .into_iter()
                .map(|z| layout.zone(z).len())
                .sum::<usize>(),
            11
        );
    }

    #[test]
    fn extensions_config_helpers_toggle_and_clear_settings() {
        let mut ext = ExtensionsConfig::default();
        ext.set_disabled("kylver.perf", true);
        ext.set_disabled("kylver.perf", true);
        assert_eq!(ext.disabled, vec!["kylver.perf"]);
        assert!(ext.is_disabled("kylver.perf"));

        ext.set_disabled("kylver.perf", false);
        assert!(!ext.is_disabled("kylver.perf"));
        assert!(ext.disabled.is_empty());

        assert!(ext.set_extension_setting("kylver.audio", "step", serde_json::json!(5),));
        assert_eq!(
            ext.extension_settings("kylver.audio")
                .and_then(|t| t.get("step"))
                .and_then(toml::Value::as_integer),
            Some(5)
        );
        // Setting Null deletes key and prunes empty table.
        assert!(ext.set_extension_setting("kylver.audio", "step", serde_json::Value::Null,));
        assert!(ext.extension_settings("kylver.audio").is_none());
        assert!(ext.settings.is_empty());
    }

    #[test]
    fn non_finite_floats_reset_to_safe_defaults_and_nested_table_before_scalar_round_trips() {
        let non_finite = ShellConfig::from_toml_str(
            r#"
[bar]
bar_height_scale = nan
floating_margin_x = inf
floating_margin_y = -inf

[launcher]
top_inset_px = nan
"#,
        )
        .expect("non-finite TOML floats parse and normalize");
        assert_eq!(non_finite.bar.bar_height_scale, 1.0);
        assert_eq!(non_finite.bar.floating_margin_x, DEFAULT_FLOATING_MARGIN_X);
        assert_eq!(non_finite.bar.floating_margin_y, DEFAULT_FLOATING_MARGIN_Y);
        assert_eq!(
            non_finite.launcher.top_inset_px,
            DEFAULT_LAUNCHER_TOP_INSET_PX
        );

        // Nested table key ("alpha") sorting lexicographically before a scalar key ("zebra")
        // must serialize to valid TOML and round-trip identically.
        let mut cfg = ShellConfig::default();
        assert!(cfg.extensions.set_extension_setting(
            "kylver.demo",
            "alpha",
            serde_json::json!({ "keep": 1 }),
        ));
        assert!(cfg.extensions.set_extension_setting(
            "kylver.demo",
            "zebra",
            serde_json::json!("value"),
        ));

        let serialized = cfg
            .to_toml_string_pretty()
            .expect("serialize nested table + trailing scalar");
        let reparsed =
            ShellConfig::from_toml_str(&serialized).expect("reparse nested table + scalar");
        assert_eq!(reparsed, cfg);
        assert_eq!(
            reparsed.extensions.extension_settings_json("kylver.demo"),
            serde_json::json!({ "alpha": { "keep": 1 }, "zebra": "value" })
        );
    }

    #[test]
    fn load_layered_deep_merges_system_and_user_overrides() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sys_path = dir.path().join("usr/share/kylver/shell.toml");
        let local_path = dir.path().join("home/.local/share/kylver/shell.toml");
        let user_path = dir.path().join("home/.config/kylver/shell.toml");
        fs::create_dir_all(sys_path.parent().expect("sys parent")).expect("mkdir sys");
        fs::create_dir_all(local_path.parent().expect("local parent")).expect("mkdir local");
        fs::create_dir_all(user_path.parent().expect("user parent")).expect("mkdir user");

        fs::write(
            &sys_path,
            r#"
[bar]
floating = true
background = "glassy"

[idle]
lock_secs = 600

[extensions.settings."kylver.clock"]
format_24h = true
show_seconds = true
"#,
        )
        .expect("write sys shell.toml");

        fs::write(
            &local_path,
            r#"
[launcher]
max_recent = 14

[extensions.settings."kylver.clock"]
show_seconds = false
"#,
        )
        .expect("write local shell.toml");

        fs::write(
            &user_path,
            r#"
[bar]
position = "bottom"
"#,
        )
        .expect("write user shell.toml");

        let missing_path = dir.path().join("usr/local/share/kylver/shell.toml");
        let merged = ShellConfig::load_layered(&[sys_path, missing_path, local_path, user_path])
            .expect("load_layered must succeed");

        // System defaults survive when untouched by higher layers:
        assert!(merged.bar.floating);
        assert_eq!(merged.bar.background, BarBackgroundMode::Glassy);
        assert_eq!(merged.idle.lock_secs, 600);
        // Local data layer survives and deep-merges nested extension settings:
        assert_eq!(merged.launcher.max_recent, 14);
        assert_eq!(
            merged.extensions.extension_settings_json("kylver.clock"),
            serde_json::json!({ "format_24h": true, "show_seconds": false })
        );
        // User override applies on top of [bar] without clobbering bar.floating:
        assert_eq!(merged.bar.position, BarPosition::Bottom);
    }

    #[test]
    fn load_layered_degrades_gracefully_on_malformed_or_invalid_user_layer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sys_path = dir.path().join("system/shell.toml");
        let user_path = dir.path().join("user/shell.toml");
        fs::create_dir_all(sys_path.parent().expect("sys parent")).expect("mkdir sys");
        fs::create_dir_all(user_path.parent().expect("user parent")).expect("mkdir user");

        fs::write(
            &sys_path,
            r#"
[bar]
floating = true

[idle]
lock_secs = 600
"#,
        )
        .expect("write sys shell.toml");

        // Case 1: syntactically broken TOML in user layer must preserve system defaults.
        fs::write(&user_path, "[[[broken toml").expect("write broken user");
        let after_syntax_err = ShellConfig::load_layered(&[sys_path.clone(), user_path.clone()])
            .expect("syntax error in user layer degrades gracefully");
        assert!(after_syntax_err.bar.floating);
        assert_eq!(after_syntax_err.idle.lock_secs, 600);

        // Case 2: schema-invalid value in user layer must also preserve system defaults.
        fs::write(&user_path, "[bar]\nposition = \"diagonal\"\n")
            .expect("write schema-invalid user");
        let after_schema_err = ShellConfig::load_layered(&[sys_path, user_path])
            .expect("invalid field in user layer degrades gracefully");
        assert!(after_schema_err.bar.floating);
        assert_eq!(after_schema_err.idle.lock_secs, 600);
        assert_eq!(after_schema_err.bar.position, BarPosition::Top);
    }

    #[test]
    fn shell_config_layers_for_env_and_save_atomic_protect_system_path() {
        let env = XdgEnv {
            home: Some(PathBuf::from("/home/alice")),
            xdg_data_dirs: Some("/opt/custom/share:/usr/share".to_owned()),
            exe_dir: Some(PathBuf::from("/usr/bin")),
            ..XdgEnv::default()
        };
        assert_eq!(
            shell_config_layers_for_env(&env),
            vec![
                PathBuf::from("/usr/share/kylver/shell.toml"),
                PathBuf::from("/opt/custom/share/kylver/shell.toml"),
                PathBuf::from("/home/alice/.local/share/kylver/shell.toml"),
                PathBuf::from("/home/alice/.config/kylver/shell.toml"),
            ]
        );

        let err = ShellConfig::default()
            .save_atomic(Path::new(SYSTEM_SHELL_CONFIG_PATH))
            .expect_err("save_atomic must refuse SYSTEM_SHELL_CONFIG_PATH");
        assert!(matches!(err, ServiceError::Config(_)));
    }

    #[test]
    fn idle_and_lock_config_toml_round_trip_aliases_and_clamping() {
        let defaults = ShellConfig::from_toml_str("").expect("empty toml parses");
        assert_eq!(defaults.idle.screensaver_secs, DEFAULT_SCREENSAVER_SECS);
        assert_eq!(defaults.idle.dim_percent, DEFAULT_IDLE_DIM_PERCENT);
        assert_eq!(defaults.idle.dpms_secs, DEFAULT_DPMS_SECS);
        assert_eq!(defaults.idle.lock_secs, DEFAULT_LOCK_SECS);
        assert_eq!(defaults.idle.suspend_secs, DEFAULT_SUSPEND_SECS);
        assert!(defaults.idle.suspend_on_battery_only);

        assert_eq!(defaults.lock.pam_service, None);
        assert!(defaults.lock.lock_on_sleep);
        assert!(!defaults.lock.lock_on_vt_return);
        assert!(defaults.lock.allow_media_keys);
        assert!(defaults.lock.allow_vt_switch_while_locked);
        assert!(defaults.lock.show_media_widget);
        assert!(defaults.lock.show_power_pills);
        assert_eq!(
            defaults.lock.lid_close_action,
            LidCloseAction::LockAndSuspend
        );
        assert_eq!(
            defaults.lock.power_button_action,
            PowerButtonAction::ShowPowerMenu
        );

        // Verify `dim_secs` alias, kebab-case & snake_case enum parsing, and value clamping.
        let aliased = ShellConfig::from_toml_str(
            r#"
[idle]
dim_secs = 90
dim_percent = 0
dpms_secs = 999999
lock_secs = 420
suspend_secs = 999999
suspend_on_battery_only = false

[lock]
pam_service = "   "
lock_on_sleep = false
lock_on_vt_return = true
allow_media_keys = false
allow_vt_switch_while_locked = false
show_media_widget = false
show_power_pills = false
lid_close_action = "disable_internal_panel"
power_button_action = "lock"
"#,
        )
        .expect("aliased idle & lock toml parses");

        assert_eq!(aliased.idle.screensaver_secs, 90);
        assert_eq!(aliased.idle.dim_percent, MIN_IDLE_DIM_PERCENT);
        assert_eq!(aliased.idle.dpms_secs, MAX_IDLE_TIMEOUT_SECS);
        assert_eq!(aliased.idle.lock_secs, 420);
        assert_eq!(aliased.idle.suspend_secs, MAX_IDLE_TIMEOUT_SECS);
        assert!(!aliased.idle.suspend_on_battery_only);

        assert_eq!(aliased.lock.pam_service, None);
        assert!(!aliased.lock.lock_on_sleep);
        assert!(aliased.lock.lock_on_vt_return);
        assert!(!aliased.lock.allow_media_keys);
        assert!(!aliased.lock.allow_vt_switch_while_locked);
        assert!(!aliased.lock.show_media_widget);
        assert!(!aliased.lock.show_power_pills);
        assert_eq!(
            aliased.lock.lid_close_action,
            LidCloseAction::DisableInternalPanel
        );
        assert_eq!(aliased.lock.power_button_action, PowerButtonAction::Lock);

        // High dim_percent clamps to 100 and explicit pam_service trims whitespace & round-trips.
        let custom = ShellConfig::from_toml_str(
            r#"
[idle]
screensaver_secs = 120
dim_percent = 250
dpms_secs = 240
lock_secs = 300
suspend_secs = 1800
suspend_on_battery_only = true

[lock]
pam_service = "  kylver-lock  "
lid_close_action = "lock-only"
power_button_action = "suspend"
"#,
        )
        .expect("custom idle & lock toml parses");
        assert_eq!(custom.idle.dim_percent, MAX_IDLE_DIM_PERCENT);
        assert_eq!(custom.lock.pam_service.as_deref(), Some("kylver-lock"));
        assert_eq!(custom.lock.lid_close_action, LidCloseAction::LockOnly);
        assert_eq!(custom.lock.power_button_action, PowerButtonAction::Suspend);

        let serialized = custom
            .to_toml_string_pretty()
            .expect("serialize shell.toml");
        let reparsed = ShellConfig::from_toml_str(&serialized).expect("reparse shell.toml");
        assert_eq!(reparsed, custom);
    }

    #[test]
    fn component_09_config_defaults_aliases_clamping_and_legacy_backwards_compat() {
        // 1. Default values for [launcher], [power], [lock], [audio].
        let defaults = ShellConfig::from_toml_str("").expect("empty toml parses");
        assert!(defaults.launcher.enable_calculator);
        assert!(defaults.launcher.enable_command_runner);
        assert!(defaults.launcher.confirm_power_actions);

        assert_eq!(defaults.idle.dim_secs(), DEFAULT_SCREENSAVER_SECS);
        assert_eq!(defaults.idle.screensaver_secs(), DEFAULT_SCREENSAVER_SECS);
        assert_eq!(defaults.idle.dpms_off_secs(), DEFAULT_DPMS_SECS);
        assert_eq!(defaults.idle.lock_secs, DEFAULT_LOCK_SECS);
        assert_eq!(defaults.idle.suspend_secs, DEFAULT_SUSPEND_SECS);

        assert_eq!(
            defaults.power.lid_close_battery,
            PowerTriggerAction::Suspend
        );
        assert_eq!(defaults.power.lid_close_ac, PowerTriggerAction::Lock);
        assert_eq!(defaults.power.power_button, PowerTriggerAction::Ask);
        assert!(!defaults.power.charge_limit_enabled);
        assert_eq!(
            defaults.power.charge_limit_pct,
            DEFAULT_POWER_CHARGE_LIMIT_PCT
        );

        let lock_screen: &LockScreenConfig = &defaults.lock;
        assert!(lock_screen.show_clock);
        assert!(lock_screen.show_media());
        assert!(lock_screen.show_media_widget);
        assert!(lock_screen.blur_wallpaper);
        assert!(lock_screen.lock_before_suspend());
        assert!(lock_screen.lock_on_sleep);

        assert_eq!(defaults.audio.system_bell_mode, SystemBellMode::Sound);
        assert_eq!(SystemBellMode::Sound.as_str(), "sound");
        assert_eq!(SystemBellMode::Visual.as_str(), "visual");
        assert_eq!(SystemBellMode::Both.as_str(), "both");
        assert_eq!(SystemBellMode::Off.as_str(), "off");

        assert_eq!(PowerTriggerAction::Nothing.as_str(), "nothing");
        assert_eq!(PowerTriggerAction::Lock.as_str(), "lock");
        assert_eq!(PowerTriggerAction::Suspend.as_str(), "suspend");
        assert_eq!(PowerTriggerAction::Hibernate.as_str(), "hibernate");
        assert_eq!(PowerTriggerAction::Shutdown.as_str(), "shutdown");
        assert_eq!(PowerTriggerAction::Ask.as_str(), "ask");

        // 2. Legacy `screensaver_secs`-only shell.toml migrates losslessly with safe defaults for
        //    all new sections.
        let legacy = ShellConfig::from_toml_str(
            r#"
[idle]
screensaver_secs = 180
lock_secs = 420
"#,
        )
        .expect("legacy screensaver_secs-only toml parses");
        assert_eq!(legacy.idle.screensaver_secs, 180);
        assert_eq!(legacy.idle.dim_secs(), 180);
        assert_eq!(legacy.idle.dpms_secs, DEFAULT_DPMS_SECS);
        assert_eq!(legacy.idle.dpms_off_secs(), DEFAULT_DPMS_SECS);
        assert_eq!(legacy.idle.lock_secs, 420);
        assert_eq!(legacy.idle.suspend_secs, DEFAULT_SUSPEND_SECS);
        assert!(legacy.launcher.enable_calculator);
        assert!(legacy.launcher.enable_command_runner);
        assert!(legacy.launcher.confirm_power_actions);
        assert_eq!(legacy.power, PowerPolicyConfig::default());
        assert_eq!(legacy.audio, AudioPreferencesConfig::default());

        // 3. Component 09 aliases (`dim_secs`, `dpms_off_secs`, `show_media`,
        //    `lock_before_suspend`) and charge_limit_pct clamping (`50..=100`).
        let low_clamped = ShellConfig::from_toml_str(
            r#"
[launcher]
enable_calculator = false
enable_command_runner = false
confirm_power_actions = false

[idle]
dim_secs = 95
dpms_off_secs = 210
lock_secs = 330
suspend_secs = 900

[power]
lid_close_battery = "hibernate"
lid_close_ac = "nothing"
power_button = "shutdown"
charge_limit_enabled = true
charge_limit_pct = 10

[lock]
show_clock = false
show_media = false
blur_wallpaper = false
lock_before_suspend = false

[audio]
system_bell_mode = "visual"
"#,
        )
        .expect("aliased component 09 toml parses");

        assert!(!low_clamped.launcher.enable_calculator);
        assert!(!low_clamped.launcher.enable_command_runner);
        assert!(!low_clamped.launcher.confirm_power_actions);

        assert_eq!(low_clamped.idle.dim_secs(), 95);
        assert_eq!(low_clamped.idle.screensaver_secs, 95);
        assert_eq!(low_clamped.idle.dpms_off_secs(), 210);
        assert_eq!(low_clamped.idle.dpms_secs, 210);
        assert_eq!(low_clamped.idle.lock_secs, 330);
        assert_eq!(low_clamped.idle.suspend_secs, 900);

        assert_eq!(
            low_clamped.power.lid_close_battery,
            PowerTriggerAction::Hibernate
        );
        assert_eq!(low_clamped.power.lid_close_ac, PowerTriggerAction::Nothing);
        assert_eq!(low_clamped.power.power_button, PowerTriggerAction::Shutdown);
        assert!(low_clamped.power.charge_limit_enabled);
        assert_eq!(
            low_clamped.power.charge_limit_pct,
            MIN_POWER_CHARGE_LIMIT_PCT
        );

        assert!(!low_clamped.lock.show_clock);
        assert!(!low_clamped.lock.show_media_widget);
        assert!(!low_clamped.lock.show_media());
        assert!(!low_clamped.lock.blur_wallpaper);
        assert!(!low_clamped.lock.lock_on_sleep);
        assert!(!low_clamped.lock.lock_before_suspend());

        assert_eq!(low_clamped.audio.system_bell_mode, SystemBellMode::Visual);

        // Upper clamp check (`charge_limit_pct > 100` -> `100`).
        let high_clamped = ShellConfig::from_toml_str(
            r#"
[power]
charge_limit_pct = 250

[audio]
system_bell_mode = "both"
"#,
        )
        .expect("high charge limit clamps");
        assert_eq!(
            high_clamped.power.charge_limit_pct,
            MAX_POWER_CHARGE_LIMIT_PCT
        );
        assert_eq!(high_clamped.audio.system_bell_mode, SystemBellMode::Both);

        // Full TOML round-trip preserves every new section identically.
        let serialized = low_clamped
            .to_toml_string_pretty()
            .expect("serialize component 09 shell.toml");
        let reparsed =
            ShellConfig::from_toml_str(&serialized).expect("reparse component 09 shell.toml");
        assert_eq!(reparsed, low_clamped);
    }

    #[test]
    fn load_layered_canonicalizes_idle_and_lock_alias_overrides() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sys_path = dir.path().join("system/shell.toml");
        let user_path = dir.path().join("user/shell.toml");
        fs::create_dir_all(sys_path.parent().expect("sys parent")).expect("mkdir sys");
        fs::create_dir_all(user_path.parent().expect("user parent")).expect("mkdir user");

        fs::write(
            &sys_path,
            r#"
[idle]
screensaver_secs = 150
dpms_secs = 300

[lock]
show_media_widget = true
lock_on_sleep = true
"#,
        )
        .expect("write sys shell.toml");

        fs::write(
            &user_path,
            r#"
[idle]
dim_secs = 75
dpms_off_secs = 180

[lock]
show_media = false
lock_before_suspend = false
"#,
        )
        .expect("write user shell.toml");

        let merged = ShellConfig::load_layered(&[sys_path, user_path])
            .expect("user alias layer cleanly overrides system canonical keys");
        assert_eq!(merged.idle.screensaver_secs, 75);
        assert_eq!(merged.idle.dim_secs(), 75);
        assert_eq!(merged.idle.dpms_secs, 180);
        assert_eq!(merged.idle.dpms_off_secs(), 180);
        assert!(!merged.lock.show_media_widget);
        assert!(!merged.lock.show_media());
        assert!(!merged.lock.lock_on_sleep);
        assert!(!merged.lock.lock_before_suspend());
    }

    #[test]
    fn workspace_count_serde_roundtrip_default_clamping_and_layered_override() {
        // 1. Backwards-compatible default when omitted from shell.toml.
        let empty = ShellConfig::from_toml_str("").expect("parse empty shell.toml");
        assert_eq!(empty.workspace_count, DEFAULT_WORKSPACE_COUNT);
        assert_eq!(ShellConfig::default().workspace_count, 5);

        // 2. Range clamping on parse and normalize (0 -> 1, 99 -> 10).
        let low = ShellConfig::from_toml_str("workspace_count = 0\n").expect("parse low count");
        assert_eq!(low.workspace_count, MIN_WORKSPACE_COUNT);
        let high = ShellConfig::from_toml_str("workspace_count = 99\n").expect("parse high count");
        assert_eq!(high.workspace_count, MAX_WORKSPACE_COUNT);

        // 3. Pretty TOML round-trip + atomic persistence.
        let custom = ShellConfig {
            workspace_count: 8,
            ..ShellConfig::default()
        };
        let toml_text = custom
            .to_toml_string_pretty()
            .expect("serialize shell.toml with workspace_count");
        assert!(
            toml_text.contains("workspace_count = 8"),
            "expected top-level workspace_count = 8 in:\n{toml_text}"
        );
        let reparsed = ShellConfig::from_toml_str(&toml_text).expect("reparse workspace_count");
        assert_eq!(reparsed.workspace_count, 8);

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("shell.toml");
        custom.save_atomic(&path).expect("save atomic");
        let loaded = ShellConfig::load_from_path(&path).expect("load saved shell.toml");
        assert_eq!(loaded.workspace_count, 8);

        // 4. Layered merge: user shell.toml overrides system shell.toml.
        let sys_path = dir.path().join("system/shell.toml");
        let user_path = dir.path().join("user/shell.toml");
        fs::create_dir_all(sys_path.parent().expect("sys parent")).expect("mkdir sys");
        fs::create_dir_all(user_path.parent().expect("user parent")).expect("mkdir user");
        fs::write(&sys_path, "workspace_count = 6\n").expect("write sys");
        fs::write(&user_path, "workspace_count = 10\n").expect("write user");
        let merged = ShellConfig::load_layered(&[sys_path, user_path]).expect("load layered");
        assert_eq!(merged.workspace_count, 10);
    }
}
