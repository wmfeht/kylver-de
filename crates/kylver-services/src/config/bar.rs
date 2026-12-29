// SPDX-License-Identifier: MIT

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::{clamp_finite, normalize_ids};

pub const MIN_BAR_HEIGHT_SCALE: f32 = 0.5;
pub const MAX_BAR_HEIGHT_SCALE: f32 = 2.0;
pub const DEFAULT_FLOATING_MARGIN_X: f32 = 10.0;
pub const DEFAULT_FLOATING_MARGIN_Y: f32 = 8.0;
pub const MAX_FLOATING_MARGIN: f32 = 64.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BarPosition {
    #[default]
    Top,
    Bottom,
    Left,
    Right,
}

pub type BarEdge = BarPosition;

impl BarPosition {
    #[must_use]
    pub const fn is_vertical(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    #[must_use]
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BarBackgroundMode {
    #[default]
    Opaque,
    Glassy,
    #[serde(alias = "none")]
    Transparent,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BarDisplayMode {
    #[default]
    All,
    Primary,
    Output,
}

impl BarDisplayMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Primary => "primary",
            Self::Output => "output",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BarZone {
    Left,
    #[serde(alias = "center_begin")]
    CenterBegin,
    Center,
    #[serde(alias = "center_end")]
    CenterEnd,
    Right,
}

impl BarZone {
    pub const ALL: [Self; 5] = [
        Self::Left,
        Self::CenterBegin,
        Self::Center,
        Self::CenterEnd,
        Self::Right,
    ];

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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BarLayoutConfig {
    pub left: Vec<String>,
    #[serde(alias = "center-begin")]
    pub center_begin: Vec<String>,
    pub center: Vec<String>,
    #[serde(alias = "center-end")]
    pub center_end: Vec<String>,
    pub right: Vec<String>,
}

impl BarLayoutConfig {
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

    pub fn zone_mut(&mut self, zone: BarZone) -> &mut Vec<String> {
        match zone {
            BarZone::Left => &mut self.left,
            BarZone::CenterBegin => &mut self.center_begin,
            BarZone::Center => &mut self.center,
            BarZone::CenterEnd => &mut self.center_end,
            BarZone::Right => &mut self.right,
        }
    }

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

    pub fn add_to_zone(&mut self, zone: BarZone, widget_id: impl Into<String>) -> bool {
        let id = widget_id.into().trim().to_owned();
        if id.is_empty() || self.contains(&id).is_some() {
            return false;
        }
        self.zone_mut(zone).push(id);
        true
    }

    pub fn remove_from_zone(&mut self, zone: BarZone, widget_id: &str) -> bool {
        let needle = widget_id.trim();
        let list = self.zone_mut(zone);
        let before = list.len();
        list.retain(|id| id != needle);
        list.len() != before
    }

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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BarConfig {
    pub position: BarPosition,
    pub background: BarBackgroundMode,
    pub floating: bool,
    pub floating_margin_x: f32,
    pub floating_margin_y: f32,
    pub show_clock: bool,
    pub show_window_title: bool,
    pub bar_height_scale: f32,
    pub fullscreen_passthrough: bool,
    pub display_cutouts_enabled: bool,
    pub display_mode: BarDisplayMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_output: Option<String>,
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
            display_cutouts_enabled: false,
            display_mode: BarDisplayMode::All,
            display_output: None,
            layout: None,
        }
    }
}

impl BarConfig {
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
