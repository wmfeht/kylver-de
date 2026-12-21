// SPDX-License-Identifier: MIT

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::{clamp_finite, normalize_ids};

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
    /// Returns the canonical 15-widget, 5-zone default bundled bar layout used when
    /// [`BarConfig::layout`] is `None`.
    #[must_use]
    pub fn default_bundled() -> Self {
        Self {
            left: vec!["kylver.workspaces".to_owned()],
            center_begin: Vec::new(),
            center: vec!["kylver.clock".to_owned()],
            center_end: vec![
                "kylver.capture".to_owned(),
                "kylver.indicators".to_owned(),
                "kylver.stay-awake".to_owned(),
            ],
            right: vec![
                "kylver.perf".to_owned(),
                "kylver.media".to_owned(),
                "kylver.tray".to_owned(),
                "kylver.keyboard-layout".to_owned(),
                "kylver.bluetooth".to_owned(),
                "kylver.audio".to_owned(),
                "kylver.network".to_owned(),
                "kylver.notifications".to_owned(),
                "kylver.power".to_owned(),
                "kylver.monitor".to_owned(),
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
            return Self::reorder_at(self.zone_mut(source_zone), needle, target_slot);
        }
        let id = needle.to_owned();
        if !self.remove_from_zone(source_zone, &id) {
            return false;
        }
        let list = self.zone_mut(target_zone);
        let insert_idx = target_slot.min(list.len());
        list.insert(insert_idx, id);
        true
    }

    fn reorder_at(list: &mut Vec<String>, needle: &str, target_slot: usize) -> bool {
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
    }

    /// Returns a normalized copy with whitespace trimmed, empty IDs dropped, and duplicate widget
    /// IDs deduplicated across all five zones in [`BarZone::ALL`] order.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        let mut seen = HashSet::new();
        for zone in BarZone::ALL {
            normalize_ids(self.zone_mut(zone), &mut seen);
        }
        self
    }
}

#[must_use]
pub fn is_bar_widget_mounted(
    widget_id: &str,
    is_bundled: bool,
    layout: Option<&BarLayoutConfig>,
) -> bool {
    if let Some(layout_cfg) = layout {
        return layout_cfg.contains(widget_id).is_some();
    }
    let default_layout = BarLayoutConfig::default_bundled();
    if default_layout.contains(widget_id).is_some() {
        return true;
    }
    !(is_bundled && widget_id.starts_with("kylver."))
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
