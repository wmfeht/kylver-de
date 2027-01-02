// SPDX-License-Identifier: MIT

pub mod config;
pub mod config_merge;
pub mod coordinator;
mod coordinator_commands;
mod coordinator_lifecycle;
pub mod coordinator_types;
pub mod discovery;
pub mod export_import;
pub mod input_region;
pub mod placement_reducer;
pub mod placement_resolve;
pub mod placement_types;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_reviews;
#[cfg(test)]
mod tests_runtime;

pub use config::{
    ConfigAnchor, DESKTOP_WIDGETS_CONFIG_FILE, DESKTOP_WIDGETS_CONFIG_VERSION,
    DesktopWidgetConfigError, DesktopWidgetPlacement, DesktopWidgetsConfig, ExternalChangeStatus,
    LoadedConfig, MAX_CONFIG_FILE_BYTES, MAX_WIDGETS_PER_OUTPUT, MAX_WIDGETS_SESSION_WIDE,
    NO_DESKTOP_WIDGETS_ENV_VAR, content_digest, default_config_path, is_desktop_widgets_disabled,
    is_desktop_widgets_disabled_from_env, is_valid_identifier, load_config,
    parse_and_validate_config, resolve_config_path, save_config_atomic, validate_config,
    validate_placement,
};
pub use config_merge::{
    check_external_change, detect_conflicting_ids, filter_settings_for_luau,
    merge_settings_preserving_unknown,
};
pub use coordinator::DesktopWidgetCoordinator;
pub use coordinator_types::{
    ControlCommand, CoordinatorPaths, DESKTOP_INBOUND_TARGET_PREFIX, DESKTOP_PLANE_PANEL_PREFIX,
    DesktopPlaneMode, FocusSession, HOT_RELOAD_DEBOUNCE_MS, LiveWidgetInstance, PendingHotReload,
    ResourceFootprint, SwapCandidate, SwapOutcome, WidgetHealthRecord, WidgetHealthStatus,
};
pub use discovery::{
    DesktopCatalog, DiscoveredDesktopPackage, DiscoveryError, collect_desktop_extension_ids,
    discover_desktop_packages, is_desktop_manifest_dir, raw_declares_desktop_kind,
};
pub use export_import::{
    ExportImportError, ImportPreview, SanitizedWidgetExport, apply_import, preview_import,
    sanitize_for_export,
};
pub use input_region::{
    WidgetInputContext, compute_plane_input_region, compute_widget_hit_rects,
    to_protocol_input_region,
};
pub use placement_reducer::{candidate_rect_on_output, reduce_placement_editor};
pub use placement_resolve::resolve_layout;
pub use placement_types::{
    ActiveGesture, DraftSnapshot, DragGestureKind, ExternalConflictPrompt, LogicalOutput,
    ParkReason, ParkedPlacement, PlacementEditorAction, PlacementEditorEffect,
    PlacementEditorState, PlacementLayoutSummary, ResolvedPlacement,
};
