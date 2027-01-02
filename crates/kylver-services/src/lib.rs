// SPDX-License-Identifier: MIT

pub mod autostart;
pub mod bluetooth;
pub mod calibration;
pub mod clipboard_history;
pub mod clock;
pub mod color_profile;
pub mod compositor;
pub mod config;
pub mod desktop_process;
pub mod diagnostics;
pub mod editor;
pub mod fcitx5;
pub mod file_chooser;
pub mod fs_watch;
pub mod icon_lookup;
pub mod idle;
pub mod io_host;
pub mod launcher;
pub mod media;
pub mod monitor;
pub mod network;
pub mod notifications;
pub mod pam;
pub mod pipewire;
pub mod polkit;
pub mod portal_picker;
pub mod power;
pub mod sync;
pub mod system_cpu;
pub mod theme;
pub mod thumbnails;
pub mod tray;
pub mod tz;
pub mod updates;

mod hub;
mod parent_death;

use thiserror::Error;

pub use updates::{
    UPDATE_AVAILABLE_SYNC_TAG, UPDATE_CHECK_DISABLE_ENV, UPDATE_OPEN_ACTION_KEY,
    UPDATE_RESTART_SYNC_TAG, UPDATE_SKIP_ACTION_PREFIX, UpdatePaths, UpdateService,
    parse_update_skip_action_key, update_skip_action_key,
};

pub use autostart::{
    AutostartEntry, AutostartSource, NewAutostartSpec, create_autostart_entry,
    create_autostart_entry_in, default_system_autostart_dirs, default_user_autostart_dir,
    is_applicable_to_kylver, list_autostart_entries, list_autostart_entries_in,
    remove_autostart_entry, remove_autostart_entry_in, set_autostart_enabled,
    set_autostart_enabled_in, validate_autostart_id,
};
pub use bluetooth::{BluetoothAdapter, BluetoothDevice, BluetoothService, BluetoothSnapshot};
pub use clipboard_history::{
    ClipboardEntry, ClipboardEntryType, ClipboardHistoryPaths, ClipboardHistoryService,
};
pub use clock::{
    ClockSnapshot, duration_until_next_minute, duration_until_next_minute_from,
    duration_until_next_second, duration_until_next_second_from,
};
pub use color_profile::{
    ColorProfileExportRequest, ColorProfileExportSource, ColorProfileFormat, ImportedColorProfile,
    PROFILES_DIR_REL as COLOR_PROFILES_DIR_REL, choose_color_profile_open_blocking,
    choose_color_profile_open_via_portal, choose_color_profile_save_blocking,
    choose_color_profile_save_via_portal, color_profile_open_filters, default_export_filename,
    default_profiles_dir as default_color_profiles_dir, export_color_profile,
    validate_and_import_color_profile,
};
pub use compositor::{KylverCompositorSnapshot, layout_icon_for, primary_output_summary};
pub use config::{
    AppearanceConfig, AudioPreferencesConfig, BarBackgroundMode, BarConfig, BarDisplayMode,
    BarEdge, BarLayoutConfig, BarPosition, BarZone, CaptureConfig, ClipboardModalConfig,
    DEFAULT_ANNOTATE_COMMAND, DEFAULT_CLIPBOARD_DECODE_MAX_PX, DEFAULT_CLIPBOARD_MAX_VISIBLE,
    DEFAULT_DPMS_SECS, DEFAULT_EMOJI_COLUMNS, DEFAULT_EMOJI_MAX_RECENTS, DEFAULT_FLOATING_MARGIN_X,
    DEFAULT_FLOATING_MARGIN_Y, DEFAULT_IDLE_DIM_PERCENT, DEFAULT_LAUNCHER_BACKDROP_DIM,
    DEFAULT_LAUNCHER_TOP_INSET_PX, DEFAULT_MAX_RECENT, DEFAULT_OSD_BOTTOM_MARGIN,
    DEFAULT_OSD_TIMEOUT_MS, DEFAULT_POWER_CHARGE_LIMIT_PCT, DEFAULT_SCROLLBAR_HOVER_WIDTH,
    DEFAULT_SUSPEND_SECS, DEFAULT_WORKSPACE_COUNT, EmojiPickerConfig, ExtensionsConfig,
    GeneralConfig, IdleConfig, LauncherConfig, LayeredShellConfig, LayeredShellConfigError,
    LidCloseAction, LidCloseOutcome, LockConfig, LockScreenConfig, MAX_BAR_HEIGHT_SCALE,
    MAX_CLIPBOARD_DECODE_MAX_PX, MAX_CLIPBOARD_MAX_VISIBLE, MAX_EMOJI_COLUMNS,
    MAX_EMOJI_MAX_RECENTS, MAX_FLOATING_MARGIN, MAX_IDLE_DIM_PERCENT, MAX_IDLE_TIMEOUT_SECS,
    MAX_LAUNCHER_BACKDROP_DIM, MAX_LAUNCHER_TOP_INSET_PX, MAX_OSD_BOTTOM_MARGIN,
    MAX_OSD_TIMEOUT_MS, MAX_POWER_CHARGE_LIMIT_PCT, MAX_RECENT_LIMIT, MAX_SCROLLBAR_HOVER_WIDTH,
    MAX_WORKSPACE_COUNT, MIN_BAR_HEIGHT_SCALE, MIN_CLIPBOARD_DECODE_MAX_PX,
    MIN_CLIPBOARD_MAX_VISIBLE, MIN_EMOJI_COLUMNS, MIN_EMOJI_MAX_RECENTS, MIN_IDLE_DIM_PERCENT,
    MIN_OSD_BOTTOM_MARGIN, MIN_OSD_TIMEOUT_MS, MIN_POWER_CHARGE_LIMIT_PCT,
    MIN_SCROLLBAR_HOVER_WIDTH, MIN_WORKSPACE_COUNT, OsdConfig, POWER_CONFIRM_EXTENSION_IDS,
    POWER_CONFIRM_SETTING_KEY, PowerButtonAction, PowerConfirmPolicy, PowerPolicyConfig,
    PowerTriggerAction, SYSTEM_SHELL_CONFIG_PATH, ScrollbarsConfig, ShellConfig, SystemBellMode,
    WorkspaceSwitchingMode, clamp_workspace_count, default_shell_config_path,
    evaluate_lid_close_policy, format_toml_pretty, is_bar_widget_mounted, kylver_cache_dir,
    kylver_config_dir, kylver_state_dir, merge_toml_tables, parse_toml,
    power_confirm_extension_overrides, shell_config_layers_for_env, write_file_atomic_private,
};
pub use desktop_process::{
    BUILTIN_DESKTOP_PROCESS_PROFILES, BWRAP_PATH, BwrapDesktopProcessRunner,
    DESKTOP_PROCESS_MAX_OUTPUT_BYTES, DESKTOP_PROCESS_MAX_TIMEOUT_MS, DesktopProcessFuture,
    DesktopProcessOutcome, DesktopProcessProfile, DesktopProcessRequest, DesktopProcessRunner,
    FakeDesktopProcessRunner, build_bwrap_args, lookup_desktop_process_profile,
};
pub use editor::{
    EditorTarget, OpenEditorOutcome, ResolvedEditor, detect_editor_display_name,
    detect_editor_display_name_with_terminal, open_in_editor, open_in_editor_with_terminal,
    prepare_editor_target, resolve_editor_command, resolve_editor_command_with_env,
    resolve_editor_command_with_terminal,
};
pub use fcitx5::{Fcitx5Group, Fcitx5InputMethod, Fcitx5Profile, Fcitx5Service, Fcitx5Snapshot};
pub use file_chooser::{
    FileChooserDialog, FileChooserFilter, FileChooserFilterRule, OpenFileRequest, SaveFileRequest,
    build_open_file_options, build_save_file_options, open_file_via_portal,
    parse_file_chooser_response, save_file_via_portal,
};
pub use fs_watch::{
    DEFAULT_DEBOUNCE, WatchGuard, WatchTarget, dir_watch_targets, file_watch_targets,
    spawn_debounced_watcher,
};
pub use icon_lookup::{
    DEFAULT_ICON_CACHE_CAPACITY, MAX_RASTER_ICON_ALLOC_BYTES, MAX_RASTER_ICON_DIMENSION,
    RasterIcon, XdgIconCache, default_xdg_icon_dirs, detect_active_icon_themes,
    detect_active_icon_themes_from, is_symbolic_icon, load_raster_icon, resolve_xdg_icon,
    resolve_xdg_icon_with_themes,
};
pub use idle::{
    AppInhibitor, IdleAction, IdleMonitorConfig, IdleMonitorStatus, IdleNotificationKind,
    IdleService, IdleSnapshot, IdleStateMachine,
};
pub use io_host::{
    HttpHostRequest, HttpHostResponse, ProcessRunResult, ProcessRunSpec, ProcessSpawnSpec,
    TcpSocketManager, UnixSocketManager,
};
pub use kylver_core::detect_terminal_display_name;
pub use launcher::{
    APP_OVERRIDES_VERSION, APPS_PROVIDER_ID, APPS_PROVIDER_PRIORITY, AppBadge, AppColorPreset,
    AppColorValue, AppIconOverride, AppOverride, AppOverrideStore, AppsProvider, BuiltInMenuRoute,
    CALCULATOR_ITEM_ID_PREFIX, CALCULATOR_PROVIDER_ID, CALCULATOR_PROVIDER_PRIORITY,
    CALCULATOR_RESULT_SCORE, COMMAND_RUNNER_PROVIDER_ID, COMMAND_RUNNER_PROVIDER_PRIORITY,
    CalcDiagnostic, CalcError, CalcResult, CalculatorProvider, CommandHistoryEntry,
    CommandHistoryStore, CommandLaunchEnv, CommandRunnerProvider, ConflictFallback,
    DEFAULT_FILE_INDEX_BUDGET, DEFAULT_FILE_INDEX_MAX_DEPTH, DEFAULT_FILE_INDEX_MAX_ENTRIES,
    DEFAULT_PROVIDER_PRIORITY, DEFAULT_SEARCH_RESULT_LIMIT, DesktopApp, DisplayRow,
    EMOJI_ICON_PREFIX, FILES_PROVIDER_ID, FILES_PROVIDER_PRIORITY, FileIndex, FileIndexLimits,
    FilesProvider, Frecency, FzfMatch, GENERATED_TREE_GLOBS, INDEX_TIME_BUDGET,
    INITIAL_DIRECTORY_BATCH, IndexOptions, IndexedFile, IndexedFileMatch,
    LAUNCHER_CONFLICT_MANAGE_ACTION_KEY, LAUNCHER_HISTORY_MAX_ENTRIES,
    LAUNCHER_HISTORY_MAX_TOTAL_RANK, LAUNCHER_HISTORY_VERSION, LauncherActionKind,
    LauncherHistoryData, LauncherHistoryEntry, LauncherHistoryStore, LauncherProviderDiagnostics,
    LauncherRefreshReport, LauncherSnapshot, LuauSearchProvider, MAX_COMMAND_HISTORY,
    MAX_EMOJI_BYTES, MAX_EXPRESSION_BYTES, MAX_INDEX_DEPTH, MAX_INDEX_ENTRIES,
    MAX_PENDING_DIRECTORIES, MAX_PIN_SHORTCUT_SLOTS, MAX_RECURSION_DEPTH, MENU_PROVIDER_ID,
    MENU_PROVIDER_PRIORITY, MENU_TREE_PROVIDER_ID, MENU_TREE_PROVIDER_PRIORITY,
    MIN_REFRESH_INTERVAL, MenuItem, MenuKind, MenuProvider, MenuTree, MenuTreeProvider,
    OPEN_WINDOW_PROVIDER_ID, OPEN_WINDOW_PROVIDER_PRIORITY, OpenWindowEntry, OpenWindowProvider,
    PIN_SLOT_DIGITS, PIN_SLOT_LABELS, PUBLISH_INTERVAL, PathExecutableIndex, PathMatcher,
    PathQuery, PinEntry, PinStore, PinTarget, PinnedChild, PowerActionKind,
    ProviderConflictDiagnostic, ProviderRegistry, ProviderRuntimeDiagnostic,
    RECENT_FILE_PROVIDER_ID, RECENT_FILE_PROVIDER_PRIORITY, RELOAD_THEME_ITEM_ID, RESULT_LIMIT,
    RecentFile, RecentFileProvider, RecentFilesStatus, RemovedPin, ResolvedAppAppearance,
    ResolvedPin, ResolvedRoute, ResolvedWindowIcon, RowSection, SEARCH_PROVIDERS_DIR_ENV_VAR,
    SearchContext, SearchCoverage, SearchEvent, SearchExclusions, SearchFeatures, SearchHandle,
    SearchItem, SearchLimits, SearchProvider, SearchProviderPolicy, SharedIndex, SplitHighlights,
    TextScore, apply_app_overrides_to_menu_tree, assign_pin_shortcut_slots, build_command_line,
    build_command_line_with_env, build_command_runner_rows, build_exec_command_with_terminal,
    build_kylver_menu_tree, build_provider_registry_from_dirs,
    build_provider_registry_from_dirs_with_policy, build_provider_registry_from_dirs_with_settings,
    built_in_registry, compare_match_score, custom_emoji_from_icon, default_app_overrides_path,
    default_command_history_path, default_launcher_history_path, digit_to_pin_index,
    discover_search_provider_dirs, ensure_reload_theme_item, evaluate_expression, evaluate_query,
    find_desktop_app_for_window, format_hex_rgb, frecency_boost, fzf_score, fzf_score_token,
    is_implicit_calc_query, load_single_luau_provider, normalize_display_name, normalize_hex_rgb,
    parse_command_runner_query, parse_hex_rgb_bytes, pin_slot_digit, pin_slot_label,
    pin_slot_shortcut, remove_recent_file, remove_recent_xbel_entry, resolve_app_appearance,
    resolve_window_icon, sanitize_window_icon_name, scan_path_executables,
    scan_path_executables_from, search_provider_policy, spawn_command_line,
    spawn_command_line_with_env, valid_app_desktop_id, validate_display_name,
};
pub use media::{MediaService, MediaSnapshot, MprisPlayer, PlaybackStatus};
pub use monitor::{
    BacklightStatus, BrightnessBackend, BrightnessWriteQueue, DEFAULT_BRIGHTNESS_CACHE_TTL,
    DEFAULT_BRIGHTNESS_WRITE_DEBOUNCE, DEFAULT_BRIGHTNESS_WRITE_HOLDOFF, DEFAULT_DDCUTIL_TIMEOUT,
    DEFAULT_MONITOR_WRITE_DEBOUNCE, DEFAULT_SYSFS_WRITE_DEBOUNCE, DdcBrightnessProvider,
    DdcDetectedDisplay, DdcError, DdcFuture, DdcTransport, DdcWriteDebouncer, DdcutilTransport,
    DisplayBrightnessInfo, I2cDeviceAccess, InMemoryDdcTransport, KbdBacklightStatus,
    MonitorBrightnessEntry, MonitorBrightnessService, MonitorSnapshot, OutputBrightnessHint,
    OutputDescriptor, UPOWER_KBD_BACKLIGHT_BUS_NAME, UPOWER_KBD_BACKLIGHT_INTERFACE,
    UPOWER_KBD_BACKLIGHT_OBJECT_PATH, WriteSchedule, adjust_backlight_percent,
    adjust_backlight_percent_in, adjust_kbd_backlight_percent, adjust_kbd_backlight_percent_in,
    discover_connector_i2c_buses, discover_connector_i2c_buses_in, is_internal_connector,
    match_detected_display_bus, parse_ddcutil_detect_terse, parse_ddcutil_getvcp_terse,
    probe_i2c_access, probe_i2c_access_in, read_all_monitor_brightness,
    read_all_monitor_brightness_in, read_backlight_status, read_backlight_status_in,
    read_kbd_backlight_status, read_kbd_backlight_status_in, set_backlight_percent,
    set_backlight_percent_in, set_kbd_backlight_percent, set_kbd_backlight_percent_in,
    set_kbd_backlight_via_upower, set_monitor_brightness, set_monitor_brightness_in,
};
pub use network::{
    ConnectivityState, NetworkDeviceInfo, NetworkKind, NetworkService, NetworkSnapshot,
    NetworkStats, WifiAccessPoint,
};
pub use notifications::{
    ActiveToast, IncomingNotification, InvokeTarget, NotificationAction, NotificationAnchor,
    NotificationCloseReason, NotificationPaths, NotificationRecord, NotificationRule,
    NotificationService, NotificationSnapshot, NotificationUrgency, NotificationsConfig,
    NotifyOutcome, STASH_RESUME_RETRY_ACTION_PREFIX, STASH_RESUME_SYNC_TAG_PREFIX,
    SuppressionReason, parse_stash_resume_retry_action_key, stash_resume_retry_action_key,
    stash_resume_sync_tag,
};
pub use pam::{
    ACCOUNTS_SERVICE_ICONS_DIR, DEFAULT_PAM_DIR, DEFAULT_PAM_SERVICE, FALLBACK_PAM_SERVICE,
    INITIAL_SECRET_CAPACITY, MockPamAuthenticator, PamAuthRequest, PamAuthResponse, PamAuthResult,
    PamAuthWorker, PamAuthenticator, PamWorkerSubmitError, SecretBuffer, SystemPamAuthenticator,
    current_display_name, current_username, discover_user_avatar, discover_user_avatar_in,
    is_pam_service_configured, is_pam_service_configured_in, map_pam_status,
    parse_gecos_display_name, resolve_pam_service, resolve_pam_service_in, resolve_username_with,
    zeroize_bytes,
};
pub use pipewire::{
    AudioDevice, AudioDeviceIdentity, AudioMoveErrorCode, AudioMoveOutcome, AudioMoveRequest,
    AudioMoveStatus, AudioObjectHandle, AudioRouteStore, AudioRoutingCapabilities,
    AudioRoutingSnapshot, AudioStream, AudioStreamDirection, AudioStreamRouting,
    DeviceTargetResolution, MicPeakSnapshot, ObservedAudioLink, ObservedRoute, PipeWireNode,
    PipeWireService, PipeWireSnapshot, RememberRouteRequest, RememberRouteUpdate,
    SavedAudioDeviceTarget, SavedAudioRoute, SavedAudioRouteKey,
};
pub use polkit::{
    DEFAULT_EXPECT_TTL, DEFAULT_POLKIT_HELPER_PATH, DEFAULT_POLKIT_HELPER_SOCKET,
    DEFAULT_UDISKSCTL_PROGRAM, DRIVE_UNLOCK_ACTION_ID, ExpectationReceipt, HelperLine,
    POLKIT_AGENT_INTERFACE, POLKIT_AGENT_PATH, POLKIT_AUTHORITY_INTERFACE, POLKIT_AUTHORITY_PATH,
    POLKIT_BUS_NAME, POLKIT_HELPER_CANDIDATE_PATHS, POLKIT_HELPER_ENV_VAR, PolkitAgent,
    PolkitDbusError, PolkitHelperConfig, PolkitIdentity, PolkitPrompt, PolkitPromptKind,
    PolkitPromptStatus, PolkitRequester, PolkitSnapshot, SecretBytes, SubmitOutcome,
    command_matches, detect_pkexec_requester, detect_pkexec_requester_in, lookup_username_by_uid,
    parse_helper_line, parse_polkit_identities, parse_username_from_passwd,
    resolve_polkit_helper_path, resolve_polkit_helper_path_with, validate_block_device_path,
    validate_polkit_cookie, validate_polkit_username,
};
pub use portal_picker::{
    InputCaptureApprovalDecision, InputCaptureApprovalSpec, PORTAL_PICKER_BUS_NAME,
    PORTAL_PICKER_INTERFACE, PORTAL_PICKER_OBJECT_PATH, PortalCandidate, PortalPickerDbusError,
    PortalPickerMode, PortalPickerOptions, PortalPickerReply, PortalPickerRequest,
    PortalPickerService, PortalPickerSnapshot, PortalSourceKind, REMOTE_DESKTOP_DEVICE_MASK,
    RemoteDesktopApprovalDecision, RemoteDesktopApprovalSpec, ShortcutApprovalDecision,
    ShortcutApprovalItem, ShortcutsApprovalSpec, WALLPAPER_PREVIEW_CONFIRM_ID,
    WallpaperPreviewSpec, parse_configure_shortcuts_payload, parse_input_capture_payload,
    parse_pick_sources_payload, parse_remote_desktop_payload, parse_wallpaper_preview_payload,
    validate_request_id,
};
pub use power::{
    BatterySnapshot, BatteryState, BatteryUsageHistory, BatteryUsageSample, ChargeLimitSnapshot,
    DEFAULT_CHARGE_LIMIT_PERCENT, HourlyBatteryBucket, LOGIND_BUS_NAME, LOGIND_MANAGER_INTERFACE,
    LOGIND_OBJECT_PATH, MAX_CHARGE_LIMIT_PERCENT, MIN_CHARGE_LIMIT_PERCENT, PowerCapabilities,
    PowerProfileSnapshot, PowerService, PowerSnapshot, SessionPowerAction,
    default_charge_limit_state_path, logind_can_result_is_allowed, read_charge_limit,
    read_charge_limit_in, write_charge_limit_in,
};
pub use sync::{
    DEFAULT_SYNC_DEBOUNCE_MS, DetectEnv, HostDetectEnv, HostReloadRunner, MAX_RELOAD_PIPE_BYTES,
    MAX_SYNC_DEBOUNCE_MS, MAX_SYNC_READ_BYTES, MAX_SYNC_READ_FILES_PER_PATTERN,
    MAX_SYNC_TARGET_READ_BYTES, MIN_SYNC_DEBOUNCE_MS, MockDetectEnv, MockReloadRunner,
    OwnedFileRecord, RELOAD_COMMAND_TIMEOUT, RecordedDbusCall, ReloadRunner,
    SYNC_LEDGER_SCHEMA_VERSION, SYSTEM_FLATPAK_APP_DIR, SyncConfig, SyncLedger,
    SyncPluginDescriptor, SyncRuntimeInputs, SyncService, TargetLedgerEntry, TargetUserConfig,
    apply_ini_merge, apply_json_merge, apply_managed_block, apply_toml_merge,
    create_first_touch_backup, default_sync_config_path, detect_target, expand_sync_path,
    find_matching_pids_in, find_matching_pids_with_uids_in, format_gsettings_value,
    gsettings_values_equal, parse_proc_status_real_uid, parse_proc_status_uids,
    read_allowed_sync_files, read_regular_file_bounded, read_regular_file_bounded_optional,
    resolve_safe_symlink_destination, sanitize_target_dir_name, sha256_hex,
    strip_jsonc_comments_and_trailing_commas, strip_managed_block, sync_backups_dir_with_env,
    sync_config_path_with_env, sync_ledger_path_with_env, unified_diff, verify_safe_write_target,
};
pub use system_cpu::{
    CpuCounters, SystemCpuSample, SystemCpuSampler, compute_cpu_percent, parse_proc_stat_cpu,
};
pub use theme::{
    BUNDLED_PRESET_NAMES, DEFAULT_PRESET_NAME, OutputWallpaperEntry,
    SUPPORTED_WALLPAPER_EXTENSIONS, SYSTEM_THEME_PATH, SYSTEM_THEMES_DIR, SYSTEM_WALLPAPERS_DIR,
    SemanticTokens, ThemeCatalogEntry, ThemeCatalogInfo, ThemeCurrentInfo, ThemeOverride,
    ThemeOwnership, ThemePaletteSummary, ThemeService, ThemeSnapshot, ThemeStore,
    ThemeWallpaperSelection, WallpaperCatalogEntry, WallpaperEntry, WallpaperFit, WallpaperImage,
    WallpaperMode, WallpaperOutputTarget, WallpaperOutputsInfo, WallpaperState,
    available_theme_catalog_in_dirs, available_theme_names_in_dirs, bundled_preset_names,
    bundled_presets, choose_wallpaper_image_via_portal, decode_file_uri, default_themes_dirs,
    default_wallpaper_dirs, discover_wallpapers_in_dirs, file_chooser_available,
    format_theme_display_name, has_session_bus_env, import_wallpaper_to_dir,
    is_supported_wallpaper_path, is_system_wallpaper_dir, normalize_theme_slug,
    pictures_wallpapers_dir, preset_by_name, resolve_theme_default, resolve_theme_in_dirs,
    resolve_wallpaper_outputs, slug_from_theme_name, user_theme_path, user_themes_dir,
    user_wallpaper_state_path, user_wallpapers_dir, validate_clone_theme_name, validate_theme_slug,
};
pub use thumbnails::{GenerationOutcome, ThumbnailManager, ThumbnailReady};
pub use tray::{TrayItem, TrayMenuItem, TrayPixmapMeta, TrayService, TraySnapshot, TrayStatus};
pub use tz::{
    DaylightKind, DaylightTimes, LunarPhase, LunarPhaseName, SolarPosition, TimezoneInfo,
};

pub use hub::{
    CaptureServiceSnapshot, RecentCaptureEntry, SCREENSHOT_ANNOTATE_ACTION_KEY, ServiceHub,
    ServicePaths, ServiceSlice, ShellDecorationSnapshot, ShellSnapshot, SliceRevisions,
    annotated_output_path, build_annotate_command, resolve_shell_decoration_from_roots,
};

#[derive(Debug, Error)]
pub enum ServiceError {
    #[error("service I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("TOML parse error: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("TOML serialize error: {0}")]
    TomlSerialize(#[from] toml::ser::Error),
    #[error("theme token error: {0}")]
    Token(#[from] kylver_tokens::TokenError),
    #[error("filesystem watcher error: {0}")]
    Watch(String),
    #[error("configuration error: {0}")]
    Config(String),
    #[error("launcher error: {0}")]
    Launcher(String),
    #[error("failed to spawn `{command}`: {source}")]
    Spawn {
        command: String,
        #[source]
        source: std::io::Error,
    },
    #[error("image decode error: {0}")]
    Image(String),
    #[error("D-Bus error: {0}")]
    Dbus(String),
    #[error("HTTP error: {0}")]
    Http(String),
    #[error("invalid arguments: {0}")]
    InvalidArgs(String),
    #[error("permission denied: {0}")]
    PermissionDenied(String),
}

#[must_use]
pub fn resolve_default_shell_decoration(tokens: &SemanticTokens) -> ShellDecorationSnapshot {
    resolve_shell_decoration_from_roots(
        kylver_luau::DecorationPluginRegistry::default_roots(None),
        tokens,
    )
}
