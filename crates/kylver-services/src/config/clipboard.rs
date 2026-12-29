// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

pub const DEFAULT_CLIPBOARD_MAX_VISIBLE: u32 = 50;
pub const MIN_CLIPBOARD_MAX_VISIBLE: u32 = 10;
pub const MAX_CLIPBOARD_MAX_VISIBLE: u32 = 200;

pub const DEFAULT_CLIPBOARD_DECODE_MAX_PX: u32 = 320;
pub const MIN_CLIPBOARD_DECODE_MAX_PX: u32 = 128;
pub const MAX_CLIPBOARD_DECODE_MAX_PX: u32 = 512;

pub const DEFAULT_EMOJI_COLUMNS: u32 = 10;
pub const MIN_EMOJI_COLUMNS: u32 = 4;
pub const MAX_EMOJI_COLUMNS: u32 = 12;

pub const DEFAULT_EMOJI_MAX_RECENTS: u32 = 32;
pub const MIN_EMOJI_MAX_RECENTS: u32 = 8;
pub const MAX_EMOJI_MAX_RECENTS: u32 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClipboardModalConfig {
    pub max_visible: u32,
    pub decode_max_px: u32,
}

impl Default for ClipboardModalConfig {
    fn default() -> Self {
        Self {
            max_visible: DEFAULT_CLIPBOARD_MAX_VISIBLE,
            decode_max_px: DEFAULT_CLIPBOARD_DECODE_MAX_PX,
        }
    }
}

impl ClipboardModalConfig {
    #[must_use]
    pub const fn normalized(mut self) -> Self {
        self.max_visible = clamp_u32(
            self.max_visible,
            MIN_CLIPBOARD_MAX_VISIBLE,
            MAX_CLIPBOARD_MAX_VISIBLE,
        );
        self.decode_max_px = clamp_u32(
            self.decode_max_px,
            MIN_CLIPBOARD_DECODE_MAX_PX,
            MAX_CLIPBOARD_DECODE_MAX_PX,
        );
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EmojiPickerConfig {
    pub columns: u32,
    pub max_recents: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub emojis_path: String,
}

impl Default for EmojiPickerConfig {
    fn default() -> Self {
        Self {
            columns: DEFAULT_EMOJI_COLUMNS,
            max_recents: DEFAULT_EMOJI_MAX_RECENTS,
            emojis_path: String::new(),
        }
    }
}

impl EmojiPickerConfig {
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.columns = clamp_u32(self.columns, MIN_EMOJI_COLUMNS, MAX_EMOJI_COLUMNS);
        self.max_recents = clamp_u32(
            self.max_recents,
            MIN_EMOJI_MAX_RECENTS,
            MAX_EMOJI_MAX_RECENTS,
        );
        self.emojis_path = self.emojis_path.trim().to_owned();
        self
    }
}

const fn clamp_u32(value: u32, min: u32, max: u32) -> u32 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}
