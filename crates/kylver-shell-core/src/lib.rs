// SPDX-License-Identifier: MIT

pub mod a11y;
pub mod cutout;
pub mod desktop_permissions;
pub mod desktop_widgets;
pub mod hardware_dispatch;
pub mod host;
pub mod idle_daemon;
pub mod luau_host;
pub mod overlay_host;
pub mod panel_runtime;
pub mod session_lock;
pub mod signals;
pub mod surface;
pub mod wayland;

pub use cutout::{DEFAULT_CUTOUTS_PATH, DisplayCutouts, NotchSpec};
pub use desktop_permissions::{
    ActivationToken, AuditEntry, AuditLog, AuditOutcome, DispatchProvenance, DispatchRequest,
    DispatchResultMeta, DispatchTicket, DispatchTrigger, EffectivePermission, GrantBinding,
    GrantDecision, GrantKey, GrantRecord, GrantStore, GrantStoreError, InboundAck,
    InboundCallRequest, InboundIpcRegistry, InboundRegistration, IpcPolicyError, OutboundCall,
    OutboundIpcAdapter, PlacementInteractionState, PolicyConfig, PolicyEnforcer, PolicyError,
    ReplyProjection, ServiceProjection, ServiceSources, TimerDeliveryToken, TimerTokenParams,
    default_grants_store_path, project_outbound_reply, project_service, resolve_grants_store_path,
};
pub use desktop_widgets::{
    ConfigAnchor, ControlCommand, CoordinatorPaths, DESKTOP_INBOUND_TARGET_PREFIX,
    DESKTOP_PLANE_PANEL_PREFIX, DESKTOP_WIDGETS_CONFIG_FILE, DESKTOP_WIDGETS_CONFIG_VERSION,
    DesktopCatalog, DesktopPlaneMode, DesktopWidgetConfigError, DesktopWidgetCoordinator,
    DesktopWidgetPlacement, DesktopWidgetsConfig, DiscoveredDesktopPackage, ExportImportError,
    ExternalChangeStatus, ExternalConflictPrompt, ImportPreview, LogicalOutput,
    NO_DESKTOP_WIDGETS_ENV_VAR, ParkReason, ParkedPlacement, PlacementEditorAction,
    PlacementEditorEffect, PlacementEditorState, PlacementLayoutSummary, ResolvedPlacement,
    ResourceFootprint, SanitizedWidgetExport, SwapCandidate, SwapOutcome, WidgetHealthRecord,
    WidgetHealthStatus, WidgetInputContext, apply_import, candidate_rect_on_output,
    check_external_change, collect_desktop_extension_ids, compute_plane_input_region,
    compute_widget_hit_rects, default_config_path, detect_conflicting_ids,
    discover_desktop_packages, filter_settings_for_luau, is_desktop_manifest_dir,
    is_desktop_widgets_disabled, is_desktop_widgets_disabled_from_env, load_config,
    merge_settings_preserving_unknown, parse_and_validate_config, preview_import,
    raw_declares_desktop_kind, reduce_placement_editor, resolve_config_path, resolve_layout,
    sanitize_for_export, save_config_atomic, to_protocol_input_region, validate_config,
};
pub use hardware_dispatch::{
    DEFAULT_MAX_VOLUME, OVER_AMPLIFIED_MAX_VOLUME, dispatch_hardware_command,
    dispatch_hardware_command_with_volume_cap, is_hardware_command_target, resolve_max_volume,
};
pub use host::{
    BarDriverFactory, DEFAULT_LAUNCHER_PANEL_ID, PanelDriverFactory, ShellHost, ShellHostError,
    build_activity_snapshot,
};
pub use idle_daemon::{
    BacklightController, BacklightDimmer, IdleCommandSink, IdleDaemon, IdleTimerSink,
    LOGIND_BUS_NAME, LOGIND_MANAGER_INTERFACE, LOGIND_OBJECT_PATH, LOGIND_SUSPEND_TIMEOUT,
    SysfsBacklightController, is_power_on_battery, suspend_via_logind,
};
pub use luau_host::{
    ActiveModal, ActiveModalState, EXTENSION_EVENT_SLICES, ExtensionEventGuard,
    ExtensionHotReloadGuard, LUAU_HUD_SURFACE_ID, LUAU_MODAL_SURFACE_ID, LUAU_PANEL_SURFACE_ID,
    NOTIFICATION_TOAST_SURFACE_ID, OfflineExtensionEvents, RealHostBridge, WORKSPACES_EXTENSION_ID,
    discover_bundled_extensions_dir, discover_bundled_extensions_dir_with,
    discover_user_extensions_dir, discover_user_extensions_dir_with,
    dispatch_notification_invocation, extension_effective_config_json, resolve_modal_xkb_layout,
    service_event_topic, slice_to_domain, slices_changed, snapshot_domain_to_json,
    spawn_extension_hot_reload, spawn_extension_hot_reload_with_bridge, sync_extensions_config,
    sync_shell_config_to_extensions, wire_service_events_to_extensions,
};
pub use overlay_host::{
    ActivePopout, BackdropClickOutcome, BarAnchorRegistry, BarBleedInsets, BarHitTarget,
    BarSection, BarWidgetAnchor, FOCUS_PRIME_DURATION, FocusPrimePhase, KeyboardPanelSpec,
    LogicalRect, PopoutKind, PopoutTransition, PopupCardSpec, PopupCoordinator,
    TOOLTIP_BORDER_WIDTH, TOOLTIP_FONT_SIZE, TOOLTIP_INITIAL_DELAY, TOOLTIP_LINE_HEIGHT,
    TOOLTIP_MAX_HEIGHT, TOOLTIP_MAX_WIDTH, TOOLTIP_MIN_HEIGHT, TOOLTIP_MIN_WIDTH,
    TOOLTIP_OFFSET_PX, TOOLTIP_PAD_X, TOOLTIP_PAD_Y, TOOLTIP_WARM_WINDOW,
    TOOLTIP_WATCHDOG_INTERVAL, TooltipCommand, TooltipManager, TooltipPhase, TooltipRequest,
    TooltipSnapshot, TooltipStateMachine, TooltipStyle, bar_chrome_local_rect, bar_surface_origin,
    bar_surface_origin_with_bleed, clamp_tooltip_font_scale, compute_bar_bleed_insets,
    compute_panel_tooltip_rect, compute_popup_rect, compute_request_tooltip_rect,
    compute_tooltip_rect, estimate_tooltip_size, estimate_tooltip_size_with_style,
    expand_bar_rect_with_bleed, fallback_anchor_for_section, is_point_in_bar_strip,
    normalize_tooltip_text, tooltip_text_style, translate_bar_rect_to_monitor,
    translate_bar_rect_to_monitor_with_bleed,
};
pub use panel_runtime::{
    ComponentPanelDriver, CpuPanelRuntime, PanelObservation, PanelRuntimeError, RunePanelComponent,
};
pub use session_lock::{
    DEFAULT_RUNE_FRAME_ACK_TIMEOUT, LockAuthOutcome, LockFontSetupFn, LockMediaCommand,
    LockMediaExecutor, LockMediaInfo, LockOutputRecord, LockOutputWallpaper, LockPhase,
    LockPowerAction, LockPowerExecutor, LockRequestReply, LockRuntimeConfig, LockShakeAnimation,
    LockStateMachine, LockStatusSnapshot, LockSurfaceState, LockUiAction, LockViewFn,
    LockWallpaperCache, LockerMediaRuntime, MAX_AVATAR_DECODE_ALLOC, MAX_AVATAR_DIM,
    MAX_AVATAR_FILE_BYTES, MAX_BLURRED_WALLPAPER_HEIGHT, MAX_BLURRED_WALLPAPER_WIDTH,
    MAX_DISPLAYED_PASSWORD_DOTS, MAX_PASSWORD_CHARS, MAX_TARGET_RENDER_DIM,
    MAX_UNBLURRED_WALLPAPER_HEIGHT, MAX_UNBLURRED_WALLPAPER_WIDTH, MAX_WALLPAPER_DECODE_ALLOC,
    MAX_WALLPAPER_DIM, MAX_WALLPAPER_FILE_BYTES, NativeSessionLocker, POWER_CONFIRM_WINDOW,
    PowerConfirmState, PowerTapOutcome, RgbaImageBuffer, SHAKE_AMPLITUDE_PX,
    SHAKE_ANIMATION_DURATION, SessionLockError, WallpaperBackdrop, command_allowed_for_snapshot,
    current_hostname, default_lock_view, dispatch_logind_power_action,
    is_valid_lock_configure_dimensions, is_video_extension, load_bounded_avatar,
};
pub use signals::{ReceivedSignal, ShutdownSignalWatcher, SignalTrigger};
pub use surface::{
    BarEdge, CAPTURE_HUD_SURFACE_ID, CAPTURE_OVERLAY_SURFACE_ID, ComponentHost,
    DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, DpmsMode, HDR_POPOVER_SURFACE_ID, KeyboardMode,
    OSD_HUD_SURFACE_ID, OutputChangeEvent, OutputInfo, PanelBlurRect, PanelDriver, PanelImeState,
    PanelRole, ShellAction, ShellComponent, ShellDispatcher, SurfaceContext, SurfaceLayer,
    SurfacePlacement, SurfaceSpec, TOOLTIP_SURFACE_ID, bar_edge_to_protocol, parse_bar_edge,
};
pub use wayland::{
    KeyRepeatInfo, TextInputEvent, TextInputRequest, TextInputV3State, TouchTracker,
    TrackedTouchEvent, WaylandClientError, WaylandEvent, WaylandPanelHandle, WaylandShellClient,
    WaylandShellState, apply_text_input_requests, translate_linux_button, translate_xkb_key,
};
