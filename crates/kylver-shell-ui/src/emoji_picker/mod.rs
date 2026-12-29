// SPDX-License-Identifier: MIT

mod bar_button;
mod catalog;
mod overlay;
mod state;
mod view;

pub use bar_button::emoji_bar_widget;
pub use catalog::EmojiEntry;
pub use overlay::EmojiPickerOverlay;
pub use state::{EmojiPickerAction, EmojiPickerEffect, EmojiPickerState};

pub const EMOJI_PICKER_MODAL_ID: &str = "kylver.emojis";
pub const EMOJI_PICKER_COMMANDS: &[&str] = &[
    EMOJI_PICKER_MODAL_ID,
    "emojis",
    "emoji-picker",
    "picker.emoji",
];

#[must_use]
pub fn is_emoji_picker_id(requested: &str) -> bool {
    let norm = requested.trim();
    EMOJI_PICKER_COMMANDS
        .iter()
        .any(|cmd| cmd.eq_ignore_ascii_case(norm))
}

#[cfg(test)]
mod tests;
