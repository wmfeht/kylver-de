// SPDX-License-Identifier: MIT

//! Standalone GPU-free Kylver Desktop Settings application (`org.kylver.Settings`).
//!
//! Renders native Rune UI over the unprivileged `kylver_rune_surface_v1` `memfd` Wayland bridge
//! using [`kylver_shell_core::CpuPanelRuntime`] (`FontSmoothing::Off`, zero Vulkan / `wgpu` /
//! `ash` / `smithay` / `winit`), deriving live theme tokens directly from [`kylver_kit::KylverLook`].

pub mod controls;
pub mod display_identity;
pub mod font_picker;
pub mod host;
pub mod instance;
pub mod observation;
pub mod pages;
mod pointer;
pub mod schema_form;
pub mod search;
pub mod search_results;
pub mod shortcut_conflicts;
pub mod state;
pub mod view;
pub mod watcher;
#[cfg(feature = "wayland")]
pub mod wayland_app;

/// Wayland `xdg_toplevel` `app_id` and desktop `StartupWMClass`.
pub const APP_ID: &str = "org.kylver.Settings";
/// Default logical window width in pixels.
pub const SETTINGS_WIDTH: f32 = 960.0;
/// Default logical window height in pixels.
pub const SETTINGS_HEIGHT: f32 = 720.0;
/// Minimum logical window width in pixels.
pub const MIN_WIDTH: f32 = 760.0;
/// Minimum logical window height in pixels.
pub const MIN_HEIGHT: f32 = 520.0;

pub use controls::{
    LogicalMonitorRect, MONITOR_SNAP_THRESHOLD_PX, MonitorCanvasState, battery_pill,
    level_meter_bar, monitor_arrangement_canvas, readable_accent_ink, signal_badge,
    snap_monitor_position,
};
pub use host::{
    BASE_FONT_SIZE_STOPS, DecorationPackSummary, DisplaysSnapshot, ExtensionHealth,
    ExtensionSettingsDescriptor, HdrSettingsSnapshot, InMemorySettingsHost, InputConfigSnapshot,
    KeybindEntry, KylverSettingsHost, LayoutPluginSummary, LiveSettingsHost, LuauConfigEntry,
    NetworkSettingsSnapshot, NightLightSettings, NotificationsRuntimeStatus, PinnedItemSummary,
    PowerLockSnapshot, ReloadAllReport, ReloadStatus, ReloadSubsystem, ResetGroup, ResetSelection,
    SavedNetworkProfile, SettingsDiagnostics, SubsystemReloadOutcome, TestNotificationOutcome,
    ThemeCatalogEntry, copy_theme_file_on_edit, default_bar_layout, discover_cursor_themes,
    discover_cursor_themes_in, format_theme_display_name, parse_shell_extensions_payload,
    resolve_keybind_entries,
};
pub use instance::{
    FocusAttempt, FocusRequest, PendingFocusRequest, SOCKET_NAME, SingleInstanceServer,
    default_socket_path, focus_existing, focus_existing_at, try_focus_existing,
    try_focus_existing_at,
};
pub use observation::SettingsObservation;
pub use pages::bar::{
    ActiveBarWidgetDrag, BAR_DRAG_ACTIVATE_THRESHOLD_PX, BarDropTarget, BarWidgetDragState,
};
pub use pointer::{dispatch_pointer_button, reconcile_post_frame_recording};
pub use schema_form::SchemaFormTarget;
pub use state::{
    DISPLAY_REVERT_TIMEOUT_SECS, DisplayRevertPending, KeybindFilter, NAV_ENTRIES, NAV_GROUPS,
    NavEntry, NavGroup, NavSection, PageTarget, SettingsPage, SettingsState, ThemeFilter,
    key_event_to_chord, parse_page_target,
};
pub use view::view;
pub use watcher::{ConfigChange, ConfigWatcher, classify_path};
#[cfg(feature = "wayland")]
pub use wayland_app::{MISSING_COMPOSITOR_ERROR, run_wayland_settings};

/// Launches the standalone GPU-free Kylver Settings window, optionally targeting a page or
/// deep-link (`page#section[:connector]`).
///
/// # Errors
/// Returns an error if connecting to the Kylver Wayland compositor fails or the event loop exits
/// with an error.
#[cfg(feature = "wayland")]
pub fn run_settings(initial_target: Option<&str>) -> anyhow::Result<()> {
    let target = initial_target
        .and_then(parse_page_target)
        .unwrap_or_default();
    run_wayland_settings(target)
}
