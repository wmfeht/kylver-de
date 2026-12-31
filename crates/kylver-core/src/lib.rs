// SPDX-License-Identifier: MIT

mod action;
pub mod astronomy;
pub mod decoration;
mod effect;
mod geometry;
pub mod gpu_policy;
pub mod hdr;
pub mod layer_shell;
pub mod layout_contract;
mod layout_engine;
pub mod monitor_identity;
pub mod night_light;
pub mod output;
pub mod overview;
pub mod power;
mod reducer;
pub mod rules;
pub mod session_lock;
pub mod spring;
mod state;
pub mod terminal;
pub mod wallpaper;

pub use action::{
    Action, AudioAction, BrightnessAction, BrightnessTarget, InitialWindowPlacement, KeyChord,
    KeyModifiers, MediaAction, NotificationAction,
};
pub use astronomy::{
    DaylightKind, DaylightTimes, SolarPosition, daylight_times, solar_position, subsolar_point,
};
pub use decoration::{
    BorderDashSpec, BorderFireSpec, BorderGradientSpec, BorderLayerSpec, BorderLiquidMetalSpec,
    BorderPaint, BorderPlacement, BorderPlasmaSpec, BorderWidths, ColorRef, CompiledDecorationSet,
    CornerRadiusSpec, DecorationPatch, DecorationProvider, DecorationRule, DecorationSpec,
    DecorationTransitionSpec, GlowLayerSpec, GlowPlacement, GlowPulseSpec, GradientKind,
    GradientStopSpec, MAX_BLEED_PX, MAX_BLUR_PX, MAX_BORDER_WIDTH_PX, MAX_DECORATION_BORDERS,
    MAX_DECORATION_GLOWS, MAX_DECORATION_GRADIENT_STOPS, MAX_DECORATION_RULES,
    MAX_DECORATION_SHADOWS, MAX_OFFSET_PX, MAX_RADIUS_PX, MAX_SPREAD_PX, MIN_SPREAD_PX,
    PLASMA_EFFECT_MARK_BASE, RadiusKind, RulePredicate, ShadowLayerSpec, StringMatcher,
    WindowDecorationContext,
};
pub use effect::Effect;
pub use geometry::{
    Anchor, DEFAULT_WORKSPACE_COUNT, DecorationStyle, MAX_WORKSPACE_COUNT, MIN_WORKSPACE_COUNT,
    Rect, Size, WindowId, WindowPose, WindowSizeHints, clamp_workspace_count,
};
pub use gpu_policy::{
    CrossGpuPresentationTier, DmabufFormatPair, FeedbackTranche, FeedbackTrancheKind, GpuCandidate,
    GpuClass, GpuPolicyOverrides, GpuSelectionPolicy, SurfaceDmabufFeedbackPlan,
    SurfaceFeedbackInput, SurfaceOverlayState, candidate_matches_spec, card_suffix_for_path,
    classify_gpu_candidate, disambiguate_connector_name, disambiguate_connector_names,
    is_internal_panel_connector, parse_drm_devices_env, parse_hex_sysfs_u32,
    plan_surface_dmabuf_feedback, select_primary_render_gpu,
};
pub use kylver_tokens::{
    DEFAULT_DORMANT_TEARDOWN_DELAY_MS, DEFAULT_PRIMARY_GPU, EdidIdentifier, GpuConfig,
    MonitorIdentity, MonitorKey, MonitorSelector, NormalizedRect, SecondaryCopyMode,
    WorkspaceSwitchingMode,
};
pub use layer_shell::{
    LayerAnchor, LayerArrangeInput, LayerArrangeOutput, LayerExclusiveEdge,
    LayerKeyboardInteractivity, LayerLevel, LayerMargins, LayerPlacement, LayerSurfaceId,
    LogicalRectI32, arrange_output_layers,
};
pub use layout_contract::{
    Direction, DragKind, GesturePhase, LayoutEffects, LayoutEvent, LayoutValue, MovedWindow,
    TabEntrySpec, TabPosition, TabStripSpec, WorkspaceMoveRequest, WorkspaceTarget,
};
pub use layout_engine::{
    LayoutEngine, LayoutInput, LayoutOutput, LayoutWindow, MasterFallbackLayout, WorkspaceSummary,
};
pub use monitor_identity::{
    denormalize_rect_in_output, guard_empty_edid, monitor_selector_matches,
    monitor_selector_specificity, normalize_rect_in_output, resolve_monitor_keys,
};
pub use night_light::{
    DEFAULT_DAY_TEMP_K, DEFAULT_NIGHT_TEMP_K, DEFAULT_TRANSITION_MINS, MAX_NIGHT_LIGHT_TEMP_K,
    MIN_NIGHT_LIGHT_TEMP_K, NightLightConfig, NightLightEvaluation, NightLightMode, clamp_kelvin,
    evaluate_night_light_kelvin,
};
pub use output::{OutputCoreState, OutputId, OutputInsets, ReturnHomeBookmark, WorkspaceKey};
pub use overview::{
    AppCatalogEntry, CELL_INNER_PAD, DEFAULT_MAX_GHOST_CARDS, DEFAULT_OVERVIEW_CARD_GAP,
    DEFAULT_OVERVIEW_CELL_SIZE, DEFAULT_OVERVIEW_LABEL_GAP, DEFAULT_OVERVIEW_LABEL_HEIGHT,
    DEFAULT_OVERVIEW_ZOOM, EMPTY_SECTION_PLACEHOLDER_HEIGHT, GOOD_APP_MATCH_THRESHOLD,
    GOOD_WINDOW_MATCH_THRESHOLD, GlobalOverviewLayout, GlobalOverviewLayoutInput,
    GlobalOverviewSectionInput, GlobalOverviewWindow, MAX_GHOST_CARDS_HARD_CAP,
    MAX_OVERVIEW_CELL_SIZE, MAX_OVERVIEW_FILTER_CHARS, MAX_PENDING_OVERVIEW_LAUNCHES,
    MIN_OVERVIEW_CELL_SIZE, OVERVIEW_BOTTOM_MARGIN, OVERVIEW_FILTER_BAR_TOP_MARGIN,
    OVERVIEW_FILTER_HUD_INSET, OVERVIEW_MAX_CONTAINER_WIDTH, OVERVIEW_SIDE_MARGIN,
    OVERVIEW_TARGET_STRIP_BOTTOM_MARGIN, OVERVIEW_TOP_MARGIN, OverviewCardGeometry,
    OverviewDirection, OverviewFilterResult, OverviewItemId, OverviewLaunchAttempt,
    OverviewLaunchFailure, OverviewLayout, OverviewLayoutInput, OverviewSectionHeaderGeometry,
    OverviewSectionKind, OverviewSelectionNotice, OverviewSelectionNoticeKind, OverviewState,
    OverviewTargetAction, OverviewWindow, ROW_GAP, SECTION_GAP, SECTION_HEADER_GAP,
    SECTION_HEADER_HEIGHT, StashRestorePlan, compute_global_overview_layout,
    compute_overview_poses, derive_overview_cards, filter_overview_items, fuzzy_subsequence_score,
    hit_test_card_or_label, hit_test_card_or_label_scrolled, is_overview_card_in_viewport,
    match_overview_window, rank_global_overview_items, score_app_catalog_entry,
    score_fuzzy_candidate, score_overview_window_fuzzy,
};
pub use power::{
    DesiredOutputPower, DpmsOffSource, InputWakeKind, LidStateSource, LidStateTransition,
    LidUpdateOutcome, OutputPowerState, PowerOutputInput, PowerState, SuspendBarrierInput,
    SuspendBarrierPhase, UserInputOutcome, resolve_output_power,
};
pub use reducer::{clamp_floating_rect_to_usable, reduce, reduce_with_layout};
pub use session_lock::{
    DpmsMode, LidCloseAction, LidCloseOutcome, PowerButtonAction, SessionLockPhase,
    evaluate_lid_close_policy,
};
pub use spring::{ReconciledWindow, SpringConfig, SpringReconciler, SpringScalar};
pub use state::{
    ActiveGrab, CloseOverviewMode, CompositorState, DEFAULT_INNER_GAP, DEFAULT_LAYOUT_ID,
    DEFAULT_MASTER_RATIO, DEFAULT_OUTER_GAP, DWINDLE_LAYOUT_ID, FLOATING_LAYOUT_ID,
    MAX_MASTER_RATIO, MAX_WINDOW_GAP, MIN_MASTER_RATIO, MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH,
    ResizeEdges, SCROLL_LAYOUT_ID, StackDividerGrab, StashSuspendState, WindowState,
};
pub use terminal::{
    FALLBACK_TERMINALS, KYLVER_DEV_TERMINAL_ENV, ResolvedTerminal, TERMINAL_ENV,
    configured_terminal, default_terminal_exec_flags, detect_terminal,
    detect_terminal_display_name, detect_terminal_spec, detect_terminal_spec_with_config,
    detect_terminal_with_config, missing_terminal_message, parse_exec_argv,
    resolve_terminal_spec_with_config_and_env, resolve_terminal_spec_with_env,
    resolve_terminal_with_config_and_env, resolve_terminal_with_env,
};
pub use wallpaper::{
    OutputWallpaperInput, ResolvedWallpaper, SpanSlice, WallpaperSource, compute_span_bbox,
    compute_span_output_rect, compute_span_slice, compute_span_slice_from_crop,
    normalized_to_pixel_rect, resolve_output_wallpaper, resolve_span_source,
};

#[cfg(test)]
mod tests;
