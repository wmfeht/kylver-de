// SPDX-License-Identifier: MIT

mod bar_button;
mod overlay;
mod preview_cache;
mod state;
mod view;
mod view_panes;

pub use bar_button::clipboard_bar_widget;
pub use overlay::ClipboardModalOverlay;
pub(crate) use preview_cache::PreviewCache;
pub use state::{
    ClipboardItem, ClipboardItemKind, ClipboardModalAction, ClipboardModalEffect,
    ClipboardModalState,
};

pub const CLIPBOARD_MODAL_ID: &str = "kylver.clipboard";
pub const CLIPBOARD_COMMANDS: &[&str] = &[
    CLIPBOARD_MODAL_ID,
    "clipboard",
    "clipboard-history",
    "picker.clipboard",
];

#[must_use]
pub fn is_clipboard_modal_id(requested: &str) -> bool {
    let norm = requested.trim();
    CLIPBOARD_COMMANDS
        .iter()
        .any(|cmd| cmd.eq_ignore_ascii_case(norm))
}

#[cfg(test)]
mod tests;
