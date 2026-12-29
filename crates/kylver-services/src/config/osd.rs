// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

pub const DEFAULT_OSD_TIMEOUT_MS: u32 = 1500;
pub const MIN_OSD_TIMEOUT_MS: u32 = 200;
pub const MAX_OSD_TIMEOUT_MS: u32 = 10_000;

pub const DEFAULT_OSD_BOTTOM_MARGIN: u32 = 67;
pub const MIN_OSD_BOTTOM_MARGIN: u32 = 12;
pub const MAX_OSD_BOTTOM_MARGIN: u32 = 300;

const fn default_timeout_ms() -> u32 {
    DEFAULT_OSD_TIMEOUT_MS
}

const fn default_bottom_margin() -> u32 {
    DEFAULT_OSD_BOTTOM_MARGIN
}

const fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OsdConfig {
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u32,
    #[serde(default = "default_bottom_margin")]
    pub bottom_margin: u32,
    #[serde(default = "default_true")]
    pub show_volume: bool,
    #[serde(default = "default_true")]
    pub show_mic: bool,
    #[serde(default = "default_true")]
    pub show_brightness: bool,
    #[serde(default = "default_true")]
    pub show_kbd_brightness: bool,
    #[serde(default = "default_true")]
    pub show_kbd_layout: bool,
    #[serde(default = "default_true")]
    pub show_lock_keys: bool,
    #[serde(default = "default_true")]
    pub show_power_profile: bool,
    #[serde(default = "default_true")]
    pub show_night_light: bool,
}

impl Default for OsdConfig {
    fn default() -> Self {
        Self {
            timeout_ms: DEFAULT_OSD_TIMEOUT_MS,
            bottom_margin: DEFAULT_OSD_BOTTOM_MARGIN,
            show_volume: true,
            show_mic: true,
            show_brightness: true,
            show_kbd_brightness: true,
            show_kbd_layout: true,
            show_lock_keys: true,
            show_power_profile: true,
            show_night_light: true,
        }
    }
}

impl OsdConfig {
    #[must_use]
    pub const fn normalized(mut self) -> Self {
        self.timeout_ms = if self.timeout_ms < MIN_OSD_TIMEOUT_MS {
            MIN_OSD_TIMEOUT_MS
        } else if self.timeout_ms > MAX_OSD_TIMEOUT_MS {
            MAX_OSD_TIMEOUT_MS
        } else {
            self.timeout_ms
        };
        self.bottom_margin = if self.bottom_margin < MIN_OSD_BOTTOM_MARGIN {
            MIN_OSD_BOTTOM_MARGIN
        } else if self.bottom_margin > MAX_OSD_BOTTOM_MARGIN {
            MAX_OSD_BOTTOM_MARGIN
        } else {
            self.bottom_margin
        };
        self
    }
}
