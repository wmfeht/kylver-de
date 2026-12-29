// SPDX-License-Identifier: MIT

mod card;
mod overlay;
mod state;
mod view;

pub use overlay::WallpaperPickerOverlay;
pub use state::{
    WallpaperPickerAction, WallpaperPickerEffect, WallpaperPickerState, WallpaperRevertSnapshot,
};

pub const WALLPAPER_PICKER_MODAL_ID: &str = "kylver.wallpaper-picker";
pub const WALLPAPER_PICKER_COMMANDS: &[&str] = &[
    WALLPAPER_PICKER_MODAL_ID,
    "picker.wallpaper",
    "wallpaper-picker",
    "picker.background",
];

#[must_use]
pub fn is_wallpaper_picker_id(requested: &str) -> bool {
    let norm = requested.trim();
    WALLPAPER_PICKER_COMMANDS
        .iter()
        .any(|cmd| cmd.eq_ignore_ascii_case(norm))
}

#[cfg(test)]
mod tests;
