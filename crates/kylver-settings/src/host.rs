// SPDX-License-Identifier: MIT

//! Decoupled [`KylverSettingsHost`] bridge connecting the Settings UI to live disk stores and
//! compositor/shell IPC ([`LiveSettingsHost`]) or deterministic in-memory fixtures for headless
//! unit tests ([`InMemorySettingsHost`]).

mod audio;
mod config_health;
mod display;
mod extensions;
mod input;
mod reload;
mod snapshots;
mod theme_ops;
mod trait_def;

pub use config_health::{ConfigFileKind, ConfigFileStatus, ConfigHealth};

#[cfg(test)]
pub(crate) use display::order_display_layout_commands;
pub(crate) use display::{
    apply_display_layout_with_rollback, build_monitor_set_command, build_night_light_commands,
    order_display_layout_entries,
};
pub use extensions::{
    ExtensionHealth, ExtensionSettingsDescriptor, parse_shell_extensions_payload,
};
pub use input::{discover_cursor_themes, discover_cursor_themes_in, resolve_keybind_entries};
pub use reload::{
    LauncherReloadStatus, ReloadAllReport, ReloadStatus, ReloadSubsystem, SubsystemReloadOutcome,
};
pub use snapshots::*;
pub use theme_ops::copy_theme_file_on_edit;
pub use trait_def::KylverSettingsHost;

#[cfg(test)]
mod tests;

mod in_memory;
mod live;

pub use in_memory::InMemorySettingsHost;
pub use live::LiveSettingsHost;

type HostResult<T = ()> = Result<T, String>;

fn default_layouts() -> Vec<String> {
    vec![
        "kylver.master".to_owned(),
        "kylver.dwindle".to_owned(),
        "kylver.scroll".to_owned(),
        "kylver.floating".to_owned(),
    ]
}
