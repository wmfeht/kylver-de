// SPDX-License-Identifier: MIT

mod bar_button;
mod card;
mod overlay;
mod state;
mod view;

pub use bar_button::theme_picker_bar_widget;
pub use overlay::ThemePickerOverlay;
pub use state::{ConfirmChoice, ThemePickerAction, ThemePickerEffect, ThemePickerState};

pub const THEME_PICKER_MODAL_ID: &str = "kylver.theme-picker";
pub const THEME_PICKER_COMMANDS: &[&str] = &[
    THEME_PICKER_MODAL_ID,
    "picker.theme",
    "theme-picker",
    "themes",
];

#[must_use]
pub fn is_theme_picker_id(requested: &str) -> bool {
    let norm = requested.trim();
    THEME_PICKER_COMMANDS
        .iter()
        .any(|cmd| cmd.eq_ignore_ascii_case(norm))
}

#[cfg(test)]
mod tests;
