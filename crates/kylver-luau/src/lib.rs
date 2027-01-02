// SPDX-License-Identifier: MIT

pub mod decoration;
pub mod desktop;
pub mod error;
pub mod ext_api;
pub mod ext_manifest;
pub mod ext_runtime;
pub mod ext_watcher;
pub mod host_bridge;
pub mod keybinds;
pub mod layout;
pub mod layout_config;
pub mod manifest;
pub mod sandbox;
pub mod search;
mod search_host_api;
pub mod search_manifest;
pub mod search_plan;
pub mod sync;
pub mod sync_helpers;
pub mod sync_manifest;
pub mod sync_plan;
pub mod universal_copy_paste;
pub mod view_node;
pub mod watcher;
pub mod workflow;

pub use decoration::{
    COMPACT_DECORATION_ID, DecorationPluginRegistry, LEFT_DECORATION_ID, LuauDecorationPlugin,
};
pub use error::{HostError, HostResult, LuauError};
pub use ext_api::{
    ExtensionBindings, HTTP_TIMEOUT_GRACE_MS, MAX_WIDGET_HTTP_TIMEOUT_MS,
    MAX_WIDGET_PROCESS_TIMEOUT_MS, MIN_WIDGET_HTTP_TIMEOUT_MS, POLKIT_SUBMIT_TIMEOUT,
    PROCESS_REAP_GRACE_MS, register_shell_module,
};
pub use ext_manifest::{
    ALLOWED_DESKTOP_CAPABILITIES, ALLOWED_SERVICE_SCOPES, ArgSchema, CompiledDesktopRule,
    DESKTOP_API_VERSION, DesktopAspect, DesktopPermissionTable, DesktopPermissions,
    DesktopRuleDescriptor, DesktopRuleKind, DesktopSpec, EnumOption, ExtensionCapability,
    ExtensionKind, ExtensionManifest, IpcCallRule, IpcCallTrigger, IpcPermissions, IpcReceiveRule,
    MAX_DESKTOP_OUTPUT_BYTES, MAX_DESKTOP_TIMEOUT_MS, MAX_SCHEMA_DEPTH, ManifestSource,
    ModalChrome, ModalKeyPolicy, ModalPlacement, ModalSpec, ProcessPermissions, ProcessRunRule,
    ProcessTrigger, ServicesPermissions, SettingFieldKind, SettingFieldSchema,
    compile_desktop_permissions, compute_package_digest, resolve_and_validate_settings,
    validate_settings_schema,
};
pub use ext_runtime::{
    BarRenderOutcome, DEFAULT_BAR_RENDER_WAIT, DEFAULT_INTERRUPT_BUDGET, DEFAULT_WALL_BUDGET,
    DEFAULT_WIDGET_STALE_TIMEOUT, ExtensionDiagnostics, ExtensionHandle, ExtensionManager,
    ExtensionStatus, ExtensionSummary, InFlightGuard, ModalCtx, ModalOpenOutcome, MonitorCtx,
    OverlayCtx, PanelCtx,
};
pub use ext_watcher::{ExtensionReloadEvent, ExtensionWatcher};
pub use host_bridge::{
    HostBridge, HttpRequest, HttpResponse, MAX_TIMER_MS, MAX_TIMERS_PER_EXT, MIN_AFTER_MS,
    MIN_EVERY_MS, MIN_WALL_CLOCK_MS, NoopHostBridge, OverlayInputMode, ProcessRunOutput,
    ProcessRunRequest, ProcessSpawnRequest, ServiceDomain, TimerSpec, UiCommand, XdgPaths,
};
pub use keybinds::{
    BUILTIN_KEYBINDS, DEFAULT_RESIZE_STEP_PX, KeybindCategory, KeybindOverrides, KeybindSpec,
    LockscreenKeybindPolicy, MAX_RESIZE_STEP_PX, MIN_RESIZE_STEP_PX, builtin_keybind_by_id,
    default_keybinds_path, detect_conflicts, format_key_chord, validate_chord,
};
pub use layout::{
    DEFAULT_DWINDLE_LAYOUT_ID, DEFAULT_FLOATING_LAYOUT_ID, DEFAULT_MASTER_LAYOUT_ID,
    DEFAULT_SCROLL_LAYOUT_ID, LayoutPluginRegistry, LuauLayoutPlugin,
};
pub use layout_config::{
    OutputWorkspaceLayoutConfig, WorkspaceLayoutConfig, default_layouts_config_path,
};
pub use manifest::{Capability, DefaultValue, FocusPolicy, PluginKind, PluginManifest};
pub use sandbox::{DEFAULT_DECORATION_BUDGET, DEFAULT_LAYOUT_BUDGET};
pub use search::{
    DEFAULT_SEARCH_BUDGET, MAX_SEARCH_MANIFEST_BYTES, MAX_SEARCH_SCRIPT_BYTES,
    SEARCH_VM_MEMORY_LIMIT_BYTES, SearchProviderPlugin, discover_search_plugins_with_sources,
};
pub use search_manifest::{
    DEFAULT_SEARCH_PROVIDER_PRIORITY, MAX_PREDICATE_ALIASES, MAX_PREDICATES_PER_PROVIDER,
    NormalizedPredicate, PredicateKind, PredicateSpec, SearchCapability, SearchProviderManifest,
};
pub use search_plan::{
    FzfMatchOutput, MAX_SEARCH_ROWS, MAX_SEARCH_SPANS, MAX_SEARCH_TEXT_BYTES, SearchActionOutput,
    SearchCalcEvalOutput, SearchCommandHistoryInput, SearchFeaturesInput, SearchHostData,
    SearchIndexedFileInput, SearchMatchSpan, SearchMenuItemInput, SearchQueryInput,
    SearchRecentFileInput, SearchResponseOutput, SearchResultRowOutput, SearchWindowInput,
};
pub use sync::{
    DEFAULT_SYNC_BUDGET, MAX_MANIFEST_BYTES, MAX_SCRIPT_BYTES, MAX_TEMPLATE_BYTES,
    MAX_TEMPLATES_PER_PLUGIN, SYNC_VM_MEMORY_LIMIT_BYTES, SyncPlugin, classify_sync_dir_source,
    discover_sync_plugins, discover_sync_plugins_with_sources,
};
pub use sync_helpers::{
    MAX_TEMPLATE_FILTERS, MAX_TEMPLATE_OUTPUT_BYTES, MAX_TEMPLATE_PATH_SEGMENTS,
    MAX_TEMPLATE_PLACEHOLDERS, register_sync_helpers,
};
pub use sync_manifest::{
    MAX_COMMAND_ARGS, SyncCategory, SyncCommandRule, SyncDbusRule, SyncDefaultMode, SyncDetectSpec,
    SyncManifest, SyncPermissions, SyncSignalKind, SyncSignalRule, is_forbidden_dbus_destination,
    is_forbidden_shell_program, is_forbidden_sync_path, normalize_sync_logical_path,
};
pub use sync_plan::{
    ColorSchemePreference, MAX_APPEND_ARRAYS, MAX_CONTENT_BYTES, MAX_INI_ENTRIES, MAX_JSON_NODES,
    MAX_RELOAD_ACTIONS, MAX_SYNC_OPS, MAX_TOTAL_PLAN_BYTES, ManagedBlockPlacement, ReloadAction,
    SyncAppearanceInput, SyncContextInput, SyncInputSettings, SyncOp, SyncPathsInput, SyncPlan,
    SyncScalar, SyncWallpaperInput, derive_palette_summary,
};
pub use universal_copy_paste::{
    UniversalCopyPasteAction, UniversalCopyPasteDecision, UniversalCopyPastePolicy,
};
pub use view_node::{
    ActionBinding, ActionRef, Align, BarSlotKind, BoxShadowSpec, ButtonVariant, CanvasOp,
    CanvasPoint, ChoiceOption, EdgeInsets, EffectSequencePreset, EffectSequenceSpec, FontWeight,
    IconSource, ImageAnchor, ImageFit, Justify, LinearGradientSpec, LinearGradientStop,
    LoopOpacitySpec, LoopRotateSpec, MAX_VIEW_NODE_DEPTH, MAX_VIEW_NODES, NodeProps, NodeStyle,
    ScrollAxis, SliderTick, SpringSpec, SurfaceEffectsRole, TextAlign, TransitionSpec, ViewNode,
    register_ui_module,
};
pub use watcher::{PluginWatcher, ReloadEvent};
pub use workflow::{
    ActiveKeybind, DEFAULT_KEYBINDS_WORKFLOW_ID, LuauWorkflowPlugin, WorkflowContext,
    WorkflowRegistry, action_allowed_when_locked, action_allowed_when_locked_with_policy,
    action_is_repeatable,
};

#[cfg(test)]
mod extension_tests;

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    mod layout_plugins;
    mod layouts;
    mod workflows;

    fn bundled_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }
}
