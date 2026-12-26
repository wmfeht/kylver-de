// SPDX-License-Identifier: MIT

//! Multi-monitor GPU-free `calloop` event loop host for `kylver-shell`.
//!
//! [`ShellHost`] mounts per-output status bars (via a bar factory) and global overlay panels
//! (such as the Start Menu launcher), routes `kylver_shell_v1` events, `wl_seat` input,
//! [`ServiceHub`] reactive snapshots, and [`ShellAction`]s on a single `calloop` loop, and
//! signals readiness/shutdown via `sd_notify`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use calloop::channel::{self, Channel, Sender};
use kylver_luau::ExtensionManager;
use kylver_protocol::ipc::{ActivitySnapshot, AppCatalogWireEntry};
use kylver_services::{ServiceHub, ShellSnapshot, SliceRevisions};
use rune::{KeyEvent, PointerButton};
use thiserror::Error;
use transport::{HostTransport, PanelTransport, SurfaceKey};

use crate::cutout::DisplayCutouts;
use crate::idle_daemon::IdleDaemon;
use crate::luau_host::{ActiveModalState, RuntimeExtensionConfigs};
use crate::overlay_host::{BarAnchorRegistry, LogicalRect, PopupCoordinator, TooltipManager};
use crate::panel_runtime::PanelRuntimeError;
use crate::surface::{
    BarEdge, KeyboardMode, OutputInfo, PanelBlurRect, PanelDriver, ShellAction, ShellDispatcher,
};
use crate::wayland::WaylandClientError;

#[cfg(test)]
use std::path::PathBuf;

mod a11y;
mod actions;
mod activity;
mod audio;
mod auto_modal;
mod bars;
mod bluetooth;
mod builtin;
mod catalog;
mod commands;
mod event_loop;
mod extensions;
mod frames;
mod hdr;
mod input;
mod launch;
mod launcher;
mod modal_commands;
mod network;
mod observation;
mod outputs;
mod overlays;
mod panel_consent;
mod panel_layout;
mod panels;
mod power;
mod semantic_actions;
mod service_observation;
mod service_sync;
mod session;
mod settings;
mod settings_app;
mod timers;
mod tooltip_layout;
mod tooltips;
mod transport;
mod visibility;
mod wayland_events;

#[cfg(test)]
mod tests;

pub use activity::build_activity_snapshot;
pub use catalog::build_app_catalog;
pub use semantic_actions::{
    ActionAuthority, AudioMuteOutcome, AudioMuteRequest, ControlAction, ControlActionOutcome,
    PanelControlRequest, SemanticActionError, audio_status, authorize_action,
    decide_control_action, deliver_audio_mute, is_session_power_action, map_observation_blocker,
    reject_session_power_action,
};
pub use service_observation::{
    AudioSinkObservation, ObservationBlocker, ObservationGate, ServiceObservation,
    project_service_observation, project_service_observation_status,
};

// Keep existing tracing filters stable across host submodules.
const LOG_TARGET: &str = module_path!();

/// Canonical `panel_id` used for the built-in launcher panel (`StartMenu`).
pub const DEFAULT_LAUNCHER_PANEL_ID: &str = "launcher";

/// Canonical extension ID for Kylver's native PolicyKit1 and LUKS drive-unlock modal.
pub const POLKIT_MODAL_EXTENSION_ID: &str = "kylver.polkit";

/// Canonical extension ID for Kylver's XDG Desktop Portal ScreenCast source picker modal.
pub const PORTAL_PICKER_MODAL_EXTENSION_ID: &str = "kylver.portal-picker";

/// Canonical modal command alias for Kylver's unified session confirmation dialog
/// (`kylver.menu-dialog`).
pub const MENU_CONFIRM_MODAL_ID: &str = "menu.confirm";

/// Reserved internal `kylver_shell_v1.shell_command` target used by `kylver` to relay
/// `ControlRequest::Sync` operations to [`ServiceHub::sync`].
pub const SYNC_SHELL_COMMAND_TARGET: &str = "__kylver_sync__";

/// Action name paired with [`SYNC_SHELL_COMMAND_TARGET`] on `kylver_shell_v1.shell_command`.
pub const SYNC_SHELL_COMMAND_ACTION: &str = "sync";

/// Default countdown duration in seconds for destructive session confirmations (`0` disables
/// automatic countdown).
const DEFAULT_SESSION_CONFIRM_COUNTDOWN_SECS: u64 = 0;

/// Upper bound on configurable session confirmation countdown durations in seconds.
const MAX_SESSION_CONFIRM_COUNTDOWN_SECS: u64 = 300;

/// Canonical executable name for the standalone Kylver Desktop Settings application.
const SETTINGS_BIN_NAME: &str = "kylver-settings";

/// Single-instance Unix socket filename for `kylver-settings`.
const SETTINGS_SOCKET_NAME: &str = "kylver-settings.sock";

/// Bounded timeout when pinging a running `kylver-settings` single-instance socket.
const SETTINGS_SOCKET_TIMEOUT: Duration = Duration::from_millis(1000);

/// Bounded timeout for synchronous `"settings"` IPC calls bridged onto [`ServiceHub`]'s Tokio
/// runtime so the `calloop` event loop never stalls indefinitely.
const SETTINGS_IPC_TIMEOUT: Duration = Duration::from_secs(5);

/// Factory producing a per-output status bar [`PanelDriver`] whenever a `wl_output` connects.
pub type BarDriverFactory =
    Box<dyn Fn(&OutputInfo, ShellDispatcher) -> Result<Box<dyn PanelDriver>, PanelRuntimeError>>;

/// Errors returned by [`ShellHost::run`] and [`ShellHost::run_with_connection`].
#[derive(Debug, Error)]
pub enum ShellHostError {
    /// Connecting to or communicating with the Wayland compositor failed.
    #[error("Wayland client error: {0}")]
    Wayland(#[from] WaylandClientError),
    /// Creating or stepping a panel's CPU-only Rune runtime or `memfd` ring failed.
    #[error("panel runtime error: {0}")]
    PanelRuntime(#[from] PanelRuntimeError),
    /// Initializing or dispatching the `calloop` event loop failed.
    #[error("event loop error: {0}")]
    EventLoop(#[from] calloop::Error),
    /// Installing or polling the POSIX shutdown signal watcher failed.
    #[error("POSIX signal watcher error: {0}")]
    Signal(std::io::Error),
}

struct MountedPanel {
    panel_id: String,
    output_global_name: Option<u32>,
    output: Option<OutputInfo>,
    logical_size: (f32, f32),
    scale: f32,
    last_geometry: Option<(i32, i32, u32, u32)>,
    last_exclusive_zone: Option<(BarEdge, u32)>,
    last_keyboard_mode: Option<KeyboardMode>,
    last_visible: Option<bool>,
    awaiting_first_commit: bool,
    protected: bool,
    a11y: Option<crate::a11y::NativeA11yBridge>,
    last_input_region: Option<Vec<(i32, i32, i32, i32)>>,
    last_blur_rect: Option<PanelBlurRect>,
    last_frame_time: Instant,
    in_flight_seq: Option<u32>,
    last_frame_slot: u32,
    wayland: Box<dyn PanelTransport>,
    driver: Box<dyn PanelDriver>,
}

struct HeldRepeatKey {
    surface_key: SurfaceKey,
    raw_keycode: u32,
    event: KeyEvent,
    next_fire: Instant,
}

/// Out-of-process GPU-free Kylver shell daemon host.
pub struct ShellHost {
    hub: ServiceHub,
    bar_factory: Option<BarDriverFactory>,
    global_panels: Vec<Box<dyn PanelDriver>>,
    cutouts: DisplayCutouts,
    bar_anchors: Arc<BarAnchorRegistry>,
    popups: Arc<Mutex<PopupCoordinator>>,
    tooltips: Arc<TooltipManager>,
    active_modal: ActiveModalState,
    ext_configs: RuntimeExtensionConfigs,
    extensions: Option<Arc<Mutex<ExtensionManager>>>,
    launcher_panel_id: String,
    action_tx: Sender<ShellAction>,
    action_rx: Option<Channel<ShellAction>>,
}

impl ShellHost {
    /// Creates a new [`ShellHost`] wired to `hub`.
    #[must_use]
    pub fn new(hub: ServiceHub) -> Self {
        let (action_tx, action_rx) = channel::channel();
        Self {
            hub,
            bar_factory: None,
            global_panels: Vec::new(),
            cutouts: DisplayCutouts::load_default(),
            bar_anchors: Arc::new(BarAnchorRegistry::new()),
            popups: Arc::new(Mutex::new(PopupCoordinator::new())),
            tooltips: Arc::new(TooltipManager::new()),
            active_modal: ActiveModalState::new(),
            ext_configs: Arc::new(Mutex::new(std::collections::HashMap::new())),
            extensions: None,
            launcher_panel_id: DEFAULT_LAUNCHER_PANEL_ID.to_owned(),
            action_tx,
            action_rx: Some(action_rx),
        }
    }

    /// Returns a cloneable, thread-safe [`ShellDispatcher`] targeting this host's `calloop` loop.
    #[must_use]
    pub fn dispatcher(&self) -> ShellDispatcher {
        ShellDispatcher::from_calloop(self.action_tx.clone())
    }

    /// Returns the shared [`ServiceHub`] handle.
    #[must_use]
    pub fn service_hub(&self) -> &ServiceHub {
        &self.hub
    }

    /// Returns the shared [`BarAnchorRegistry`] for widget layout anchor capture.
    #[must_use]
    pub fn bar_anchors(&self) -> Arc<BarAnchorRegistry> {
        Arc::clone(&self.bar_anchors)
    }

    /// Returns the shared [`PopupCoordinator`] for anchored popup panels.
    #[must_use]
    pub fn popups(&self) -> Arc<Mutex<PopupCoordinator>> {
        Arc::clone(&self.popups)
    }

    /// Returns the shared [`TooltipManager`] coordinating floating bar and panel tooltips.
    #[must_use]
    pub fn tooltips(&self) -> Arc<TooltipManager> {
        Arc::clone(&self.tooltips)
    }

    /// Returns the shared [`ActiveModalState`] for standalone Luau modal overlays.
    #[must_use]
    pub fn active_modal(&self) -> ActiveModalState {
        self.active_modal.clone()
    }

    /// Returns the shared runtime extension config overrides map.
    #[must_use]
    pub fn ext_configs(&self) -> RuntimeExtensionConfigs {
        Arc::clone(&self.ext_configs)
    }

    /// Configures the per-output bar factory invoked for every connected (and hotplugged) Wayland
    /// output.
    #[must_use]
    pub fn with_bar_factory(
        mut self,
        factory: impl Fn(
            &OutputInfo,
            ShellDispatcher,
        ) -> Result<Box<dyn PanelDriver>, PanelRuntimeError>
        + 'static,
    ) -> Self {
        self.bar_factory = Some(Box::new(factory));
        self
    }

    /// Registers a global overlay panel (such as `StartMenu`) mounted once across the session.
    #[must_use]
    pub fn with_panel(mut self, panel: Box<dyn PanelDriver>) -> Self {
        self.global_panels.push(panel);
        self
    }

    /// Registers a global overlay panel mutably before [`Self::run`].
    pub fn register_panel(&mut self, panel: Box<dyn PanelDriver>) {
        self.global_panels.push(panel);
    }

    /// Overrides the hardware [`DisplayCutouts`] table (useful in tests).
    #[must_use]
    pub fn with_cutouts(mut self, cutouts: DisplayCutouts) -> Self {
        self.cutouts = cutouts;
        self
    }

    /// Overrides the panel ID targeted by `launcher_command` and launcher [`ShellAction`]s
    /// (defaults to [`DEFAULT_LAUNCHER_PANEL_ID`]).
    #[must_use]
    pub fn with_launcher_panel_id(mut self, panel_id: impl Into<String>) -> Self {
        self.launcher_panel_id = panel_id.into();
        self
    }

    /// Attaches the shared Luau [`ExtensionManager`] so `kylver-shell` can serve `"settings"`
    /// IPC extension inspection, enable/disable, reload, and config update commands.
    #[must_use]
    pub fn with_extensions(mut self, extensions: Arc<Mutex<ExtensionManager>>) -> Self {
        self.extensions = Some(extensions);
        self
    }

    /// Attaches the shared Luau [`ExtensionManager`] mutably before [`Self::run`].
    pub fn set_extensions(&mut self, extensions: Arc<Mutex<ExtensionManager>>) {
        self.extensions = Some(extensions);
    }
}

#[cfg(test)]
type LaunchedDesktopAppLog = Arc<Mutex<Vec<(String, u32, String, Vec<String>, bool)>>>;

struct DeferredShellReply {
    seq: u32,
    ok: bool,
    payload: String,
}

pub(super) struct ClipboardCopyResult {
    seq: u64,
    text: String,
    feedback: String,
    error: Option<String>,
}

pub(super) enum LaunchOutcome {
    Launch(LaunchResult),
    RemoveRecent(RemoveRecentResult),
    DesktopApp(DesktopAppLaunchResult),
}

pub(super) struct DesktopAppLaunchResult {
    request_id: u64,
    error: Option<String>,
}

pub(super) struct LaunchResult {
    seq: u64,
    kind: &'static str,
    target: String,
    terminal: bool,
    error: Option<String>,
    missing_file: bool,
}

pub(super) struct RemoveRecentResult {
    path: String,
    removed: bool,
    error: Option<String>,
}

struct HostRuntime<T: HostTransport> {
    observation: Option<observation::Observation>,
    panel_consent: Option<panel_consent::PanelConsent>,
    a11y_wake: Option<calloop::ping::Ping>,
    hub: ServiceHub,
    wayland: T,
    dispatcher: ShellDispatcher,
    sync_reply_tx: Option<Sender<DeferredShellReply>>,
    clipboard_reply_tx: Option<Sender<ClipboardCopyResult>>,
    clipboard_copy_seq: u64,
    launch_reply_tx: Option<Sender<LaunchOutcome>>,
    launch_seq: u64,
    pin_result_seq: u64,
    bar_factory: Option<BarDriverFactory>,
    cutouts: DisplayCutouts,
    bar_anchors: Arc<BarAnchorRegistry>,
    popups: Arc<Mutex<PopupCoordinator>>,
    active_modal: ActiveModalState,
    ext_configs: RuntimeExtensionConfigs,
    extensions: Option<Arc<Mutex<ExtensionManager>>>,
    tooltips: Arc<TooltipManager>,
    idle_daemon: IdleDaemon,
    launcher_panel_id: String,
    launcher_provider_diagnostics: kylver_services::LauncherProviderDiagnostics,
    notified_launcher_conflict_keys: BTreeSet<String>,
    outputs: BTreeMap<u32, OutputInfo>,
    /// Exact output geometry from panel `configure` events, keyed by connector name.
    configured_geometry: BTreeMap<String, outputs::ConfiguredGeometry>,
    panels: BTreeMap<String, MountedPanel>,
    latest_snapshot: Arc<ShellSnapshot>,
    snapshot_channel_active: bool,
    last_slices: SliceRevisions,
    last_activity_snapshot: Option<ActivitySnapshot>,
    last_app_catalog: Option<Vec<AppCatalogWireEntry>>,
    activity_pipewire_ready: bool,
    activity_media_ready: bool,
    activity_tray_ready: bool,
    bar_hidden: bool,
    held_repeat: Option<HeldRepeatKey>,
    hovered_panel_id: Option<String>,
    hovered_panel_surface: Option<SurfaceKey>,
    tooltip_source_panel_id: Option<String>,
    focused_keyboard_panel: Option<String>,
    focused_ime_panel: Option<String>,
    hdr_ab_bypass_window: Option<u64>,
    should_quit: bool,
    session_quit_requested: bool,
    #[cfg(test)]
    settings_socket_override: Option<PathBuf>,
    #[cfg(test)]
    settings_bin_override: Option<String>,
    #[cfg(test)]
    launched_desktop_apps: Option<LaunchedDesktopAppLog>,
    #[cfg(test)]
    clipboard_override: Option<Arc<kylver_services::ClipboardHistoryService>>,
    #[cfg(test)]
    launch_override: Option<LaunchOverrideFn>,
    #[cfg(test)]
    audio_test_sound_override: Option<audio::AudioTestSoundCandidates>,
}

#[cfg(test)]
type LaunchOverrideFn = Arc<dyn Fn(&str, &str, bool) -> Result<(), String> + Send + Sync>;

struct ShowTooltipParams {
    owner: String,
    text: String,
    anchor_rect: Option<LogicalRect>,
    monitor_name: Option<String>,
    monitor_global_id: Option<u32>,
    is_panel: bool,
}

struct KeyInput {
    raw_keycode: u32,
    event: KeyEvent,
    pressed: bool,
    repeats: bool,
}

struct PointerClick {
    x: f32,
    y: f32,
    button: PointerButton,
    pressed: bool,
}

struct PanelLayout {
    output_size: (f32, f32),
    floating: bool,
}

#[derive(Clone, Copy)]
struct PanelConfigure<'a> {
    width: u32,
    height: u32,
    scale_120: u32,
    output_name: &'a str,
}

type CommandResult = Result<serde_json::Value, String>;
#[derive(Clone, Copy)]
struct CommandRoute<'a> {
    seq: u32,
    target: &'a str,
    action: &'a str,
}

struct Displays {
    wayland_display: Option<String>,
    xwayland_display: Option<String>,
}
