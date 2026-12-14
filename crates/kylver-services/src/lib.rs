//! Reactive background `tokio` + `notify` + `zbus` service bus, D-Bus desktop services, and
//! pure-Rust launcher providers for `kylver-shell`.
//!
//! Coordinates live compositor state snapshots (pushed from `kylver_shell_v1.state_snapshot`),
//! layered TOML themes (`kylver-tokens`), wall-clock ticks, `shell.toml` hot-reload, XDG icon
//! lookup caching, native launcher providers (`.desktop` apps, open windows,
//! `recently-used.xbel`, `pins.toml`, built-in menu tree, and ranked search), and Slice 2 D-Bus &
//! desktop services (SNI/DBusMenu tray, PipeWire/WirePlumber audio, NetworkManager, UPower +
//! PowerProfilesDaemon, BlueZ, MPRIS2 media, `org.freedesktop.Notifications` daemon, Fcitx5,
//! clipboard history, idle inhibition, IANA timezone/solar/lunar helpers, bounded HTTP/process
//! I/O, bounded image thumbnails, and sandboxed external theme & settings sync) without linking
//! GPU, Smithay, or Rune crates.

pub mod autostart;
pub mod bluetooth;
pub mod clipboard_history;
pub mod clock;
pub mod compositor;
pub mod config;
pub mod editor;
pub mod fcitx5;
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
pub mod theme;
pub mod thumbnails;
pub mod tray;
pub mod tz;

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;

use kylver_protocol::ipc::{CaptureEventPayload, CaptureStatusSnapshot, CompositorSnapshot};
use serde::{Deserialize, Serialize};
use thiserror::Error;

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
pub use compositor::{KylverCompositorSnapshot, layout_icon_for, primary_output_summary};
pub use config::{
    AudioPreferencesConfig, BarBackgroundMode, BarConfig, BarDisplayMode, BarEdge, BarLayoutConfig,
    BarPosition, BarZone, DEFAULT_DPMS_SECS, DEFAULT_FLOATING_MARGIN_X, DEFAULT_FLOATING_MARGIN_Y,
    DEFAULT_IDLE_DIM_PERCENT, DEFAULT_LAUNCHER_BACKDROP_DIM, DEFAULT_LAUNCHER_TOP_INSET_PX,
    DEFAULT_MAX_RECENT, DEFAULT_POWER_CHARGE_LIMIT_PCT, DEFAULT_SCROLLBAR_HOVER_WIDTH,
    DEFAULT_SUSPEND_SECS, DEFAULT_WORKSPACE_COUNT, ExtensionsConfig, GeneralConfig, IdleConfig,
    LauncherConfig, LauncherLayout, LidCloseAction, LockConfig, LockScreenConfig,
    MAX_BAR_HEIGHT_SCALE, MAX_FLOATING_MARGIN, MAX_IDLE_DIM_PERCENT, MAX_IDLE_TIMEOUT_SECS,
    MAX_LAUNCHER_BACKDROP_DIM, MAX_LAUNCHER_TOP_INSET_PX, MAX_POWER_CHARGE_LIMIT_PCT,
    MAX_RECENT_LIMIT, MAX_SCROLLBAR_HOVER_WIDTH, MAX_WORKSPACE_COUNT, MIN_BAR_HEIGHT_SCALE,
    MIN_IDLE_DIM_PERCENT, MIN_POWER_CHARGE_LIMIT_PCT, MIN_SCROLLBAR_HOVER_WIDTH,
    MIN_WORKSPACE_COUNT, PinnedLayout, PowerButtonAction, PowerPolicyConfig, PowerTriggerAction,
    SYSTEM_SHELL_CONFIG_PATH, ScrollbarsConfig, ShellConfig, SystemBellMode, clamp_workspace_count,
    default_shell_config_path, kylver_cache_dir, kylver_config_dir, kylver_state_dir,
    merge_toml_tables, shell_config_layers_for_env,
};
pub use editor::{
    EditorTarget, OpenEditorOutcome, ResolvedEditor, detect_editor_display_name, open_in_editor,
    prepare_editor_target, resolve_editor_command, resolve_editor_command_with_env,
};
pub use fcitx5::{Fcitx5Group, Fcitx5InputMethod, Fcitx5Profile, Fcitx5Service, Fcitx5Snapshot};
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
pub use launcher::{
    AppBadge, BuiltInMenuRoute, CALCULATOR_ITEM_ID_PREFIX, CALCULATOR_PROVIDER_ID,
    CALCULATOR_PROVIDER_PRIORITY, CALCULATOR_RESULT_SCORE, COMMAND_RUNNER_PROVIDER_ID,
    COMMAND_RUNNER_PROVIDER_PRIORITY, CalcResult, CalculatorProvider, CommandHistoryEntry,
    CommandHistoryStore, CommandRunnerProvider, DEFAULT_PROVIDER_PRIORITY, DesktopApp, DisplayRow,
    LauncherActionKind, LauncherSnapshot, MAX_COMMAND_HISTORY, MAX_EXPRESSION_BYTES,
    MAX_RECURSION_DEPTH, MENU_TREE_PROVIDER_ID, MENU_TREE_PROVIDER_PRIORITY, MenuItem, MenuKind,
    MenuTree, MenuTreeProvider, OPEN_WINDOW_PROVIDER_ID, OPEN_WINDOW_PROVIDER_PRIORITY,
    OpenWindowEntry, OpenWindowProvider, PathExecutableIndex, PinEntry, PinStore, PinTarget,
    PinnedChild, PowerActionKind, ProviderRegistry, RECENT_FILE_PROVIDER_ID,
    RECENT_FILE_PROVIDER_PRIORITY, RecentFile, RecentFileProvider, ResolvedRoute, RowSection,
    SearchContext, SearchProvider, build_command_line_with_env, build_command_runner_rows,
    built_in_registry, default_command_history_path, evaluate_expression,
    parse_command_runner_query, scan_path_executables, scan_path_executables_from,
    spawn_command_line_with_env,
};
pub use media::{MediaService, MediaSnapshot, MprisPlayer, PlaybackStatus};
pub use monitor::{
    BacklightStatus, BrightnessBackend, DEFAULT_BRIGHTNESS_CACHE_TTL,
    DEFAULT_BRIGHTNESS_WRITE_DEBOUNCE, DEFAULT_BRIGHTNESS_WRITE_HOLDOFF, DEFAULT_DDCUTIL_TIMEOUT,
    DEFAULT_MONITOR_WRITE_DEBOUNCE, DdcBrightnessProvider, DdcDetectedDisplay, DdcError, DdcFuture,
    DdcTransport, DdcWriteDebouncer, DdcutilTransport, DisplayBrightnessInfo, I2cDeviceAccess,
    InMemoryDdcTransport, KbdBacklightStatus, MonitorBrightnessEntry, MonitorBrightnessService,
    MonitorSnapshot, OutputBrightnessHint, OutputDescriptor, UPOWER_KBD_BACKLIGHT_BUS_NAME,
    UPOWER_KBD_BACKLIGHT_INTERFACE, UPOWER_KBD_BACKLIGHT_OBJECT_PATH, adjust_backlight_percent,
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
    NotifyOutcome,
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
    AudioDevice, AudioStream, AudioStreamDirection, MicPeakSnapshot, PipeWireNode, PipeWireService,
    PipeWireSnapshot,
};
pub use polkit::{
    DEFAULT_POLKIT_HELPER_PATH, DEFAULT_UDISKSCTL_PROGRAM, DRIVE_UNLOCK_ACTION_ID, HelperLine,
    POLKIT_AGENT_INTERFACE, POLKIT_AGENT_PATH, POLKIT_AUTHORITY_INTERFACE, POLKIT_AUTHORITY_PATH,
    POLKIT_BUS_NAME, POLKIT_HELPER_CANDIDATE_PATHS, POLKIT_HELPER_ENV_VAR, PolkitAgent,
    PolkitDbusError, PolkitHelperConfig, PolkitIdentity, PolkitPrompt, PolkitPromptKind,
    PolkitPromptStatus, PolkitSnapshot, SecretBytes, SubmitOutcome, lookup_username_by_uid,
    parse_helper_line, parse_polkit_identities, parse_username_from_passwd,
    resolve_polkit_helper_path, resolve_polkit_helper_path_with, validate_block_device_path,
    validate_polkit_cookie, validate_polkit_username,
};
pub use portal_picker::{
    PORTAL_PICKER_BUS_NAME, PORTAL_PICKER_INTERFACE, PORTAL_PICKER_OBJECT_PATH, PortalCandidate,
    PortalPickerDbusError, PortalPickerOptions, PortalPickerReply, PortalPickerRequest,
    PortalPickerService, PortalPickerSnapshot, PortalSourceKind, parse_pick_sources_payload,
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
pub use theme::{
    BUNDLED_PRESET_NAMES, DEFAULT_PRESET_NAME, SUPPORTED_WALLPAPER_EXTENSIONS, SYSTEM_THEME_PATH,
    SYSTEM_THEMES_DIR, SYSTEM_WALLPAPERS_DIR, SemanticTokens, ThemeCatalogEntry, ThemeCatalogInfo,
    ThemeCurrentInfo, ThemeOverride, ThemePaletteSummary, ThemeService, ThemeSnapshot, ThemeStore,
    ThemeWallpaperSelection, WallpaperCatalogEntry, WallpaperEntry, WallpaperFit, WallpaperState,
    available_theme_catalog_in_dirs, available_theme_names_in_dirs, bundled_preset_names,
    bundled_presets, default_themes_dirs, default_wallpaper_dirs, discover_wallpapers_in_dirs,
    format_theme_display_name, is_supported_wallpaper_path, normalize_theme_slug,
    pictures_wallpapers_dir, preset_by_name, resolve_theme_default, resolve_theme_in_dirs,
    user_theme_path, user_themes_dir, user_wallpaper_state_path, user_wallpapers_dir,
    validate_theme_slug,
};
pub use thumbnails::{GenerationOutcome, ThumbnailManager, ThumbnailReady};
pub use tray::{TrayItem, TrayMenuItem, TrayPixmapMeta, TrayService, TraySnapshot, TrayStatus};
pub use tz::{
    DaylightKind, DaylightTimes, LunarPhase, LunarPhaseName, SolarPosition, TimezoneInfo,
};

const RUNTIME_WORKER_THREADS: usize = 2;
const RUNTIME_MAX_BLOCKING_THREADS: usize = 8;
const RUNTIME_BLOCKING_KEEP_ALIVE: Duration = Duration::from_secs(10);

/// Errors returned by `kylver-services` operations.
#[derive(Debug, Error)]
pub enum ServiceError {
    /// Underlying filesystem or OS I/O error.
    #[error("service I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// JSON serialization or deserialization failure.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    /// TOML deserialization failure.
    #[error("TOML parse error: {0}")]
    Toml(#[from] toml::de::Error),
    /// TOML serialization failure.
    #[error("TOML serialize error: {0}")]
    TomlSerialize(#[from] toml::ser::Error),
    /// Theme token parsing or validation error.
    #[error("theme token error: {0}")]
    Token(#[from] kylver_tokens::TokenError),
    /// Filesystem watcher initialization error.
    #[error("filesystem watcher error: {0}")]
    Watch(String),
    /// Configuration validation or lookup error.
    #[error("configuration error: {0}")]
    Config(String),
    /// Launcher provider or action error.
    #[error("launcher error: {0}")]
    Launcher(String),
    /// Subprocess spawn failure.
    #[error("failed to spawn `{command}`: {source}")]
    Spawn {
        /// Command line that failed to spawn.
        command: String,
        /// Underlying OS spawn error.
        #[source]
        source: std::io::Error,
    },
    /// Raster icon decoding error.
    #[error("image decode error: {0}")]
    Image(String),
    /// D-Bus connection, proxy, or method call failure.
    #[error("D-Bus error: {0}")]
    Dbus(String),
    /// HTTP request or download failure.
    #[error("HTTP error: {0}")]
    Http(String),
    /// Invalid arguments passed to a service action or host helper.
    #[error("invalid arguments: {0}")]
    InvalidArgs(String),
    /// Operation failed due to missing OS or sysfs permissions.
    #[error("permission denied: {0}")]
    PermissionDenied(String),
}

/// Identifies a single reactive data domain inside [`ShellSnapshot`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ServiceSlice {
    /// Compositor workspaces, windows, active layout, and outputs.
    Compositor,
    /// Semantic design tokens and active theme preset.
    Theme,
    /// Local wall-clock time and calendar date.
    Clock,
    /// User shell configuration (`shell.toml`).
    Config,
    /// Launcher apps, open windows, recent files, pins, and menu tree.
    Launcher,
    /// SNI / DBusMenu system tray items.
    Tray,
    /// MPRIS2 media players and active playback state.
    Media,
    /// NetworkManager connectivity, devices, and Wi-Fi scan results.
    Network,
    /// UPower battery telemetry and PowerProfilesDaemon state.
    Power,
    /// PipeWire / WirePlumber audio devices, streams, and mic peak.
    PipeWire,
    /// Idle inhibitor / stay-awake status.
    Idle,
    /// Fcitx5 input method indicator state.
    Fcitx5,
    /// BlueZ Bluetooth adapters and devices.
    Bluetooth,
    /// Clipboard history entries.
    Clipboard,
    /// Desktop notifications, active toasts, history, and DND state.
    Notifications,
    /// Native compositor screenshot and screen recording status & recent captures.
    Capture,
    /// Per-connector display brightness (sysfs backlight and external DDC/CI monitors).
    Monitors,
    /// Reactive display/keyboard backlight and Night Light state (`monitor.changed`).
    Monitor,
    /// Native PolicyKit1 authentication agent and LUKS drive unlock prompts.
    Polkit,
    /// Session D-Bus XDG Desktop Portal ScreenCast source picker requests.
    PortalPicker,
}

impl ServiceSlice {
    /// All reactive domains in canonical order.
    pub const ALL: [Self; 20] = [
        Self::Compositor,
        Self::Theme,
        Self::Clock,
        Self::Config,
        Self::Launcher,
        Self::Tray,
        Self::Media,
        Self::Network,
        Self::Power,
        Self::PipeWire,
        Self::Idle,
        Self::Fcitx5,
        Self::Bluetooth,
        Self::Clipboard,
        Self::Notifications,
        Self::Capture,
        Self::Monitors,
        Self::Monitor,
        Self::Polkit,
        Self::PortalPicker,
    ];
}

/// Per-domain monotonic revision counters enabling selective wakeups of shell surfaces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SliceRevisions {
    /// Revision counter for [`ServiceSlice::Compositor`].
    pub compositor: u64,
    /// Revision counter for [`ServiceSlice::Theme`].
    pub theme: u64,
    /// Revision counter for [`ServiceSlice::Clock`].
    pub clock: u64,
    /// Revision counter for [`ServiceSlice::Config`].
    pub config: u64,
    /// Revision counter for [`ServiceSlice::Launcher`].
    pub launcher: u64,
    /// Revision counter for [`ServiceSlice::Tray`].
    pub tray: u64,
    /// Revision counter for [`ServiceSlice::Media`].
    pub media: u64,
    /// Revision counter for [`ServiceSlice::Network`].
    pub network: u64,
    /// Revision counter for [`ServiceSlice::Power`].
    pub power: u64,
    /// Revision counter for [`ServiceSlice::PipeWire`].
    pub pipewire: u64,
    /// Revision counter for [`ServiceSlice::Idle`].
    pub idle: u64,
    /// Revision counter for [`ServiceSlice::Fcitx5`].
    pub fcitx5: u64,
    /// Revision counter for [`ServiceSlice::Bluetooth`].
    pub bluetooth: u64,
    /// Revision counter for [`ServiceSlice::Clipboard`].
    pub clipboard: u64,
    /// Revision counter for [`ServiceSlice::Notifications`].
    pub notifications: u64,
    /// Revision counter for [`ServiceSlice::Capture`].
    pub capture: u64,
    /// Revision counter for [`ServiceSlice::Monitors`].
    pub monitors: u64,
    /// Revision counter for [`ServiceSlice::Monitor`].
    pub monitor: u64,
    /// Revision counter for [`ServiceSlice::Polkit`].
    pub polkit: u64,
    /// Revision counter for [`ServiceSlice::PortalPicker`].
    pub portal_picker: u64,
}

impl SliceRevisions {
    /// Returns initial revision counters (all set to `1`).
    #[must_use]
    pub const fn initial() -> Self {
        Self {
            compositor: 1,
            theme: 1,
            clock: 1,
            config: 1,
            launcher: 1,
            tray: 1,
            media: 1,
            network: 1,
            power: 1,
            pipewire: 1,
            idle: 1,
            fcitx5: 1,
            bluetooth: 1,
            clipboard: 1,
            notifications: 1,
            capture: 1,
            monitors: 1,
            monitor: 1,
            polkit: 1,
            portal_picker: 1,
        }
    }

    /// Increments the revision counter for `slice`.
    pub const fn bump(&mut self, slice: ServiceSlice) {
        let slot = match slice {
            ServiceSlice::Compositor => &mut self.compositor,
            ServiceSlice::Theme => &mut self.theme,
            ServiceSlice::Clock => &mut self.clock,
            ServiceSlice::Config => &mut self.config,
            ServiceSlice::Launcher => &mut self.launcher,
            ServiceSlice::Tray => &mut self.tray,
            ServiceSlice::Media => &mut self.media,
            ServiceSlice::Network => &mut self.network,
            ServiceSlice::Power => &mut self.power,
            ServiceSlice::PipeWire => &mut self.pipewire,
            ServiceSlice::Idle => &mut self.idle,
            ServiceSlice::Fcitx5 => &mut self.fcitx5,
            ServiceSlice::Bluetooth => &mut self.bluetooth,
            ServiceSlice::Clipboard => &mut self.clipboard,
            ServiceSlice::Notifications => &mut self.notifications,
            ServiceSlice::Capture => &mut self.capture,
            ServiceSlice::Monitors => &mut self.monitors,
            ServiceSlice::Monitor => &mut self.monitor,
            ServiceSlice::Polkit => &mut self.polkit,
            ServiceSlice::PortalPicker => &mut self.portal_picker,
        };
        *slot = slot.saturating_add(1);
    }

    /// Returns the revision counter for `slice`.
    #[must_use]
    pub const fn get(&self, slice: ServiceSlice) -> u64 {
        match slice {
            ServiceSlice::Compositor => self.compositor,
            ServiceSlice::Theme => self.theme,
            ServiceSlice::Clock => self.clock,
            ServiceSlice::Config => self.config,
            ServiceSlice::Launcher => self.launcher,
            ServiceSlice::Tray => self.tray,
            ServiceSlice::Media => self.media,
            ServiceSlice::Network => self.network,
            ServiceSlice::Power => self.power,
            ServiceSlice::PipeWire => self.pipewire,
            ServiceSlice::Idle => self.idle,
            ServiceSlice::Fcitx5 => self.fcitx5,
            ServiceSlice::Bluetooth => self.bluetooth,
            ServiceSlice::Clipboard => self.clipboard,
            ServiceSlice::Notifications => self.notifications,
            ServiceSlice::Capture => self.capture,
            ServiceSlice::Monitors => self.monitors,
            ServiceSlice::Monitor => self.monitor,
            ServiceSlice::Polkit => self.polkit,
            ServiceSlice::PortalPicker => self.portal_picker,
        }
    }

    /// Returns every [`ServiceSlice`] whose revision differs from `since`.
    #[must_use]
    pub fn changed_slices(&self, since: &Self) -> Vec<ServiceSlice> {
        ServiceSlice::ALL
            .into_iter()
            .filter(|&slice| self.get(slice) != since.get(slice))
            .collect()
    }

    /// Returns `true` if any slice listed in `interest` changed relative to `since`.
    #[must_use]
    pub fn any_changed(&self, since: &Self, interest: &[ServiceSlice]) -> bool {
        interest
            .iter()
            .any(|&slice| self.get(slice) != since.get(slice))
    }
}

/// Single completed screenshot or video recording tracked in [`CaptureServiceSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentCaptureEntry {
    /// `"screenshot"` or `"recording"`.
    pub kind: String,
    /// Full filesystem path to the saved PNG or MP4 file.
    pub path: String,
    /// Display filename basename.
    pub filename: String,
    /// Captured width in pixels.
    pub width: u32,
    /// Captured height in pixels.
    pub height: u32,
    /// Optional duration in milliseconds (for video recordings).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Unix epoch timestamp in milliseconds when the capture completed.
    pub timestamp_unix_ms: u64,
}

/// Reactive shell-side screen/video capture snapshot combining live compositor recording state
/// with recent captures and the latest lifecycle event.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureServiceSnapshot {
    /// Live capture/recording state reported by the compositor.
    pub status: CaptureStatusSnapshot,
    /// Newest-first bounded history of screenshots and recordings saved during this session.
    pub recent: Vec<RecentCaptureEntry>,
    /// Most recent capture lifecycle event received from the compositor, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event: Option<CaptureEventPayload>,
}

/// Resolved active window decoration pack snapshot mirrored into `kylver-shell` surfaces.
#[derive(Clone, Debug, PartialEq)]
pub struct ShellDecorationSnapshot {
    /// Active window decoration pack ID (e.g. `"kylver.default"`, `"kylver.neon"`,
    /// `"kylver.minimal"`).
    pub pack_id: String,
    /// Pure-Rust focused window [`kylver_core::DecorationSpec`] evaluated from the active pack.
    pub spec: kylver_core::DecorationSpec,
    /// Monotonic revision bumped whenever the active pack ID or loaded `.luau` rules change.
    pub revision: u64,
}

impl Default for ShellDecorationSnapshot {
    fn default() -> Self {
        let ctx = shell_decoration_context(false);
        let spec = kylver_core::CompiledDecorationSet::builtin_default().evaluate(&ctx);
        Self {
            pack_id: kylver_tokens::DEFAULT_DECORATION_ID.to_owned(),
            spec,
            revision: 1,
        }
    }
}

fn shell_decoration_context(is_light: bool) -> kylver_core::WindowDecorationContext<'static> {
    kylver_core::WindowDecorationContext {
        focused: true,
        is_light,
        decoration_style: kylver_core::DecorationStyle::TilingBorder,
        app_id: "kylver-shell",
        title: "Kylver Shell",
        ..kylver_core::WindowDecorationContext::default()
    }
}

fn evaluate_shell_decoration(
    registry: &mut kylver_luau::DecorationPluginRegistry,
    requested_id: &str,
    theme_revision: u64,
    is_light: bool,
) -> ShellDecorationSnapshot {
    use kylver_core::DecorationProvider as _;

    if requested_id != registry.active_id()
        && registry.resolve_id(requested_id).is_none()
        && !registry.roots().is_empty()
    {
        registry.rescan_and_reload();
    }
    let _ = registry.sync_from_theme(requested_id);
    let ctx = shell_decoration_context(is_light);
    let spec = registry.resolve(&ctx, theme_revision);
    ShellDecorationSnapshot {
        pack_id: registry.active_id().to_owned(),
        spec,
        revision: registry.revision(),
    }
}

fn decoration_content_changed(
    prev: &ShellDecorationSnapshot,
    next: &ShellDecorationSnapshot,
) -> bool {
    prev.pack_id != next.pack_id || prev.spec != next.spec
}

/// Discovers `.luau` window decoration packs under `roots` and evaluates the focused shell
/// [`ShellDecorationSnapshot`] matching `tokens.decoration` and `tokens.is_light`.
#[must_use]
pub fn resolve_shell_decoration_from_roots(
    roots: Vec<PathBuf>,
    tokens: &SemanticTokens,
) -> ShellDecorationSnapshot {
    let mut registry =
        kylver_luau::DecorationPluginRegistry::discover(roots, Some(tokens.decoration.as_str()));
    evaluate_shell_decoration(&mut registry, &tokens.decoration, 1, tokens.is_light)
}

/// Discovers `.luau` window decoration packs from the standard XDG / install search roots and
/// evaluates the focused [`ShellDecorationSnapshot`] matching `tokens`.
#[must_use]
pub fn resolve_default_shell_decoration(tokens: &SemanticTokens) -> ShellDecorationSnapshot {
    resolve_shell_decoration_from_roots(
        kylver_luau::DecorationPluginRegistry::default_roots(None),
        tokens,
    )
}

/// Immutable reactive state snapshot shared across all mounted `kylver-shell` surfaces.
#[derive(Clone, Debug)]
pub struct ShellSnapshot {
    /// Live compositor workspaces, active layout, open windows, and outputs.
    pub compositor: KylverCompositorSnapshot,
    /// Formatted local wall-clock time and date.
    pub clock: ClockSnapshot,
    /// Resolved semantic theme tokens and active preset metadata.
    pub theme: ThemeSnapshot,
    /// Resolved active window decoration pack specification for shell surfaces.
    pub decoration: ShellDecorationSnapshot,
    /// User shell configuration (`shell.toml`).
    pub config: ShellConfig,
    /// Launcher providers snapshot (apps, open windows, recent files, pins, menu tree).
    pub launcher: LauncherSnapshot,
    /// SNI / DBusMenu system tray snapshot.
    pub tray: TraySnapshot,
    /// MPRIS2 media playback snapshot.
    pub media: MediaSnapshot,
    /// NetworkManager connectivity and Wi-Fi snapshot.
    pub network: NetworkSnapshot,
    /// UPower battery and PowerProfilesDaemon snapshot.
    pub power: PowerSnapshot,
    /// PipeWire / WirePlumber audio snapshot.
    pub pipewire: PipeWireSnapshot,
    /// Idle inhibitor / stay-awake snapshot.
    pub idle: IdleSnapshot,
    /// Fcitx5 input method indicator snapshot.
    pub fcitx5: Fcitx5Snapshot,
    /// BlueZ Bluetooth adapter and device snapshot.
    pub bluetooth: BluetoothSnapshot,
    /// Clipboard history entries (most recent first).
    pub clipboard: Vec<ClipboardEntry>,
    /// Desktop notification center, active toast deck, and DND snapshot.
    pub notifications: NotificationSnapshot,
    /// Native compositor screen & video capture status and recent captures.
    pub capture: CaptureServiceSnapshot,
    /// Per-connector display brightness state (sysfs backlights and external DDC/CI displays).
    pub brightness_by_connector: BTreeMap<String, DisplayBrightnessInfo>,
    /// Reactive display/keyboard backlight and Night Light state.
    pub monitor: MonitorSnapshot,
    /// Native PolicyKit1 authentication agent registration status and active/queued prompts.
    pub polkit: PolkitSnapshot,
    /// Session D-Bus ScreenCast source picker active request and queue depth.
    pub portal_picker: PortalPickerSnapshot,
    /// Per-slice monotonic revision counters.
    pub slices: SliceRevisions,
    /// Global monotonically increasing snapshot revision.
    pub revision: u64,
}

/// Explicit filesystem paths used by [`ServiceHub::with_paths`] for deterministic testing or
/// custom environments.
#[derive(Clone, Debug, Default)]
pub struct ServicePaths {
    /// Ascending-precedence system/data `shell.toml` layers loaded before [`Self::shell_config`]
    /// (e.g. `/usr/share/kylver/shell.toml`, `/usr/local/share/kylver/shell.toml`,
    /// `~/.local/share/kylver/shell.toml` in live mode).
    pub system_shell_configs: Vec<PathBuf>,
    /// Optional per-user `shell.toml` configuration path (`~/.config/kylver/shell.toml` in live
    /// mode). Writes always target only this path.
    pub shell_config: Option<PathBuf>,
    /// Optional immutable primary system `theme.toml` path.
    pub system_theme: Option<PathBuf>,
    /// Ascending-precedence system/data `theme.toml` layers loaded before [`Self::user_theme`].
    pub system_themes: Vec<PathBuf>,
    /// Ascending-precedence named `themes/` search directories.
    pub themes_dirs: Vec<PathBuf>,
    /// Optional per-user `theme.toml` path.
    pub user_theme: Option<PathBuf>,
    /// Optional per-user `pins.toml` path.
    pub pins: Option<PathBuf>,
    /// Optional XDG `recently-used.xbel` path.
    pub recent_xbel: Option<PathBuf>,
    /// Application `.desktop` search directories (highest priority first).
    pub app_dirs: Vec<PathBuf>,
    /// XDG icon theme search directories.
    pub icon_dirs: Vec<PathBuf>,
    /// Optional pinned icon theme names (`None` auto-detects from XDG config).
    pub icon_themes: Option<Vec<String>>,
    /// Optional Kylver state directory (`~/.local/state/kylver` in live mode).
    pub state_dir: Option<PathBuf>,
    /// Optional Kylver cache directory (`~/.cache/kylver` in live mode).
    pub cache_dir: Option<PathBuf>,
    /// Wallpaper search directories (Kylver-only: `~/.config/kylver/wallpapers`,
    /// `~/Pictures/Wallpapers`, `~/.local/share/kylver/wallpapers`, and `$XDG_DATA_DIRS`
    /// `kylver/wallpapers` in live mode).
    pub wallpaper_dirs: Vec<PathBuf>,
    /// Optional Fcitx5 profile path (`~/.config/fcitx5/profile` in live mode).
    pub fcitx5_profile: Option<PathBuf>,
    /// Optional command-runner history file (`~/.local/state/kylver/command-history.json` in live
    /// mode).
    pub command_history: Option<PathBuf>,
    /// Directories scanned for `$PATH` executable completions in the `>` command runner.
    pub path_dirs: Vec<PathBuf>,
    /// Optional per-user `sync.toml` configuration path (`~/.config/kylver/sync.toml` in live
    /// mode).
    pub sync_config: Option<PathBuf>,
    /// Ascending-precedence external sync plugin search directories (`sync/`).
    pub sync_dirs: Vec<PathBuf>,
    /// Ascending-precedence `.luau` window decoration pack search directories (`decorations/`).
    pub decoration_dirs: Vec<PathBuf>,
    /// Optional per-user `input.toml` configuration path (`~/.config/kylver/input.toml` in live
    /// mode).
    pub input_config: Option<PathBuf>,
    /// Optional XDG environment snapshot used by [`SyncService`] to expand anchored paths
    /// hermetically without touching the host environment in tests.
    pub xdg_env: Option<kylver_tokens::XdgEnv>,
}

impl ServicePaths {
    /// Builds paths pointing at the live Linux desktop environment (`~/.config/kylver/*`,
    /// `~/.local/state/kylver`, `~/.cache/kylver`, `$XDG_DATA_DIRS` / `$XDG_DATA_HOME`
    /// `kylver/{shell.toml,theme.toml,themes,wallpapers,sync,decorations}`, and standard XDG
    /// application/icon/recent locations).
    #[must_use]
    pub fn live() -> Self {
        let env = kylver_tokens::XdgEnv::from_env();
        let system_shell_configs = kylver_tokens::kylver_data_file_candidates(&env, "shell.toml");
        let system_themes = kylver_tokens::kylver_data_file_candidates(&env, "theme.toml");
        let themes_dirs = kylver_tokens::loader::default_themes_dirs_with_env(&env);
        let sync_config = sync::sync_config_path_with_env(&env);
        let sync_dirs = kylver_tokens::default_sync_dirs();
        let decoration_dirs = kylver_luau::DecorationPluginRegistry::default_roots(None);
        let input_config = kylver_tokens::user_input_path_with_env(&env);
        let path_dirs = std::env::var_os("PATH")
            .map(|raw| {
                std::env::split_paths(&raw)
                    .filter(|dir| !dir.as_os_str().is_empty())
                    .collect()
            })
            .unwrap_or_default();
        Self {
            system_shell_configs,
            shell_config: default_shell_config_path(),
            system_theme: Some(PathBuf::from(SYSTEM_THEME_PATH)),
            system_themes,
            themes_dirs,
            user_theme: user_theme_path(),
            pins: launcher::default_pins_path(),
            recent_xbel: Some(launcher::default_recent_xbel_path()),
            app_dirs: launcher::xdg_application_dirs(),
            icon_dirs: default_xdg_icon_dirs(),
            icon_themes: None,
            state_dir: kylver_state_dir(),
            cache_dir: kylver_cache_dir(),
            wallpaper_dirs: default_wallpaper_dirs(),
            fcitx5_profile: Some(fcitx5::default_profile_path()),
            command_history: launcher::default_command_history_path(),
            path_dirs,
            sync_config,
            sync_dirs,
            decoration_dirs,
            input_config,
            xdg_env: Some(env),
        }
    }

    /// Builds completely isolated paths rooted inside `root` (ideal for `TempDir` unit tests).
    #[must_use]
    pub fn in_dir(root: &Path) -> Self {
        let xdg = kylver_tokens::XdgEnv {
            home: Some(root.to_path_buf()),
            xdg_config_home: Some(root.join("config")),
            xdg_data_home: Some(root.join("data")),
            xdg_state_home: Some(root.join("state")),
            xdg_cache_home: Some(root.join("cache")),
            ..kylver_tokens::XdgEnv::default()
        };
        Self {
            system_shell_configs: vec![root.join("system/shell.toml")],
            shell_config: Some(root.join("config/shell.toml")),
            system_theme: Some(root.join("system/theme.toml")),
            system_themes: vec![root.join("system/theme.toml")],
            themes_dirs: vec![root.join("system/themes"), root.join("config/themes")],
            user_theme: Some(root.join("config/theme.toml")),
            pins: Some(root.join("config/pins.toml")),
            recent_xbel: Some(root.join("data/recently-used.xbel")),
            app_dirs: vec![root.join("data/applications")],
            icon_dirs: vec![root.join("data/icons")],
            icon_themes: Some(Vec::new()),
            state_dir: Some(root.join("state")),
            cache_dir: Some(root.join("cache")),
            wallpaper_dirs: vec![root.join("config/wallpapers")],
            fcitx5_profile: Some(root.join("config/fcitx5/profile")),
            command_history: Some(root.join("state/command-history.json")),
            path_dirs: vec![root.join("bin")],
            sync_config: Some(root.join("config/kylver/sync.toml")),
            sync_dirs: vec![root.join("system/sync"), root.join("config/kylver/sync")],
            decoration_dirs: vec![
                root.join("system/decorations"),
                root.join("config/decorations"),
            ],
            input_config: Some(root.join("config/kylver/input.toml")),
            xdg_env: Some(xdg),
        }
    }

    /// Builds an empty offline path set that never touches the host filesystem.
    #[must_use]
    pub fn offline() -> Self {
        Self {
            system_shell_configs: Vec::new(),
            shell_config: None,
            system_theme: None,
            system_themes: Vec::new(),
            themes_dirs: Vec::new(),
            user_theme: None,
            pins: None,
            recent_xbel: None,
            app_dirs: Vec::new(),
            icon_dirs: Vec::new(),
            icon_themes: Some(Vec::new()),
            state_dir: None,
            cache_dir: None,
            wallpaper_dirs: Vec::new(),
            fcitx5_profile: None,
            command_history: None,
            path_dirs: Vec::new(),
            sync_config: None,
            sync_dirs: Vec::new(),
            decoration_dirs: Vec::new(),
            input_config: None,
            xdg_env: None,
        }
    }

    /// Returns all `shell.toml` layer paths in ascending precedence order
    /// ([`Self::system_shell_configs`] followed by [`Self::shell_config`], deduplicated).
    #[must_use]
    pub fn shell_config_layers(&self) -> Vec<PathBuf> {
        let mut layers = self.system_shell_configs.clone();
        if let Some(user_path) = self.shell_config.as_ref() {
            if let Some(pos) = layers.iter().position(|existing| existing == user_path) {
                layers.remove(pos);
            }
            layers.push(user_path.clone());
        }
        layers
    }
}

type Subscriber = Arc<dyn Fn(&ShellSnapshot) + Send + Sync>;

struct SubscriberEntry {
    interest: Option<&'static [ServiceSlice]>,
    listener: Subscriber,
}

/// Owns the shared background Tokio runtime and stops watchers/tasks + shuts down the runtime
/// non-blockingly when the last [`ServiceHub`] handle is dropped.
struct OwnedRuntime {
    runtime: Mutex<Option<tokio::runtime::Runtime>>,
    inner: Mutex<Weak<ServiceHubInner>>,
}

impl OwnedRuntime {
    fn new() -> (Self, tokio::runtime::Handle) {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(RUNTIME_WORKER_THREADS)
            .max_blocking_threads(RUNTIME_MAX_BLOCKING_THREADS)
            .thread_keep_alive(RUNTIME_BLOCKING_KEEP_ALIVE)
            .thread_name("kylver-svc")
            .enable_all()
            .build()
            .expect("failed to initialize kylver-services background tokio runtime");
        let handle = rt.handle().clone();
        (
            Self {
                runtime: Mutex::new(Some(rt)),
                inner: Mutex::new(Weak::new()),
            },
            handle,
        )
    }

    fn attach(&self, inner: &Arc<ServiceHubInner>) {
        *self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::downgrade(inner);
    }
}

impl Drop for OwnedRuntime {
    fn drop(&mut self) {
        if let Some(inner) = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .upgrade()
        {
            inner.stop();
        }
        if let Some(rt) = self
            .runtime
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            rt.shutdown_background();
        }
    }
}

struct ServiceHubInner {
    state: RwLock<ShellSnapshot>,
    subscribers: Mutex<Vec<SubscriberEntry>>,
    theme: ThemeService,
    decorations: Mutex<kylver_luau::DecorationPluginRegistry>,
    icon_cache: Arc<XdgIconCache>,
    tray: TrayService,
    media: MediaService,
    network: NetworkService,
    power: PowerService,
    pipewire: PipeWireService,
    bluetooth: BluetoothService,
    notifications: NotificationService,
    fcitx5: Fcitx5Service,
    clipboard: ClipboardHistoryService,
    idle: IdleService,
    monitors: MonitorBrightnessService,
    backlight_root: RwLock<Option<PathBuf>>,
    leds_root: RwLock<Option<PathBuf>>,
    polkit: PolkitAgent,
    portal_picker: PortalPickerService,
    thumbnails: ThumbnailManager,
    sync: SyncService,
    input_store: kylver_tokens::InputConfigStore,
    sync_trigger_tx: Mutex<Option<tokio::sync::mpsc::UnboundedSender<bool>>>,
    paths: ServicePaths,
    running: Arc<AtomicBool>,
    session_running: Arc<AtomicBool>,
    runtime_handle: tokio::runtime::Handle,
    watchers: Mutex<Vec<WatchGuard>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl ServiceHubInner {
    fn stop(&self) {
        self.running.store(false, Ordering::Release);
        self.session_running.store(false, Ordering::Release);
        *self
            .sync_trigger_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.bluetooth.stop();
        self.idle.stop();
        self.fcitx5.stop();
        self.monitors.stop();
        self.polkit.cancel_all();
        self.portal_picker.stop();
        self.notifications.stop();
        self.clipboard.stop_watchers();
        self.thumbnails.shutdown();
        for task in self
            .tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
        {
            task.abort();
        }
        self.watchers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    fn sync_runtime_inputs(&self) -> SyncRuntimeInputs {
        let committed_theme = self.theme.committed_snapshot();
        let input = self.input_store.snapshot().config;
        SyncRuntimeInputs::from_theme_and_input(&committed_theme, input)
    }

    fn request_sync(&self, reload_plugins: bool) {
        if self.sync.is_offline() {
            return;
        }
        if let Some(tx) = self
            .sync_trigger_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            let _ = tx.send(reload_plugins);
        }
    }

    fn snapshot(&self) -> ShellSnapshot {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn mutate_slice(&self, slice: ServiceSlice, update: impl FnOnce(&mut ShellSnapshot) -> bool) {
        self.mutate_slices(|snap| {
            if update(snap) {
                vec![slice]
            } else {
                Vec::new()
            }
        });
    }

    fn mutate_slices(&self, update: impl FnOnce(&mut ShellSnapshot) -> Vec<ServiceSlice>) {
        let (updated, changed_slices) = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let changed = update(&mut guard);
            if changed.is_empty() {
                return;
            }
            for &slice in &changed {
                guard.slices.bump(slice);
            }
            guard.revision = guard.revision.saturating_add(1);
            (guard.clone(), changed)
        };

        let listeners: Vec<Subscriber> = self
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|entry| {
                entry
                    .interest
                    .is_none_or(|wanted| changed_slices.iter().any(|s| wanted.contains(s)))
            })
            .map(|entry| Arc::clone(&entry.listener))
            .collect();
        for listener in listeners {
            listener(&updated);
        }
    }

    fn refresh_clock(&self) {
        let next = ClockSnapshot::now();
        self.mutate_slice(ServiceSlice::Clock, |snap| {
            if snap.clock != next {
                snap.clock = next;
                true
            } else {
                false
            }
        });
    }

    fn reload_config(&self) -> ShellConfig {
        let layers = self.paths.shell_config_layers();
        if layers.is_empty() {
            return self.snapshot().config;
        }
        if let Some(user_path) = self.paths.shell_config.as_deref()
            && user_path.is_file()
            && let Err(err) = ShellConfig::load_from_path(user_path)
        {
            tracing::warn!(
                path = %user_path.display(),
                error = %err,
                "ignoring invalid shell.toml during reload"
            );
            return self.snapshot().config;
        }
        let next = match ShellConfig::load_layered(&layers) {
            Ok(cfg) => cfg,
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "ignoring invalid layered shell.toml during reload"
                );
                return self.snapshot().config;
            }
        };
        let mut max_recent_changed = false;
        let mut notifications_changed = false;
        self.mutate_slice(ServiceSlice::Config, |snap| {
            if snap.config != next {
                max_recent_changed = snap.config.launcher.max_recent != next.launcher.max_recent;
                notifications_changed = snap.config.notifications != next.notifications;
                snap.config = next.clone();
                true
            } else {
                false
            }
        });
        if notifications_changed {
            self.notifications.update_config(next.notifications.clone());
        }
        if max_recent_changed {
            self.refresh_launcher();
        }
        next
    }

    fn reload_theme(&self) -> ThemeSnapshot {
        self.reload_theme_with_changed().0
    }

    fn resolve_decoration_for_theme(&self, theme: &ThemeSnapshot) -> ShellDecorationSnapshot {
        let mut reg = self
            .decorations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        evaluate_shell_decoration(
            &mut reg,
            &theme.tokens.decoration,
            theme.revision,
            theme.tokens.is_light,
        )
    }

    fn reload_decorations(&self) -> ShellDecorationSnapshot {
        let theme = self.theme.snapshot();
        let next_dec = {
            let mut reg = self
                .decorations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            reg.rescan_and_reload();
            evaluate_shell_decoration(
                &mut reg,
                &theme.tokens.decoration,
                theme.revision,
                theme.tokens.is_light,
            )
        };
        self.mutate_slice(ServiceSlice::Theme, |snap| {
            if decoration_content_changed(&snap.decoration, &next_dec) {
                snap.decoration = next_dec.clone();
                true
            } else {
                false
            }
        });
        next_dec
    }

    fn reload_theme_with_changed(&self) -> (ThemeSnapshot, bool) {
        let next = self.theme.reload();
        let next_dec = self.resolve_decoration_for_theme(&next);
        let mut theme_changed = false;
        self.mutate_slice(ServiceSlice::Theme, |snap| {
            if snap.theme.tokens != next.tokens
                || snap.theme.active_preset != next.active_preset
                || decoration_content_changed(&snap.decoration, &next_dec)
            {
                snap.theme = next.clone();
                if decoration_content_changed(&snap.decoration, &next_dec) {
                    snap.decoration = next_dec.clone();
                }
                theme_changed = true;
                true
            } else {
                false
            }
        });
        if theme_changed {
            self.icon_cache.invalidate();
            self.notifications.invalidate_icon_cache();
        }
        self.refresh_launcher_themes();
        if theme_changed {
            self.request_sync(false);
        }
        (next, theme_changed)
    }

    fn refresh_launcher_themes(&self) {
        let theme_entries = self.theme.available_theme_palettes();
        let theme_names: Vec<String> = theme_entries.iter().map(|(slug, _)| slug.clone()).collect();
        let theme_palettes: BTreeMap<String, ThemePaletteSummary> =
            theme_entries.into_iter().collect();
        self.mutate_slice(ServiceSlice::Launcher, |snap| {
            let next_tree = launcher::build_kylver_menu_tree(&snap.launcher.apps, &theme_names);
            if snap.launcher.theme_palettes != theme_palettes
                || snap.launcher.menu_tree != next_tree
            {
                snap.launcher.theme_palettes = theme_palettes;
                snap.launcher.menu_tree = next_tree;
                true
            } else {
                false
            }
        });
    }

    fn apply_theme_toml(&self, toml_payload: &str) -> Result<ThemeSnapshot, ServiceError> {
        let next = self.theme.apply_toml(toml_payload)?;
        let next_dec = self.resolve_decoration_for_theme(&next);
        self.icon_cache.invalidate();
        self.notifications.invalidate_icon_cache();
        self.mutate_slice(ServiceSlice::Theme, |snap| {
            snap.theme = next.clone();
            snap.decoration = next_dec.clone();
            true
        });
        self.request_sync(false);
        Ok(next)
    }

    fn apply_theme_preset(&self, preset_name: &str) -> Result<ThemeSnapshot, ServiceError> {
        let next = self.theme.apply_preset(preset_name)?;
        let next_dec = self.resolve_decoration_for_theme(&next);
        self.icon_cache.invalidate();
        self.notifications.invalidate_icon_cache();
        self.mutate_slice(ServiceSlice::Theme, |snap| {
            snap.theme = next.clone();
            snap.decoration = next_dec.clone();
            true
        });
        self.request_sync(false);
        Ok(next)
    }

    fn preview_theme_preset(&self, slug: Option<&str>) -> Result<ThemeSnapshot, ServiceError> {
        let next = self.theme.preview_theme_preset(slug)?;
        let next_dec = self.resolve_decoration_for_theme(&next);
        self.mutate_slice(ServiceSlice::Theme, |snap| {
            let dec_changed = decoration_content_changed(&snap.decoration, &next_dec);
            if snap.theme != next || dec_changed {
                snap.theme = next.clone();
                if dec_changed {
                    snap.decoration = next_dec.clone();
                }
                true
            } else {
                false
            }
        });
        Ok(next)
    }

    fn remove_user_theme(&self, slug: &str) -> Result<(), ServiceError> {
        self.theme.remove_user_theme(slug)?;
        let next = self.theme.snapshot();
        let next_dec = self.resolve_decoration_for_theme(&next);
        self.mutate_slice(ServiceSlice::Theme, |snap| {
            snap.theme = next.clone();
            snap.decoration = next_dec.clone();
            true
        });
        self.refresh_launcher();
        Ok(())
    }

    fn refresh_launcher(&self) {
        let max_recent = self.snapshot().config.launcher.max_recent;
        let theme_entries = self.theme.available_theme_palettes();
        let theme_names: Vec<String> = theme_entries.iter().map(|(slug, _)| slug.clone()).collect();
        let theme_palettes: BTreeMap<String, ThemePaletteSummary> =
            theme_entries.into_iter().collect();
        let disk_command_history = self
            .paths
            .command_history
            .as_deref()
            .map(CommandHistoryStore::load_from_path);
        let path_executables = scan_path_executables_from(&self.paths.path_dirs);
        let mut next = LauncherSnapshot::load_from_with_themes(
            &self.paths.app_dirs,
            self.paths.pins.as_deref(),
            self.paths.recent_xbel.as_deref(),
            max_recent,
            &[],
            Some(&self.icon_cache),
            &theme_names,
        )
        .with_theme_palettes(theme_palettes)
        .with_command_runner_data(
            disk_command_history.clone().unwrap_or_default(),
            path_executables,
        );
        self.mutate_slice(ServiceSlice::Launcher, |snap| {
            // Sync open_windows from the live compositor snapshot under the write lock so
            // concurrent compositor updates during disk scanning are never clobbered.
            next.open_windows = snap
                .compositor
                .visible_windows()
                .into_iter()
                .map(OpenWindowEntry::from)
                .collect();
            if disk_command_history.is_none() {
                next.command_history = snap.launcher.command_history.clone();
            }
            if snap.launcher != next {
                snap.launcher = next;
                true
            } else {
                false
            }
        });
    }
}

impl Drop for ServiceHubInner {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Thread-safe reactive service bus coordinating compositor snapshots, TOML themes, `shell.toml`
/// hot-reload, wall-clock ticks, XDG icon caching, and launcher providers on a compact 2-thread
/// background Tokio runtime.
#[derive(Clone)]
pub struct ServiceHub {
    // Declared BEFORE `inner` so `OwnedRuntime::drop` runs while `inner` is still alive and can
    // upgrade its `Weak<ServiceHubInner>` to stop background services before shutting down tokio.
    _runtime: Arc<OwnedRuntime>,
    inner: Arc<ServiceHubInner>,
}

impl Default for ServiceHub {
    fn default() -> Self {
        Self::new()
    }
}

impl ServiceHub {
    /// Creates a live [`ServiceHub`] using standard XDG and Kylver paths.
    #[must_use]
    pub fn new() -> Self {
        Self::with_paths(ServicePaths::live())
    }

    /// Creates a deterministic offline [`ServiceHub`] isolated from the host environment (never
    /// reads `$HOME` / `XDG_*` configs, apps, or themes).
    #[must_use]
    pub fn offline() -> Self {
        Self::with_paths(ServicePaths::offline())
    }

    /// Creates a deterministic offline [`ServiceHub`] with an injected [`MonitorBrightnessService`]
    /// (ideal for hermetic unit tests exercising per-connector sysfs/DDC brightness).
    #[must_use]
    pub fn offline_with_monitors(monitors: MonitorBrightnessService) -> Self {
        Self::with_paths_and_monitors(ServicePaths::offline(), monitors)
    }

    /// Creates a [`ServiceHub`] pinned to explicit [`ServicePaths`] (ideal for isolated tests or
    /// custom installations).
    #[must_use]
    pub fn with_paths(paths: ServicePaths) -> Self {
        Self::with_paths_and_monitors(paths, MonitorBrightnessService::offline())
    }

    /// Creates a [`ServiceHub`] pinned to explicit [`ServicePaths`] and a preconfigured
    /// [`MonitorBrightnessService`].
    #[must_use]
    pub fn with_paths_and_monitors(
        paths: ServicePaths,
        monitors: MonitorBrightnessService,
    ) -> Self {
        let (owned_rt, handle) = OwnedRuntime::new();
        monitors.attach_runtime(handle.clone());
        let wallpaper_state_path = paths
            .state_dir
            .as_ref()
            .map(|d| d.join("wallpapers.toml"))
            .or_else(|| {
                paths
                    .user_theme
                    .as_deref()
                    .and_then(Path::parent)
                    .map(|p| p.join("wallpapers.toml"))
            });
        let system_themes = if paths.system_themes.is_empty() {
            paths.system_theme.clone().into_iter().collect()
        } else {
            paths.system_themes.clone()
        };
        let themes_dirs = if paths.themes_dirs.is_empty() {
            kylver_tokens::loader::themes_dirs_for_layers(
                &system_themes,
                paths.user_theme.as_deref(),
            )
        } else {
            paths.themes_dirs.clone()
        };
        let theme = ThemeService::from_layers_full(
            system_themes,
            paths.user_theme.clone(),
            themes_dirs,
            wallpaper_state_path,
            paths.wallpaper_dirs.clone(),
        );
        let icon_cache = Arc::new(XdgIconCache::with_roots(
            DEFAULT_ICON_CACHE_CAPACITY,
            paths.icon_dirs.clone(),
            paths.icon_themes.clone(),
        ));
        let config_layers = paths.shell_config_layers();
        let config = if config_layers.is_empty() {
            ShellConfig::default()
        } else {
            match ShellConfig::load_layered(&config_layers) {
                Ok(cfg) => cfg,
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "failed to parse layered shell.toml; falling back to defaults"
                    );
                    ShellConfig::default()
                }
            }
        };

        let compositor = KylverCompositorSnapshot::disconnected();
        let theme_entries = theme.available_theme_palettes();
        let theme_names: Vec<String> = theme_entries.iter().map(|(slug, _)| slug.clone()).collect();
        let theme_palettes: BTreeMap<String, ThemePaletteSummary> =
            theme_entries.into_iter().collect();
        let command_history = paths
            .command_history
            .as_deref()
            .map(CommandHistoryStore::load_from_path)
            .unwrap_or_default();
        let path_executables = scan_path_executables_from(&paths.path_dirs);
        let launcher = LauncherSnapshot::load_from_with_themes(
            &paths.app_dirs,
            paths.pins.as_deref(),
            paths.recent_xbel.as_deref(),
            config.launcher.max_recent,
            compositor.open_windows(),
            Some(&icon_cache),
            &theme_names,
        )
        .with_theme_palettes(theme_palettes)
        .with_command_runner_data(command_history, path_executables);

        let tray = TrayService::with_icon_paths(
            paths.icon_dirs.clone(),
            paths
                .cache_dir
                .as_ref()
                .map(|d| d.join("tray-icons"))
                .unwrap_or_default(),
        );
        let media = MediaService::offline_with_cache_dir(
            paths
                .cache_dir
                .as_ref()
                .map(|d| d.join("mpris-art"))
                .unwrap_or_default(),
        );
        let network = NetworkService::offline();
        let power = paths
            .state_dir
            .as_ref()
            .map(|d| PowerService::with_usage_path(d.join("battery/usage.json")))
            .unwrap_or_else(PowerService::offline);
        let pipewire = PipeWireService::offline();
        let bluetooth = BluetoothService::offline();
        let idle = paths
            .state_dir
            .as_ref()
            .map(|d| IdleService::with_flag_path(d.join("indicators/stay-awake")))
            .unwrap_or_else(IdleService::offline);
        let fcitx5 = paths
            .fcitx5_profile
            .as_ref()
            .map(|p| Fcitx5Service::with_profile_path(p.clone()))
            .unwrap_or_else(Fcitx5Service::offline);
        let clipboard = paths
            .state_dir
            .as_ref()
            .map(|d| {
                ClipboardHistoryService::offline(
                    ClipboardHistoryPaths::from_root(d.clone()),
                    clipboard_history::DEFAULT_MAX_ENTRIES,
                )
            })
            .unwrap_or_else(|| {
                ClipboardHistoryService::in_memory(clipboard_history::DEFAULT_MAX_ENTRIES)
            });
        let notifications = if let Some(state_dir) = paths.state_dir.as_deref() {
            let image_cache = paths
                .cache_dir
                .as_ref()
                .map(|c| c.join("notification-icons"))
                .unwrap_or_else(|| state_dir.join("ephemeral-images"));
            let resolver = notifications::images::NotificationImageResolver::with_roots_and_cache(
                paths.icon_dirs.clone(),
                paths.icon_themes.clone(),
                image_cache,
            );
            let sound = if paths.icon_themes.is_none() {
                notifications::sound::SoundPlayer::system()
            } else {
                notifications::sound::SoundPlayer::disabled()
            };
            NotificationService::offline_with_deps(
                config.notifications.clone(),
                NotificationPaths::from_dir(state_dir),
                resolver,
                sound,
            )
        } else {
            NotificationService::in_memory(config.notifications.clone())
        };
        let thumbnails = ThumbnailManager::new(
            paths
                .cache_dir
                .as_ref()
                .map(|d| d.join("thumbnails"))
                .unwrap_or_default(),
        );
        let polkit = PolkitAgent::offline();
        let portal_picker = PortalPickerService::offline();
        let sync = if let Some(xdg) = paths.xdg_env.clone() {
            let sync_config_path = paths
                .sync_config
                .clone()
                .or_else(|| sync::sync_config_path_with_env(&xdg));
            let ledger_path = paths
                .state_dir
                .as_ref()
                .map(|d| d.join("sync-state.json"))
                .or_else(|| sync::sync_ledger_path_with_env(&xdg));
            let backups_dir = paths
                .state_dir
                .as_ref()
                .map(|d| d.join("sync-backups"))
                .or_else(|| sync::sync_backups_dir_with_env(&xdg));
            let detector = Arc::new(HostDetectEnv::new(
                paths.path_dirs.clone(),
                xdg.data_home()
                    .map(|d| d.join("flatpak").join("app"))
                    .into_iter()
                    .chain(std::iter::once(PathBuf::from(SYSTEM_FLATPAK_APP_DIR)))
                    .collect(),
            ));
            let reloader = Arc::new(HostReloadRunner::new());
            let tagged_dirs: Vec<(PathBuf, kylver_luau::ManifestSource)> = paths
                .sync_dirs
                .iter()
                .map(|dir| {
                    (
                        dir.clone(),
                        kylver_luau::classify_sync_dir_source(dir, &xdg),
                    )
                })
                .collect();
            SyncService::with_env_and_runners(
                xdg,
                tagged_dirs,
                sync_config_path,
                ledger_path,
                backups_dir,
                detector,
                reloader,
            )
        } else {
            SyncService::offline()
        };
        let input_store = if let Some(input_path) = paths.input_config.clone() {
            kylver_tokens::InputConfigStore::load_from_paths(None, Some(input_path))
        } else {
            kylver_tokens::InputConfigStore::in_memory(kylver_tokens::InputConfig::default())
        };

        let initial_theme = theme.snapshot();
        let mut decorations = kylver_luau::DecorationPluginRegistry::discover(
            paths.decoration_dirs.clone(),
            Some(initial_theme.tokens.decoration.as_str()),
        );
        let initial_decoration = evaluate_shell_decoration(
            &mut decorations,
            &initial_theme.tokens.decoration,
            initial_theme.revision,
            initial_theme.tokens.is_light,
        );

        let initial = ShellSnapshot {
            compositor,
            clock: ClockSnapshot::now(),
            theme: initial_theme,
            decoration: initial_decoration,
            config,
            launcher,
            tray: tray.snapshot(),
            media: media.snapshot(),
            network: network.snapshot(),
            power: power.snapshot(),
            pipewire: pipewire.snapshot(),
            idle: idle.snapshot(),
            fcitx5: fcitx5.snapshot(),
            bluetooth: bluetooth.snapshot(),
            clipboard: clipboard.list(),
            notifications: notifications.snapshot(),
            capture: CaptureServiceSnapshot::default(),
            brightness_by_connector: monitors.snapshot(),
            monitor: MonitorSnapshot::default(),
            polkit: polkit.snapshot(),
            portal_picker: portal_picker.snapshot(),
            slices: SliceRevisions::initial(),
            revision: 1,
        };

        let inner = Arc::new(ServiceHubInner {
            state: RwLock::new(initial),
            subscribers: Mutex::new(Vec::new()),
            theme,
            decorations: Mutex::new(decorations),
            icon_cache,
            tray,
            media,
            network,
            power,
            pipewire,
            bluetooth,
            notifications,
            fcitx5,
            clipboard,
            idle,
            monitors,
            backlight_root: RwLock::new(None),
            leds_root: RwLock::new(None),
            polkit,
            portal_picker,
            thumbnails,
            sync,
            input_store,
            sync_trigger_tx: Mutex::new(None),
            paths,
            running: Arc::new(AtomicBool::new(false)),
            session_running: Arc::new(AtomicBool::new(false)),
            runtime_handle: handle,
            watchers: Mutex::new(Vec::new()),
            tasks: Mutex::new(Vec::new()),
        });

        // Wire direct in-process mutations on clipboard, notification, monitor brightness,
        // PolicyKit1, & portal source picker services into ShellSnapshot using Weak references so
        // ServiceHubInner can drop cleanly.
        {
            let weak = Arc::downgrade(&inner);
            inner.clipboard.subscribe(move |entries| {
                if let Some(hub_inner) = weak.upgrade() {
                    let next = entries.to_vec();
                    hub_inner.mutate_slice(ServiceSlice::Clipboard, |snap| {
                        if snap.clipboard != next {
                            snap.clipboard = next;
                            true
                        } else {
                            false
                        }
                    });
                }
            });
        }
        {
            let weak = Arc::downgrade(&inner);
            inner.notifications.subscribe(move |notif_snap| {
                if let Some(hub_inner) = weak.upgrade() {
                    let next = notif_snap.clone();
                    hub_inner.mutate_slice(ServiceSlice::Notifications, |snap| {
                        if snap.notifications != next {
                            snap.notifications = next;
                            true
                        } else {
                            false
                        }
                    });
                }
            });
        }
        {
            let weak = Arc::downgrade(&inner);
            inner.monitors.subscribe(move |brightness_map| {
                if let Some(hub_inner) = weak.upgrade() {
                    let next = brightness_map.clone();
                    hub_inner.mutate_slice(ServiceSlice::Monitors, |snap| {
                        if snap.brightness_by_connector != next {
                            snap.brightness_by_connector = next;
                            true
                        } else {
                            false
                        }
                    });
                }
            });
        }
        {
            let weak = Arc::downgrade(&inner);
            inner.polkit.subscribe(move |polkit_snap| {
                if let Some(hub_inner) = weak.upgrade() {
                    let next = polkit_snap.clone();
                    hub_inner.mutate_slice(ServiceSlice::Polkit, |snap| {
                        if snap.polkit != next {
                            snap.polkit = next;
                            true
                        } else {
                            false
                        }
                    });
                }
            });
        }
        {
            let weak = Arc::downgrade(&inner);
            inner.portal_picker.subscribe(move |picker_snap| {
                if let Some(hub_inner) = weak.upgrade() {
                    let next = picker_snap.clone();
                    hub_inner.mutate_slice(ServiceSlice::PortalPicker, |snap| {
                        if snap.portal_picker != next {
                            snap.portal_picker = next;
                            true
                        } else {
                            false
                        }
                    });
                }
            });
        }
        {
            let weak = Arc::downgrade(&inner);
            inner.fcitx5.subscribe(move |fcitx5_snap| {
                if let Some(hub_inner) = weak.upgrade() {
                    let next = fcitx5_snap.clone();
                    hub_inner.mutate_slice(ServiceSlice::Fcitx5, |snap| {
                        if snap.fcitx5 != next {
                            snap.fcitx5 = next;
                            true
                        } else {
                            false
                        }
                    });
                }
            });
        }

        owned_rt.attach(&inner);
        Self {
            _runtime: Arc::new(owned_rt),
            inner,
        }
    }

    /// Returns a cloned copy of the latest [`ShellSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> ShellSnapshot {
        self.inner.snapshot()
    }

    /// Returns a handle to the shared background Tokio runtime (2 worker threads).
    #[must_use]
    pub fn runtime_handle(&self) -> tokio::runtime::Handle {
        self.inner.runtime_handle.clone()
    }

    /// Spawns an asynchronous task onto the shared background Tokio runtime.
    pub fn spawn_task<F>(&self, future: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.inner.runtime_handle.spawn(future)
    }

    /// Runs a blocking closure on the Tokio blocking thread pool so UI threads never stall on
    /// filesystem or subprocess I/O.
    pub fn spawn_blocking<F, R>(&self, f: F) -> tokio::task::JoinHandle<R>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        self.inner.runtime_handle.spawn_blocking(f)
    }

    /// Returns the shared bounded [`XdgIconCache`] (invalidated automatically on theme reloads).
    #[must_use]
    pub fn icon_cache(&self) -> Arc<XdgIconCache> {
        Arc::clone(&self.inner.icon_cache)
    }

    /// Returns the SNI / DBusMenu system tray service handle.
    #[must_use]
    pub fn tray(&self) -> &TrayService {
        &self.inner.tray
    }

    /// Returns the MPRIS2 media player service handle.
    #[must_use]
    pub fn media(&self) -> &MediaService {
        &self.inner.media
    }

    /// Returns the NetworkManager D-Bus service handle.
    #[must_use]
    pub fn network(&self) -> &NetworkService {
        &self.inner.network
    }

    /// Returns the UPower + PowerProfilesDaemon service handle.
    #[must_use]
    pub fn power(&self) -> &PowerService {
        &self.inner.power
    }

    /// Returns the PipeWire / WirePlumber audio service handle.
    #[must_use]
    pub fn pipewire(&self) -> &PipeWireService {
        &self.inner.pipewire
    }

    /// Returns the BlueZ Bluetooth service handle.
    #[must_use]
    pub fn bluetooth(&self) -> &BluetoothService {
        &self.inner.bluetooth
    }

    /// Returns the `org.freedesktop.Notifications` service handle.
    #[must_use]
    pub fn notifications(&self) -> &NotificationService {
        &self.inner.notifications
    }

    /// Returns the Fcitx5 input method indicator service handle.
    #[must_use]
    pub fn fcitx5(&self) -> &Fcitx5Service {
        &self.inner.fcitx5
    }

    /// Returns the clipboard history store service handle.
    #[must_use]
    pub fn clipboard(&self) -> &ClipboardHistoryService {
        &self.inner.clipboard
    }

    /// Returns the idle / stay-awake inhibitor service handle.
    #[must_use]
    pub fn idle(&self) -> &IdleService {
        &self.inner.idle
    }

    /// Returns the per-connector monitor brightness service handle (sysfs backlight + DDC/CI).
    #[must_use]
    pub fn monitors(&self) -> &MonitorBrightnessService {
        &self.inner.monitors
    }

    /// Returns the native PolicyKit1 authentication agent & LUKS drive-unlock handle.
    #[must_use]
    pub fn polkit(&self) -> &PolkitAgent {
        &self.inner.polkit
    }

    /// Returns the session D-Bus XDG Desktop Portal ScreenCast source picker service handle.
    #[must_use]
    pub fn portal_picker(&self) -> &PortalPickerService {
        &self.inner.portal_picker
    }

    /// Returns the external theme & settings sync service handle.
    #[must_use]
    pub fn sync(&self) -> &SyncService {
        &self.inner.sync
    }

    /// Builds current [`SyncRuntimeInputs`] from the committed theme snapshot and `input.toml`
    /// configuration.
    #[must_use]
    pub fn sync_runtime_inputs(&self) -> SyncRuntimeInputs {
        self.inner.sync_runtime_inputs()
    }

    /// Returns the cached [`DisplayBrightnessInfo`] for `connector`, if known.
    #[must_use]
    pub fn brightness_for_connector(&self, connector: &str) -> Option<DisplayBrightnessInfo> {
        self.inner.monitors.get_cached(connector)
    }

    /// Sets brightness for `connector` (`1..=100`), updating the reactive snapshot optimistically
    /// and coalescing external DDC/CI writes on the connector's I2C bus worker.
    ///
    /// # Errors
    /// Returns an error message if `connector` has no available brightness backend or a sysfs
    /// write fails.
    pub fn set_connector_brightness(
        &self,
        connector: &str,
        percent: u32,
    ) -> Result<DisplayBrightnessInfo, String> {
        self.inner.monitors.set_brightness(connector, percent)
    }

    /// Adjusts brightness for `connector` relatively by `delta_percent` (clamped to `1..=100`).
    ///
    /// # Errors
    /// Returns an error message if `connector` has no available brightness backend or updating
    /// brightness fails.
    pub fn adjust_connector_brightness(
        &self,
        connector: &str,
        delta_percent: i32,
    ) -> Result<DisplayBrightnessInfo, String> {
        self.inner
            .monitors
            .adjust_brightness(connector, delta_percent)
    }

    /// Asynchronously refreshes brightness for `connector`, honoring the 1.5 s post-write holdoff
    /// (and the 30 s cache TTL unless `force` is `true`).
    pub async fn refresh_connector_brightness(
        &self,
        connector: &str,
        force: bool,
    ) -> Option<DisplayBrightnessInfo> {
        self.inner
            .monitors
            .refresh_connector(connector, force)
            .await
    }

    /// Asynchronously refreshes brightness for all tracked display connectors.
    pub async fn refresh_all_monitor_brightness(
        &self,
        force: bool,
    ) -> BTreeMap<String, DisplayBrightnessInfo> {
        self.inner.monitors.refresh_all(force).await
    }

    /// Schedules a non-blocking background refresh of tracked monitors on the hub's Tokio
    /// runtime (no-op in offline mode; when `force` is `false`, only refreshes connectors whose
    /// cache is stale and not already refreshing).
    pub fn request_monitor_brightness_refresh(&self, force: bool) {
        if self.inner.monitors.is_offline() {
            return;
        }
        if !force {
            let _ = self.inner.monitors.request_refresh_if_stale();
            return;
        }
        let monitors = self.inner.monitors.clone();
        drop(self.inner.runtime_handle.spawn(async move {
            let _ = monitors.refresh_all(true).await;
        }));
    }

    /// Directly replaces the reactive [`MonitorSnapshot`] (useful for deterministic headless tests
    /// and previews) and bumps [`ServiceSlice::Monitor`] when changed.
    pub fn set_monitor_snapshot(&self, monitor: MonitorSnapshot) {
        self.inner.mutate_slice(ServiceSlice::Monitor, |snap| {
            if snap.monitor != monitor {
                snap.monitor = monitor;
                true
            } else {
                false
            }
        });
    }

    /// Configures explicit sysfs roots for primary display backlight (`/sys/class/backlight`) and
    /// keyboard LED backlight (`/sys/class/leds`) and immediately refreshes [`ShellSnapshot::monitor`].
    pub fn set_monitor_sysfs_roots(
        &self,
        backlight_root: Option<PathBuf>,
        leds_root: Option<PathBuf>,
    ) {
        let display_backlight = backlight_root
            .as_deref()
            .map(read_backlight_status_in)
            .unwrap_or_default();
        let kbd_backlight = leds_root
            .as_deref()
            .map(read_kbd_backlight_status_in)
            .unwrap_or_default();
        *self
            .inner
            .backlight_root
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = backlight_root;
        *self
            .inner
            .leds_root
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = leds_root;
        self.inner.mutate_slice(ServiceSlice::Monitor, |snap| {
            let changed = snap.monitor.display_backlight != display_backlight
                || snap.monitor.kbd_backlight != kbd_backlight;
            if changed {
                snap.monitor.display_backlight = display_backlight;
                snap.monitor.kbd_backlight = kbd_backlight;
            }
            changed
        });
    }

    /// Adjusts display backlight brightness relatively by `delta_pct` (`1..=100`), updates
    /// [`ShellSnapshot::monitor`], and bumps [`ServiceSlice::Monitor`] immediately so reactive
    /// listeners (e.g. `kylver.osd`) receive `monitor.changed`.
    ///
    /// # Errors
    /// Returns an error message if no sysfs backlight or DDC/CI display is available or updating
    /// brightness fails.
    pub fn adjust_display_brightness(&self, delta_pct: i32) -> Result<BacklightStatus, String> {
        let backlight_root = self
            .inner
            .backlight_root
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        let status = if let Some(root) = backlight_root
            && read_backlight_status_in(&root).available
        {
            adjust_backlight_percent_in(&root, delta_pct)?
        } else {
            let snap = self.snapshot();
            let preferred_connector = snap
                .compositor
                .focused_output()
                .map(|o| o.name.as_str())
                .filter(|name| {
                    snap.brightness_by_connector
                        .get(*name)
                        .is_some_and(|info| info.available)
                })
                .map(str::to_owned)
                .or_else(|| {
                    snap.brightness_by_connector
                        .iter()
                        .find_map(|(name, info)| info.available.then(|| name.clone()))
                });

            if let Some(connector) = preferred_connector {
                let updated = self
                    .inner
                    .monitors
                    .adjust_brightness(&connector, delta_pct)?;
                BacklightStatus {
                    available: updated.available,
                    percent: updated.percent,
                    device: Some(updated.connector),
                }
            } else if snap.monitor.display_backlight.available {
                let next = i32::try_from(snap.monitor.display_backlight.percent)
                    .unwrap_or(100)
                    .saturating_add(delta_pct)
                    .clamp(1, 100);
                BacklightStatus {
                    available: true,
                    percent: u32::try_from(next).unwrap_or(1),
                    device: snap.monitor.display_backlight.device,
                }
            } else {
                return Err("no backlight device available".to_owned());
            }
        };

        let result = status.clone();
        self.inner.mutate_slice(ServiceSlice::Monitor, |snap| {
            snap.monitor.display_backlight = status;
            true
        });
        Ok(result)
    }

    /// Asynchronously adjusts display brightness relatively by `delta_pct` (`1..=100`).
    ///
    /// When falling back to an external DDC/CI monitor (no sysfs backlight), lazily refreshes
    /// that connector first if its cache is older than [`DEFAULT_BRIGHTNESS_CACHE_TTL`] (and
    /// outside the post-write holdoff window) so brightness keys stay accurate after external
    /// monitor OSD changes without background polling.
    ///
    /// # Errors
    /// Returns an error message if no sysfs backlight or DDC/CI display is available or updating
    /// brightness fails.
    pub async fn adjust_display_brightness_async(
        &self,
        delta_pct: i32,
    ) -> Result<BacklightStatus, String> {
        let backlight_root = self
            .inner
            .backlight_root
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        if let Some(root) = backlight_root
            && read_backlight_status_in(&root).available
        {
            let hub = self.clone();
            return tokio::task::spawn_blocking(move || hub.adjust_display_brightness(delta_pct))
                .await
                .map_err(|err| format!("display brightness worker failed: {err}"))?;
        }

        let snap = self.snapshot();
        let preferred_connector = snap
            .compositor
            .focused_output()
            .map(|o| o.name.as_str())
            .filter(|name| {
                snap.brightness_by_connector
                    .get(*name)
                    .is_some_and(|info| info.available)
            })
            .map(str::to_owned)
            .or_else(|| {
                snap.brightness_by_connector
                    .iter()
                    .find_map(|(name, info)| info.available.then(|| name.clone()))
            });

        if let Some(connector) = preferred_connector {
            let _ = self
                .inner
                .monitors
                .refresh_connector(&connector, false)
                .await;
            let updated = self
                .inner
                .monitors
                .adjust_brightness(&connector, delta_pct)?;
            let status = BacklightStatus {
                available: updated.available,
                percent: updated.percent,
                device: Some(updated.connector),
            };
            let result = status.clone();
            self.inner.mutate_slice(ServiceSlice::Monitor, |snap| {
                snap.monitor.display_backlight = status;
                true
            });
            return Ok(result);
        }

        self.adjust_display_brightness(delta_pct)
    }

    /// Sets keyboard LED backlight brightness to an absolute `percent` (`0..=100`), updates
    /// [`ShellSnapshot::monitor`], and bumps [`ServiceSlice::Monitor`] immediately so reactive
    /// listeners (e.g. `kylver.osd`) receive `monitor.changed`.
    ///
    /// # Errors
    /// Returns an error message if no keyboard backlight device is available or updating
    /// brightness fails.
    pub fn set_kbd_brightness(&self, percent: u32) -> Result<KbdBacklightStatus, String> {
        let clamped = percent.min(100);
        let leds_root = self
            .inner
            .leds_root
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        let status = if let Some(root) = leds_root {
            set_kbd_backlight_percent_in(&root, clamped)?
        } else {
            let snap = self.snapshot();
            if snap.monitor.kbd_backlight.available {
                KbdBacklightStatus {
                    available: true,
                    percent: clamped,
                    device: snap.monitor.kbd_backlight.device,
                }
            } else {
                return Err("no keyboard backlight device available".to_owned());
            }
        };

        let result = status.clone();
        self.inner.mutate_slice(ServiceSlice::Monitor, |snap| {
            snap.monitor.kbd_backlight = status;
            true
        });
        Ok(result)
    }

    /// Adjusts keyboard LED backlight brightness relatively by `delta_pct` (`0..=100`), updates
    /// [`ShellSnapshot::monitor`], and bumps [`ServiceSlice::Monitor`] immediately so reactive
    /// listeners (e.g. `kylver.osd`) receive `monitor.changed`.
    ///
    /// # Errors
    /// Returns an error message if no keyboard backlight device is available or updating
    /// brightness fails.
    pub fn adjust_kbd_brightness(&self, delta_pct: i32) -> Result<KbdBacklightStatus, String> {
        let leds_root = self
            .inner
            .leds_root
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        let status = if let Some(root) = leds_root {
            adjust_kbd_backlight_percent_in(&root, delta_pct)?
        } else {
            let snap = self.snapshot();
            if snap.monitor.kbd_backlight.available {
                let next = i32::try_from(snap.monitor.kbd_backlight.percent)
                    .unwrap_or(0)
                    .saturating_add(delta_pct)
                    .clamp(0, 100);
                KbdBacklightStatus {
                    available: true,
                    percent: u32::try_from(next).unwrap_or(0),
                    device: snap.monitor.kbd_backlight.device,
                }
            } else {
                return Err("no keyboard backlight device available".to_owned());
            }
        };

        let result = status.clone();
        self.inner.mutate_slice(ServiceSlice::Monitor, |snap| {
            snap.monitor.kbd_backlight = status;
            true
        });
        Ok(result)
    }

    /// Updates Night Light enabled state and color temperature (`1700..=6500` K; passing `0` keeps
    /// the current temperature) in [`ShellSnapshot::monitor`] and bumps [`ServiceSlice::Monitor`]
    /// immediately.
    #[must_use]
    pub fn set_night_light(&self, enabled: bool, kelvin: u32) -> MonitorSnapshot {
        let mut updated = MonitorSnapshot::default();
        self.inner.mutate_slice(ServiceSlice::Monitor, |snap| {
            snap.monitor.night_light_enabled = enabled;
            if kelvin > 0 {
                snap.monitor.night_light_kelvin = kylver_core::clamp_kelvin(kelvin);
            }
            updated = snap.monitor.clone();
            true
        });
        updated
    }

    /// Returns the bounded async image thumbnail manager handle.
    #[must_use]
    pub fn thumbnails(&self) -> &ThumbnailManager {
        &self.inner.thumbnails
    }

    /// Registers a reactive listener invoked whenever any [`ServiceSlice`] updates.
    pub fn subscribe(&self, listener: impl Fn(&ShellSnapshot) + Send + Sync + 'static) {
        self.inner
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(SubscriberEntry {
                interest: None,
                listener: Arc::new(listener),
            });
    }

    /// Registers a selective reactive listener invoked only when one of the specified
    /// [`ServiceSlice`] domains changes.
    pub fn subscribe_slices(
        &self,
        interest: &'static [ServiceSlice],
        listener: impl Fn(&ShellSnapshot) + Send + Sync + 'static,
    ) {
        self.inner
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(SubscriberEntry {
                interest: Some(interest),
                listener: Arc::new(listener),
            });
    }

    /// Updates compositor state from a `kylver_shell_v1.state_snapshot` payload, bumping
    /// [`ServiceSlice::Compositor`] when compositor state changes, bumping
    /// [`ServiceSlice::Launcher`] when open windows change, and triggering per-connector
    /// brightness discovery when `outputs` changes (notifying each matching subscriber at most
    /// once).
    pub fn update_compositor_snapshot(&self, snapshot: CompositorSnapshot) {
        let next_capture = snapshot.capture.clone();
        let next_outputs = snapshot.outputs.clone();
        let next_night_light = snapshot.night_light.clone();
        let next = KylverCompositorSnapshot::from_protocol(snapshot);
        let fullscreen_active = next.visible_windows().into_iter().any(|w| w.fullscreen);
        self.inner
            .notifications
            .set_fullscreen_active(fullscreen_active);
        let mut outputs_changed = false;
        self.inner.mutate_slices(|snap| {
            let capture_changed = snap.capture.status != next_capture;
            let comp_changed = snap.compositor != next;
            let monitor_nl_changed = next_night_light.as_ref().is_some_and(|nl| {
                snap.monitor.night_light_enabled != nl.enabled
                    || snap.monitor.night_light_kelvin != nl.effective_kelvin
            });
            if !comp_changed && !capture_changed && !monitor_nl_changed {
                return Vec::new();
            }
            let mut changed = Vec::new();
            if comp_changed {
                outputs_changed = snap.compositor.outputs() != next.outputs();
                let next_windows: Vec<OpenWindowEntry> = next
                    .visible_windows()
                    .into_iter()
                    .map(OpenWindowEntry::from)
                    .collect();
                let windows_changed = snap.launcher.open_windows != next_windows;
                if windows_changed {
                    snap.launcher.open_windows = next_windows;
                }
                snap.compositor = next;
                changed.push(ServiceSlice::Compositor);
                if windows_changed {
                    changed.push(ServiceSlice::Launcher);
                }
            }
            if capture_changed {
                snap.capture.status = next_capture;
                changed.push(ServiceSlice::Capture);
            }
            if monitor_nl_changed && let Some(nl) = next_night_light {
                snap.monitor.night_light_enabled = nl.enabled;
                snap.monitor.night_light_kelvin = nl.effective_kelvin;
                changed.push(ServiceSlice::Monitor);
            }
            changed
        });
        if outputs_changed {
            let _ = self.inner.monitors.on_outputs_changed(&next_outputs);
        }
    }

    /// Records a [`CaptureEventPayload`] received from the compositor, updates recent capture
    /// history, wakes [`ServiceSlice::Capture`] subscribers, and posts a desktop notification
    /// toast summarizing the capture result.
    pub fn record_capture_event(&self, event: CaptureEventPayload) {
        const MAX_RECENT_CAPTURES: usize = 12;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|d| u64::try_from(d.as_millis()).ok())
            .unwrap_or(0);

        let toast: Option<(String, String, NotificationUrgency)> = match &event {
            CaptureEventPayload::ScreenshotSaved {
                path,
                width,
                height,
                copied_to_clipboard,
            } => {
                let name = Path::new(path)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(path);
                let clip_note = if *copied_to_clipboard {
                    " • copied to clipboard"
                } else {
                    ""
                };
                Some((
                    "Screenshot Saved".to_owned(),
                    format!("{name} ({width}×{height}){clip_note}"),
                    NotificationUrgency::Normal,
                ))
            }
            CaptureEventPayload::RecordingStopped {
                path,
                duration_ms,
                width,
                height,
                ..
            } => {
                let name = Path::new(path)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(path);
                let secs = duration_ms / 1000;
                Some((
                    "Recording Saved".to_owned(),
                    format!(
                        "{name} ({width}×{height} • {:02}:{:02})",
                        secs / 60,
                        secs % 60
                    ),
                    NotificationUrgency::Normal,
                ))
            }
            CaptureEventPayload::Error { message } => Some((
                "Capture Error".to_owned(),
                message.clone(),
                NotificationUrgency::Critical,
            )),
            CaptureEventPayload::RecordingStarted { .. } => None,
        };

        self.inner.mutate_slices(|snap| {
            match &event {
                CaptureEventPayload::ScreenshotSaved {
                    path,
                    width,
                    height,
                    ..
                } => {
                    snap.capture.status.last_screenshot_path = Some(path.clone());
                    let filename = Path::new(path)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or(path)
                        .to_owned();
                    snap.capture.recent.retain(|e| e.path != *path);
                    snap.capture.recent.insert(
                        0,
                        RecentCaptureEntry {
                            kind: "screenshot".to_owned(),
                            path: path.clone(),
                            filename,
                            width: *width,
                            height: *height,
                            duration_ms: None,
                            timestamp_unix_ms: now_ms,
                        },
                    );
                    snap.capture.recent.truncate(MAX_RECENT_CAPTURES);
                }
                CaptureEventPayload::RecordingStopped {
                    path,
                    duration_ms,
                    width,
                    height,
                    ..
                } => {
                    snap.capture.status.last_recording_path = Some(path.clone());
                    let filename = Path::new(path)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or(path)
                        .to_owned();
                    snap.capture.recent.retain(|e| e.path != *path);
                    snap.capture.recent.insert(
                        0,
                        RecentCaptureEntry {
                            kind: "recording".to_owned(),
                            path: path.clone(),
                            filename,
                            width: *width,
                            height: *height,
                            duration_ms: Some(*duration_ms),
                            timestamp_unix_ms: now_ms,
                        },
                    );
                    snap.capture.recent.truncate(MAX_RECENT_CAPTURES);
                }
                CaptureEventPayload::RecordingStarted { .. }
                | CaptureEventPayload::Error { .. } => {}
            }
            snap.capture.last_event = Some(event);
            vec![ServiceSlice::Capture]
        });

        if let Some((summary, body, urgency)) = toast {
            let incoming = IncomingNotification {
                app_name: "Kylver Capture".to_owned(),
                summary,
                body,
                urgency,
                expire_timeout: 4500,
                ..IncomingNotification::default()
            };
            let _ = self.inner.notifications.ingest(incoming);
            let next_notif = self.inner.notifications.snapshot();
            self.inner.mutate_slices(|snap| {
                snap.notifications = next_notif;
                vec![ServiceSlice::Notifications]
            });
        }
    }

    /// Parses and applies a TOML theme payload (e.g. pushed by `kylver_shell_v1.theme_changed`),
    /// invalidates the XDG icon cache, and wakes [`ServiceSlice::Theme`] subscribers.
    ///
    /// # Errors
    /// Returns [`ServiceError::Token`] if `toml_payload` is malformed.
    pub fn apply_theme_toml(&self, toml_payload: &str) -> Result<ThemeSnapshot, ServiceError> {
        self.inner.apply_theme_toml(toml_payload)
    }

    /// Switches the active theme to a named bundled preset (e.g. `"tokyo-night"`), invalidates
    /// the XDG icon cache, and wakes [`ServiceSlice::Theme`] subscribers.
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if `preset_name` is not a recognized preset.
    pub fn apply_theme_preset(&self, preset_name: &str) -> Result<ThemeSnapshot, ServiceError> {
        self.inner.apply_theme_preset(preset_name)
    }

    /// Returns all available theme slugs (built-in presets plus custom `.toml` themes in
    /// configured `themes/` directories).
    #[must_use]
    pub fn available_themes(&self) -> Vec<String> {
        self.inner.theme.available_themes()
    }

    /// Returns all available themes (bundled presets, system themes, and custom user themes)
    /// paired with their derived 15-color [`ThemePaletteSummary`].
    #[must_use]
    pub fn available_theme_palettes(&self) -> Vec<(String, ThemePaletteSummary)> {
        self.inner.theme.available_theme_palettes()
    }

    /// Lists all available themes enriched with 15-color [`ThemePaletteSummary`] palettes,
    /// ownership/deletable flags, active status, theme-matched wallpapers, and cached thumbnails.
    #[must_use]
    pub fn list_theme_entries(&self) -> Vec<ThemeCatalogEntry> {
        self.inner
            .theme
            .list_theme_entries_with_thumbnails(Some(&self.inner.thumbnails))
    }

    /// Returns metadata describing the currently active persisted theme (independent of any
    /// transient live preview).
    #[must_use]
    pub fn current_theme_info(&self) -> ThemeCurrentInfo {
        self.inner.theme.current_theme_info()
    }

    /// Applies (`Some(slug)`) or clears (`None`) a live transient in-memory theme preview and
    /// wakes [`ServiceSlice::Theme`] subscribers without writing `theme.toml` to disk.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if `slug` fails slug validation, or
    /// [`ServiceError::Config`] if `slug` does not match any known theme.
    pub fn preview_theme_preset(&self, slug: Option<&str>) -> Result<ThemeSnapshot, ServiceError> {
        self.inner.preview_theme_preset(slug)
    }

    /// Returns the canonical slug of the theme currently under transient preview, or `None` when
    /// no preview is active.
    #[must_use]
    pub fn preview_theme_slug(&self) -> Option<String> {
        self.inner.theme.preview_slug()
    }

    /// Safely deletes an inactive user-created `.toml` theme file strictly inside the configured
    /// user `themes/` directory, wakes [`ServiceSlice::Theme`] subscribers, and refreshes launcher
    /// theme entries.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] for invalid/traversal slugs or symlink/containment
    /// violations, [`ServiceError::Config`] for stock, active, previewed, or missing themes, or
    /// [`ServiceError::Io`] on removal failure.
    pub fn remove_user_theme(&self, slug: &str) -> Result<(), ServiceError> {
        self.inner.remove_user_theme(slug)
    }

    /// Lists discovered Kylver wallpapers for `theme_override` (or the active theme) plus global
    /// wallpaper folders, enriched with cached thumbnails and image dimensions.
    #[must_use]
    pub fn list_wallpapers(
        &self,
        theme_override: Option<&str>,
        include_all_themes: bool,
    ) -> Vec<WallpaperCatalogEntry> {
        self.inner
            .theme
            .list_wallpapers(theme_override, include_all_themes, &self.inner.thumbnails)
    }

    /// Returns the currently active wallpaper path, if any.
    #[must_use]
    pub fn current_wallpaper(&self) -> Option<String> {
        self.inner.theme.snapshot().tokens.wallpaper
    }

    /// Sets the active theme's wallpaper, persists it to `wallpapers.toml`, and wakes
    /// [`ServiceSlice::Theme`] subscribers.
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if `path` is missing or an unsupported format.
    pub fn set_wallpaper(
        &self,
        path: &str,
        fit: Option<WallpaperFit>,
    ) -> Result<ThemeSnapshot, ServiceError> {
        let next = self.inner.theme.set_wallpaper(path, fit)?;
        self.inner.mutate_slice(ServiceSlice::Theme, |snap| {
            snap.theme = next.clone();
            true
        });
        self.inner.request_sync(false);
        Ok(next)
    }

    /// Cycles forward (`delta > 0`) or backward (`delta < 0`) through discovered wallpapers for
    /// the active theme and wakes [`ServiceSlice::Theme`] subscribers.
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if no wallpapers exist in the configured directories.
    pub fn cycle_wallpaper(&self, delta: isize) -> Result<ThemeSnapshot, ServiceError> {
        let next = self.inner.theme.cycle_wallpaper(delta)?;
        self.inner.mutate_slice(ServiceSlice::Theme, |snap| {
            snap.theme = next.clone();
            true
        });
        self.inner.request_sync(false);
        Ok(next)
    }

    /// Updates the session typography base font size in pixels (`8.0..=28.0`), persists it to
    /// `theme.toml`, and wakes [`ServiceSlice::Theme`] subscribers.
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if `px` is non-finite.
    pub fn set_text_size(&self, px: f32) -> Result<ThemeSnapshot, ServiceError> {
        let next = self.inner.theme.set_text_size(px)?;
        self.inner.mutate_slice(ServiceSlice::Theme, |snap| {
            snap.theme = next.clone();
            true
        });
        self.inner.request_sync(false);
        Ok(next)
    }

    /// Enqueues wallpaper thumbnail generation onto the bounded background [`ThumbnailManager`]
    /// pool, invoking `on_ready` as each thumbnail finishes writing to disk.
    pub fn prefetch_wallpaper_thumbnails<I, F>(&self, paths: I, max_px: u32, on_ready: F)
    where
        I: IntoIterator<Item = PathBuf>,
        F: Fn(ThumbnailReady) + Send + Sync + 'static,
    {
        self.inner.thumbnails.prefetch(paths, max_px, on_ready);
    }

    /// Reloads the layered system and user `theme.toml` files from disk, invalidates the XDG icon
    /// cache, synchronizes the active window decoration pack, and wakes [`ServiceSlice::Theme`]
    /// subscribers.
    pub fn reload_theme(&self) -> ThemeSnapshot {
        self.inner.reload_theme()
    }

    /// Rescans and reloads `.luau` window decoration packs from configured search directories,
    /// waking [`ServiceSlice::Theme`] subscribers if the resolved active spec changed.
    pub fn reload_decorations(&self) -> ShellDecorationSnapshot {
        self.inner.reload_decorations()
    }

    /// Reloads `shell.toml` from disk (keeping the previous config if the file is malformed) and
    /// wakes [`ServiceSlice::Config`] subscribers when values change.
    pub fn reload_config(&self) -> ShellConfig {
        self.inner.reload_config()
    }

    /// Replaces the in-memory [`ShellConfig`] snapshot directly (without touching disk) and wakes
    /// [`ServiceSlice::Config`] subscribers when values change.
    pub fn set_config(&self, config: ShellConfig) {
        self.inner.mutate_slice(ServiceSlice::Config, |snap| {
            if snap.config != config {
                snap.config = config;
                true
            } else {
                false
            }
        });
    }

    /// Mutates the active [`ShellConfig`], persists it atomically to `shell.toml` when a config
    /// path is configured, updates dependent services, and wakes [`ServiceSlice::Config`]
    /// subscribers.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if saving `shell.toml` fails.
    pub fn update_config<F>(&self, mutate: F) -> Result<ShellConfig, ServiceError>
    where
        F: FnOnce(&mut ShellConfig),
    {
        let mut next = self.snapshot().config;
        mutate(&mut next);
        let next = next.normalized();
        if let Some(path) = self.inner.paths.shell_config.as_deref() {
            next.save_atomic(path)?;
        }
        let mut max_recent_changed = false;
        let mut notifications_changed = false;
        self.inner.mutate_slice(ServiceSlice::Config, |snap| {
            if snap.config != next {
                max_recent_changed = snap.config.launcher.max_recent != next.launcher.max_recent;
                notifications_changed = snap.config.notifications != next.notifications;
                snap.config = next.clone();
                true
            } else {
                false
            }
        });
        if notifications_changed {
            self.inner
                .notifications
                .update_config(next.notifications.clone());
        }
        if max_recent_changed {
            self.inner.refresh_launcher();
        }
        Ok(next)
    }

    /// Enables or disables idle inhibition (`stay_awake`), persisting the stay-awake indicator
    /// flag file when configured and immediately waking [`ServiceSlice::Idle`] subscribers.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if updating the stay-awake flag file fails.
    pub fn set_stay_awake(&self, enabled: bool) -> Result<IdleSnapshot, ServiceError> {
        let handle = self.inner.runtime_handle.clone();
        let idle = self.inner.idle.clone();
        let next = if tokio::runtime::Handle::try_current().is_ok() {
            std::thread::scope(|scope| {
                scope
                    .spawn(move || handle.block_on(idle.set_inhibited(enabled)))
                    .join()
                    .unwrap_or_else(|_| {
                        Err(ServiceError::Config("idle worker panicked".to_owned()))
                    })
            })?
        } else {
            handle.block_on(idle.set_inhibited(enabled))?
        };
        self.inner.mutate_slice(ServiceSlice::Idle, |snap| {
            if snap.idle != next {
                snap.idle = next.clone();
                true
            } else {
                false
            }
        });
        Ok(next)
    }

    /// Refreshes the wall-clock snapshot immediately and wakes [`ServiceSlice::Clock`]
    /// subscribers if the formatted time changed.
    pub fn refresh_clock(&self) {
        self.inner.refresh_clock();
    }

    /// Replaces the in-memory [`ClockSnapshot`] directly (ideal for deterministic headless runs
    /// and tests) and wakes [`ServiceSlice::Clock`] subscribers when values change.
    pub fn set_clock_snapshot(&self, clock: ClockSnapshot) {
        self.inner.mutate_slice(ServiceSlice::Clock, |snap| {
            if snap.clock != clock {
                snap.clock = clock;
                true
            } else {
                false
            }
        });
    }

    /// Rescans desktop applications, `pins.toml`, and `recently-used.xbel`, waking
    /// [`ServiceSlice::Launcher`] subscribers if anything changed.
    pub fn refresh_launcher(&self) {
        self.inner.refresh_launcher();
    }

    /// Replaces the in-memory [`LauncherSnapshot`] directly (ideal for deterministic offline
    /// previews and tests) and wakes [`ServiceSlice::Launcher`] subscribers.
    pub fn set_launcher_snapshot(&self, launcher: LauncherSnapshot) {
        self.inner.mutate_slice(ServiceSlice::Launcher, |snap| {
            if snap.launcher != launcher {
                snap.launcher = launcher;
                true
            } else {
                false
            }
        });
    }

    /// Synchronizes the aggregated [`ShellSnapshot`] from every underlying service's current
    /// in-memory snapshot (useful in offline mode where background D-Bus loops are not started)
    /// and notifies subscribers for any slices whose values changed.
    pub fn sync_service_snapshots(&self) {
        let tray = self.inner.tray.snapshot();
        let media = self.inner.media.snapshot();
        let network = self.inner.network.snapshot();
        let power = self.inner.power.snapshot();
        let pipewire = self.inner.pipewire.snapshot();
        let idle = self.inner.idle.snapshot();
        let fcitx5 = self.inner.fcitx5.snapshot();
        let bluetooth = self.inner.bluetooth.snapshot();
        let clipboard = self.inner.clipboard.list();
        let notifications = self.inner.notifications.snapshot();
        let brightness_by_connector = self.inner.monitors.snapshot();
        let polkit = self.inner.polkit.snapshot();
        let portal_picker = self.inner.portal_picker.snapshot();

        self.inner.mutate_slices(|snap| {
            let mut changed = Vec::new();
            if snap.tray != tray {
                snap.tray = tray;
                changed.push(ServiceSlice::Tray);
            }
            if snap.media != media {
                snap.media = media;
                changed.push(ServiceSlice::Media);
            }
            if snap.network != network {
                snap.network = network;
                changed.push(ServiceSlice::Network);
            }
            if snap.power != power {
                snap.power = power;
                changed.push(ServiceSlice::Power);
            }
            if snap.pipewire != pipewire {
                snap.pipewire = pipewire;
                changed.push(ServiceSlice::PipeWire);
            }
            if snap.idle != idle {
                snap.idle = idle;
                changed.push(ServiceSlice::Idle);
            }
            if snap.fcitx5 != fcitx5 {
                snap.fcitx5 = fcitx5;
                changed.push(ServiceSlice::Fcitx5);
            }
            if snap.bluetooth != bluetooth {
                snap.bluetooth = bluetooth;
                changed.push(ServiceSlice::Bluetooth);
            }
            if snap.clipboard != clipboard {
                snap.clipboard = clipboard;
                changed.push(ServiceSlice::Clipboard);
            }
            if snap.notifications != notifications {
                snap.notifications = notifications;
                changed.push(ServiceSlice::Notifications);
            }
            if snap.brightness_by_connector != brightness_by_connector {
                snap.brightness_by_connector = brightness_by_connector;
                changed.push(ServiceSlice::Monitors);
            }
            if snap.polkit != polkit {
                snap.polkit = polkit;
                changed.push(ServiceSlice::Polkit);
            }
            if snap.portal_picker != portal_picker {
                snap.portal_picker = portal_picker;
                changed.push(ServiceSlice::PortalPicker);
            }
            changed
        });
    }

    /// Pins `item_id`, persists `pins.toml` when a pins path is configured, and wakes
    /// [`ServiceSlice::Launcher`] subscribers.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if saving `pins.toml` fails.
    pub fn pin_item(&self, item_id: &str) -> Result<bool, ServiceError> {
        let mut changed = false;
        let mut store_to_save = None;
        self.inner.mutate_slice(ServiceSlice::Launcher, |snap| {
            if snap.launcher.pins.pin(item_id) {
                changed = true;
                store_to_save = Some(snap.launcher.pins.clone());
                true
            } else {
                false
            }
        });
        if let (Some(store), Some(path)) = (store_to_save, self.inner.paths.pins.as_deref()) {
            store.save(path)?;
        }
        Ok(changed)
    }

    /// Unpins `item_id`, persists `pins.toml` when a pins path is configured, and wakes
    /// [`ServiceSlice::Launcher`] subscribers.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if saving `pins.toml` fails.
    pub fn unpin_item(&self, item_id: &str) -> Result<bool, ServiceError> {
        let mut changed = false;
        let mut store_to_save = None;
        self.inner.mutate_slice(ServiceSlice::Launcher, |snap| {
            if snap.launcher.pins.unpin(item_id) {
                changed = true;
                store_to_save = Some(snap.launcher.pins.clone());
                true
            } else {
                false
            }
        });
        if let (Some(store), Some(path)) = (store_to_save, self.inner.paths.pins.as_deref()) {
            store.save(path)?;
        }
        Ok(changed)
    }

    /// Toggles pin state for `item_id`, persists `pins.toml` when configured, and returns whether
    /// `item_id` is now pinned. Invalid IDs (empty or `"root"`) are ignored as no-ops.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if saving `pins.toml` fails.
    pub fn toggle_pin(&self, item_id: &str) -> Result<bool, ServiceError> {
        let trimmed = item_id.trim();
        if trimmed.is_empty() || trimmed == "root" {
            return Ok(false);
        }
        let mut now_pinned = false;
        let mut store_to_save = None;
        self.inner.mutate_slice(ServiceSlice::Launcher, |snap| {
            let before = snap.launcher.pins.is_pinned(trimmed);
            now_pinned = snap.launcher.pins.toggle(trimmed);
            if now_pinned != before {
                store_to_save = Some(snap.launcher.pins.clone());
                true
            } else {
                false
            }
        });
        if let (Some(store), Some(path)) = (store_to_save, self.inner.paths.pins.as_deref()) {
            store.save(path)?;
        }
        Ok(now_pinned)
    }

    /// Returns `true` when background session services (D-Bus, PipeWire, NetworkManager, BlueZ,
    /// UPower) have been started via [`Self::start_session_services`].
    #[must_use]
    pub fn is_session_services_running(&self) -> bool {
        self.inner.session_running.load(Ordering::Acquire)
    }

    /// Records a command executed via the `>` command runner into
    /// [`LauncherSnapshot::command_history`], wakes [`ServiceSlice::Launcher`] subscribers, and
    /// persists `command-history.json` atomically when a path is configured (remaining purely
    /// in-memory in [`ServiceHub::offline`] mode).
    ///
    /// Returns `Ok(false)` without mutating or writing when `command` is empty after trimming.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if persisting `command-history.json` fails.
    pub fn record_command_history(
        &self,
        command: &str,
        terminal: bool,
    ) -> Result<bool, ServiceError> {
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let mut recorded = false;
        let mut store_to_save = None;
        self.inner.mutate_slice(ServiceSlice::Launcher, |snap| {
            if snap
                .launcher
                .command_history
                .record(command, terminal, now_unix)
            {
                recorded = true;
                store_to_save = Some(snap.launcher.command_history.clone());
                true
            } else {
                false
            }
        });
        if let (Some(store), Some(path)) =
            (store_to_save, self.inner.paths.command_history.as_deref())
        {
            store.save_to_path(path)?;
        }
        Ok(recorded)
    }

    /// Clears all entries from [`LauncherSnapshot::command_history`], wakes
    /// [`ServiceSlice::Launcher`] subscribers if any entries were removed, and persists the empty
    /// store to `command-history.json` when a path is configured (remaining purely in-memory in
    /// [`ServiceHub::offline`] mode).
    ///
    /// Returns the number of cleared entries.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if persisting `command-history.json` fails.
    pub fn clear_command_history(&self) -> Result<usize, ServiceError> {
        let mut removed = 0;
        let mut store_to_save = None;
        self.inner.mutate_slice(ServiceSlice::Launcher, |snap| {
            removed = snap.launcher.command_history.len();
            snap.launcher.command_history.clear();
            store_to_save = Some(snap.launcher.command_history.clone());
            removed > 0
        });
        if let (Some(store), Some(path)) =
            (store_to_save, self.inner.paths.command_history.as_deref())
        {
            store.save_to_path(path)?;
        }
        Ok(removed)
    }

    /// Starts background service workers:
    /// - Second-aligned wall-clock ticker (`ServiceSlice::Clock`)
    /// - `notify` watcher on `shell.toml` (`ServiceSlice::Config`)
    /// - `notify` watcher on system/user `theme.toml` (`ServiceSlice::Theme`)
    /// - `notify` watcher on `pins.toml`, `recently-used.xbel`, and `.desktop` dirs
    ///   (`ServiceSlice::Launcher`)
    ///
    /// Safe to call more than once; subsequent calls are no-ops until [`Self::stop`] is called.
    pub fn start_background_watchers(&self) {
        if self.inner.running.swap(true, Ordering::AcqRel) {
            return;
        }

        let rt = self.inner.runtime_handle.clone();

        // 1. Second-aligned wall-clock ticker.
        {
            let inner = Arc::clone(&self.inner);
            let running = Arc::clone(&self.inner.running);
            let task = rt.spawn(async move {
                while running.load(Ordering::Acquire) {
                    tokio::time::sleep(duration_until_next_second()).await;
                    if !running.load(Ordering::Acquire) {
                        break;
                    }
                    inner.refresh_clock();
                }
            });
            self.record_task(task);
        }

        // 2. Layered `shell.toml` live config watcher.
        let config_paths = self.inner.paths.shell_config_layers();
        let config_targets = file_watch_targets(&config_paths);
        if !config_targets.is_empty() {
            let inner = Arc::clone(&self.inner);
            match spawn_debounced_watcher(
                &rt,
                config_targets,
                DEFAULT_DEBOUNCE,
                Arc::clone(&self.inner.running),
                move || {
                    let _ = inner.reload_config();
                },
            ) {
                Ok(guard) => self.record_watcher(guard),
                Err(err) => {
                    tracing::warn!(error = %err, "failed to start shell.toml watcher");
                }
            }
        }

        // 3. Layered `theme.toml`, `themes/`, `wallpapers.toml`, and wallpaper directories watcher.
        let theme_paths = self.inner.theme.watched_paths().to_vec();
        let mut theme_targets = file_watch_targets(&theme_paths);
        theme_targets.extend(dir_watch_targets(self.inner.theme.themes_dirs()));
        theme_targets.extend(dir_watch_targets(self.inner.theme.wallpaper_dirs()));
        if !theme_targets.is_empty() {
            let inner = Arc::clone(&self.inner);
            match spawn_debounced_watcher(
                &rt,
                theme_targets,
                DEFAULT_DEBOUNCE,
                Arc::clone(&self.inner.running),
                move || {
                    let (_, theme_changed) = inner.reload_theme_with_changed();
                    if theme_changed {
                        inner.refresh_launcher();
                    }
                },
            ) {
                Ok(guard) => self.record_watcher(guard),
                Err(err) => {
                    tracing::warn!(error = %err, "failed to start theme.toml watcher");
                }
            }
        }

        // 3b. Window decoration pack directory watcher (`decorations/` + pack subdirs).
        if !self.inner.paths.decoration_dirs.is_empty() {
            let mut dec_targets = Vec::new();
            for dir in &self.inner.paths.decoration_dirs {
                dec_targets.push(WatchTarget::dir(dir.clone()));
                if let Ok(entries) = std::fs::read_dir(dir) {
                    for entry in entries.flatten() {
                        let sub = entry.path();
                        if sub.is_dir() {
                            dec_targets.push(WatchTarget::dir(sub));
                        }
                    }
                }
            }
            if !dec_targets.is_empty() {
                let inner = Arc::clone(&self.inner);
                match spawn_debounced_watcher(
                    &rt,
                    dec_targets,
                    DEFAULT_DEBOUNCE,
                    Arc::clone(&self.inner.running),
                    move || {
                        let _ = inner.reload_decorations();
                    },
                ) {
                    Ok(guard) => self.record_watcher(guard),
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to start decorations watcher");
                    }
                }
            }
        }

        // 4. Launcher `pins.toml`, `recently-used.xbel`, and `.desktop` directories watcher.
        let mut launcher_targets = Vec::new();
        if let Some(pins_path) = self.inner.paths.pins.clone() {
            launcher_targets.push(WatchTarget::file(pins_path));
        }
        if let Some(recent_path) = self.inner.paths.recent_xbel.clone() {
            launcher_targets.push(WatchTarget::file(recent_path));
        }
        launcher_targets.extend(dir_watch_targets(&self.inner.paths.app_dirs));
        if !launcher_targets.is_empty() {
            let inner = Arc::clone(&self.inner);
            match spawn_debounced_watcher(
                &rt,
                launcher_targets,
                DEFAULT_DEBOUNCE,
                Arc::clone(&self.inner.running),
                move || {
                    inner.refresh_launcher();
                },
            ) {
                Ok(guard) => self.record_watcher(guard),
                Err(err) => {
                    tracing::warn!(error = %err, "failed to start launcher watcher");
                }
            }
        }

        // 5. External theme & settings sync debounced worker + watcher on `sync.toml`,
        //    `input.toml`, and `sync/` plugin directories.
        if !self.inner.sync.is_offline() {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<bool>();
            *self
                .inner
                .sync_trigger_tx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tx);

            let inner = Arc::clone(&self.inner);
            let running = Arc::clone(&self.inner.running);
            let rt_for_blocking = rt.clone();
            let sync_task = rt.spawn(async move {
                let mut pending = false;
                let mut needs_reload = false;
                let sleep = tokio::time::sleep(Duration::from_secs(3600));
                tokio::pin!(sleep);

                loop {
                    if !running.load(Ordering::Acquire) {
                        break;
                    }
                    tokio::select! {
                        msg = rx.recv() => {
                            match msg {
                                Some(reload_flag) => {
                                    needs_reload |= reload_flag;
                                    pending = true;
                                    let delay = Duration::from_millis(inner.sync.config().debounce_ms);
                                    sleep.as_mut().reset(tokio::time::Instant::now() + delay);
                                }
                                None => break,
                            }
                        }
                        () = &mut sleep, if pending => {
                            pending = false;
                            let do_reload = std::mem::take(&mut needs_reload);
                            if !running.load(Ordering::Acquire) {
                                break;
                            }
                            let inner_bg = Arc::clone(&inner);
                            let _ = rt_for_blocking
                                .spawn_blocking(move || {
                                    if do_reload {
                                        if let Err(err) = inner_bg.sync.reload_config() {
                                            tracing::warn!(
                                                error = %err,
                                                "ignoring invalid sync.toml during reload"
                                            );
                                        }
                                        inner_bg.sync.reload_plugins();
                                    }
                                    let _ = inner_bg.input_store.reload();
                                    let cfg = inner_bg.sync.config();
                                    if cfg.enabled && cfg.auto_sync_on_change {
                                        let inputs = inner_bg.sync_runtime_inputs();
                                        if let Err(err) = inner_bg.sync.run(None, false, &inputs) {
                                            tracing::warn!(
                                                error = %err,
                                                "background external theme sync pass failed"
                                            );
                                        }
                                    }
                                })
                                .await;
                        }
                    }
                }
            });
            self.record_task(sync_task);

            let (sync_cfg_path, sync_dirs) = self.inner.sync.watched_paths();
            let mut sync_targets = Vec::new();
            if let Some(cfg_path) = sync_cfg_path {
                sync_targets.push(WatchTarget::file(cfg_path));
            }
            if let Some(input_path) = self.inner.paths.input_config.clone() {
                sync_targets.push(WatchTarget::file(input_path));
            }
            for dir in &sync_dirs {
                sync_targets.push(WatchTarget::dir(dir.clone()));
                if let Ok(entries) = std::fs::read_dir(dir) {
                    for entry in entries.flatten() {
                        let sub = entry.path();
                        if sub.is_dir() {
                            sync_targets.push(WatchTarget::dir(sub));
                        }
                    }
                }
            }
            if !sync_targets.is_empty() {
                let inner = Arc::clone(&self.inner);
                match spawn_debounced_watcher(
                    &rt,
                    sync_targets,
                    DEFAULT_DEBOUNCE,
                    Arc::clone(&self.inner.running),
                    move || {
                        inner.request_sync(true);
                    },
                ) {
                    Ok(guard) => self.record_watcher(guard),
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to start external sync watcher");
                    }
                }
            }
        }
    }

    /// Starts live Slice 2 desktop session services on the shared background Tokio runtime:
    /// - SNI / DBusMenu tray (`ServiceSlice::Tray`)
    /// - MPRIS2 media players (`ServiceSlice::Media`)
    /// - NetworkManager (`ServiceSlice::Network`)
    /// - UPower + PowerProfilesDaemon (`ServiceSlice::Power`)
    /// - PipeWire / WirePlumber audio (`ServiceSlice::PipeWire`, feeding active audio playback
    ///   apps into [`MediaService::set_active_audio_apps`])
    /// - BlueZ Bluetooth (`ServiceSlice::Bluetooth`)
    /// - `org.freedesktop.Notifications` daemon (`ServiceSlice::Notifications`)
    /// - Fcitx5 input method indicator (`ServiceSlice::Fcitx5`)
    /// - Idle / stay-awake watcher + `org.freedesktop.ScreenSaver` (`ServiceSlice::Idle`)
    /// - Wayland clipboard history watchers (`ServiceSlice::Clipboard`)
    ///
    /// Never blocks the caller and degrades gracefully when D-Bus, PipeWire, or Wayland services
    /// are unavailable. Safe to call more than once; subsequent calls are no-ops until
    /// [`Self::stop`] is called.
    pub fn start_session_services(&self) {
        if self.inner.session_running.swap(true, Ordering::AcqRel) {
            return;
        }

        let rt = self.inner.runtime_handle.clone();
        let running = Arc::clone(&self.inner.session_running);

        // 1. System tray (SNI / DBusMenu).
        {
            let weak = Arc::downgrade(&self.inner);
            let task = self
                .inner
                .tray
                .start(&rt, Arc::clone(&running), move |next| {
                    if let Some(inner) = weak.upgrade() {
                        inner.mutate_slice(ServiceSlice::Tray, |snap| {
                            snap.tray = next;
                            true
                        });
                    }
                });
            self.record_task(task);
        }

        // 2. MPRIS2 media players.
        {
            let weak = Arc::downgrade(&self.inner);
            let task = self
                .inner
                .media
                .start(&rt, Arc::clone(&running), move |next| {
                    if let Some(inner) = weak.upgrade() {
                        inner.mutate_slice(ServiceSlice::Media, |snap| {
                            if snap.media != next {
                                snap.media = next;
                                true
                            } else {
                                false
                            }
                        });
                    }
                });
            self.record_task(task);
        }

        // 3. NetworkManager.
        {
            let weak = Arc::downgrade(&self.inner);
            let task = self
                .inner
                .network
                .start(&rt, Arc::clone(&running), move |next| {
                    if let Some(inner) = weak.upgrade() {
                        inner.mutate_slice(ServiceSlice::Network, |snap| {
                            if snap.network != next {
                                snap.network = next;
                                true
                            } else {
                                false
                            }
                        });
                    }
                });
            self.record_task(task);
        }

        // 4. UPower + PowerProfilesDaemon.
        {
            let weak = Arc::downgrade(&self.inner);
            let task = self
                .inner
                .power
                .start(&rt, Arc::clone(&running), move |next| {
                    if let Some(inner) = weak.upgrade() {
                        inner.mutate_slice(ServiceSlice::Power, |snap| {
                            if snap.power != next {
                                snap.power = next;
                                true
                            } else {
                                false
                            }
                        });
                    }
                });
            self.record_task(task);
        }

        // 5. PipeWire / WirePlumber audio (also synchronizes active playback apps to MPRIS2).
        {
            let weak = Arc::downgrade(&self.inner);
            let task = self
                .inner
                .pipewire
                .start(&rt, Arc::clone(&running), move |next| {
                    if let Some(inner) = weak.upgrade() {
                        let active_apps: Vec<String> = next
                            .playback_streams()
                            .into_iter()
                            .filter(|s| s.state.eq_ignore_ascii_case("running") && !s.muted)
                            .filter_map(|s| {
                                s.app_name
                                    .as_deref()
                                    .filter(|n| !n.trim().is_empty())
                                    .or_else(|| {
                                        (!s.name.trim().is_empty()).then_some(s.name.as_str())
                                    })
                                    .map(str::to_owned)
                            })
                            .collect();
                        let updated_media = inner.media.set_active_audio_apps(active_apps);
                        inner.mutate_slices(|snap| {
                            let mut changed = Vec::new();
                            if snap.pipewire != next {
                                snap.pipewire = next;
                                changed.push(ServiceSlice::PipeWire);
                            }
                            if let Some(media_snap) = updated_media
                                && snap.media != media_snap
                            {
                                snap.media = media_snap;
                                changed.push(ServiceSlice::Media);
                            }
                            changed
                        });
                    }
                });
            self.record_task(task);
        }

        // 6. BlueZ Bluetooth.
        {
            let weak = Arc::downgrade(&self.inner);
            let task = self
                .inner
                .bluetooth
                .start(&rt, Arc::clone(&running), move |next| {
                    if let Some(inner) = weak.upgrade() {
                        inner.mutate_slice(ServiceSlice::Bluetooth, |snap| {
                            if snap.bluetooth != next {
                                snap.bluetooth = next;
                                true
                            } else {
                                false
                            }
                        });
                    }
                });
            self.record_task(task);
        }

        // 7. Idle / stay-awake + ScreenSaver inhibition.
        {
            let weak = Arc::downgrade(&self.inner);
            let task = self
                .inner
                .idle
                .start(&rt, Arc::clone(&running), true, move |next| {
                    if let Some(inner) = weak.upgrade() {
                        inner.mutate_slice(ServiceSlice::Idle, |snap| {
                            if snap.idle != next {
                                snap.idle = next;
                                true
                            } else {
                                false
                            }
                        });
                    }
                });
            self.record_task(task);
        }

        // 8. Fcitx5 input method indicator.
        {
            let weak = Arc::downgrade(&self.inner);
            let task = self
                .inner
                .fcitx5
                .start(&rt, Arc::clone(&running), true, move |next| {
                    if let Some(inner) = weak.upgrade() {
                        inner.mutate_slice(ServiceSlice::Fcitx5, |snap| {
                            if snap.fcitx5 != next {
                                snap.fcitx5 = next;
                                true
                            } else {
                                false
                            }
                        });
                    }
                });
            self.record_task(task);
        }

        // 9. org.freedesktop.Notifications daemon (snapshot updates flow via subscribe()).
        for task in self.inner.notifications.start(&rt, Arc::clone(&running)) {
            self.record_task(task);
        }

        // 10. Clipboard history watchers (snapshot updates flow via subscribe()).
        self.inner.clipboard.start_watchers();

        // 11. Per-connector sysfs & DDC/CI external monitor brightness (updates flow via
        //     subscribe()).
        let initial_outputs = self.snapshot().compositor.outputs().to_vec();
        let monitor_task = self
            .inner
            .monitors
            .start(&rt, Arc::clone(&running), initial_outputs);
        self.record_task(monitor_task);

        // 12. Native PolicyKit1 AuthenticationAgent registration with bounded backoff (5 attempts:
        //     immediate, then 1s -> 2s -> 4s -> 4s) so early login before polkitd starts succeeds
        //     without blocking the shell. Snapshot updates flow via subscribe().
        {
            const MAX_POLKIT_ATTEMPTS: u32 = 5;
            const POLKIT_BACKOFF_SECS: [u64; 4] = [1, 2, 4, 4];
            let weak = Arc::downgrade(&self.inner);
            let running_flag = Arc::clone(&running);
            let rt_for_polkit = rt.clone();
            let polkit_task = rt.spawn(async move {
                for attempt in 1..=MAX_POLKIT_ATTEMPTS {
                    if !running_flag.load(Ordering::Acquire) {
                        return;
                    }
                    let Some(inner) = weak.upgrade() else {
                        return;
                    };
                    match inner.polkit.register(&rt_for_polkit).await {
                        Ok(()) => {
                            tracing::info!(
                                attempt,
                                "registered native PolicyKit1 authentication agent"
                            );
                            return;
                        }
                        Err(err) => {
                            let err_str = err.to_string();
                            if attempt == MAX_POLKIT_ATTEMPTS {
                                tracing::warn!(
                                    attempt,
                                    error = %err_str,
                                    "failed to register native PolicyKit1 authentication agent after {MAX_POLKIT_ATTEMPTS} attempts"
                                );
                                return;
                            }
                            let delay_secs = POLKIT_BACKOFF_SECS
                                .get(usize::try_from(attempt - 1).unwrap_or(0))
                                .copied()
                                .unwrap_or(4);
                            if err_str.contains("AlreadyExists") {
                                tracing::warn!(
                                    attempt,
                                    delay_secs,
                                    error = %err_str,
                                    "another PolicyKit1 authentication agent is already registered; retrying"
                                );
                            } else {
                                tracing::debug!(
                                    attempt,
                                    delay_secs,
                                    error = %err_str,
                                    "PolicyKit1 registration failed; retrying after backoff"
                                );
                            }
                            drop(inner);
                            tokio::time::sleep(Duration::from_secs(delay_secs)).await;
                        }
                    }
                }
            });
            self.record_task(polkit_task);
        }

        // 13. Session D-Bus ScreenCast source picker (org.kylver.Shell.PortalPicker; snapshot
        //     updates already flow via subscribe() registered in with_paths_and_monitors()).
        let picker_task = self
            .inner
            .portal_picker
            .start(&rt, Arc::clone(&running), |_| {});
        self.record_task(picker_task);

        // 14. Primary sysfs display/keyboard backlight initial snapshot (only when live session
        //     services are started and no test override was installed).
        {
            let mut bl_guard = self
                .inner
                .backlight_root
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if bl_guard.is_none() {
                *bl_guard = Some(PathBuf::from("/sys/class/backlight"));
            }
            let bl_root = bl_guard.clone();
            drop(bl_guard);

            let mut leds_guard = self
                .inner
                .leds_root
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if leds_guard.is_none() {
                *leds_guard = Some(PathBuf::from("/sys/class/leds"));
            }
            let leds_root = leds_guard.clone();
            drop(leds_guard);

            let weak = Arc::downgrade(&self.inner);
            let task = rt.spawn(async move {
                let probe = tokio::task::spawn_blocking(move || {
                    let display = bl_root
                        .as_deref()
                        .map(read_backlight_status_in)
                        .unwrap_or_default();
                    let kbd = leds_root
                        .as_deref()
                        .map(read_kbd_backlight_status_in)
                        .unwrap_or_default();
                    (display, kbd)
                })
                .await;
                if let Ok((display, kbd)) = probe
                    && let Some(inner) = weak.upgrade()
                {
                    inner.mutate_slice(ServiceSlice::Monitor, |snap| {
                        let changed = snap.monitor.display_backlight != display
                            || snap.monitor.kbd_backlight != kbd;
                        if changed {
                            snap.monitor.display_backlight = display;
                            snap.monitor.kbd_backlight = kbd;
                        }
                        changed
                    });
                }
            });
            self.record_task(task);
        }
    }

    /// Stops all active background watchers, session services, and tasks cleanly without blocking.
    pub fn stop(&self) {
        self.inner.stop();
    }

    fn record_watcher(&self, guard: WatchGuard) {
        self.inner
            .watchers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(guard);
    }

    fn record_task(&self, task: tokio::task::JoinHandle<()>) {
        self.inner
            .tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(task);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use kylver_protocol::ipc::{WindowSummary, WorkspaceSnapshot};

    use super::*;

    #[test]
    fn slice_revisions_tracks_bumps_and_selective_changes() {
        let initial = SliceRevisions::initial();
        assert_eq!(initial.get(ServiceSlice::Compositor), 1);
        assert!(initial.changed_slices(&initial).is_empty());
        assert!(!initial.any_changed(&initial, &ServiceSlice::ALL));

        let mut next = initial;
        next.bump(ServiceSlice::Theme);
        next.bump(ServiceSlice::Launcher);
        assert_eq!(next.get(ServiceSlice::Theme), 2);
        assert_eq!(next.get(ServiceSlice::Launcher), 2);
        assert_eq!(next.get(ServiceSlice::Clock), 1);
        assert_eq!(
            next.changed_slices(&initial),
            vec![ServiceSlice::Theme, ServiceSlice::Launcher]
        );
        assert!(next.any_changed(&initial, &[ServiceSlice::Theme]));
        assert!(!next.any_changed(&initial, &[ServiceSlice::Clock, ServiceSlice::Config]));
    }

    #[test]
    fn service_hub_selective_slice_wakeups_and_compositor_updates() {
        let hub = ServiceHub::offline();
        let comp_hits = Arc::new(AtomicUsize::new(0));
        let launcher_hits = Arc::new(AtomicUsize::new(0));
        let comp_and_launcher_hits = Arc::new(AtomicUsize::new(0));
        let theme_hits = Arc::new(AtomicUsize::new(0));
        let all_hits = Arc::new(AtomicUsize::new(0));

        let c_cb = Arc::clone(&comp_hits);
        hub.subscribe_slices(&[ServiceSlice::Compositor], move |_| {
            c_cb.fetch_add(1, Ordering::AcqRel);
        });

        let l_cb = Arc::clone(&launcher_hits);
        hub.subscribe_slices(&[ServiceSlice::Launcher], move |_| {
            l_cb.fetch_add(1, Ordering::AcqRel);
        });

        let cl_cb = Arc::clone(&comp_and_launcher_hits);
        hub.subscribe_slices(
            &[ServiceSlice::Compositor, ServiceSlice::Launcher],
            move |_| {
                cl_cb.fetch_add(1, Ordering::AcqRel);
            },
        );

        let t_cb = Arc::clone(&theme_hits);
        hub.subscribe_slices(&[ServiceSlice::Theme], move |_| {
            t_cb.fetch_add(1, Ordering::AcqRel);
        });

        let a_cb = Arc::clone(&all_hits);
        hub.subscribe(move |_| {
            a_cb.fetch_add(1, Ordering::AcqRel);
        });

        let mut proto = CompositorSnapshot {
            wayland_display: "wayland-1".to_owned(),
            xwayland_display: None,
            active_workspace: 2,
            active_layout: "master".to_owned(),
            available_layouts: vec!["master".to_owned(), "dwindle".to_owned()],
            focused_window_id: Some(55),
            shell_connected: true,
            theme_name: "kylver-dark".to_owned(),
            roundness_percent: 100,
            workspaces: vec![WorkspaceSnapshot {
                id: 2,
                name: "2".to_owned(),
                layout_id: "master".to_owned(),
                window_count: 1,
                active: true,
                urgent: false,
            }],
            windows: vec![WindowSummary {
                id: 55,
                app_id: "foot".to_owned(),
                title: "Shell".to_owned(),
                workspace_id: 2,
                focused: true,
                floating: false,
                fullscreen: false,
                maximized: false,
                urgent: false,
                geometry: [0, 0, 800, 600],
                ..WindowSummary::default()
            }],
            outputs: Vec::new(),
            panels: Vec::new(),
            capture: CaptureStatusSnapshot::default(),
            overview: None,
            compositor_fps: 0,
            compositor_cpu_tenths: 0,
            ..CompositorSnapshot::default()
        };

        // Window list changed from empty -> 1 window: both Compositor and Launcher slices bump,
        // while dual/all subscribers fire exactly once (no double notification).
        hub.update_compositor_snapshot(proto.clone());
        assert_eq!(comp_hits.load(Ordering::Acquire), 1);
        assert_eq!(launcher_hits.load(Ordering::Acquire), 1);
        assert_eq!(comp_and_launcher_hits.load(Ordering::Acquire), 1);
        assert_eq!(theme_hits.load(Ordering::Acquire), 0);
        assert_eq!(all_hits.load(Ordering::Acquire), 1);

        // Identical compositor snapshot must not spuriously notify.
        hub.update_compositor_snapshot(proto.clone());
        assert_eq!(comp_hits.load(Ordering::Acquire), 1);
        assert_eq!(launcher_hits.load(Ordering::Acquire), 1);

        // Layout-only change with identical open windows wakes Compositor, NOT Launcher.
        proto.active_layout = "dwindle".to_owned();
        hub.update_compositor_snapshot(proto);
        assert_eq!(comp_hits.load(Ordering::Acquire), 2);
        assert_eq!(launcher_hits.load(Ordering::Acquire), 1);
        assert_eq!(comp_and_launcher_hits.load(Ordering::Acquire), 2);
        assert_eq!(all_hits.load(Ordering::Acquire), 2);

        let snap = hub.snapshot();
        assert_eq!(snap.compositor.active_workspace_id(), 2);
        assert_eq!(snap.compositor.active_layout_icon(), "layout-grid");
        assert_eq!(snap.launcher.open_windows.len(), 1);
        assert_eq!(snap.launcher.open_windows[0].window_id, 55);

        // Theme TOML update wakes Theme subscriber only, not Compositor or Launcher.
        let updated_theme = hub
            .apply_theme_toml("preset = \"tokyo-night\"\nroundness = 140\n")
            .expect("apply theme toml");
        assert_eq!(updated_theme.active_preset, "tokyo-night");
        assert_eq!(comp_hits.load(Ordering::Acquire), 2);
        assert_eq!(launcher_hits.load(Ordering::Acquire), 1);
        assert_eq!(theme_hits.load(Ordering::Acquire), 1);
        assert_eq!(all_hits.load(Ordering::Acquire), 3);

        // Invalid toggle_pin IDs must be no-ops without bumping Launcher.
        assert!(!hub.toggle_pin("").expect("empty toggle_pin"));
        assert!(!hub.toggle_pin("   ").expect("blank toggle_pin"));
        assert!(!hub.toggle_pin("root").expect("root toggle_pin"));
        assert_eq!(launcher_hits.load(Ordering::Acquire), 1);
    }

    #[test]
    fn stashed_windows_are_excluded_from_launcher_and_fullscreen_quiet_mode() {
        let hub = ServiceHub::offline();
        hub.update_compositor_snapshot(CompositorSnapshot {
            wayland_display: "wayland-stash-filter-test".to_owned(),
            active_workspace: 1,
            active_layout: "master".to_owned(),
            focused_window_id: Some(55),
            windows: vec![
                WindowSummary {
                    id: 55,
                    app_id: "foot".to_owned(),
                    title: "Shell".to_owned(),
                    workspace_id: 1,
                    focused: true,
                    geometry: [0, 0, 800, 600],
                    ..WindowSummary::default()
                },
                WindowSummary {
                    id: 99,
                    app_id: "firefox".to_owned(),
                    title: "Hidden Fullscreen".to_owned(),
                    workspace_id: 3,
                    fullscreen: true,
                    stashed: true,
                    suspend_state: "process_frozen".to_owned(),
                    geometry: [0, 0, 1920, 1080],
                    ..WindowSummary::default()
                },
            ],
            ..CompositorSnapshot::default()
        });

        let snap = hub.snapshot();
        assert_eq!(snap.compositor.open_windows().len(), 2);
        assert_eq!(snap.compositor.visible_windows().len(), 1);
        assert_eq!(
            snap.launcher.open_windows.len(),
            1,
            "stashed windows must be excluded from launcher.open_windows"
        );
        assert_eq!(snap.launcher.open_windows[0].window_id, 55);
        assert!(
            !snap.notifications.fullscreen_quiet_active,
            "stashed fullscreen windows must not activate fullscreen notification quiet mode"
        );
    }

    #[test]
    fn service_hub_hot_reloads_shell_toml_and_persists_pins_in_tempdir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ServicePaths::in_dir(dir.path());
        let app_dir = paths.app_dirs[0].clone();
        fs::create_dir_all(&app_dir).expect("mkdir apps");
        fs::write(
            app_dir.join("foot.desktop"),
            "[Desktop Entry]\nType=Application\nName=Foot\nExec=foot\n",
        )
        .expect("write foot.desktop");
        fs::write(
            app_dir.join("firefox.desktop"),
            "[Desktop Entry]\nType=Application\nName=Firefox\nExec=firefox %u\n",
        )
        .expect("write firefox.desktop");

        let config_path = paths
            .shell_config
            .clone()
            .expect("shell_config path present");
        let pins_path = paths.pins.clone().expect("pins path present");

        let hub = ServiceHub::with_paths(paths);
        assert_eq!(hub.snapshot().launcher.apps.len(), 2);
        // Default pins seeded automatically when pins.toml doesn't exist yet.
        assert!(hub.snapshot().launcher.pins.is_pinned("apps.foot"));

        assert!(hub.unpin_item("apps.foot").expect("unpin foot"));
        assert!(!hub.snapshot().launcher.pins.is_pinned("apps.foot"));
        assert!(pins_path.is_file());

        let config_hits = Arc::new(AtomicUsize::new(0));
        let cfg_cb = Arc::clone(&config_hits);
        hub.subscribe_slices(&[ServiceSlice::Config], move |_| {
            cfg_cb.fetch_add(1, Ordering::AcqRel);
        });

        hub.start_background_watchers();

        let next_cfg = ShellConfig {
            bar: BarConfig {
                position: BarPosition::Bottom,
                background: BarBackgroundMode::Glassy,
                floating: true,
                show_clock: true,
                show_window_title: false,
                bar_height_scale: 1.2,
                ..BarConfig::default()
            },
            launcher: LauncherConfig {
                layout: LauncherLayout::Omacast,
                max_recent: 12,
                show_open_windows: true,
                ..LauncherConfig::default()
            },
            ..ShellConfig::default()
        };
        next_cfg
            .save_atomic(&config_path)
            .expect("save shell.toml atomically");

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while config_hits.load(Ordering::Acquire) == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }

        assert!(
            config_hits.load(Ordering::Acquire) >= 1,
            "notify watcher must reload shell.toml"
        );
        assert_eq!(hub.snapshot().config, next_cfg);

        // Malformed TOML reload keeps last valid config.
        fs::write(&config_path, "[[[broken").expect("write malformed");
        assert_eq!(hub.reload_config(), next_cfg);

        hub.stop();
    }

    #[test]
    fn slice_revisions_covers_all_slice2_domains() {
        assert_eq!(ServiceSlice::ALL.len(), 20);
        let initial = SliceRevisions::initial();
        for slice in ServiceSlice::ALL {
            assert_eq!(initial.get(slice), 1);
        }
        let mut next = initial;
        for slice in [
            ServiceSlice::Tray,
            ServiceSlice::Media,
            ServiceSlice::Network,
            ServiceSlice::Power,
            ServiceSlice::PipeWire,
            ServiceSlice::Idle,
            ServiceSlice::Fcitx5,
            ServiceSlice::Bluetooth,
            ServiceSlice::Clipboard,
            ServiceSlice::Notifications,
            ServiceSlice::Capture,
            ServiceSlice::Monitors,
            ServiceSlice::Monitor,
            ServiceSlice::Polkit,
            ServiceSlice::PortalPicker,
        ] {
            next.bump(slice);
            assert_eq!(next.get(slice), 2);
        }
        assert_eq!(next.changed_slices(&initial).len(), 15);
        assert!(!next.any_changed(
            &initial,
            &[
                ServiceSlice::Compositor,
                ServiceSlice::Theme,
                ServiceSlice::Clock,
                ServiceSlice::Config,
                ServiceSlice::Launcher,
            ]
        ));
    }

    #[test]
    fn service_hub_offline_isolates_slice2_services_and_fires_selective_wakeups() {
        let hub = ServiceHub::offline();
        let snap = hub.snapshot();
        assert!(snap.tray.items.is_empty());
        assert!(snap.media.players.is_empty());
        assert!(!snap.network.available);
        assert!(!snap.power.available);
        assert!(!snap.pipewire.available);
        assert!(!snap.idle.stay_awake);
        assert!(!snap.fcitx5.available);
        assert!(!snap.bluetooth.available);
        assert!(snap.clipboard.is_empty());
        assert!(snap.notifications.active_toasts.is_empty());
        assert!(!snap.polkit.registered);
        assert!(snap.polkit.active.is_none());
        assert!(snap.portal_picker.active.is_none());
        assert_eq!(snap.portal_picker.queue_len, 0);

        // Accessors return valid offline service handles.
        assert!(hub.tray().snapshot().items.is_empty());
        assert!(hub.media().snapshot().players.is_empty());
        assert!(!hub.network().snapshot().available);
        assert!(!hub.power().snapshot().available);
        assert!(!hub.pipewire().snapshot().available);
        assert!(!hub.bluetooth().snapshot().available);
        assert!(!hub.fcitx5().snapshot().available);
        assert!(!hub.idle().snapshot().stay_awake);
        assert!(!hub.polkit().snapshot().registered);
        assert!(hub.portal_picker().snapshot().active.is_none());
        assert_eq!(hub.thumbnails().cache_dir(), Path::new(""));

        let notif_hits = Arc::new(AtomicUsize::new(0));
        let clip_hits = Arc::new(AtomicUsize::new(0));
        let comp_hits = Arc::new(AtomicUsize::new(0));
        let polkit_hits = Arc::new(AtomicUsize::new(0));
        let picker_hits = Arc::new(AtomicUsize::new(0));

        let n_cb = Arc::clone(&notif_hits);
        hub.subscribe_slices(&[ServiceSlice::Notifications], move |_| {
            n_cb.fetch_add(1, Ordering::AcqRel);
        });
        let c_cb = Arc::clone(&clip_hits);
        hub.subscribe_slices(&[ServiceSlice::Clipboard], move |_| {
            c_cb.fetch_add(1, Ordering::AcqRel);
        });
        let comp_cb = Arc::clone(&comp_hits);
        hub.subscribe_slices(&[ServiceSlice::Compositor], move |_| {
            comp_cb.fetch_add(1, Ordering::AcqRel);
        });
        let p_cb = Arc::clone(&polkit_hits);
        hub.subscribe_slices(&[ServiceSlice::Polkit], move |_| {
            p_cb.fetch_add(1, Ordering::AcqRel);
        });
        let pk_cb = Arc::clone(&picker_hits);
        hub.subscribe_slices(&[ServiceSlice::PortalPicker], move |_| {
            pk_cb.fetch_add(1, Ordering::AcqRel);
        });

        // Ingesting a notification updates ShellSnapshot::notifications and wakes ONLY
        // Notifications subscribers.
        let outcome = hub.notifications().ingest(IncomingNotification {
            app_name: "KylverTest".to_owned(),
            summary: "Build finished".to_owned(),
            body: "All targets green".to_owned(),
            ..IncomingNotification::default()
        });
        assert!(outcome.id > 0);
        assert_eq!(notif_hits.load(Ordering::Acquire), 1);
        assert_eq!(clip_hits.load(Ordering::Acquire), 0);
        assert_eq!(comp_hits.load(Ordering::Acquire), 0);
        assert_eq!(hub.snapshot().notifications.active_toasts.len(), 1);
        assert_eq!(
            hub.snapshot().notifications.active_toasts[0].record.summary,
            "Build finished"
        );

        // Toggling DND updates ShellSnapshot::notifications again.
        assert!(hub.notifications().set_dnd(true));
        assert!(hub.snapshot().notifications.dnd);
        assert_eq!(notif_hits.load(Ordering::Acquire), 2);

        // Recording a clipboard text entry wakes ONLY Clipboard subscribers.
        let entry = hub
            .clipboard()
            .record_text("hello kylver", &["text/plain"])
            .expect("record clipboard text");
        assert!(entry.is_some());
        assert_eq!(clip_hits.load(Ordering::Acquire), 1);
        assert_eq!(notif_hits.load(Ordering::Acquire), 2);
        assert_eq!(comp_hits.load(Ordering::Acquire), 0);
        assert_eq!(hub.snapshot().clipboard.len(), 1);
        assert_eq!(
            hub.snapshot().clipboard[0].text.as_deref(),
            Some("hello kylver")
        );

        // Enqueuing a Polkit prompt wakes ONLY Polkit subscribers.
        let _polkit_rx = hub.polkit().enqueue_test_prompt(
            "hub-cookie-1",
            "org.freedesktop.policykit.exec",
            "Authenticate",
            "security-high",
            vec![PolkitIdentity {
                kind: "unix-user".to_owned(),
                uid: Some(1000),
                username: "alice".to_owned(),
            }],
        );
        assert_eq!(polkit_hits.load(Ordering::Acquire), 1);
        assert_eq!(picker_hits.load(Ordering::Acquire), 0);
        assert_eq!(
            hub.snapshot()
                .polkit
                .active
                .as_ref()
                .map(|p| p.cookie.as_str()),
            Some("hub-cookie-1")
        );
        assert!(hub.polkit().cancel("hub-cookie-1"));
        assert_eq!(polkit_hits.load(Ordering::Acquire), 2);
        assert!(hub.snapshot().polkit.active.is_none());

        // Enqueuing a PortalPicker request wakes ONLY PortalPicker subscribers.
        let mut picker_rx = hub
            .portal_picker()
            .enqueue_test_request(PortalPickerRequest {
                request_id: "hub-pick-1".to_owned(),
                app_id: "org.mozilla.firefox".to_owned(),
                allow_monitors: true,
                allow_windows: true,
                multiple: false,
                allow_persist: false,
                cursor_mode: 1,
                candidates: vec![PortalCandidate {
                    id: "DP-1".to_owned(),
                    kind: PortalSourceKind::Monitor,
                    title: "DP-1".to_owned(),
                    subtitle: "2560x1440".to_owned(),
                    app_id: None,
                    width: 2560,
                    height: 1440,
                    thumbnail_path: None,
                }],
            });
        assert_eq!(picker_hits.load(Ordering::Acquire), 1);
        assert_eq!(polkit_hits.load(Ordering::Acquire), 2);
        assert_eq!(hub.snapshot().portal_picker.queue_len, 1);

        // Stopping the hub cancels pending portal picker requests cleanly.
        hub.stop();
        assert!(matches!(
            picker_rx.try_recv().expect("picker stop reply"),
            Err(PortalPickerDbusError::Cancelled(_))
        ));
    }

    #[test]
    fn service_hub_in_dir_isolates_slice2_persistence() {
        let dir = tempfile::tempdir().expect("tempdir");
        let hub = ServiceHub::with_paths(ServicePaths::in_dir(dir.path()));

        let entry = hub
            .clipboard()
            .record_text("persisted snippet", &["text/plain"])
            .expect("record persisted snippet");
        assert!(entry.is_some());
        assert!(dir.path().join("state/clipboard-history.json").is_file());

        let _ = hub.notifications().set_dnd(true);
        hub.notifications()
            .flush_persistence()
            .expect("flush notifications");
        assert!(dir.path().join("state/notifications-state.json").is_file());

        hub.stop();
    }

    #[test]
    fn service_hub_drop_flushes_dirty_notification_persistence_without_explicit_stop() {
        let dir = tempfile::tempdir().expect("tempdir");
        {
            let hub = ServiceHub::with_paths(ServicePaths::in_dir(dir.path()));
            assert!(hub.notifications().set_dnd(true));
            let outcome = hub.notifications().ingest(IncomingNotification {
                app_name: "DropTest".to_owned(),
                summary: "Flush on drop".to_owned(),
                body: "Should persist automatically".to_owned(),
                ..IncomingNotification::default()
            });
            assert!(outcome.id > 0);
            // Intentionally drop `hub` without calling `hub.stop()` or `flush_persistence()`.
        }

        let state_path = dir.path().join("state/notifications-state.json");
        let history_path = dir.path().join("state/notifications-history.json");
        assert!(
            state_path.is_file(),
            "dropping ServiceHub must flush dirty notifications-state.json"
        );
        assert!(
            history_path.is_file(),
            "dropping ServiceHub must flush dirty notifications-history.json"
        );
        let state_raw = fs::read_to_string(&state_path).expect("read state json");
        assert!(state_raw.contains("\"dnd\": true"));
    }

    #[test]
    fn service_hub_layers_system_and_user_shell_config_and_persists_only_to_user_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ServicePaths::in_dir(dir.path());
        assert_eq!(
            paths.system_shell_configs,
            vec![dir.path().join("system/shell.toml")]
        );
        assert!(ServicePaths::offline().system_shell_configs.is_empty());

        let sys_cfg = dir.path().join("system/shell.toml");
        let user_cfg = dir.path().join("config/shell.toml");
        fs::create_dir_all(sys_cfg.parent().expect("sys parent")).expect("mkdir sys");
        fs::create_dir_all(user_cfg.parent().expect("user parent")).expect("mkdir user");
        let sys_content = "[bar]\nfloating = true\n\n[idle]\nlock_secs = 600\n";
        fs::write(&sys_cfg, sys_content).expect("write system shell.toml");
        fs::write(&user_cfg, "[bar]\nposition = \"bottom\"\n").expect("write user shell.toml");

        let hub = ServiceHub::with_paths(paths);
        let initial = hub.snapshot().config;
        assert!(initial.bar.floating);
        assert_eq!(initial.idle.lock_secs, 600);
        assert_eq!(initial.bar.position, BarPosition::Bottom);

        // Mutating via update_config persists ONLY to user_cfg; sys_cfg stays untouched.
        let updated = hub
            .update_config(|cfg| {
                cfg.bar.position = BarPosition::Left;
            })
            .expect("update_config");
        assert_eq!(updated.bar.position, BarPosition::Left);
        assert!(updated.bar.floating);
        assert_eq!(
            fs::read_to_string(&sys_cfg).expect("read system shell.toml"),
            sys_content
        );
        let user_written = fs::read_to_string(&user_cfg).expect("read user shell.toml");
        assert!(user_written.contains("position = \"left\""));
    }

    #[test]
    fn service_hub_rediscovers_monitors_when_compositor_outputs_change() {
        let drm_dir = tempfile::tempdir().expect("drm tempdir");
        let bl_dir = tempfile::tempdir().expect("bl tempdir");
        fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

        let intel_bl = bl_dir.path().join("intel_backlight");
        fs::create_dir_all(&intel_bl).expect("mkdir backlight");
        fs::write(intel_bl.join("brightness"), "800\n").expect("write brightness");
        fs::write(intel_bl.join("max_brightness"), "1000\n").expect("write max_brightness");

        let transport = Arc::new(InMemoryDdcTransport::new().with_bus(7, 65));
        let monitors = MonitorBrightnessService::with_deps(
            drm_dir.path().to_path_buf(),
            bl_dir.path().to_path_buf(),
            transport.clone(),
            DEFAULT_BRIGHTNESS_CACHE_TTL,
            DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
            Duration::from_millis(20),
            None,
        );
        let hub = ServiceHub::offline_with_monitors(monitors);

        let monitor_hits = Arc::new(AtomicUsize::new(0));
        let hits_cb = Arc::clone(&monitor_hits);
        hub.subscribe_slices(&[ServiceSlice::Monitors], move |_| {
            hits_cb.fetch_add(1, Ordering::AcqRel);
        });

        let internal_out = kylver_protocol::ipc::OutputSummary {
            name: "eDP-1".to_owned(),
            width: 1920,
            height: 1080,
            internal: true,
            focused: true,
            ..kylver_protocol::ipc::OutputSummary::default()
        };
        let external_out = kylver_protocol::ipc::OutputSummary {
            name: "DP-1".to_owned(),
            width: 2560,
            height: 1440,
            internal: false,
            ..kylver_protocol::ipc::OutputSummary::default()
        };

        hub.update_compositor_snapshot(CompositorSnapshot {
            outputs: vec![internal_out.clone(), external_out],
            ..CompositorSnapshot::default()
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            let snap = hub.snapshot();
            if snap
                .brightness_by_connector
                .get("DP-1")
                .is_some_and(|b| b.available && b.percent == 65)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        let snap = hub.snapshot();
        assert!(monitor_hits.load(Ordering::Acquire) >= 1);
        assert_eq!(
            snap.brightness_by_connector.get("eDP-1"),
            Some(&DisplayBrightnessInfo {
                connector: "eDP-1".to_owned(),
                available: true,
                percent: 80,
                backend: BrightnessBackend::Sysfs {
                    device: "intel_backlight".to_owned(),
                },
            })
        );
        assert_eq!(
            snap.brightness_by_connector.get("DP-1"),
            Some(&DisplayBrightnessInfo {
                connector: "DP-1".to_owned(),
                available: true,
                percent: 65,
                backend: BrightnessBackend::DdcCi { bus: 7 },
            })
        );

        let set_res = hub
            .set_connector_brightness("DP-1", 42)
            .expect("set DP-1 brightness");
        assert_eq!(set_res.percent, 42);
        assert_eq!(
            hub.snapshot()
                .brightness_by_connector
                .get("DP-1")
                .map(|b| b.percent),
            Some(42)
        );

        let write_deadline = std::time::Instant::now() + Duration::from_secs(1);
        while transport.brightness_for_bus(7) != Some(42)
            && std::time::Instant::now() < write_deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(transport.brightness_for_bus(7), Some(42));

        // Removing DP-1 from CompositorSnapshot.outputs removes it from brightness_by_connector.
        hub.update_compositor_snapshot(CompositorSnapshot {
            outputs: vec![internal_out],
            ..CompositorSnapshot::default()
        });
        let unplug_deadline = std::time::Instant::now() + Duration::from_secs(2);
        while hub.snapshot().brightness_by_connector.contains_key("DP-1")
            && std::time::Instant::now() < unplug_deadline
        {
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(!hub.snapshot().brightness_by_connector.contains_key("DP-1"));
        assert!(hub.snapshot().brightness_by_connector.contains_key("eDP-1"));

        hub.stop();
    }

    #[test]
    fn service_hub_monitor_slice_bumps_on_brightness_and_night_light_updates() {
        let dir = tempfile::tempdir().expect("sysfs tempdir");
        let bl_dir = dir.path().join("backlight/intel_backlight");
        let leds_dir = dir.path().join("leds/tpacpi::kbd_backlight");
        std::fs::create_dir_all(&bl_dir).expect("mkdir backlight");
        std::fs::create_dir_all(&leds_dir).expect("mkdir leds");
        std::fs::write(bl_dir.join("brightness"), "500\n").expect("write bl cur");
        std::fs::write(bl_dir.join("max_brightness"), "1000\n").expect("write bl max");
        std::fs::write(leds_dir.join("brightness"), "1\n").expect("write kbd cur");
        std::fs::write(leds_dir.join("max_brightness"), "2\n").expect("write kbd max");

        let hub = ServiceHub::offline();
        let monitor_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        {
            let hits = Arc::clone(&monitor_hits);
            hub.subscribe_slices(&[ServiceSlice::Monitor], move |_| {
                hits.fetch_add(1, Ordering::AcqRel);
            });
        }

        let rev0 = hub.snapshot().slices.monitor;
        hub.set_monitor_sysfs_roots(
            Some(dir.path().join("backlight")),
            Some(dir.path().join("leds")),
        );
        let rev1 = hub.snapshot().slices.monitor;
        assert!(rev1 > rev0, "setting sysfs roots must bump slices.monitor");
        assert_eq!(hub.snapshot().monitor.display_backlight.percent, 50);
        assert_eq!(hub.snapshot().monitor.kbd_backlight.percent, 50);

        let disp = hub
            .adjust_display_brightness(10)
            .expect("adjust display +10%");
        assert_eq!(disp.percent, 60);
        let rev2 = hub.snapshot().slices.monitor;
        assert!(
            rev2 > rev1,
            "adjust_display_brightness must bump slices.monitor"
        );
        assert_eq!(hub.snapshot().monitor.display_backlight.percent, 60);

        let kbd = hub.adjust_kbd_brightness(50).expect("adjust kbd +50%");
        assert_eq!(kbd.percent, 100);
        let rev3 = hub.snapshot().slices.monitor;
        assert!(
            rev3 > rev2,
            "adjust_kbd_brightness must bump slices.monitor"
        );
        assert_eq!(hub.snapshot().monitor.kbd_backlight.percent, 100);

        let nl = hub.set_night_light(true, 3_800);
        assert!(nl.night_light_enabled);
        assert_eq!(nl.night_light_kelvin, 3_800);
        let rev4 = hub.snapshot().slices.monitor;
        assert!(rev4 > rev3, "set_night_light must bump slices.monitor");
        assert!(hub.snapshot().monitor.night_light_enabled);
        assert_eq!(hub.snapshot().monitor.night_light_kelvin, 3_800);
        assert_eq!(monitor_hits.load(Ordering::Acquire), 4);

        hub.stop();
    }

    #[test]
    fn service_hub_adjust_display_brightness_falls_back_to_ddc_when_sysfs_backlight_empty() {
        let dir = tempfile::tempdir().expect("desktop tempdir");
        let empty_bl_dir = dir.path().join("empty_backlight");
        let drm_dir = dir.path().join("drm");
        std::fs::create_dir_all(&empty_bl_dir).expect("mkdir empty backlight");
        std::fs::create_dir_all(drm_dir.join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

        let transport = Arc::new(InMemoryDdcTransport::new().with_bus(7, 60));
        let monitors = MonitorBrightnessService::with_deps(
            drm_dir,
            empty_bl_dir.clone(),
            Arc::clone(&transport) as Arc<dyn DdcTransport>,
            Duration::from_secs(30),
            DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
            Duration::from_millis(15),
            None,
        );
        let hub = ServiceHub::offline_with_monitors(monitors);
        // Simulate a desktop PC where `/sys/class/backlight` exists and is configured, but empty.
        hub.set_monitor_sysfs_roots(Some(empty_bl_dir), None);

        let monitor_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        {
            let hits = Arc::clone(&monitor_hits);
            hub.subscribe_slices(&[ServiceSlice::Monitor], move |_| {
                hits.fetch_add(1, Ordering::AcqRel);
            });
        }

        hub.update_compositor_snapshot(CompositorSnapshot {
            outputs: vec![kylver_protocol::ipc::OutputSummary {
                name: "DP-1".to_owned(),
                width: 2560,
                height: 1440,
                refresh_mhz: 144_000,
                scale_120: 120,
                focused: true,
                ..kylver_protocol::ipc::OutputSummary::default()
            }],
            ..CompositorSnapshot::default()
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !hub.snapshot().brightness_by_connector.contains_key("DP-1")
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            hub.snapshot()
                .brightness_by_connector
                .get("DP-1")
                .map(|b| b.percent),
            Some(60)
        );

        let rev_before = hub.snapshot().slices.monitor;
        let updated = hub
            .adjust_display_brightness(10)
            .expect("empty sysfs backlight must fall back to DDC/CI");
        assert_eq!(
            updated,
            BacklightStatus {
                available: true,
                percent: 70,
                device: Some("DP-1".to_owned()),
            }
        );
        let snap = hub.snapshot();
        assert!(
            snap.slices.monitor > rev_before,
            "DDC/CI fallback must bump slices.monitor"
        );
        assert_eq!(snap.monitor.display_backlight, updated);
        assert!(monitor_hits.load(Ordering::Acquire) >= 1);

        let write_deadline = std::time::Instant::now() + Duration::from_secs(1);
        while transport.brightness_for_bus(7) != Some(70)
            && std::time::Instant::now() < write_deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(transport.brightness_for_bus(7), Some(70));

        hub.stop();
    }

    #[test]
    fn service_hub_command_history_records_and_clears_offline_and_persisted() {
        // 1. Offline mode updates in-memory only and survives refresh_launcher().
        let offline = ServiceHub::offline();
        assert!(!offline.is_session_services_running());
        assert!(!offline.record_command_history("   ", false).expect("blank"));
        let rev0 = offline.snapshot().slices.launcher;
        assert!(
            offline
                .record_command_history("htop", true)
                .expect("record offline")
        );
        let snap1 = offline.snapshot();
        assert!(snap1.slices.launcher > rev0);
        assert_eq!(snap1.launcher.command_history.entries.len(), 1);
        assert_eq!(snap1.launcher.command_history.entries[0].command, "htop");
        assert!(snap1.launcher.command_history.entries[0].terminal);

        offline.refresh_launcher();
        assert_eq!(offline.snapshot().launcher.command_history.entries.len(), 1);

        let cleared = offline.clear_command_history().expect("clear offline");
        assert_eq!(cleared, 1);
        assert!(offline.snapshot().launcher.command_history.is_empty());

        // 2. in_dir mode persists to state/command-history.json atomically.
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let paths = ServicePaths::in_dir(tmp.path());
        let hist_path = paths
            .command_history
            .clone()
            .expect("in_dir command_history path");
        let hub = ServiceHub::with_paths(paths);
        assert!(
            hub.record_command_history("foot --title test", false)
                .expect("record persisted")
        );
        assert!(hist_path.is_file());
        let reloaded = CommandHistoryStore::load_from_path(&hist_path);
        assert_eq!(reloaded.entries.len(), 1);
        assert_eq!(reloaded.entries[0].command, "foot --title test");

        let cleared_disk = hub.clear_command_history().expect("clear persisted");
        assert_eq!(cleared_disk, 1);
        assert!(CommandHistoryStore::load_from_path(&hist_path).is_empty());
    }

    #[test]
    fn service_hub_adjust_display_brightness_async_lazily_refreshes_stale_ddc_before_stepping() {
        let dir = tempfile::tempdir().expect("desktop tempdir");
        let empty_bl_dir = dir.path().join("empty_backlight");
        let drm_dir = dir.path().join("drm");
        std::fs::create_dir_all(&empty_bl_dir).expect("mkdir empty backlight");
        std::fs::create_dir_all(drm_dir.join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

        let transport = Arc::new(InMemoryDdcTransport::new().with_bus(7, 60));
        let ttl = Duration::from_millis(45);
        let monitors = MonitorBrightnessService::with_deps(
            drm_dir,
            empty_bl_dir.clone(),
            Arc::clone(&transport) as Arc<dyn DdcTransport>,
            ttl,
            Duration::from_millis(200),
            Duration::from_millis(15),
            None,
        );
        let hub = ServiceHub::offline_with_monitors(monitors);
        hub.set_monitor_sysfs_roots(Some(empty_bl_dir), None);

        hub.update_compositor_snapshot(CompositorSnapshot {
            outputs: vec![kylver_protocol::ipc::OutputSummary {
                name: "DP-1".to_owned(),
                width: 2560,
                height: 1440,
                refresh_mhz: 144_000,
                scale_120: 120,
                focused: true,
                ..kylver_protocol::ipc::OutputSummary::default()
            }],
            ..CompositorSnapshot::default()
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while hub
            .snapshot()
            .brightness_by_connector
            .get("DP-1")
            .is_none_or(|b| !b.available || b.percent != 60)
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(transport.get_calls(), vec![7]);

        // Stay idle well past TTL: no background polling occurs.
        std::thread::sleep(ttl * 3);
        assert_eq!(transport.get_calls(), vec![7]);

        // Simulate external monitor OSD change to 85% before pressing brightness-down (-5%).
        transport.set_bus_value(7, 85);
        let stepped = hub
            .runtime_handle()
            .block_on(hub.adjust_display_brightness_async(-5))
            .expect("async step -5");
        assert_eq!(stepped.percent, 80);
        assert_eq!(transport.get_calls(), vec![7, 7]);

        // Immediate second press stays inside TTL + write holdoff -> no redundant get_brightness.
        let stepped_again = hub
            .runtime_handle()
            .block_on(hub.adjust_display_brightness_async(-5))
            .expect("second async step -5");
        assert_eq!(stepped_again.percent, 75);
        assert_eq!(transport.get_calls(), vec![7, 7]);

        hub.stop();
    }

    #[test]
    fn service_hub_loads_switches_and_reloads_window_decoration_packs_live() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let bundled_decorations = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../decorations");
        let custom_decorations = tmp.path().join("custom-decorations");
        std::fs::create_dir_all(&custom_decorations).expect("mkdir custom decorations");

        let mut paths = ServicePaths::in_dir(tmp.path());
        paths.decoration_dirs = vec![bundled_decorations, custom_decorations.clone()];
        let hub = ServiceHub::with_paths(paths);

        // Initial snapshot resolves bundled `kylver.default`.
        let initial = hub.snapshot();
        assert_eq!(initial.decoration.pack_id, "kylver.default");
        assert!(initial.decoration.spec.enabled);
        assert!(!initial.decoration.spec.borders.is_empty());
        assert!(!initial.decoration.spec.shadows.is_empty());
        assert!(!initial.decoration.spec.glows.is_empty());
        let rev_before = initial.slices.theme;

        // Switching to `kylver.neon` via `apply_theme_toml` updates decoration spec and bumps
        // `ServiceSlice::Theme` live.
        let mut neon_tokens = initial.theme.tokens.clone();
        neon_tokens.decoration = "kylver.neon".to_owned();
        let neon_toml = toml::to_string_pretty(&neon_tokens).expect("serialize neon tokens");
        hub.apply_theme_toml(&neon_toml)
            .expect("apply neon theme toml");
        let neon_snap = hub.snapshot();
        assert_eq!(neon_snap.decoration.pack_id, "kylver.neon");
        assert!(neon_snap.slices.theme > rev_before);
        assert!(matches!(
            neon_snap.decoration.spec.borders[0].paint,
            kylver_core::BorderPaint::Gradient(_)
        ));

        // Switching to `kylver.minimal` drops shadows and glows cleanly.
        let mut min_tokens = neon_snap.theme.tokens.clone();
        min_tokens.decoration = "kylver.minimal".to_owned();
        let min_toml = toml::to_string_pretty(&min_tokens).expect("serialize minimal tokens");
        hub.apply_theme_toml(&min_toml)
            .expect("apply minimal theme toml");
        let min_snap = hub.snapshot();
        assert_eq!(min_snap.decoration.pack_id, "kylver.minimal");
        assert!(min_snap.decoration.spec.shadows.is_empty());
        assert!(min_snap.decoration.spec.glows.is_empty());

        // Adding a custom pack on disk and reloading picks it up live without restart.
        let user_pack_dir = custom_decorations.join("custom");
        std::fs::create_dir_all(&user_pack_dir).expect("mkdir user pack");
        std::fs::write(
            user_pack_dir.join("manifest.toml"),
            r#"
id = "user.custom"
name = "Custom"
version = "0.1.0"
kind = "decoration"
entry = "decoration.luau"
"#,
        )
        .expect("write manifest");
        std::fs::write(
            user_pack_dir.join("decoration.luau"),
            r#"
return {
    base = {
        border = { width = 4, color = "border.danger" },
        shadows = {},
        glow = {},
    },
    rules = {},
}
"#,
        )
        .expect("write decoration.luau");

        let mut custom_tokens = min_snap.theme.tokens.clone();
        custom_tokens.decoration = "user.custom".to_owned();
        let custom_toml = toml::to_string_pretty(&custom_tokens).expect("serialize custom tokens");
        hub.apply_theme_toml(&custom_toml)
            .expect("apply custom pack");
        let custom_snap = hub.snapshot();
        assert_eq!(custom_snap.decoration.pack_id, "user.custom");
        assert_eq!(
            custom_snap.decoration.spec.borders[0].widths.max_width(),
            4.0
        );

        // Editing the pack on disk and invoking `reload_decorations` bumps the theme slice live.
        let rev_custom = custom_snap.slices.theme;
        std::fs::write(
            user_pack_dir.join("decoration.luau"),
            r#"
return {
    base = {
        border = { width = 6, color = "text.success" },
        shadows = {},
        glow = {},
    },
    rules = {},
}
"#,
        )
        .expect("update decoration.luau");
        let reloaded = hub.reload_decorations();
        assert_eq!(reloaded.spec.borders[0].widths.max_width(), 6.0);
        let after_reload = hub.snapshot();
        assert!(after_reload.slices.theme > rev_custom);
        assert_eq!(
            after_reload.decoration.spec.borders[0].widths.max_width(),
            6.0
        );

        hub.stop();
    }
}
