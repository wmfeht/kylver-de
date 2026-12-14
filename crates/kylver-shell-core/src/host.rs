//! Multi-monitor GPU-free `calloop` event loop host for `kylver-shell`.
//!
//! [`ShellHost`] mounts per-output status bars (via a bar factory) and global overlay panels
//! (such as the Start Menu launcher), routes `kylver_shell_v1` events, `wl_seat` input,
//! [`ServiceHub`] reactive snapshots, and [`ShellAction`]s on a single `calloop` loop, and
//! signals readiness/shutdown via `sd_notify`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::future::Future;
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use calloop::channel::{self, Channel, Event as ChannelEvent, Sender};
use calloop::generic::Generic;
use calloop::{EventLoop, Interest, LoopHandle, Mode, PostAction};
use calloop_wayland_source::WaylandSource;
use kylver_luau::{
    ExtensionKind, ExtensionManager, ExtensionStatus, ManifestSource, ModalCtx, ModalSpec,
};
use kylver_protocol::ipc::{
    ActivitySnapshot, AppCatalogWireEntry, PanelSummary, SyncCommand, sd_notify_ready,
    sd_notify_stopping,
};
use kylver_protocol::shm_ring::FrameCommitMeta;
use kylver_services::bluetooth::validate_bluetooth_address;
use kylver_services::idle::default_stay_awake_path;
use kylver_services::io_host::{ProcessRunSpec, process_run};
use kylver_services::launcher::actions::{
    detect_terminal_command, open_recent_file_with_env, parse_exec_argv, reap_exited_children,
    spawn_command_line_with_env,
};
use kylver_services::launcher::{LauncherActionKind, MenuKind};
use kylver_services::pipewire::{VOLUME_MAX, VOLUME_MIN, volume_to_percent};
use kylver_services::polkit::PolkitPromptKind;
use kylver_services::{
    BarDisplayMode, BarLayoutConfig, BarZone, IdleAction, IdleNotificationKind,
    IncomingNotification, MAX_CHARGE_LIMIT_PERCENT, MIN_CHARGE_LIMIT_PERCENT, NotificationUrgency,
    PlaybackStatus, ServiceHub, ServiceSlice, SessionPowerAction, ShellSnapshot, SliceRevisions,
};
use rune::{KeyEvent, PointerButton};
use rustix::fs::{MemfdFlags, memfd_create};
use thiserror::Error;
use wayland_client::Connection;
use wayland_client::backend::ObjectId;

use crate::cutout::DisplayCutouts;
use crate::idle_daemon::{IdleCommandSink, IdleDaemon, IdleTimerSink, suspend_via_logind};
use crate::luau_host::{
    ActiveModal, ActiveModalState, LUAU_MODAL_SURFACE_ID, LUAU_PANEL_SURFACE_ID,
    extension_effective_config_json, sync_shell_config_to_extensions,
};
use crate::overlay_host::{
    BarAnchorRegistry, BarSection, LogicalRect, PopupCoordinator, TOOLTIP_OFFSET_PX,
    TooltipCommand, TooltipManager, TooltipRequest, compute_request_tooltip_rect,
    estimate_tooltip_size_with_style, fallback_anchor_for_section,
};
use crate::panel_runtime::PanelRuntimeError;
use crate::signals::ShutdownSignalWatcher;
use crate::surface::{
    BarEdge, CAPTURE_HUD_SURFACE_ID, CAPTURE_OVERLAY_SURFACE_ID, DEFAULT_OUTPUT_HEIGHT,
    DEFAULT_OUTPUT_WIDTH, DpmsMode, KeyboardMode, OutputChangeEvent, OutputInfo, PanelDriver,
    PanelImeState, PanelRole, ShellAction, ShellDispatcher, SurfaceContext, SurfaceLayer,
    TOOLTIP_SURFACE_ID,
};
use crate::wayland::{
    KeyRepeatInfo, WaylandClientError, WaylandEvent, WaylandPanelHandle, WaylandShellClient,
    WaylandShellState,
};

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
const SETTINGS_SOCKET_TIMEOUT: Duration = Duration::from_millis(250);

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

/// Internal transport-agnostic panel surface identifier.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum SurfaceKey {
    Wayland(ObjectId),
    #[cfg(test)]
    Mock(u64),
}

/// Internal abstraction over a per-panel protocol handle (`WaylandPanelHandle` in production,
/// mock recorder in isolated unit tests).
trait PanelTransport {
    fn surface_key(&self) -> SurfaceKey;
    fn attach_ring(&self, memfd: BorrowedFd<'_>, byte_size: u32);
    fn set_geometry(&self, x: i32, y: i32, width: u32, height: u32);
    fn set_exclusive_zone(&self, zone: Option<(BarEdge, u32)>);
    fn set_keyboard_interactivity(&self, mode: KeyboardMode);
    fn set_visible(&self, visible: bool);
    fn set_input_region(&self, rects: Option<&[(i32, i32, i32, i32)]>);
    fn commit_frame(&self, meta: &FrameCommitMeta);
}

impl PanelTransport for WaylandPanelHandle {
    fn surface_key(&self) -> SurfaceKey {
        SurfaceKey::Wayland(self.surface_id())
    }

    fn attach_ring(&self, memfd: BorrowedFd<'_>, byte_size: u32) {
        WaylandPanelHandle::attach_ring(self, memfd, byte_size);
    }

    fn set_geometry(&self, x: i32, y: i32, width: u32, height: u32) {
        WaylandPanelHandle::set_geometry(self, x, y, width, height);
    }

    fn set_exclusive_zone(&self, zone: Option<(BarEdge, u32)>) {
        WaylandPanelHandle::set_exclusive_zone(self, zone);
    }

    fn set_keyboard_interactivity(&self, mode: KeyboardMode) {
        WaylandPanelHandle::set_keyboard_interactivity(self, mode);
    }

    fn set_visible(&self, visible: bool) {
        WaylandPanelHandle::set_visible(self, visible);
    }

    fn set_input_region(&self, rects: Option<&[(i32, i32, i32, i32)]>) {
        WaylandPanelHandle::set_input_region(self, rects);
    }

    fn commit_frame(&self, meta: &FrameCommitMeta) {
        WaylandPanelHandle::commit_frame(self, meta);
    }
}

/// Internal abstraction over compositor protocol state (`WaylandShellState` in production,
/// mock transport in isolated unit tests).
trait HostTransport {
    fn drain_events(&mut self) -> Vec<WaylandEvent>;
    fn panel_id_for_surface(&self, surface_key: &SurfaceKey) -> Option<&str>;
    fn unregister_surface(&mut self, surface_key: &SurfaceKey);
    fn repeat_info(&self) -> KeyRepeatInfo;
    fn create_panel(
        &mut self,
        panel_id: String,
        output_global_name: Option<u32>,
        role: PanelRole,
        layer: SurfaceLayer,
    ) -> Result<Box<dyn PanelTransport>, WaylandClientError>;
    fn switch_workspace(&self, workspace_id: u32);
    fn cycle_layout(&self);
    fn set_layout(&self, layout_id: &str);
    fn focus_window(&self, window_id: u64);
    fn close_window(&self, window_id: u64);
    fn toggle_float(&self, window_id: u64);
    fn reload_theme(&self);
    fn shell_reply(&self, seq: u32, ok: bool, json_payload: &str);
    fn capture_request(&self, action: &str, args_json: &str);
    fn quit_session(&self) -> bool;
    fn set_night_light(&self, enabled: bool, temperature_k: u32, mode: &str) -> bool;
    fn set_dpms(&self, mode: DpmsMode, output_name: Option<&str>) -> bool;
    fn request_lock(&self) -> bool;
    fn switch_keyboard_layout(&mut self, delta: i32) -> bool;
    fn set_keyboard_layout_index(&mut self, index: u32) -> bool;
    fn sync_activity_snapshot(&self, json_payload: &str) -> bool;
    fn sync_app_catalog_fd(&self, memfd: BorrowedFd<'_>, byte_size: u32) -> bool;
    fn register_idle_timeout(&mut self, kind: IdleNotificationKind, timeout_ms: u32) -> bool;
    fn clear_idle_timeout(&mut self, kind: IdleNotificationKind);
    fn sync_text_input(
        &mut self,
        enabled: bool,
        secure: bool,
        cursor_rect: Option<[i32; 4]>,
    ) -> bool;
}

struct TransportTimerSink<'a, T: HostTransport>(&'a mut T);

impl<T: HostTransport> IdleTimerSink for TransportTimerSink<'_, T> {
    fn register_idle_timeout(&mut self, kind: IdleNotificationKind, timeout_ms: u32) -> bool {
        self.0.register_idle_timeout(kind, timeout_ms)
    }

    fn clear_idle_timeout(&mut self, kind: IdleNotificationKind) {
        self.0.clear_idle_timeout(kind);
    }
}

struct TransportCommandSink<'a, T: HostTransport> {
    wayland: &'a T,
    hub: &'a ServiceHub,
}

impl<T: HostTransport> IdleCommandSink for TransportCommandSink<'_, T> {
    fn set_dpms(&mut self, mode: DpmsMode, output_name: Option<&str>) {
        let _ = self.wayland.set_dpms(mode, output_name);
    }

    fn request_lock(&mut self) {
        let _ = self.wayland.request_lock();
    }

    fn request_suspend(&mut self) {
        drop(self.hub.spawn_task(async {
            if let Err(err) = suspend_via_logind().await {
                tracing::warn!(error = %err, "idle auto-suspend request failed");
            }
        }));
    }
}

impl HostTransport for WaylandShellState {
    fn drain_events(&mut self) -> Vec<WaylandEvent> {
        WaylandShellState::drain_events(self)
    }

    fn panel_id_for_surface(&self, surface_key: &SurfaceKey) -> Option<&str> {
        match surface_key {
            SurfaceKey::Wayland(id) => WaylandShellState::panel_id_for_surface(self, id),
            #[cfg(test)]
            SurfaceKey::Mock(_) => None,
        }
    }

    fn unregister_surface(&mut self, surface_key: &SurfaceKey) {
        match surface_key {
            SurfaceKey::Wayland(id) => WaylandShellState::unregister_surface(self, id),
            #[cfg(test)]
            SurfaceKey::Mock(_) => {}
        }
    }

    fn repeat_info(&self) -> KeyRepeatInfo {
        WaylandShellState::repeat_info(self)
    }

    fn create_panel(
        &mut self,
        panel_id: String,
        output_global_name: Option<u32>,
        role: PanelRole,
        layer: SurfaceLayer,
    ) -> Result<Box<dyn PanelTransport>, WaylandClientError> {
        let handle =
            WaylandShellState::create_panel(self, panel_id, output_global_name, role, layer)?;
        Ok(Box::new(handle))
    }

    fn switch_workspace(&self, workspace_id: u32) {
        WaylandShellState::switch_workspace(self, workspace_id);
    }

    fn cycle_layout(&self) {
        WaylandShellState::cycle_layout(self);
    }

    fn set_layout(&self, layout_id: &str) {
        WaylandShellState::set_layout(self, layout_id);
    }

    fn focus_window(&self, window_id: u64) {
        WaylandShellState::focus_window(self, window_id);
    }

    fn close_window(&self, window_id: u64) {
        WaylandShellState::close_window(self, window_id);
    }

    fn toggle_float(&self, window_id: u64) {
        WaylandShellState::toggle_float(self, window_id);
    }

    fn reload_theme(&self) {
        WaylandShellState::reload_theme(self);
    }

    fn shell_reply(&self, seq: u32, ok: bool, json_payload: &str) {
        WaylandShellState::shell_reply(self, seq, ok, json_payload);
    }

    fn capture_request(&self, action: &str, args_json: &str) {
        WaylandShellState::capture_request(self, action, args_json);
    }

    fn quit_session(&self) -> bool {
        WaylandShellState::quit_session(self)
    }

    fn set_night_light(&self, enabled: bool, temperature_k: u32, mode: &str) -> bool {
        WaylandShellState::set_night_light(self, enabled, temperature_k, mode)
    }

    fn set_dpms(&self, mode: DpmsMode, output_name: Option<&str>) -> bool {
        WaylandShellState::set_dpms(self, mode, output_name)
    }

    fn request_lock(&self) -> bool {
        WaylandShellState::request_lock(self)
    }

    fn switch_keyboard_layout(&mut self, delta: i32) -> bool {
        WaylandShellState::switch_keyboard_layout(self, delta)
    }

    fn set_keyboard_layout_index(&mut self, index: u32) -> bool {
        WaylandShellState::set_keyboard_layout_index(self, index)
    }

    fn sync_activity_snapshot(&self, json_payload: &str) -> bool {
        WaylandShellState::sync_activity_snapshot(self, json_payload)
    }

    fn sync_app_catalog_fd(&self, memfd: BorrowedFd<'_>, byte_size: u32) -> bool {
        WaylandShellState::sync_app_catalog_fd(self, memfd, byte_size)
    }

    fn register_idle_timeout(&mut self, kind: IdleNotificationKind, timeout_ms: u32) -> bool {
        WaylandShellState::register_idle_timeout(self, kind, timeout_ms)
    }

    fn clear_idle_timeout(&mut self, kind: IdleNotificationKind) {
        WaylandShellState::clear_idle_timeout(self, kind);
    }

    fn sync_text_input(
        &mut self,
        enabled: bool,
        secure: bool,
        cursor_rect: Option<[i32; 4]>,
    ) -> bool {
        WaylandShellState::sync_text_input(self, enabled, secure, cursor_rect)
    }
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
    last_input_region: Option<Vec<(i32, i32, i32, i32)>>,
    last_frame_time: Instant,
    in_flight_seq: Option<u32>,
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

    /// Subscribes to [`ServiceSlice::Polkit`] on [`ServiceHub`] so incoming PolicyKit1 and LUKS
    /// encrypted drive-unlock prompts automatically open the `kylver.polkit` modal and close it
    /// with reason `"polkit-cleared"` once the prompt queue empties.
    ///
    /// Uses `try_lock()` + `hub.spawn_blocking(...)` around [`ExtensionManager`] so re-entrant
    /// cancellation or prompt transitions triggered from inside a Luau turn never self-deadlock.
    pub fn attach_polkit_auto_modal(&self) {
        let hub = self.hub.clone();
        let active_modal = self.active_modal.clone();
        let extensions = self.extensions.clone();
        let dispatcher = self.dispatcher();

        self.hub
            .subscribe_slices(&[ServiceSlice::Polkit], move |snap| {
                if let Some(active) = &snap.polkit.active {
                    let args = match &active.kind {
                        PolkitPromptKind::DriveUnlock { device, label } => serde_json::json!({
                            "mode": "drive_unlock",
                            "cookie": active.cookie,
                            "action_id": active.action_id,
                            "message": active.message,
                            "device": device,
                            "label": label,
                        }),
                        PolkitPromptKind::Polkit => serde_json::json!({
                            "mode": "polkit",
                            "cookie": active.cookie,
                            "action_id": active.action_id,
                            "message": active.message,
                        }),
                    };
                    open_auto_modal_deadlock_free(
                        POLKIT_MODAL_EXTENSION_ID,
                        args,
                        &hub,
                        &active_modal,
                        extensions.as_ref(),
                        &dispatcher,
                        |h| h.polkit().snapshot().active.is_some(),
                    );
                } else {
                    close_auto_modal_deadlock_free(
                        POLKIT_MODAL_EXTENSION_ID,
                        "polkit-cleared",
                        &hub,
                        &active_modal,
                        extensions.as_ref(),
                        &dispatcher,
                        |h| h.polkit().snapshot().active.is_none(),
                    );
                }
            });
    }

    /// Subscribes to [`ServiceSlice::PortalPicker`] on [`ServiceHub`] so incoming XDG Desktop
    /// Portal `PickSources` requests automatically open the `kylver.portal-picker` modal and
    /// close it with reason `"portal-cancelled"` when `CancelPick` or completion clears the queue.
    ///
    /// Uses `try_lock()` + `hub.spawn_blocking(...)` around [`ExtensionManager`] so re-entrant
    /// confirmation or cancellation triggered from inside a Luau turn never self-deadlock.
    pub fn attach_portal_picker_auto_modal(&self) {
        let hub = self.hub.clone();
        let active_modal = self.active_modal.clone();
        let extensions = self.extensions.clone();
        let dispatcher = self.dispatcher();

        self.hub
            .subscribe_slices(&[ServiceSlice::PortalPicker], move |snap| {
                if let Some(active) = &snap.portal_picker.active {
                    let args = serde_json::json!({
                        "request_id": active.request_id,
                        "app_id": active.app_id,
                        "allow_monitors": active.allow_monitors,
                        "allow_windows": active.allow_windows,
                        "multiple": active.multiple,
                        "allow_persist": active.allow_persist,
                        "cursor_mode": active.cursor_mode,
                    });
                    open_auto_modal_deadlock_free(
                        PORTAL_PICKER_MODAL_EXTENSION_ID,
                        args,
                        &hub,
                        &active_modal,
                        extensions.as_ref(),
                        &dispatcher,
                        |h| h.portal_picker().snapshot().active.is_some(),
                    );
                } else {
                    close_auto_modal_deadlock_free(
                        PORTAL_PICKER_MODAL_EXTENSION_ID,
                        "portal-cancelled",
                        &hub,
                        &active_modal,
                        extensions.as_ref(),
                        &dispatcher,
                        |h| h.portal_picker().snapshot().active.is_none(),
                    );
                }
            });
    }

    /// Connects to the compositor via `WAYLAND_SOCKET` or `WAYLAND_DISPLAY` and runs the shell
    /// `calloop` event loop until [`ShellAction::Quit`], [`ShellAction::QuitSession`], a POSIX
    /// shutdown signal (`SIGTERM`, `SIGINT`, `SIGHUP`), or compositor disconnect.
    ///
    /// # Errors
    /// Returns [`ShellHostError`] if connecting, binding `kylver_shell_manager_v1`, installing
    /// signal handlers, or running the event loop fails.
    pub fn run(self) -> Result<(), ShellHostError> {
        let client = WaylandShellClient::connect_to_env()?;
        self.run_with_client(client)
    }

    /// Runs the shell event loop on an already-connected Wayland [`Connection`] (ideal for
    /// socketpair integration tests).
    ///
    /// # Errors
    /// Returns [`ShellHostError`] if initial protocol setup, signal handler installation, or loop
    /// dispatch fails.
    pub fn run_with_connection(self, connection: Connection) -> Result<(), ShellHostError> {
        let client = WaylandShellClient::from_connection(connection)?;
        self.run_with_client(client)
    }

    fn run_with_client(mut self, client: WaylandShellClient) -> Result<(), ShellHostError> {
        let (connection, event_queue, wayland_state) = client.into_parts();
        let mut event_loop: EventLoop<HostRuntime<WaylandShellState>> = EventLoop::try_new()?;
        let loop_handle = event_loop.handle();

        let signal_watcher =
            Arc::new(ShutdownSignalWatcher::install().map_err(ShellHostError::Signal)?);

        let action_rx = self
            .action_rx
            .take()
            .unwrap_or_else(|| channel::channel().1);
        let dispatcher = self.dispatcher();

        let (snapshot_tx, snapshot_rx) = channel::channel::<Arc<ShellSnapshot>>();
        self.hub.subscribe(move |snap| {
            let _ = snapshot_tx.send(Arc::new(snap.clone()));
        });
        self.hub.start_background_watchers();

        let initial_snapshot = Arc::new(self.hub.snapshot());
        let initial_slices = initial_snapshot.slices;
        let initial_outputs = wayland_state.outputs();

        let stay_awake_path = self
            .hub
            .idle()
            .flag_path()
            .map(Path::to_path_buf)
            .unwrap_or_else(default_stay_awake_path);
        let mut idle_daemon = IdleDaemon::new(&initial_snapshot.config.idle, stay_awake_path);
        let _ = idle_daemon.on_idle_snapshot(&initial_snapshot.idle);
        let _ = idle_daemon.on_power_snapshot(&initial_snapshot.power);
        idle_daemon.sync_to_service(self.hub.idle());

        let activity_dispatcher = dispatcher.clone();
        self.hub.idle().subscribe_user_activity(move || {
            activity_dispatcher.dispatch(ShellAction::SimulateUserActivity);
        });

        self.tooltips
            .set_style_from_tokens(&initial_snapshot.theme.tokens);

        let (sync_reply_tx, sync_reply_rx): (
            Sender<DeferredShellReply>,
            Channel<DeferredShellReply>,
        ) = channel::channel();

        let (activity_pipewire_ready, activity_media_ready, activity_tray_ready) =
            initial_activity_service_readiness(
                self.hub.is_session_services_running(),
                &initial_snapshot,
                initial_slices,
            );

        let mut runtime = HostRuntime {
            hub: self.hub.clone(),
            wayland: wayland_state,
            dispatcher,
            sync_reply_tx: Some(sync_reply_tx),
            bar_factory: self.bar_factory.take(),
            cutouts: self.cutouts,
            bar_anchors: self.bar_anchors,
            popups: self.popups,
            active_modal: self.active_modal,
            extensions: self.extensions.take(),
            tooltips: self.tooltips,
            idle_daemon,
            launcher_panel_id: self.launcher_panel_id,
            outputs: initial_outputs.clone(),
            panels: BTreeMap::new(),
            latest_snapshot: initial_snapshot,
            last_slices: initial_slices,
            last_activity_snapshot: None,
            last_app_catalog: None,
            activity_pipewire_ready,
            activity_media_ready,
            activity_tray_ready,
            bar_hidden: false,
            held_repeat: None,
            hovered_panel_id: None,
            hovered_panel_surface: None,
            tooltip_source_panel_id: None,
            focused_keyboard_panel: None,
            focused_ime_panel: None,
            should_quit: false,
            session_quit_requested: false,
            #[cfg(test)]
            settings_socket_override: None,
            #[cfg(test)]
            settings_bin_override: None,
            #[cfg(test)]
            launched_desktop_apps: None,
        };

        // Mount registered global panels (e.g. StartMenu) and per-output status bars.
        for driver in self.global_panels.drain(..) {
            let panel_id = driver.spec().panel_id.clone();
            if let Err(err) = runtime.mount_panel(driver, None) {
                tracing::error!(
                    panel_id = %panel_id,
                    error = %err,
                    "failed to mount global shell panel; continuing with remaining surfaces"
                );
            }
        }
        runtime.reconcile_bar_outputs();

        // Arm initial ext-idle-notify-v1 timeout stages and process any events captured during the
        // initial roundtrip (e.g. initial state_snapshot or theme_changed) before entering the
        // steady-state loop.
        runtime.arm_idle_timers();
        runtime.sync_activity_snapshot_if_changed(true);
        runtime.sync_app_catalog_if_changed(true);
        runtime.process_wayland_events();
        runtime.commit_pending_frames();
        let _ = connection.flush();

        let wayland_source = WaylandSource::new(connection.clone(), event_queue);
        loop_handle
            .insert_source(
                wayland_source,
                |_, queue, rt: &mut HostRuntime<WaylandShellState>| {
                    let count = queue.dispatch_pending(&mut rt.wayland)?;
                    rt.process_wayland_events();
                    Ok(count)
                },
            )
            .map_err(|err| err.error)?;

        let action_conn = connection.clone();
        loop_handle
            .insert_source(
                action_rx,
                move |event, _, rt: &mut HostRuntime<WaylandShellState>| match event {
                    ChannelEvent::Msg(action) => {
                        let was_quit_requested = rt.session_quit_requested;
                        rt.handle_action(action);
                        if !was_quit_requested
                            && rt.session_quit_requested
                            && let Err(err) = action_conn.flush()
                        {
                            if is_would_block(&err) {
                                tracing::debug!(
                                    error = %err,
                                    "Wayland flush after quit_session returned WouldBlock; retrying on event loop"
                                );
                            } else {
                                tracing::info!(
                                    error = %err,
                                    "Wayland flush after quit_session saw closed socket; exiting shell"
                                );
                                rt.should_quit = true;
                            }
                        }
                    }
                    ChannelEvent::Closed => rt.should_quit = true,
                },
            )
            .map_err(|err| err.error)?;

        loop_handle
            .insert_source(
                snapshot_rx,
                |event, _, rt: &mut HostRuntime<WaylandShellState>| {
                    if let ChannelEvent::Msg(snapshot) = event {
                        rt.apply_service_snapshot(snapshot);
                    }
                },
            )
            .map_err(|err| err.error)?;

        let reply_conn = connection.clone();
        loop_handle
            .insert_source(
                sync_reply_rx,
                move |event, _, rt: &mut HostRuntime<WaylandShellState>| {
                    if let ChannelEvent::Msg(reply) = event {
                        rt.wayland.shell_reply(reply.seq, reply.ok, &reply.payload);
                        if let Err(err) = reply_conn.flush()
                            && !is_would_block(&err)
                        {
                            tracing::debug!(
                                error = %err,
                                "Wayland flush after deferred sync shell_reply failed"
                            );
                        }
                    }
                },
            )
            .map_err(|err| err.error)?;

        register_signal_source(&loop_handle, signal_watcher)?;

        run_event_loop(&mut event_loop, &mut runtime, || connection.flush())
    }
}

fn build_auto_modal_ctx(hub: &ServiceHub, args: serde_json::Value) -> ModalCtx {
    let snap = hub.snapshot();
    ModalCtx {
        monitor_name: snap
            .compositor
            .focused_output()
            .map(|o| o.name.clone())
            .unwrap_or_default(),
        monitor_width: DEFAULT_OUTPUT_WIDTH as u32,
        monitor_height: DEFAULT_OUTPUT_HEIGHT as u32,
        scale: 1.0,
        font_scale: 1.0,
        corner_radius: snap.theme.tokens.base_radius,
        reduce_motion: false,
        is_light: snap.theme.tokens.is_light,
        args,
        open_generation: 1,
    }
}

fn open_auto_modal_with_mgr(
    modal_id: &str,
    args: serde_json::Value,
    hub: &ServiceHub,
    active_modal: &ActiveModalState,
    mgr: &mut ExtensionManager,
) {
    let spec = mgr.modal_spec(modal_id).unwrap_or_default();
    let previous = active_modal.set(ActiveModal {
        ext_id: modal_id.to_owned(),
        args: args.clone(),
        monitor: None,
        spec,
    });
    let modal_ctx = build_auto_modal_ctx(hub, args.clone());
    if let Some(prev) = previous
        && prev.ext_id != modal_id
        && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            mgr.on_modal_close(&prev.ext_id, "replaced");
        }))
        .is_err()
    {
        tracing::error!(
            extension = %prev.ext_id,
            "isolated panic inside Luau extension on_modal_close(replaced)"
        );
    }
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = mgr.on_modal_open(modal_id, args, &modal_ctx);
    }))
    .is_err()
    {
        tracing::error!(
            extension = %modal_id,
            "isolated panic inside Luau extension on_modal_open"
        );
    }
}

fn open_auto_modal_deadlock_free(
    modal_id: &'static str,
    args: serde_json::Value,
    hub: &ServiceHub,
    active_modal: &ActiveModalState,
    extensions: Option<&Arc<Mutex<ExtensionManager>>>,
    dispatcher: &ShellDispatcher,
    is_still_active: impl Fn(&ServiceHub) -> bool + Send + 'static,
) {
    if active_modal.is_active(modal_id) {
        return;
    }

    if let Some(ext_arc) = extensions {
        match ext_arc.try_lock() {
            Ok(mut mgr) => {
                open_auto_modal_with_mgr(modal_id, args, hub, active_modal, &mut mgr);
                drop(mgr);
                dispatcher.dispatch(ShellAction::ShowPanel(LUAU_MODAL_SURFACE_ID.to_owned()));
                dispatcher.dispatch(ShellAction::RequestRedraw);
            }
            Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                let mut mgr = poisoned.into_inner();
                open_auto_modal_with_mgr(modal_id, args, hub, active_modal, &mut mgr);
                drop(mgr);
                dispatcher.dispatch(ShellAction::ShowPanel(LUAU_MODAL_SURFACE_ID.to_owned()));
                dispatcher.dispatch(ShellAction::RequestRedraw);
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                // Re-entrant trigger while a Luau turn already holds `ExtensionManager`'s mutex:
                // offload to the blocking pool so the outer turn releases the lock first.
                let hub_bg = hub.clone();
                let active_modal_bg = active_modal.clone();
                let ext_bg = Arc::clone(ext_arc);
                let dispatcher_bg = dispatcher.clone();
                drop(hub.spawn_blocking(move || {
                    if !is_still_active(&hub_bg) || active_modal_bg.is_active(modal_id) {
                        return;
                    }
                    let mut mgr = ext_bg
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if !is_still_active(&hub_bg) || active_modal_bg.is_active(modal_id) {
                        return;
                    }
                    open_auto_modal_with_mgr(modal_id, args, &hub_bg, &active_modal_bg, &mut mgr);
                    drop(mgr);
                    dispatcher_bg
                        .dispatch(ShellAction::ShowPanel(LUAU_MODAL_SURFACE_ID.to_owned()));
                    dispatcher_bg.dispatch(ShellAction::RequestRedraw);
                }));
            }
        }
    } else {
        let _ = active_modal.set(ActiveModal {
            ext_id: modal_id.to_owned(),
            args,
            monitor: None,
            spec: ModalSpec::default(),
        });
        dispatcher.dispatch(ShellAction::ShowPanel(LUAU_MODAL_SURFACE_ID.to_owned()));
        dispatcher.dispatch(ShellAction::RequestRedraw);
    }
}

fn close_auto_modal_with_mgr(
    modal_id: &str,
    reason: &str,
    active_modal: &ActiveModalState,
    mgr: &mut ExtensionManager,
) -> bool {
    if !active_modal.clear_if_ext(modal_id) {
        return false;
    }
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        mgr.on_modal_close(modal_id, reason);
    }))
    .is_err()
    {
        tracing::error!(
            extension = %modal_id,
            reason = reason,
            "isolated panic inside Luau extension on_modal_close"
        );
    }
    true
}

fn close_auto_modal_deadlock_free(
    modal_id: &'static str,
    reason: &'static str,
    hub: &ServiceHub,
    active_modal: &ActiveModalState,
    extensions: Option<&Arc<Mutex<ExtensionManager>>>,
    dispatcher: &ShellDispatcher,
    is_still_cleared: impl Fn(&ServiceHub) -> bool + Send + 'static,
) {
    if !active_modal.is_active(modal_id) {
        return;
    }

    if let Some(ext_arc) = extensions {
        match ext_arc.try_lock() {
            Ok(mut mgr) => {
                let closed = close_auto_modal_with_mgr(modal_id, reason, active_modal, &mut mgr);
                drop(mgr);
                if closed {
                    dispatcher.dispatch(ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned()));
                    dispatcher.dispatch(ShellAction::RequestRedraw);
                }
            }
            Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                let mut mgr = poisoned.into_inner();
                let closed = close_auto_modal_with_mgr(modal_id, reason, active_modal, &mut mgr);
                drop(mgr);
                if closed {
                    dispatcher.dispatch(ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned()));
                    dispatcher.dispatch(ShellAction::RequestRedraw);
                }
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                // Re-entrant cancellation from inside a Luau turn: defer `on_modal_close` to the
                // blocking pool so the current thread never self-deadlocks on `ExtensionManager`.
                let hub_bg = hub.clone();
                let active_modal_bg = active_modal.clone();
                let ext_bg = Arc::clone(ext_arc);
                let dispatcher_bg = dispatcher.clone();
                drop(hub.spawn_blocking(move || {
                    if !is_still_cleared(&hub_bg) {
                        return;
                    }
                    let mut mgr = ext_bg
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if !is_still_cleared(&hub_bg) {
                        return;
                    }
                    let closed =
                        close_auto_modal_with_mgr(modal_id, reason, &active_modal_bg, &mut mgr);
                    drop(mgr);
                    if closed {
                        dispatcher_bg
                            .dispatch(ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned()));
                        dispatcher_bg.dispatch(ShellAction::RequestRedraw);
                    }
                }));
            }
        }
    } else if active_modal.clear_if_ext(modal_id) {
        dispatcher.dispatch(ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned()));
        dispatcher.dispatch(ShellAction::RequestRedraw);
    }
}

fn is_would_block(err: &wayland_client::backend::WaylandError) -> bool {
    matches!(
        err,
        wayland_client::backend::WaylandError::Io(io_err)
            if io_err.kind() == std::io::ErrorKind::WouldBlock
    )
}

fn register_signal_source<T: HostTransport>(
    loop_handle: &LoopHandle<'_, HostRuntime<T>>,
    watcher: Arc<ShutdownSignalWatcher>,
) -> Result<(), ShellHostError> {
    let poll_fd = watcher.poll_fd().map_err(ShellHostError::Signal)?;
    loop_handle
        .insert_source(
            Generic::new(poll_fd, Interest::READ, Mode::Level),
            move |_, _, rt: &mut HostRuntime<T>| {
                let (signal, eof) = watcher.drain_signal_status();
                if let Some(signal) = signal {
                    tracing::info!(
                        signal = signal.as_str(),
                        "received POSIX shutdown signal; shutting down kylver-shell cleanly"
                    );
                    rt.should_quit = true;
                }
                if eof {
                    Ok(PostAction::Remove)
                } else {
                    Ok(PostAction::Continue)
                }
            },
        )
        .map_err(|err| ShellHostError::EventLoop(err.error))?;
    Ok(())
}

fn run_event_loop<T: HostTransport>(
    event_loop: &mut EventLoop<'_, HostRuntime<T>>,
    runtime: &mut HostRuntime<T>,
    mut flush_wayland: impl FnMut() -> Result<(), wayland_client::backend::WaylandError>,
) -> Result<(), ShellHostError> {
    sd_notify_ready("kylver-shell running");

    let mut loop_result = Ok(());
    while !runtime.should_quit {
        let timeout = runtime.next_timeout(Instant::now());
        if let Err(err) = event_loop.dispatch(timeout, runtime) {
            if runtime.session_quit_requested {
                tracing::info!(
                    error = %err,
                    "Wayland compositor disconnected after quit_session; shutting down shell cleanly"
                );
            } else {
                tracing::warn!(error = %err, "Wayland/calloop dispatch ended; shutting down shell");
                loop_result = Err(ShellHostError::EventLoop(err));
            }
            break;
        }

        if runtime.should_quit {
            break;
        }

        let now = Instant::now();
        runtime.tick_timers(now);
        runtime.process_wayland_events();
        runtime.commit_pending_frames();
        let _ = reap_exited_children();
        reap_host_children();

        if runtime.should_quit {
            break;
        }

        if let Err(err) = flush_wayland() {
            if is_would_block(&err) {
                tracing::debug!(
                    error = %err,
                    "Wayland flush returned WouldBlock; continuing event loop"
                );
                continue;
            }
            if runtime.session_quit_requested {
                tracing::info!(
                    error = %err,
                    "Wayland connection closed after quit_session; shutting down shell cleanly"
                );
            } else {
                tracing::warn!(error = %err, "Wayland connection closed; shutting down shell");
            }
            break;
        }
    }

    sd_notify_stopping();
    runtime.shutdown();
    let _ = flush_wayland();

    if runtime.should_quit || runtime.session_quit_requested {
        Ok(())
    } else {
        loop_result
    }
}

#[cfg(test)]
type LaunchedDesktopAppLog = Arc<Mutex<Vec<(String, u32, String, Vec<String>, bool)>>>;

struct DeferredShellReply {
    seq: u32,
    ok: bool,
    payload: String,
}

struct HostRuntime<T: HostTransport> {
    hub: ServiceHub,
    wayland: T,
    dispatcher: ShellDispatcher,
    sync_reply_tx: Option<Sender<DeferredShellReply>>,
    bar_factory: Option<BarDriverFactory>,
    cutouts: DisplayCutouts,
    bar_anchors: Arc<BarAnchorRegistry>,
    popups: Arc<Mutex<PopupCoordinator>>,
    active_modal: ActiveModalState,
    extensions: Option<Arc<Mutex<ExtensionManager>>>,
    tooltips: Arc<TooltipManager>,
    idle_daemon: IdleDaemon,
    launcher_panel_id: String,
    outputs: BTreeMap<u32, OutputInfo>,
    panels: BTreeMap<String, MountedPanel>,
    latest_snapshot: Arc<ShellSnapshot>,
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
    should_quit: bool,
    session_quit_requested: bool,
    #[cfg(test)]
    settings_socket_override: Option<PathBuf>,
    #[cfg(test)]
    settings_bin_override: Option<String>,
    #[cfg(test)]
    launched_desktop_apps: Option<LaunchedDesktopAppLog>,
}

/// Computes initial `(pipewire_ready, media_ready, tray_ready)` flags for gating the first
/// `sync_activity_snapshot` push to the compositor.
///
/// Compares slice revisions against [`SliceRevisions::initial`] (which starts at `1`, not `0`) so
/// live session services never push a premature empty snapshot before initial PipeWire, MPRIS2,
/// and SNI tray discovery completes.
fn initial_activity_service_readiness(
    live_session_services: bool,
    snapshot: &ShellSnapshot,
    slices: SliceRevisions,
) -> (bool, bool, bool) {
    let base = SliceRevisions::initial();
    let pipewire =
        !live_session_services || snapshot.pipewire.available || slices.pipewire > base.pipewire;
    let media = !live_session_services || snapshot.media.available || slices.media > base.media;
    let tray = !live_session_services || snapshot.tray.available || slices.tray > base.tray;
    (pipewire, media, tray)
}

/// Builds a normalized [`ActivitySnapshot`] from live PipeWire, MPRIS2, and StatusNotifierItem
/// snapshots for `kylver_shell_manager_v1.sync_activity_snapshot` (protocol v6).
#[must_use]
pub fn build_activity_snapshot(snapshot: &ShellSnapshot) -> ActivitySnapshot {
    let mut activity = ActivitySnapshot::default();

    for node in &snapshot.pipewire.nodes {
        if node.is_active_media_stream() {
            if let Some(pid) = node.sec_pid {
                activity.active_media_pids.push(pid);
            }
            if let Some(app) = node.app_name.as_deref() {
                activity.active_media_app_names.push(app.to_owned());
            }
        }
    }

    for stream in &snapshot.pipewire.streams {
        if stream.state.eq_ignore_ascii_case("running") {
            if let Some(pid) = stream.sec_pid {
                activity.active_media_pids.push(pid);
            }
            if let Some(app) = stream.app_name.as_deref() {
                activity.active_media_app_names.push(app.to_owned());
            }
        }
    }

    for player in &snapshot.media.players {
        if let Some(pid) = player.owner_pid {
            activity.dbus_service_pids.push(pid);
        }
        if player.playback_status == PlaybackStatus::Playing {
            if let Some(pid) = player.owner_pid {
                activity.active_media_pids.push(pid);
            }
            if let Some(entry) = player.desktop_entry.as_deref() {
                activity.active_media_app_names.push(entry.to_owned());
            }
            if !player.identity.trim().is_empty() {
                activity
                    .active_media_app_names
                    .push(player.identity.clone());
            }
            if let Some(key_base) = player.key.split('.').next()
                && !key_base.trim().is_empty()
            {
                activity.active_media_app_names.push(key_base.to_owned());
            }
        }
    }

    for item in &snapshot.tray.items {
        if let Some(pid) = item.owner_pid {
            activity.dbus_service_pids.push(pid);
        }
    }

    activity.normalize();
    activity
}

/// Extracts the executable basename from a parsed `.desktop` `Exec=` argv, skipping leading
/// `env` / `KEY=VALUE` wrapper tokens.
fn extract_exec_basename(exec_argv: &[String]) -> String {
    for tok in exec_argv {
        let trimmed = tok.trim();
        if trimmed.is_empty() {
            continue;
        }
        let base = Path::new(trimmed)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(trimmed);
        if base == "env" || trimmed.contains('=') {
            continue;
        }
        return base.to_owned();
    }
    exec_argv
        .first()
        .and_then(|tok| Path::new(tok).file_name().and_then(|s| s.to_str()))
        .unwrap_or_default()
        .to_owned()
}

/// Builds a deterministic sorted list of [`AppCatalogWireEntry`] items from the live
/// [`ShellSnapshot::launcher`] state (all installed desktop applications in `apps` and `menu_tree`,
/// incorporating Start Menu pins, recent command-history rank, resolved icon paths, and fallback
/// `exec_argv`) for `kylver_shell_manager_v1.sync_app_catalog_fd` (protocol v6).
#[must_use]
pub fn build_app_catalog(snapshot: &ShellSnapshot) -> Vec<AppCatalogWireEntry> {
    let launcher = &snapshot.launcher;

    // Build recency rank lookup from command-runner MRU history (highest rank = most recent).
    let history_entries = &launcher.command_history.entries;
    let history_len = history_entries.len();
    let mut recent_ranks: HashMap<String, u32> = HashMap::new();
    for (idx, hist) in history_entries.iter().enumerate() {
        let rank = u32::try_from(history_len.saturating_sub(idx)).unwrap_or(u32::MAX);
        let argv = parse_exec_argv(&hist.command);
        let base = extract_exec_basename(&argv).to_ascii_lowercase();
        if !base.is_empty() {
            recent_ranks
                .entry(base)
                .and_modify(|existing| *existing = (*existing).max(rank))
                .or_insert(rank);
        }
    }

    let mut entries = Vec::with_capacity(launcher.apps.len());
    let mut seen_ids: BTreeSet<String> = BTreeSet::new();

    for app in &launcher.apps {
        let desktop_id = app.desktop_id.trim();
        if desktop_id.is_empty() || !seen_ids.insert(desktop_id.to_owned()) {
            continue;
        }
        let exec_argv = parse_exec_argv(&app.exec);
        let exec_basename = extract_exec_basename(&exec_argv);
        let app_id = app
            .startup_wm_class
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(desktop_id)
            .to_owned();
        let pinned = launcher.pins.is_pinned(&app.id) || launcher.pins.is_pinned(desktop_id);
        let recent_rank = recent_ranks
            .get(&exec_basename.to_ascii_lowercase())
            .copied()
            .max(recent_ranks.get(&desktop_id.to_ascii_lowercase()).copied())
            .unwrap_or(0);

        entries.push(AppCatalogWireEntry {
            desktop_id: desktop_id.to_owned(),
            name: app.name.clone(),
            generic_name: app.generic_name.clone(),
            app_id,
            keywords: app.keywords.clone(),
            exec_basename,
            icon_name: app.icon_name.clone(),
            icon_path: app
                .icon_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            pinned,
            recent_rank,
            exec_argv,
            terminal: app.terminal,
        });
    }

    // Include any additional `MenuKind::App` entries present in `menu_tree` that were not already
    // collected from `launcher.apps`.
    for item_id in &launcher.menu_tree.order {
        let Some(item) = launcher.menu_tree.items.get(item_id) else {
            continue;
        };
        if item.kind != MenuKind::App {
            continue;
        }
        let desktop_id = if !item.app_id.trim().is_empty() {
            item.app_id.trim()
        } else {
            item.id
                .strip_prefix("apps.")
                .unwrap_or(item.id.as_str())
                .trim()
        };
        if desktop_id.is_empty() || !seen_ids.insert(desktop_id.to_owned()) {
            continue;
        }
        let (exec_argv, terminal) = match &item.action_kind {
            LauncherActionKind::LaunchApp { exec, terminal, .. } => {
                (parse_exec_argv(exec), *terminal)
            }
            _ => (Vec::new(), false),
        };
        let exec_basename = extract_exec_basename(&exec_argv);
        let pinned = launcher.pins.is_pinned(&item.id) || launcher.pins.is_pinned(desktop_id);
        let recent_rank = recent_ranks
            .get(&exec_basename.to_ascii_lowercase())
            .copied()
            .max(recent_ranks.get(&desktop_id.to_ascii_lowercase()).copied())
            .unwrap_or(0);

        entries.push(AppCatalogWireEntry {
            desktop_id: desktop_id.to_owned(),
            name: item.label.clone(),
            generic_name: item.description.clone(),
            app_id: desktop_id.to_owned(),
            keywords: item.aliases.clone(),
            exec_basename,
            icon_name: item.app_icon.clone(),
            icon_path: item
                .icon_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            pinned,
            recent_rank,
            exec_argv,
            terminal,
        });
    }

    entries.sort_by(|a, b| a.desktop_id.cmp(&b.desktop_id));
    entries
}

fn write_app_catalog_memfd(bytes: &[u8]) -> std::io::Result<(File, u32)> {
    let byte_size = u32::try_from(bytes.len()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "app catalog JSON exceeds u32 byte length",
        )
    })?;
    let owned_fd =
        memfd_create(c"kylver-app-catalog", MemfdFlags::CLOEXEC).map_err(std::io::Error::from)?;
    let mut file = File::from(owned_fd);
    file.write_all(bytes)?;
    file.seek(SeekFrom::Start(0))?;
    Ok((file, byte_size))
}

impl<T: HostTransport> HostRuntime<T> {
    const fn is_activity_snapshot_ready(&self) -> bool {
        self.activity_pipewire_ready && self.activity_media_ready && self.activity_tray_ready
    }

    fn sync_activity_snapshot_if_changed(&mut self, force: bool) {
        if !self.is_activity_snapshot_ready() {
            return;
        }
        let next = build_activity_snapshot(&self.latest_snapshot);
        if !force && self.last_activity_snapshot.as_ref() == Some(&next) {
            return;
        }
        if let Ok(json) = serde_json::to_string(&next) {
            let _ = self.wayland.sync_activity_snapshot(&json);
            self.last_activity_snapshot = Some(next);
        }
    }

    fn sync_app_catalog_if_changed(&mut self, force: bool) {
        let next = build_app_catalog(&self.latest_snapshot);
        if !force && self.last_app_catalog.as_ref() == Some(&next) {
            return;
        }
        let bytes = match serde_json::to_vec(&next) {
            Ok(b) => b,
            Err(err) => {
                tracing::warn!(error = %err, "failed to serialize app catalog for compositor sync");
                return;
            }
        };
        let (file, byte_size) = match write_app_catalog_memfd(&bytes) {
            Ok(pair) => pair,
            Err(err) => {
                tracing::warn!(error = %err, "failed to create memfd for sync_app_catalog_fd");
                return;
            }
        };
        if self.wayland.sync_app_catalog_fd(file.as_fd(), byte_size) {
            self.last_app_catalog = Some(next);
        }
    }

    fn handle_launch_desktop_app(&mut self, desktop_id: &str, target_workspace: u32) {
        let Some((resolved_id, program, args, terminal)) =
            resolve_desktop_app_launch(&self.latest_snapshot, desktop_id)
        else {
            tracing::warn!(
                %desktop_id,
                target_workspace,
                "cannot launch desktop app requested by compositor: no matching entry in launcher catalog"
            );
            return;
        };

        #[cfg(test)]
        if let Some(ref recorder) = self.launched_desktop_apps {
            recorder.lock().expect("launched_desktop_apps lock").push((
                resolved_id,
                target_workspace,
                program,
                args,
                terminal,
            ));
            return;
        }

        let comp = self.latest_snapshot.compositor.raw();
        let wayland_display =
            (!comp.wayland_display.is_empty()).then(|| comp.wayland_display.clone());
        let xwayland_display = comp.xwayland_display.clone();
        tracing::info!(
            desktop_id = %resolved_id,
            target_workspace,
            program = %program,
            terminal,
            "launching desktop app requested via kylver_shell_v1.launch_desktop_app"
        );
        self.hub.spawn_blocking(move || {
            if let Err(err) = spawn_desktop_app_scoped(
                &resolved_id,
                &program,
                &args,
                terminal,
                wayland_display.as_deref(),
                xwayland_display.as_deref(),
            ) {
                tracing::warn!(
                    desktop_id = %resolved_id,
                    program = %program,
                    error = %err,
                    "failed to launch desktop app from overview ghost card"
                );
            }
        });
    }

    fn arm_idle_timers(&mut self) {
        let mut sink = TransportTimerSink(&mut self.wayland);
        self.idle_daemon.arm_timers(&mut sink);
        self.idle_daemon.sync_to_service(self.hub.idle());
    }

    fn execute_idle_actions(&self, actions: &[IdleAction]) {
        if actions.is_empty() {
            return;
        }
        let mut cmd_sink = TransportCommandSink {
            wayland: &self.wayland,
            hub: &self.hub,
        };
        self.idle_daemon
            .execute_actions_async(actions, &self.hub, &mut cmd_sink);
    }

    fn clear_held_repeat_for_surface(&mut self, surface_key: &SurfaceKey) {
        if self
            .held_repeat
            .as_ref()
            .is_some_and(|held| &held.surface_key == surface_key)
        {
            self.held_repeat = None;
        }
    }

    fn recover_from_panel_panic(&mut self, panel_id: &str) {
        if panel_id == LUAU_PANEL_SURFACE_ID {
            let _ = self
                .popups
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .dismiss();
            if let Some(panel) = self.panels.get_mut(panel_id) {
                panel.in_flight_seq = None;
                let _ = guard_panel_call(panel_id, "set_visible(false)", || {
                    panel.driver.set_visible(false);
                });
                panel.wayland.set_input_region(Some(&[]));
                panel.last_input_region = Some(Vec::new());
                panel.wayland.set_visible(false);
                panel.last_visible = Some(false);
                panel.wayland.set_keyboard_interactivity(KeyboardMode::None);
                panel.last_keyboard_mode = Some(KeyboardMode::None);
            }
            self.refresh_bar_popout_owners();
        } else if panel_id == LUAU_MODAL_SURFACE_ID {
            let _ = self.active_modal.clear();
            if let Some(panel) = self.panels.get_mut(panel_id) {
                panel.in_flight_seq = None;
                let _ = guard_panel_call(panel_id, "set_visible(false)", || {
                    panel.driver.set_visible(false);
                });
                panel.wayland.set_input_region(Some(&[]));
                panel.last_input_region = Some(Vec::new());
                panel.wayland.set_visible(false);
                panel.last_visible = Some(false);
                panel.wayland.set_keyboard_interactivity(KeyboardMode::None);
                panel.last_keyboard_mode = Some(KeyboardMode::None);
            }
        } else if let Some(panel) = self.panels.get_mut(panel_id) {
            panel.in_flight_seq = None;
        }
    }

    fn resolve_primary_output_gid(&self) -> Option<u32> {
        let comp_outputs = self.latest_snapshot.compositor.outputs();
        if !comp_outputs.is_empty() {
            let matching_gid = |summary: &kylver_protocol::ipc::OutputSummary| {
                self.outputs
                    .values()
                    .find(|out| out.connector_name == summary.name)
                    .map(|out| out.global_name)
            };
            if let Some(gid) = comp_outputs
                .iter()
                .filter(|s| s.enabled && s.mirror_of.is_none() && s.x == 0 && s.y == 0)
                .find_map(matching_gid)
            {
                return Some(gid);
            }
            if let Some(gid) = comp_outputs
                .iter()
                .filter(|s| s.enabled && s.mirror_of.is_none())
                .find_map(matching_gid)
            {
                return Some(gid);
            }
            if let Some(gid) = comp_outputs
                .iter()
                .filter(|s| s.enabled)
                .find_map(matching_gid)
            {
                return Some(gid);
            }
            if let Some(gid) = comp_outputs.iter().find_map(matching_gid) {
                return Some(gid);
            }
        }
        self.outputs.keys().next().copied()
    }

    fn desired_bar_output_gids(&self) -> BTreeSet<u32> {
        let mut desired = BTreeSet::new();
        if self.outputs.is_empty() {
            return desired;
        }
        let bar_cfg = &self.latest_snapshot.config.bar;
        match bar_cfg.display_mode {
            BarDisplayMode::All => {
                desired.extend(self.outputs.keys().copied());
            }
            BarDisplayMode::Primary => {
                if let Some(primary) = self.resolve_primary_output_gid() {
                    desired.insert(primary);
                }
            }
            BarDisplayMode::Output => {
                let comp_outputs = self.latest_snapshot.compositor.outputs();
                let target = bar_cfg
                    .display_output
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .and_then(|connector| {
                        let available = match comp_outputs.iter().find(|s| s.name == connector) {
                            Some(summary) => summary.enabled && summary.mirror_of.is_none(),
                            None => true,
                        };
                        available.then(|| {
                            self.outputs
                                .values()
                                .find(|out| out.connector_name == connector)
                                .map(|out| out.global_name)
                        })?
                    })
                    .or_else(|| self.resolve_primary_output_gid());
                if let Some(gid) = target {
                    desired.insert(gid);
                }
            }
        }
        desired
    }

    fn unmount_bar_panel(&mut self, panel_id: &str) {
        let Some(panel) = self.panels.remove(panel_id) else {
            return;
        };
        if let Some(out) = &panel.output {
            self.bar_anchors.clear_monitor(&out.connector_name);
        }
        let mut dismissed_popup = false;
        if let Some(gid) = panel.output_global_name {
            self.bar_anchors.clear_monitor_global_id(gid);
            let mut popups = self
                .popups
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            dismissed_popup = popups.dismiss_for_monitor(gid).is_some();
            popups.clear_bar_targets_for_monitor(Some(gid));
        }

        let surface_key = panel.wayland.surface_key();
        self.clear_held_repeat_for_surface(&surface_key);
        if self.focused_keyboard_panel.as_deref() == Some(panel_id) {
            self.focused_keyboard_panel = None;
        }
        if self.focused_ime_panel.as_deref() == Some(panel_id) {
            self.focused_ime_panel = None;
        }
        let cleared_hover = self.hovered_panel_id.as_deref() == Some(panel_id);
        if cleared_hover {
            self.hovered_panel_id = None;
            self.hovered_panel_surface = None;
        }
        let tooltip_affected = cleared_hover
            || self.tooltip_source_panel_id.as_deref() == Some(panel_id)
            || panel.output_global_name.is_some_and(|gid| {
                self.tooltips
                    .pending_or_visible_request()
                    .is_some_and(|req| req.monitor_global_id == Some(gid) && !req.is_panel)
            });

        if panel.last_exclusive_zone.is_some() {
            panel.wayland.set_exclusive_zone(None);
        }
        if panel.last_visible != Some(false) {
            panel.wayland.set_visible(false);
        }
        self.wayland.unregister_surface(&surface_key);
        drop(panel.wayland);

        if tooltip_affected {
            self.dismiss_tooltip_at(Instant::now(), false);
        }
        if dismissed_popup {
            if self.panels.contains_key(LUAU_PANEL_SURFACE_ID) {
                self.set_panel_visibility(LUAU_PANEL_SURFACE_ID, false);
            } else {
                self.refresh_bar_popout_owners();
            }
        }
    }

    fn reconcile_bar_outputs(&mut self) {
        let desired_gids = self.desired_bar_output_gids();

        let to_unmount: Vec<String> = self
            .panels
            .iter()
            .filter_map(|(id, panel)| {
                if panel.driver.spec().role == PanelRole::Bar
                    && let Some(gid) = panel.output_global_name
                    && !desired_gids.contains(&gid)
                {
                    Some(id.clone())
                } else {
                    None
                }
            })
            .collect();
        for panel_id in to_unmount {
            self.unmount_bar_panel(&panel_id);
        }

        let outputs_to_mount: Vec<OutputInfo> = desired_gids
            .iter()
            .filter_map(|gid| self.outputs.get(gid).cloned())
            .collect();
        for output in outputs_to_mount {
            self.mount_bar_for_output(&output);
        }
    }

    fn mount_bar_for_output(&mut self, output: &OutputInfo) {
        let Some(factory) = &self.bar_factory else {
            return;
        };
        let already_mounted = self.panels.values().any(|p| {
            p.driver.spec().role == PanelRole::Bar
                && p.output_global_name == Some(output.global_name)
        });
        let panel_id = format!("bar:{}", output.connector_name);
        if already_mounted || self.panels.contains_key(&panel_id) {
            return;
        }
        let created = guard_panel_call(&panel_id, "bar_factory", || {
            factory(output, self.dispatcher.clone())
        });
        match created {
            Some(Ok(driver)) => {
                if let Err(err) = self.mount_panel(driver, Some(output.clone())) {
                    tracing::warn!(
                        panel_id = %panel_id,
                        error = %err,
                        "failed to mount status bar for output"
                    );
                }
            }
            Some(Err(err)) => {
                tracing::warn!(
                    output = %output.connector_name,
                    error = %err,
                    "bar factory failed to create panel driver"
                );
            }
            None => {}
        }
    }

    fn mount_panel(
        &mut self,
        mut driver: Box<dyn PanelDriver>,
        output: Option<OutputInfo>,
    ) -> Result<(), ShellHostError> {
        let spec = driver.spec().clone();
        let panel_id = spec.panel_id.clone();
        let output_gid = output.as_ref().map(|o| o.global_name);

        let wayland_panel =
            self.wayland
                .create_panel(panel_id.clone(), output_gid, spec.role, spec.layer)?;

        // Attach the initial double-buffered memfd ring before configuring geometry or visibility.
        let _ = driver.take_ring_reattach();
        wayland_panel.attach_ring(driver.ring_fd(), driver.ring_byte_size());

        let output_size = output.as_ref().map_or(
            (DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT),
            OutputInfo::logical_size,
        );
        let scale = output.as_ref().map_or(1.0, |o| o.scale);

        let floating = self.latest_snapshot.config.bar.floating;
        let rect = self.compute_panel_rect(&*driver, output.as_ref(), output_size, floating);
        driver.set_viewport((rect.width, rect.height), scale);

        let initial_visible = if spec.role == PanelRole::Bar && self.bar_hidden {
            false
        } else {
            driver.is_visible()
        };
        driver.set_visible(initial_visible);

        let ctx = self.build_context(
            &panel_id,
            output.clone(),
            (rect.width, rect.height),
            scale,
            initial_visible,
        );
        let _ = guard_panel_call(&panel_id, "on_context", || driver.on_context(&ctx));

        let mut mounted = MountedPanel {
            panel_id: panel_id.clone(),
            output_global_name: output_gid,
            output,
            logical_size: (rect.width, rect.height),
            scale,
            last_geometry: None,
            last_exclusive_zone: None,
            last_keyboard_mode: None,
            last_visible: None,
            last_input_region: None,
            last_frame_time: Instant::now(),
            in_flight_seq: None,
            wayland: wayland_panel,
            driver,
        };
        self.sync_panel_properties(&mut mounted, rect);
        if let Some(old) = self.panels.insert(panel_id, mounted) {
            let old_key = old.wayland.surface_key();
            self.clear_held_repeat_for_surface(&old_key);
            self.wayland.unregister_surface(&old_key);
            drop(old.wayland);
        }
        Ok(())
    }

    fn compute_panel_rect(
        &self,
        driver: &dyn PanelDriver,
        output: Option<&OutputInfo>,
        output_size: (f32, f32),
        floating: bool,
    ) -> LogicalRect {
        let panel_id = &driver.spec().panel_id;
        if panel_id == TOOLTIP_SURFACE_ID
            && let Some(active_rect) = self.tooltips.active_rect()
        {
            return active_rect;
        }
        let mut rect = guard_panel_call(panel_id, "desired_geometry", || {
            driver.desired_geometry(output_size, floating)
        })
        .unwrap_or(LogicalRect {
            x: 0.0,
            y: 0.0,
            width: output_size.0.max(1.0),
            height: 30.0,
        });
        if self.latest_snapshot.config.bar.display_cutouts_enabled
            && driver.spec().role == PanelRole::Bar
            && let Some(connector) = output.map(|o| o.connector_name.as_str())
        {
            let edge = driver
                .desired_exclusive_zone(false)
                .map(|(e, _)| e)
                .or_else(|| driver.spec().placement.bar_edge())
                .unwrap_or(self.latest_snapshot.config.bar.position);
            if edge.is_horizontal() {
                let old_h = rect.height;
                let new_h = self.cutouts.effective_bar_size(connector, edge, old_h);
                if new_h > old_h {
                    rect.height = new_h;
                    if edge == BarEdge::Bottom {
                        rect.y = (rect.y - (new_h - old_h)).max(0.0);
                    }
                }
            } else {
                let old_w = rect.width;
                let new_w = self.cutouts.effective_bar_size(connector, edge, old_w);
                if new_w > old_w {
                    rect.width = new_w;
                    if edge == BarEdge::Right {
                        rect.x = (rect.x - (new_w - old_w)).max(0.0);
                    }
                }
            }
        }
        rect
    }

    fn sync_panel_properties(&self, panel: &mut MountedPanel, rect: LogicalRect) {
        let geom = rect.to_protocol_geometry();
        if panel.last_geometry != Some(geom) {
            panel.wayland.set_geometry(geom.0, geom.1, geom.2, geom.3);
            panel.last_geometry = Some(geom);
        }

        let floating = self.latest_snapshot.config.bar.floating;
        let mut zone = guard_panel_call(&panel.panel_id, "desired_exclusive_zone", || {
            panel.driver.desired_exclusive_zone(floating)
        })
        .flatten();
        if self.latest_snapshot.config.bar.display_cutouts_enabled
            && let Some((edge, size)) = zone
            && let Some(connector) = panel.output.as_ref().map(|o| o.connector_name.as_str())
        {
            let raised = self
                .cutouts
                .effective_bar_size(connector, edge, size as f32)
                .ceil() as u32;
            zone = Some((edge, raised));
        }
        if panel.last_exclusive_zone != zone {
            panel.wayland.set_exclusive_zone(zone);
            panel.last_exclusive_zone = zone;
        }

        let visible = panel.driver.is_visible();
        let kb_mode = if visible {
            guard_panel_call(&panel.panel_id, "keyboard_mode", || {
                panel.driver.keyboard_mode()
            })
            .unwrap_or(KeyboardMode::None)
        } else {
            KeyboardMode::None
        };
        if panel.last_keyboard_mode != Some(kb_mode) {
            panel.wayland.set_keyboard_interactivity(kb_mode);
            panel.last_keyboard_mode = Some(kb_mode);
        }

        sync_panel_input_region(panel);

        if panel.last_visible != Some(visible) {
            panel.wayland.set_visible(visible);
            panel.last_visible = Some(visible);
        }
    }

    fn build_context(
        &self,
        panel_id: &str,
        output: Option<OutputInfo>,
        logical_size: (f32, f32),
        scale: f32,
        visible: bool,
    ) -> SurfaceContext {
        let mut ctx = SurfaceContext::new(
            panel_id.to_owned(),
            Arc::clone(&self.latest_snapshot),
            output,
            logical_size,
            scale,
            visible,
        );
        ctx.active_popout_owner = self.effective_active_popout_owner();
        ctx
    }

    fn effective_active_popout_owner(&self) -> Option<String> {
        self.popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_popout_owner()
            .map(str::to_owned)
            .or_else(|| {
                self.panels
                    .get(&self.launcher_panel_id)
                    .filter(|p| p.driver.is_visible())
                    .map(|_| self.launcher_panel_id.clone())
            })
    }

    fn apply_service_snapshot(&mut self, snapshot: Arc<ShellSnapshot>) {
        let prev_slices = self.last_slices;
        let config_changed = snapshot
            .slices
            .any_changed(&prev_slices, &[ServiceSlice::Config]);
        let compositor_changed = snapshot
            .slices
            .any_changed(&prev_slices, &[ServiceSlice::Compositor]);
        let theme_changed = snapshot
            .slices
            .any_changed(&prev_slices, &[ServiceSlice::Theme]);
        let idle_changed = snapshot
            .slices
            .any_changed(&prev_slices, &[ServiceSlice::Idle]);
        let power_changed = snapshot
            .slices
            .any_changed(&prev_slices, &[ServiceSlice::Power]);
        let notifications_changed = snapshot
            .slices
            .any_changed(&prev_slices, &[ServiceSlice::Notifications]);
        let pipewire_changed = snapshot.slices.pipewire != prev_slices.pipewire;
        let media_changed = snapshot.slices.media != prev_slices.media;
        let tray_changed = snapshot.slices.tray != prev_slices.tray;
        let launcher_changed = snapshot.slices.launcher != prev_slices.launcher;
        if pipewire_changed {
            self.activity_pipewire_ready = true;
        }
        if media_changed {
            self.activity_media_ready = true;
        }
        if tray_changed {
            self.activity_tray_ready = true;
        }
        let activity_changed = pipewire_changed || media_changed || tray_changed;
        self.last_slices = snapshot.slices;
        self.latest_snapshot = Arc::clone(&snapshot);

        if activity_changed {
            self.sync_activity_snapshot_if_changed(false);
        }
        if launcher_changed {
            self.sync_app_catalog_if_changed(false);
        }

        if theme_changed {
            self.tooltips
                .set_style_from_tokens(&self.latest_snapshot.theme.tokens);
            if let Some(req) = self.tooltips.visible_request() {
                self.apply_tooltip_command(TooltipCommand::Show(req));
            }
        }

        if config_changed || idle_changed || power_changed {
            let mut idle_actions = Vec::new();
            let mut needs_rearm = false;
            if config_changed {
                let mut timer_sink = TransportTimerSink(&mut self.wayland);
                idle_actions.extend(
                    self.idle_daemon
                        .on_config_changed(&snapshot.config.idle, &mut timer_sink),
                );
            }
            if idle_changed {
                let (actions, rearm) = self.idle_daemon.on_idle_snapshot(&snapshot.idle);
                idle_actions.extend(actions);
                needs_rearm |= rearm;
            }
            if power_changed {
                let (_, rearm) = self.idle_daemon.on_power_snapshot(&snapshot.power);
                needs_rearm |= rearm;
            }
            if needs_rearm {
                let mut timer_sink = TransportTimerSink(&mut self.wayland);
                self.idle_daemon.arm_timers(&mut timer_sink);
            }
            self.execute_idle_actions(&idle_actions);
            self.idle_daemon.sync_to_service(self.hub.idle());
        }

        if notifications_changed {
            let has_toasts = !self.latest_snapshot.notifications.active_toasts.is_empty();
            let toast_panels: Vec<String> = self
                .panels
                .iter()
                .filter(|(_, p)| p.driver.spec().role == PanelRole::Notification)
                .map(|(id, _)| id.clone())
                .collect();
            for id in toast_panels {
                self.set_panel_visibility(&id, has_toasts);
            }
        }

        if snapshot.slices.capture != prev_slices.capture
            && self.panels.contains_key(CAPTURE_HUD_SURFACE_ID)
        {
            let recording = snapshot.capture.status.recording;
            self.set_panel_visibility(CAPTURE_HUD_SURFACE_ID, recording);
        }

        if config_changed || compositor_changed {
            self.reconcile_bar_outputs();
        }

        let panel_ids: Vec<String> = self.panels.keys().cloned().collect();
        let floating = self.latest_snapshot.config.bar.floating;
        let popout_owner = self.effective_active_popout_owner();

        for id in panel_ids {
            let Some(panel) = self.panels.get(&id) else {
                continue;
            };
            let interested = snapshot
                .slices
                .any_changed(&prev_slices, panel.driver.interested_slices());
            if !interested && !config_changed {
                continue;
            }
            let output = panel.output.clone();
            let output_size = output.as_ref().map_or(
                (DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT),
                OutputInfo::logical_size,
            );
            let prev_logical_size = panel.logical_size;
            let scale = panel.scale;
            let visible = panel.driver.is_visible();

            let mut panicked = false;
            if interested || config_changed {
                let pre_ctx = SurfaceContext {
                    panel_id: id.clone(),
                    snapshot: Arc::clone(&self.latest_snapshot),
                    output: output.clone(),
                    logical_size: prev_logical_size,
                    scale,
                    visible,
                    active_popout_owner: popout_owner.clone(),
                };
                if let Some(panel) = self.panels.get_mut(&id)
                    && guard_panel_call(&id, "on_context", || panel.driver.on_context(&pre_ctx))
                        .is_none()
                {
                    panicked = true;
                }
            }
            if panicked {
                self.recover_from_panel_panic(&id);
                continue;
            }
            if (config_changed || theme_changed)
                && let Some(mut panel) = self.panels.remove(&id)
            {
                let rect = self.compute_panel_rect(
                    &*panel.driver,
                    panel.output.as_ref(),
                    output_size,
                    floating,
                );
                let next_size = (rect.width, rect.height);
                let mut resized_panicked = false;
                if panel.logical_size != next_size {
                    panel.logical_size = next_size;
                    let _ = guard_panel_call(&id, "set_viewport", || {
                        panel.driver.set_viewport(next_size, panel.scale);
                    });
                    let sized_ctx = SurfaceContext {
                        panel_id: id.clone(),
                        snapshot: Arc::clone(&self.latest_snapshot),
                        output: panel.output.clone(),
                        logical_size: next_size,
                        scale: panel.scale,
                        visible: panel.driver.is_visible(),
                        active_popout_owner: popout_owner.clone(),
                    };
                    if guard_panel_call(&id, "on_context", || panel.driver.on_context(&sized_ctx))
                        .is_none()
                    {
                        resized_panicked = true;
                    }
                }
                self.sync_panel_properties(&mut panel, rect);
                self.panels.insert(id.clone(), panel);
                if resized_panicked {
                    self.recover_from_panel_panic(&id);
                }
            }
        }
    }

    fn process_wayland_events(&mut self) {
        let events = self.wayland.drain_events();
        for event in events {
            match event {
                WaylandEvent::OutputChanged(change) => self.handle_output_change(change),
                WaylandEvent::StateSnapshot(snapshot) => {
                    let was_dpms_on = self.idle_daemon.lock_status().dpms_on;
                    let next_dpms_on = snapshot.dpms_on;
                    let _ = self
                        .idle_daemon
                        .sync_from_compositor_snapshot(snapshot.locked, next_dpms_on);
                    self.idle_daemon.sync_to_service(self.hub.idle());
                    self.hub.update_compositor_snapshot(*snapshot);
                    self.apply_service_snapshot(Arc::new(self.hub.snapshot()));
                    if was_dpms_on && !next_dpms_on {
                        self.hub.monitors().invalidate_cache(None);
                    } else if !was_dpms_on && next_dpms_on {
                        let _ = self.hub.monitors().request_refresh_if_stale();
                    }
                }
                WaylandEvent::ThemeChanged(toml_payload) => {
                    if let Err(err) = self.hub.apply_theme_toml(&toml_payload) {
                        tracing::warn!(error = %err, "failed to apply theme_changed payload");
                    }
                }
                WaylandEvent::LauncherCommand { action, route } => {
                    self.handle_launcher_command(&action, route.as_deref());
                }
                WaylandEvent::BarCommand { action } => {
                    self.handle_bar_command(&action);
                }
                WaylandEvent::ShellCommand {
                    seq,
                    target,
                    action,
                    args_json,
                } => {
                    self.handle_shell_command(seq, &target, &action, &args_json);
                }
                WaylandEvent::GpuReset => {
                    tracing::info!("received compositor gpu_reset; resyncing all panel atlases");
                    for panel in self.panels.values_mut() {
                        panel.in_flight_seq = None;
                        let id = panel.panel_id.clone();
                        let _ = guard_panel_call(&id, "on_gpu_reset", || {
                            panel.driver.on_gpu_reset();
                        });
                    }
                }
                WaylandEvent::CaptureCommand { action, args_json } => {
                    self.handle_capture_command(&action, &args_json);
                }
                WaylandEvent::CaptureEvent(ev) => {
                    self.hub.record_capture_event(ev);
                }
                WaylandEvent::DpmsChanged {
                    output_name,
                    powered,
                } => {
                    let _ = self.idle_daemon.on_dpms_changed(&output_name, powered);
                    self.idle_daemon.sync_to_service(self.hub.idle());
                    let trimmed = output_name.trim();
                    let target = (!trimmed.is_empty()).then_some(trimmed);
                    if !powered {
                        self.hub.monitors().invalidate_cache(target);
                    } else if let Some(connector) = target {
                        let _ = self
                            .hub
                            .monitors()
                            .request_connector_refresh_if_stale(connector);
                    } else {
                        let _ = self.hub.monitors().request_refresh_if_stale();
                    }
                }
                WaylandEvent::LockStateChanged { locked, secure } => {
                    let _ = self.idle_daemon.on_lock_state_changed(locked, secure);
                    self.idle_daemon.sync_to_service(self.hub.idle());
                }
                WaylandEvent::LaunchDesktopApp {
                    desktop_id,
                    target_workspace,
                } => {
                    self.handle_launch_desktop_app(&desktop_id, target_workspace);
                }
                WaylandEvent::IdleChanged { kind, idled } => {
                    let actions = self.idle_daemon.on_idle_notification(kind, idled);
                    self.execute_idle_actions(&actions);
                    self.idle_daemon.sync_to_service(self.hub.idle());
                }
                WaylandEvent::PanelConfigure {
                    panel_id,
                    width,
                    height,
                    scale_120,
                    output_name,
                } => {
                    self.handle_panel_configure(&panel_id, width, height, scale_120, &output_name);
                }
                WaylandEvent::PanelFrameDone {
                    panel_id,
                    slot_idx,
                    frame_seq,
                } => {
                    if let Some(panel) = self.panels.get_mut(&panel_id) {
                        if panel.in_flight_seq == Some(frame_seq) {
                            panel.in_flight_seq = None;
                        }
                        let _ = guard_panel_call(&panel_id, "on_frame_done", || {
                            panel.driver.on_frame_done(slot_idx, frame_seq);
                        });
                    }
                }
                WaylandEvent::PanelClosed { panel_id } => {
                    if panel_id == TOOLTIP_SURFACE_ID {
                        self.dismiss_tooltip_at(Instant::now(), false);
                        self.rebind_mounted_tooltip_unpinned();
                        continue;
                    }
                    if self.focused_keyboard_panel.as_deref() == Some(panel_id.as_str()) {
                        self.focused_keyboard_panel = None;
                    }
                    if self.focused_ime_panel.as_deref() == Some(panel_id.as_str()) {
                        self.focused_ime_panel = None;
                    }
                    let cleared_hover = self.hovered_panel_id.as_deref() == Some(panel_id.as_str());
                    if cleared_hover {
                        self.hovered_panel_id = None;
                        self.hovered_panel_surface = None;
                    }
                    let matched_tooltip_source =
                        self.tooltip_source_panel_id.as_deref() == Some(panel_id.as_str());
                    if let Some(panel) = self.panels.remove(&panel_id) {
                        let surface_key = panel.wayland.surface_key();
                        self.clear_held_repeat_for_surface(&surface_key);
                        self.wayland.unregister_surface(&surface_key);
                        drop(panel.wayland);
                    }
                    if cleared_hover || matched_tooltip_source {
                        self.dismiss_tooltip_at(Instant::now(), false);
                    }
                }
                WaylandEvent::PointerMove { surface_id, x, y } => {
                    self.handle_pointer_move_at(
                        SurfaceKey::Wayland(surface_id),
                        x,
                        y,
                        Instant::now(),
                    );
                }
                WaylandEvent::PointerLeave { surface_id } => {
                    self.handle_pointer_leave_at(SurfaceKey::Wayland(surface_id), Instant::now());
                }
                WaylandEvent::PointerButton {
                    surface_id,
                    x,
                    y,
                    button,
                    pressed,
                } => {
                    self.handle_pointer_button_at(
                        SurfaceKey::Wayland(surface_id),
                        x,
                        y,
                        button,
                        pressed,
                        Instant::now(),
                    );
                }
                WaylandEvent::PointerScroll {
                    surface_id,
                    x,
                    y,
                    dx,
                    dy,
                } => {
                    let key = SurfaceKey::Wayland(surface_id);
                    if let Some(panel_id) =
                        self.wayland.panel_id_for_surface(&key).map(str::to_owned)
                        && let Some(panel) = self.panels.get_mut(&panel_id)
                        && guard_panel_call(&panel_id, "on_pointer_scroll", || {
                            panel.driver.on_pointer_scroll(x, y, dx, dy);
                        })
                        .is_none()
                    {
                        self.recover_from_panel_panic(&panel_id);
                    }
                }
                WaylandEvent::KeyboardEnter { surface_id } => {
                    let key = SurfaceKey::Wayland(surface_id);
                    if let Some(panel_id) =
                        self.wayland.panel_id_for_surface(&key).map(str::to_owned)
                    {
                        self.focused_keyboard_panel = Some(panel_id.clone());
                        if let Some(panel) = self.panels.get_mut(&panel_id)
                            && guard_panel_call(&panel_id, "on_keyboard_enter", || {
                                panel.driver.on_keyboard_enter();
                            })
                            .is_none()
                        {
                            self.recover_from_panel_panic(&panel_id);
                        }
                    }
                }
                WaylandEvent::KeyboardLeave { surface_id } => {
                    let key = SurfaceKey::Wayland(surface_id);
                    self.clear_held_repeat_for_surface(&key);
                    if let Some(panel_id) =
                        self.wayland.panel_id_for_surface(&key).map(str::to_owned)
                    {
                        if self.focused_keyboard_panel.as_deref() == Some(panel_id.as_str()) {
                            self.focused_keyboard_panel = None;
                        }
                        if let Some(panel) = self.panels.get_mut(&panel_id)
                            && guard_panel_call(&panel_id, "on_keyboard_leave", || {
                                panel.driver.on_keyboard_leave();
                            })
                            .is_none()
                        {
                            self.recover_from_panel_panic(&panel_id);
                        }
                    }
                }
                WaylandEvent::KeyboardKey {
                    surface_id,
                    raw_keycode,
                    event,
                    pressed,
                    repeats,
                } => {
                    let key = SurfaceKey::Wayland(surface_id);
                    self.handle_keyboard_key(key, raw_keycode, event, pressed, repeats);
                }
                WaylandEvent::KeyboardModifiers {
                    surface_id,
                    mods,
                    mod_state,
                } => {
                    if let Some(sid) = surface_id {
                        let key = SurfaceKey::Wayland(sid);
                        if let Some(panel_id) =
                            self.wayland.panel_id_for_surface(&key).map(str::to_owned)
                            && let Some(panel) = self.panels.get_mut(&panel_id)
                            && guard_panel_call(&panel_id, "on_modifiers", || {
                                panel.driver.on_modifiers(mods, mod_state);
                            })
                            .is_none()
                        {
                            self.recover_from_panel_panic(&panel_id);
                        }
                    }
                }
                WaylandEvent::KeyboardRepeatInfo(KeyRepeatInfo { rate_hz, .. }) => {
                    if rate_hz <= 0 {
                        self.held_repeat = None;
                    }
                }
                WaylandEvent::ImeFocus {
                    surface_id,
                    entered,
                } => {
                    let key = SurfaceKey::Wayland(surface_id);
                    if let Some(panel_id) =
                        self.wayland.panel_id_for_surface(&key).map(str::to_owned)
                    {
                        if entered {
                            self.focused_ime_panel = Some(panel_id.clone());
                        } else if self.focused_ime_panel.as_deref() == Some(panel_id.as_str()) {
                            self.focused_ime_panel = None;
                        }
                        if let Some(panel) = self.panels.get_mut(&panel_id)
                            && guard_panel_call(&panel_id, "on_ime_focus", || {
                                panel.driver.on_ime_focus(entered);
                            })
                            .is_none()
                        {
                            self.recover_from_panel_panic(&panel_id);
                        } else if entered {
                            self.sync_focused_panel_text_input();
                        }
                    }
                }
                WaylandEvent::ImePreedit {
                    surface_id,
                    text,
                    cursor_begin,
                    cursor_end,
                } => {
                    let key = SurfaceKey::Wayland(surface_id);
                    if let Some(panel_id) =
                        self.wayland.panel_id_for_surface(&key).map(str::to_owned)
                        && let Some(panel) = self.panels.get_mut(&panel_id)
                        && guard_panel_call(&panel_id, "on_ime_preedit", || {
                            panel.driver.on_ime_preedit(text, cursor_begin, cursor_end);
                        })
                        .is_none()
                    {
                        self.recover_from_panel_panic(&panel_id);
                    }
                }
                WaylandEvent::ImeCommit { surface_id, text } => {
                    let key = SurfaceKey::Wayland(surface_id);
                    if let Some(panel_id) =
                        self.wayland.panel_id_for_surface(&key).map(str::to_owned)
                        && let Some(panel) = self.panels.get_mut(&panel_id)
                        && guard_panel_call(&panel_id, "on_ime_commit", || {
                            panel.driver.on_ime_commit(text);
                        })
                        .is_none()
                    {
                        self.recover_from_panel_panic(&panel_id);
                    }
                }
                WaylandEvent::ImeDeleteSurrounding {
                    surface_id,
                    before_length,
                    after_length,
                } => {
                    let key = SurfaceKey::Wayland(surface_id);
                    if let Some(panel_id) =
                        self.wayland.panel_id_for_surface(&key).map(str::to_owned)
                        && let Some(panel) = self.panels.get_mut(&panel_id)
                        && guard_panel_call(&panel_id, "on_ime_delete_surrounding", || {
                            panel
                                .driver
                                .on_ime_delete_surrounding(before_length, after_length);
                        })
                        .is_none()
                    {
                        self.recover_from_panel_panic(&panel_id);
                    }
                }
                WaylandEvent::Touch {
                    surface_id,
                    id,
                    phase,
                    x,
                    y,
                    time_ms,
                } => {
                    let key = SurfaceKey::Wayland(surface_id);
                    if let Some(panel_id) =
                        self.wayland.panel_id_for_surface(&key).map(str::to_owned)
                        && let Some(panel) = self.panels.get_mut(&panel_id)
                        && guard_panel_call(&panel_id, "on_touch", || {
                            panel.driver.on_touch(id, phase, x, y, time_ms);
                        })
                        .is_none()
                    {
                        self.recover_from_panel_panic(&panel_id);
                    }
                }
            }
        }
    }

    fn is_tooltip_hover_alive(&self) -> bool {
        let Some(source_id) = self.tooltip_source_panel_id.as_deref() else {
            return false;
        };
        self.hovered_panel_id.as_deref() == Some(source_id)
            && self
                .panels
                .get(source_id)
                .is_some_and(|panel| panel.driver.is_visible())
    }

    fn dismiss_tooltip_at(&mut self, now: Instant, preserve_warm: bool) {
        let cmd = self.tooltips.dismiss(now, preserve_warm);
        self.apply_tooltip_command(cmd);
    }

    fn rebind_tooltip_panel_output(
        &mut self,
        panel: &mut MountedPanel,
        target_gid: Option<u32>,
        target_output: Option<OutputInfo>,
    ) {
        let spec = panel.driver.spec().clone();
        match self.wayland.create_panel(
            TOOLTIP_SURFACE_ID.to_owned(),
            target_gid,
            spec.role,
            spec.layer,
        ) {
            Ok(new_wayland) => {
                let _ = panel.driver.take_ring_reattach();
                new_wayland.attach_ring(panel.driver.ring_fd(), panel.driver.ring_byte_size());
                let _ = guard_panel_call(TOOLTIP_SURFACE_ID, "on_gpu_reset", || {
                    panel.driver.on_gpu_reset();
                });
                let old_key = panel.wayland.surface_key();
                self.clear_held_repeat_for_surface(&old_key);
                self.wayland.unregister_surface(&old_key);
                let old_wayland = std::mem::replace(&mut panel.wayland, new_wayland);
                drop(old_wayland);
                panel.output_global_name = target_gid;
                panel.output = target_output;
                if let Some(out) = &panel.output {
                    panel.scale = out.scale;
                }
                panel.last_geometry = None;
                panel.last_exclusive_zone = None;
                panel.last_keyboard_mode = None;
                panel.last_visible = None;
                panel.in_flight_seq = None;
            }
            Err(err) => {
                tracing::warn!(
                    target_output_global = ?target_gid,
                    error = %err,
                    "failed to rebind bar-tooltip panel to target wl_output"
                );
                if let Some(out) = target_output {
                    panel.scale = out.scale;
                    panel.output = Some(out);
                } else {
                    panel.output = None;
                }
            }
        }
    }

    fn rebind_mounted_tooltip_unpinned(&mut self) {
        let Some(mut panel) = self.panels.remove(TOOLTIP_SURFACE_ID) else {
            return;
        };
        panel.driver.set_visible(false);
        self.rebind_tooltip_panel_output(&mut panel, None, None);
        panel.wayland.set_visible(false);
        panel.last_visible = Some(false);
        self.panels.insert(TOOLTIP_SURFACE_ID.to_owned(), panel);
    }

    fn handle_pointer_move_at(&mut self, key: SurfaceKey, x: f32, y: f32, now: Instant) {
        if let Some(panel_id) = self.wayland.panel_id_for_surface(&key).map(str::to_owned) {
            if panel_id != TOOLTIP_SURFACE_ID {
                self.hovered_panel_id = Some(panel_id.clone());
                self.hovered_panel_surface = Some(key);
                if let Some(req) = self.tooltips.pending_or_visible_request() {
                    if self.tooltip_source_panel_id.as_deref() == Some(panel_id.as_str()) {
                        self.tooltips.hover_heartbeat(&req.owner_id, now);
                    } else {
                        self.dismiss_tooltip_at(now, true);
                    }
                }
            }
            if let Some(panel) = self.panels.get_mut(&panel_id)
                && guard_panel_call(&panel_id, "on_pointer_move", || {
                    panel.driver.on_pointer_move(x, y);
                })
                .is_none()
            {
                self.recover_from_panel_panic(&panel_id);
            }
        }
    }

    fn handle_pointer_leave_at(&mut self, key: SurfaceKey, now: Instant) {
        let matched_panel_id = self.wayland.panel_id_for_surface(&key).map(str::to_owned);
        let is_tooltip_surface = matched_panel_id.as_deref() == Some(TOOLTIP_SURFACE_ID);
        let matches_hovered = self.hovered_panel_surface.as_ref() == Some(&key)
            || (matched_panel_id.is_some() && self.hovered_panel_id == matched_panel_id);
        let matches_tooltip_source =
            matched_panel_id.is_some() && self.tooltip_source_panel_id == matched_panel_id;
        if !is_tooltip_surface && matches_hovered {
            self.hovered_panel_id = None;
            self.hovered_panel_surface = None;
        }
        if !is_tooltip_surface && (matches_hovered || matches_tooltip_source) {
            self.dismiss_tooltip_at(now, true);
        }
        if let Some(panel_id) = matched_panel_id
            && let Some(panel) = self.panels.get_mut(&panel_id)
            && guard_panel_call(&panel_id, "on_pointer_leave", || {
                panel.driver.on_pointer_leave();
            })
            .is_none()
        {
            self.recover_from_panel_panic(&panel_id);
        }
    }

    fn handle_pointer_button_at(
        &mut self,
        key: SurfaceKey,
        x: f32,
        y: f32,
        button: PointerButton,
        pressed: bool,
        now: Instant,
    ) {
        if pressed {
            self.dismiss_tooltip_at(now, false);
        }
        if let Some(panel_id) = self.wayland.panel_id_for_surface(&key).map(str::to_owned)
            && let Some(panel) = self.panels.get_mut(&panel_id)
            && guard_panel_call(&panel_id, "on_pointer_button", || {
                panel.driver.on_pointer_button(x, y, button, pressed);
            })
            .is_none()
        {
            self.recover_from_panel_panic(&panel_id);
        }
    }

    fn handle_show_tooltip_at(&mut self, params: ShowTooltipParams, now: Instant) {
        let ShowTooltipParams {
            owner,
            text,
            anchor_rect,
            monitor_name,
            monitor_global_id,
            is_panel,
        } = params;
        let hovered_output = self
            .hovered_panel_id
            .as_deref()
            .and_then(|id| self.panels.get(id))
            .and_then(|p| p.output.clone());
        let lookup_monitor_name = monitor_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| hovered_output.as_ref().map(|o| o.connector_name.as_str()));
        let lookup_monitor_gid =
            monitor_global_id.or_else(|| hovered_output.as_ref().map(|o| o.global_name));
        let recorded_anchor = self
            .bar_anchors
            .get(lookup_monitor_name, lookup_monitor_gid, &owner)
            .or_else(|| self.bar_anchors.any_for_owner(&owner));

        let effective_gid = monitor_global_id
            .or_else(|| recorded_anchor.as_ref().and_then(|a| a.monitor_global_id));
        let effective_name = monitor_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                recorded_anchor
                    .as_ref()
                    .map(|a| a.monitor_name.as_str())
                    .filter(|s| !s.is_empty() && *s != "primary")
            });

        let resolved_output = effective_gid
            .and_then(|gid| self.outputs.get(&gid).cloned())
            .or_else(|| {
                effective_name.and_then(|name| {
                    self.outputs
                        .values()
                        .find(|o| o.connector_name == name)
                        .cloned()
                })
            })
            .or(hovered_output)
            .or_else(|| {
                self.latest_snapshot
                    .compositor
                    .focused_output()
                    .and_then(|focused| {
                        self.outputs
                            .values()
                            .find(|o| o.connector_name == focused.name)
                            .cloned()
                    })
            })
            .or_else(|| self.outputs.values().next().cloned());

        let monitor_size = resolved_output
            .as_ref()
            .map(OutputInfo::logical_size)
            .or_else(|| {
                self.latest_snapshot
                    .compositor
                    .focused_output()
                    .filter(|o| o.width > 0 && o.height > 0)
                    .map(|o| {
                        let scale = if o.scale_120 > 0 {
                            (o.scale_120 as f32) / 120.0
                        } else {
                            1.0
                        };
                        let (phys_w, phys_h) = if matches!(o.transform, 1 | 3) {
                            (o.height as f32, o.width as f32)
                        } else {
                            (o.width as f32, o.height as f32)
                        };
                        (phys_w / scale, phys_h / scale)
                    })
            })
            .unwrap_or((DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT));
        let resolved_gid = resolved_output
            .as_ref()
            .map(|o| o.global_name)
            .or(effective_gid);

        let bar_cfg = &self.latest_snapshot.config.bar;
        let bar_edge = bar_cfg.position;
        let floating_margins = bar_cfg
            .floating
            .then_some((bar_cfg.floating_margin_x, bar_cfg.floating_margin_y));
        let token_bar_thickness = (self.latest_snapshot.theme.tokens.space.bar_height
            * bar_cfg.bar_height_scale)
            .max(24.0);
        let mounted_bar = self.panels.values().find(|p| {
            p.driver.spec().role == PanelRole::Bar
                && (resolved_gid.is_none() || p.output_global_name == resolved_gid)
        });
        // Derive visible bar thickness without shadow-bleed inflation: prefer the bar's
        // non-floating exclusive zone (strictly visible bar thickness), then `SurfacePlacement::Bar`,
        // then theme token height, applying any active display cutout floor.
        let mut bar_thickness = mounted_bar
            .and_then(|p| {
                p.driver
                    .desired_exclusive_zone(false)
                    .map(|(_, px)| px as f32)
                    .or_else(|| match p.driver.spec().placement {
                        crate::surface::SurfacePlacement::Bar { thickness, .. } => Some(thickness),
                        _ => None,
                    })
            })
            .filter(|t| t.is_finite() && *t > 0.0)
            .unwrap_or(token_bar_thickness);
        if bar_cfg.display_cutouts_enabled
            && let Some(connector) = resolved_output
                .as_ref()
                .map(|o| o.connector_name.as_str())
                .or(effective_name)
        {
            bar_thickness = self
                .cutouts
                .effective_bar_size(connector, bar_edge, bar_thickness);
        }
        let section = recorded_anchor
            .as_ref()
            .map(|a| a.section)
            .or_else(|| {
                let default_layout;
                let effective_layout = match bar_cfg.layout.as_ref() {
                    Some(layout) => layout,
                    None => {
                        default_layout = BarLayoutConfig::default_bundled();
                        &default_layout
                    }
                };
                effective_layout.contains(&owner).map(|zone| match zone {
                    BarZone::Left => BarSection::Left,
                    BarZone::CenterBegin => BarSection::CenterBegin,
                    BarZone::Center => BarSection::Center,
                    BarZone::CenterEnd => BarSection::CenterEnd,
                    BarZone::Right => BarSection::Right,
                })
            })
            .unwrap_or(BarSection::Center);
        let resolved_anchor = anchor_rect
            .filter(|r| is_valid_anchor_rect(*r))
            .or_else(|| recorded_anchor.as_ref().map(|a| a.rect))
            .unwrap_or_else(|| {
                fallback_anchor_for_section(
                    section,
                    bar_edge,
                    bar_thickness,
                    floating_margins,
                    8.0,
                    monitor_size,
                )
            });

        let source_panel_id = self
            .hovered_panel_id
            .clone()
            .or_else(|| is_panel.then(|| LUAU_PANEL_SURFACE_ID.to_owned()))
            .or_else(|| {
                resolved_gid.and_then(|gid| {
                    self.panels
                        .iter()
                        .find(|(_, p)| {
                            p.driver.spec().role == PanelRole::Bar
                                && p.output_global_name == Some(gid)
                        })
                        .map(|(id, _)| id.clone())
                })
            })
            .or_else(|| {
                resolved_output
                    .as_ref()
                    .map(|o| format!("bar:{}", o.connector_name))
            });

        self.tooltips
            .set_style_from_tokens(&self.latest_snapshot.theme.tokens);

        let request = TooltipRequest {
            owner_id: owner,
            text,
            anchor_rect: resolved_anchor,
            bar_edge,
            is_panel,
            monitor_size,
            monitor_global_id: resolved_gid,
        };
        let cmd = self.tooltips.hover_enter(request, now);
        self.tooltip_source_panel_id = if self.tooltips.pending_or_visible_request().is_some() {
            source_panel_id
        } else {
            None
        };
        self.apply_tooltip_command(cmd);
    }

    fn handle_hide_tooltip_at(&mut self, owner: Option<String>, now: Instant) {
        let cmd = match owner {
            Some(owner_id) => self.tooltips.hover_leave(&owner_id, now),
            None => self.tooltips.dismiss(now, false),
        };
        self.apply_tooltip_command(cmd);
    }

    fn apply_tooltip_command(&mut self, cmd: TooltipCommand) {
        match cmd {
            TooltipCommand::Show(req) => {
                let rect = self.tooltips.active_rect().unwrap_or_else(|| {
                    let style = self.tooltips.tooltip_style();
                    let est = estimate_tooltip_size_with_style(&req.text, &style);
                    compute_request_tooltip_rect(&req, est, TOOLTIP_OFFSET_PX)
                });
                let target_output = req
                    .monitor_global_id
                    .and_then(|gid| self.outputs.get(&gid).cloned());
                let target_gid = target_output.as_ref().map(|o| o.global_name);
                if let Some(mut panel) = self.panels.remove(TOOLTIP_SURFACE_ID) {
                    if target_gid.is_some() && panel.output_global_name != target_gid {
                        self.rebind_tooltip_panel_output(&mut panel, target_gid, target_output);
                    } else if let Some(out) = target_output {
                        panel.scale = out.scale;
                        panel.output = Some(out);
                    }
                    if !panel.driver.is_visible() {
                        panel.in_flight_seq = None;
                    }
                    let next_size = (rect.width.max(1.0), rect.height.max(1.0));
                    panel.logical_size = next_size;
                    let _ = guard_panel_call(TOOLTIP_SURFACE_ID, "set_viewport", || {
                        panel.driver.set_viewport(next_size, panel.scale);
                    });
                    panel.driver.set_visible(true);
                    let ctx = self.build_context(
                        TOOLTIP_SURFACE_ID,
                        panel.output.clone(),
                        panel.logical_size,
                        panel.scale,
                        true,
                    );
                    let panicked = guard_panel_call(TOOLTIP_SURFACE_ID, "on_context", || {
                        panel.driver.on_context(&ctx);
                    })
                    .is_none();
                    self.sync_panel_properties(&mut panel, rect);
                    self.panels.insert(TOOLTIP_SURFACE_ID.to_owned(), panel);
                    if panicked {
                        self.recover_from_panel_panic(TOOLTIP_SURFACE_ID);
                    }
                }
            }
            TooltipCommand::Hide => {
                self.tooltip_source_panel_id = None;
                self.set_panel_visibility(TOOLTIP_SURFACE_ID, false);
            }
            TooltipCommand::ScheduleTick(_) | TooltipCommand::Noop => {
                if self.tooltips.pending_or_visible_request().is_none() {
                    self.tooltip_source_panel_id = None;
                }
            }
        }
    }

    fn dismiss_overlays_for_modal(&mut self) {
        let _ = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .dismiss();
        if self.panels.contains_key(LUAU_PANEL_SURFACE_ID) {
            self.set_panel_visibility(LUAU_PANEL_SURFACE_ID, false);
        } else {
            self.refresh_bar_popout_owners();
        }
        let launcher_id = self.launcher_panel_id.clone();
        if self
            .panels
            .get(&launcher_id)
            .is_some_and(|p| p.driver.is_visible())
        {
            self.handle_launcher_command("close", None);
        }
        self.dismiss_tooltip_at(Instant::now(), false);
    }

    fn confirm_power_actions_enabled(&self) -> bool {
        let ext_cfg = &self.latest_snapshot.config.extensions;
        for ext_id in ["kylver.menu-dialog", "kylver.power"] {
            if let Some(enabled) = ext_cfg
                .extension_settings_json(ext_id)
                .get("confirm_power_actions")
                .and_then(serde_json::Value::as_bool)
            {
                return enabled;
            }
        }
        self.latest_snapshot.config.launcher.confirm_power_actions
    }

    fn confirm_countdown_secs(&self) -> u64 {
        let ext_cfg = &self.latest_snapshot.config.extensions;
        for ext_id in ["kylver.menu-dialog", "kylver.power"] {
            let settings = ext_cfg.extension_settings_json(ext_id);
            for key in ["confirm_countdown_secs", "countdown_secs"] {
                if let Some(secs) = settings.get(key).and_then(serde_json::Value::as_u64) {
                    return secs.min(MAX_SESSION_CONFIRM_COUNTDOWN_SECS);
                }
            }
        }
        DEFAULT_SESSION_CONFIRM_COUNTDOWN_SECS
    }

    fn handle_keyboard_key(
        &mut self,
        surface_key: SurfaceKey,
        raw_keycode: u32,
        event: KeyEvent,
        pressed: bool,
        repeats: bool,
    ) {
        if pressed {
            let repeat_info = self.wayland.repeat_info();
            if repeats && repeat_info.rate_hz > 0 {
                let delay = Duration::from_millis(repeat_info.delay_ms.max(1) as u64);
                self.held_repeat = Some(HeldRepeatKey {
                    surface_key: surface_key.clone(),
                    raw_keycode,
                    event: event.clone(),
                    next_fire: Instant::now() + delay,
                });
            } else {
                self.held_repeat = None;
            }
        } else if self
            .held_repeat
            .as_ref()
            .is_some_and(|held| held.raw_keycode == raw_keycode)
        {
            self.held_repeat = None;
        }

        if let Some(panel_id) = self
            .wayland
            .panel_id_for_surface(&surface_key)
            .map(str::to_owned)
            && let Some(panel) = self.panels.get_mut(&panel_id)
            && guard_panel_call(&panel_id, "on_key", || {
                let _ = panel.driver.on_key(event, pressed, false, &self.dispatcher);
            })
            .is_none()
        {
            self.recover_from_panel_panic(&panel_id);
        }
    }

    fn handle_output_change(&mut self, change: OutputChangeEvent) {
        match change {
            OutputChangeEvent::Added(info) => {
                self.outputs.insert(info.global_name, info);
                self.reconcile_bar_outputs();
            }
            OutputChangeEvent::Updated(info) => {
                let gid = info.global_name;
                self.outputs.insert(gid, info.clone());
                let affected: Vec<String> = self
                    .panels
                    .iter()
                    .filter(|(_, p)| p.output_global_name == Some(gid))
                    .map(|(id, _)| id.clone())
                    .collect();
                let floating = self.latest_snapshot.config.bar.floating;
                for id in affected {
                    if let Some(mut panel) = self.panels.remove(&id) {
                        panel.output = Some(info.clone());
                        panel.scale = info.scale;
                        let rect = self.compute_panel_rect(
                            &*panel.driver,
                            panel.output.as_ref(),
                            info.logical_size(),
                            floating,
                        );
                        panel.logical_size = (rect.width, rect.height);
                        let _ = guard_panel_call(&id, "set_viewport", || {
                            panel.driver.set_viewport(panel.logical_size, panel.scale);
                        });
                        let ctx = self.build_context(
                            &id,
                            panel.output.clone(),
                            panel.logical_size,
                            panel.scale,
                            panel.driver.is_visible(),
                        );
                        let _ = guard_panel_call(&id, "on_context", || {
                            panel.driver.on_context(&ctx);
                        });
                        self.sync_panel_properties(&mut panel, rect);
                        self.panels.insert(id, panel);
                    }
                }
                self.reconcile_bar_outputs();
            }
            OutputChangeEvent::Removed {
                global_name,
                connector_name,
            } => {
                self.outputs.remove(&global_name);
                self.bar_anchors.clear_monitor(&connector_name);
                self.bar_anchors.clear_monitor_global_id(global_name);
                let dismissed_popup = {
                    let mut popups = self
                        .popups
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let dismissed = popups.dismiss_for_monitor(global_name).is_some();
                    popups.clear_bar_targets_for_monitor(Some(global_name));
                    dismissed
                };

                let doomed: Vec<String> = self
                    .panels
                    .iter()
                    .filter(|(id, p)| {
                        id.as_str() != TOOLTIP_SURFACE_ID
                            && p.output_global_name == Some(global_name)
                    })
                    .map(|(id, _)| id.clone())
                    .collect();
                let tooltip_affected = self
                    .tooltips
                    .pending_or_visible_request()
                    .is_some_and(|req| req.monitor_global_id == Some(global_name))
                    || self
                        .tooltip_source_panel_id
                        .as_deref()
                        .is_some_and(|src| doomed.iter().any(|id| id == src));
                let tooltip_pinned_to_removed = self
                    .panels
                    .get(TOOLTIP_SURFACE_ID)
                    .is_some_and(|p| p.output_global_name == Some(global_name));

                if tooltip_affected {
                    self.dismiss_tooltip_at(Instant::now(), false);
                }
                if tooltip_pinned_to_removed {
                    self.rebind_mounted_tooltip_unpinned();
                } else if let Some(tooltip_panel) = self.panels.get_mut(TOOLTIP_SURFACE_ID)
                    && tooltip_panel
                        .output
                        .as_ref()
                        .is_some_and(|o| o.global_name == global_name)
                {
                    tooltip_panel.output = None;
                }

                for id in doomed {
                    if self.hovered_panel_id.as_deref() == Some(id.as_str()) {
                        self.hovered_panel_id = None;
                        self.hovered_panel_surface = None;
                    }
                    if self.focused_keyboard_panel.as_deref() == Some(id.as_str()) {
                        self.focused_keyboard_panel = None;
                    }
                    if self.focused_ime_panel.as_deref() == Some(id.as_str()) {
                        self.focused_ime_panel = None;
                    }
                    if let Some(panel) = self.panels.remove(&id) {
                        let surface_key = panel.wayland.surface_key();
                        self.clear_held_repeat_for_surface(&surface_key);
                        if panel.last_exclusive_zone.is_some() {
                            panel.wayland.set_exclusive_zone(None);
                        }
                        self.wayland.unregister_surface(&surface_key);
                        drop(panel.wayland);
                    }
                }
                if dismissed_popup {
                    if self.panels.contains_key(LUAU_PANEL_SURFACE_ID) {
                        self.set_panel_visibility(LUAU_PANEL_SURFACE_ID, false);
                    } else {
                        self.refresh_bar_popout_owners();
                    }
                }
                self.reconcile_bar_outputs();
            }
        }
    }

    fn handle_panel_configure(
        &mut self,
        panel_id: &str,
        width: u32,
        height: u32,
        scale_120: u32,
        output_name: &str,
    ) {
        let Some(mut panel) = self.panels.remove(panel_id) else {
            return;
        };
        let scale = if scale_120 > 0 {
            (scale_120 as f32) / 120.0
        } else {
            panel.scale
        };
        let out_w = if width > 0 {
            width as f32
        } else {
            DEFAULT_OUTPUT_WIDTH
        };
        let out_h = if height > 0 {
            height as f32
        } else {
            DEFAULT_OUTPUT_HEIGHT
        };

        let existing_gid = panel.output_global_name.unwrap_or(0);
        let refresh_mhz = panel.output.as_ref().map_or(0, |o| o.refresh_mhz);
        let updated_output = OutputInfo::new(
            existing_gid,
            if output_name.is_empty() {
                panel
                    .output
                    .as_ref()
                    .map_or_else(String::new, |o| o.connector_name.clone())
            } else {
                output_name.to_owned()
            },
            out_w,
            out_h,
            scale,
            refresh_mhz,
        );
        panel.output = Some(updated_output);
        panel.scale = scale;

        let floating = self.latest_snapshot.config.bar.floating;
        let rect = self.compute_panel_rect(
            &*panel.driver,
            panel.output.as_ref(),
            (out_w, out_h),
            floating,
        );
        panel.logical_size = (rect.width, rect.height);
        let _ = guard_panel_call(panel_id, "set_viewport", || {
            panel.driver.set_viewport(panel.logical_size, panel.scale);
        });
        let ctx = self.build_context(
            panel_id,
            panel.output.clone(),
            panel.logical_size,
            panel.scale,
            panel.driver.is_visible(),
        );
        let _ = guard_panel_call(panel_id, "on_context", || {
            panel.driver.on_context(&ctx);
        });
        self.sync_panel_properties(&mut panel, rect);
        self.panels.insert(panel_id.to_owned(), panel);
    }

    fn handle_action(&mut self, action: ShellAction) {
        match action {
            ShellAction::SwitchWorkspace(id) => self.wayland.switch_workspace(id),
            ShellAction::CycleLayout => self.wayland.cycle_layout(),
            ShellAction::SetLayout(layout_id) => self.wayland.set_layout(&layout_id),
            ShellAction::FocusWindow(id) => self.wayland.focus_window(id),
            ShellAction::CloseWindow(id) => self.wayland.close_window(id),
            ShellAction::ToggleFloat(id) => self.wayland.toggle_float(id),
            ShellAction::ReloadTheme => {
                let _ = self.hub.reload_theme();
                self.wayland.reload_theme();
            }
            ShellAction::ShowPanel(id) => self.request_action_panel_visibility(&id, true),
            ShellAction::HidePanel(id) => self.set_panel_visibility(&id, false),
            ShellAction::TogglePanel(id) => {
                let currently_visible = self
                    .panels
                    .get(&id)
                    .is_some_and(|panel| panel.driver.is_visible());
                self.request_action_panel_visibility(&id, !currently_visible);
            }
            ShellAction::ToggleLauncher(route) => {
                self.handle_launcher_command("toggle", route.as_deref());
            }
            ShellAction::ShowLauncher(route) => {
                self.handle_launcher_command("show", route.as_deref());
            }
            ShellAction::HideLauncher => {
                self.handle_launcher_command("close", None);
            }
            ShellAction::SetPanelVisibility { id, visible } => {
                self.request_action_panel_visibility(&id, visible);
            }
            ShellAction::SetKeyboardMode { id, mode } => {
                if let Some(panel) = self.panels.get_mut(&id) {
                    panel.wayland.set_keyboard_interactivity(mode);
                    panel.last_keyboard_mode = Some(mode);
                }
            }
            ShellAction::LaunchApp {
                program,
                args,
                terminal,
            } => {
                let comp = self.latest_snapshot.compositor.raw();
                let wayland_display =
                    (!comp.wayland_display.is_empty()).then(|| comp.wayland_display.clone());
                let xwayland_display = comp.xwayland_display.clone();
                self.hub.spawn_blocking(move || {
                    if let Err(err) = spawn_detached_app(
                        &program,
                        &args,
                        terminal,
                        wayland_display.as_deref(),
                        xwayland_display.as_deref(),
                    ) {
                        tracing::warn!(program = %program, error = %err, "failed to launch app");
                    }
                });
            }
            ShellAction::OpenFile(path) => {
                let comp = self.latest_snapshot.compositor.raw();
                let wayland_display =
                    (!comp.wayland_display.is_empty()).then(|| comp.wayland_display.clone());
                let xwayland_display = comp.xwayland_display.clone();
                self.hub.spawn_blocking(move || {
                    let path_buf = PathBuf::from(&path);
                    if let Err(err) = open_recent_file_with_env(
                        &path_buf,
                        None,
                        wayland_display.as_deref(),
                        xwayland_display.as_deref(),
                    ) {
                        tracing::warn!(path = %path, error = %err, "failed to open file");
                    }
                });
            }
            ShellAction::PinItem(id) => {
                if let Err(err) = self.hub.pin_item(&id) {
                    tracing::warn!(item_id = %id, error = %err, "failed to pin launcher item");
                }
            }
            ShellAction::UnpinItem(id) => {
                if let Err(err) = self.hub.unpin_item(&id) {
                    tracing::warn!(item_id = %id, error = %err, "failed to unpin launcher item");
                }
            }
            ShellAction::ApplyThemePreset(preset) => match self.hub.apply_theme_preset(&preset) {
                Ok(_) => {
                    self.wayland.reload_theme();
                }
                Err(err) => {
                    tracing::warn!(preset = %preset, error = %err, "failed to apply theme preset");
                }
            },
            ShellAction::OpenModal { modal_id, args } => {
                if self.panels.contains_key(LUAU_MODAL_SURFACE_ID) {
                    self.dismiss_overlays_for_modal();
                    let args_json = if args.is_null() {
                        "{}".to_owned()
                    } else {
                        args.to_string()
                    };
                    let cmd_args = vec![modal_id.clone(), args_json];
                    let (queued_tx, queued_rx) = std::sync::mpsc::channel();
                    let local_dispatcher = ShellDispatcher::from_mpsc(queued_tx);
                    let open_result = self.panels.get_mut(LUAU_MODAL_SURFACE_ID).map(|panel| {
                        guard_panel_call(LUAU_MODAL_SURFACE_ID, "on_command(open)", || {
                            panel
                                .driver
                                .on_command("open", &cmd_args, &local_dispatcher)
                        })
                    });
                    drop(local_dispatcher);
                    match open_result {
                        Some(Some(Ok(val))) => {
                            while let Ok(queued_action) = queued_rx.try_recv() {
                                self.handle_action(queued_action);
                            }
                            let should_show =
                                val.get("visible").and_then(serde_json::Value::as_bool)
                                    != Some(false);
                            if should_show
                                && !self
                                    .panels
                                    .get(LUAU_MODAL_SURFACE_ID)
                                    .is_some_and(|p| p.driver.is_visible())
                            {
                                self.set_panel_visibility(LUAU_MODAL_SURFACE_ID, true);
                            }
                        }
                        Some(Some(Err(err))) => {
                            tracing::warn!(
                                modal_id = %modal_id,
                                error = %err,
                                "failed to open Luau modal"
                            );
                        }
                        Some(None) => {
                            self.recover_from_panel_panic(LUAU_MODAL_SURFACE_ID);
                        }
                        None => {}
                    }
                } else {
                    tracing::warn!(
                        modal_id = %modal_id,
                        "cannot open Luau modal: luau-modal surface is not mounted"
                    );
                }
            }
            ShellAction::OpenSettings(page) => {
                let page = page.map(|p| p.trim().to_owned()).filter(|p| !p.is_empty());
                #[cfg(test)]
                let socket_path = self
                    .settings_socket_override
                    .clone()
                    .unwrap_or_else(settings_socket_path);
                #[cfg(not(test))]
                let socket_path = settings_socket_path();
                #[cfg(test)]
                let bin = self
                    .settings_bin_override
                    .clone()
                    .unwrap_or_else(resolve_settings_binary);
                #[cfg(not(test))]
                let bin = resolve_settings_binary();

                let comp = self.latest_snapshot.compositor.raw();
                let wayland_display =
                    (!comp.wayland_display.is_empty()).then(|| comp.wayland_display.clone());
                let xwayland_display = comp.xwayland_display.clone();
                drop(self.hub.spawn_blocking(move || {
                    if try_focus_running_settings(&socket_path, page.as_deref()) {
                        return;
                    }
                    let args: Vec<String> = page.into_iter().collect();
                    if let Err(err) = spawn_detached_app(
                        &bin,
                        &args,
                        false,
                        wayland_display.as_deref(),
                        xwayland_display.as_deref(),
                    ) {
                        tracing::warn!(
                            program = %bin,
                            error = %err,
                            "failed to launch kylver-settings"
                        );
                    }
                }));
            }
            ShellAction::DismissPopout => {
                let _ = self
                    .popups
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .dismiss();
                self.set_panel_visibility(LUAU_PANEL_SURFACE_ID, false);
                self.refresh_bar_popout_owners();
            }
            ShellAction::ShowTooltip {
                owner,
                text,
                anchor_rect,
                monitor_name,
                monitor_global_id,
                is_panel,
            } => {
                self.handle_show_tooltip_at(
                    ShowTooltipParams {
                        owner,
                        text,
                        anchor_rect,
                        monitor_name,
                        monitor_global_id,
                        is_panel,
                    },
                    Instant::now(),
                );
            }
            ShellAction::HideTooltip { owner } => {
                self.handle_hide_tooltip_at(owner, Instant::now());
            }
            ShellAction::OpenCaptureOverlay(mode) => {
                let args_json = mode
                    .map(|m| serde_json::json!({ "mode": m }).to_string())
                    .unwrap_or_else(|| "{}".to_owned());
                self.handle_capture_command("overlay", &args_json);
            }
            ShellAction::CloseCaptureOverlay => {
                self.handle_capture_command("close-overlay", "{}");
            }
            ShellAction::CaptureRequest { action, args_json } => {
                self.wayland.capture_request(&action, &args_json);
            }
            ShellAction::SetNightLight {
                enabled,
                temperature_k,
                mode,
            } => {
                let _ = self.wayland.set_night_light(enabled, temperature_k, &mode);
            }
            ShellAction::SetDpms { mode, output_name } => {
                let _ = self.wayland.set_dpms(mode, output_name.as_deref());
            }
            ShellAction::RequestLock => {
                let _ = self.wayland.request_lock();
            }
            ShellAction::SwitchKeyboardLayout(delta) => {
                let _ = self.wayland.switch_keyboard_layout(delta);
            }
            ShellAction::SetKeyboardLayoutIndex(index) => {
                let _ = self.wayland.set_keyboard_layout_index(index);
            }
            ShellAction::RequestSessionAction {
                action,
                skip_confirm,
            } => {
                if action == SessionPowerAction::Lock {
                    self.handle_action(ShellAction::RequestLock);
                    return;
                }
                if skip_confirm || !self.confirm_power_actions_enabled() {
                    self.handle_action(ShellAction::ExecuteSessionAction(action));
                    return;
                }
                self.dismiss_overlays_for_modal();
                let countdown_secs = self.confirm_countdown_secs();
                let args = serde_json::json!({
                    "mode": "confirm",
                    "session_action": action.as_str(),
                    "countdown_secs": countdown_secs,
                });
                self.handle_action(ShellAction::OpenModal {
                    modal_id: MENU_CONFIRM_MODAL_ID.to_owned(),
                    args,
                });
            }
            ShellAction::ExecuteSessionAction(action) => match action {
                SessionPowerAction::Lock => {
                    let _ = self.wayland.request_lock();
                }
                SessionPowerAction::Logout => {
                    self.handle_action(ShellAction::QuitSession);
                }
                SessionPowerAction::Suspend
                | SessionPowerAction::Reboot
                | SessionPowerAction::Shutdown => {
                    let hub = self.hub.clone();
                    let power = hub.power().clone();
                    drop(hub.runtime_handle().spawn(async move {
                        if let Err(err) = power.execute_session_action(action).await {
                            tracing::warn!(
                                action = action.as_str(),
                                error = %err,
                                "failed to execute session power action via logind"
                            );
                            let action_label = match action {
                                SessionPowerAction::Suspend => "Suspend",
                                SessionPowerAction::Reboot => "Reboot",
                                SessionPowerAction::Shutdown => "Shut Down",
                                SessionPowerAction::Lock => "Lock",
                                SessionPowerAction::Logout => "Log Out",
                            };
                            let _ = hub.notifications().ingest(IncomingNotification {
                                app_name: "Kylver Session".to_owned(),
                                app_icon: "dialog-error-symbolic".to_owned(),
                                summary: format!("{action_label} Failed"),
                                body: err.to_string(),
                                urgency: NotificationUrgency::Critical,
                                expire_timeout: 6000,
                                transient: true,
                                category: Some("system.power.error".to_owned()),
                                ..IncomingNotification::default()
                            });
                            hub.sync_service_snapshots();
                        }
                    }));
                }
            },
            ShellAction::SimulateUserActivity => {
                let actions = self.idle_daemon.on_simulate_user_activity();
                self.execute_idle_actions(&actions);
                self.arm_idle_timers();
            }
            ShellAction::RequestRedraw => {
                self.refresh_visible_panels();
            }
            ShellAction::CopyToClipboard { text, feedback } => {
                let hub = self.hub.clone();
                let comp = self.latest_snapshot.compositor.raw();
                let wayland_display =
                    (!comp.wayland_display.is_empty()).then(|| comp.wayland_display.clone());
                drop(self.hub.spawn_blocking(move || {
                    if let Err(err) = hub.clipboard().copy_text(&text, wayland_display.as_deref()) {
                        tracing::warn!(
                            feedback = %feedback,
                            error = %err,
                            "failed to copy text to clipboard"
                        );
                    } else {
                        tracing::debug!(feedback = %feedback, "copied text to clipboard");
                    }
                }));
            }
            ShellAction::RunCommand { command, terminal } => {
                let trimmed = command.trim().to_owned();
                if trimmed.is_empty() {
                    return;
                }
                let hub = self.hub.clone();
                let comp = self.latest_snapshot.compositor.raw();
                let wayland_display =
                    (!comp.wayland_display.is_empty()).then(|| comp.wayland_display.clone());
                let xwayland_display = comp.xwayland_display.clone();
                drop(self.hub.spawn_blocking(move || {
                    match spawn_command_line_with_env(
                        &trimmed,
                        terminal,
                        None,
                        wayland_display.as_deref(),
                        xwayland_display.as_deref(),
                    ) {
                        Ok(()) => {
                            if let Err(err) = hub.record_command_history(&trimmed, terminal) {
                                tracing::warn!(
                                    command = %trimmed,
                                    error = %err,
                                    "failed to persist command runner history"
                                );
                            }
                        }
                        Err(err) => {
                            tracing::warn!(
                                command = %trimmed,
                                error = %err,
                                "failed to run launcher command"
                            );
                        }
                    }
                }));
            }
            ShellAction::Quit => {
                self.should_quit = true;
            }
            ShellAction::QuitSession => {
                if self.wayland.quit_session() {
                    self.session_quit_requested = true;
                    tracing::info!(
                        "sent quit_session to compositor; waiting for compositor disconnect"
                    );
                } else {
                    tracing::warn!(
                        "quit_session unavailable on compositor transport; falling back to shell exit"
                    );
                    self.should_quit = true;
                }
            }
        }
    }

    fn refresh_visible_panels(&mut self) {
        let owner = self.effective_active_popout_owner();
        let ids: Vec<String> = self
            .panels
            .iter()
            .filter(|(_, p)| p.driver.is_visible())
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            let panicked = if let Some(panel) = self.panels.get_mut(&id) {
                let mut ctx = SurfaceContext::new(
                    id.clone(),
                    Arc::clone(&self.latest_snapshot),
                    panel.output.clone(),
                    panel.logical_size,
                    panel.scale,
                    true,
                );
                ctx.active_popout_owner = owner.clone();
                guard_panel_call(&id, "on_context", || {
                    panel.driver.on_context(&ctx);
                })
                .is_none()
            } else {
                false
            };
            if panicked {
                self.recover_from_panel_panic(&id);
            }
        }
    }

    fn request_action_panel_visibility(&mut self, panel_id: &str, visible: bool) {
        if visible && panel_id == LUAU_PANEL_SURFACE_ID {
            let has_active_popout = self
                .popups
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .active()
                .is_some();
            if !has_active_popout {
                tracing::debug!(
                    panel_id,
                    "ignoring ShowPanel for luau-panel because PopupCoordinator has no active popout"
                );
                self.set_panel_visibility(panel_id, false);
                return;
            }
        }
        self.set_panel_visibility(panel_id, visible);
    }

    fn set_panel_visibility(&mut self, panel_id: &str, visible: bool) {
        let Some(mut panel) = self.panels.remove(panel_id) else {
            return;
        };
        let was_visible = panel.driver.is_visible();
        if was_visible != visible {
            // Clear any in-flight frame wait across visibility transitions so hiding while a frame
            // is pending cannot deadlock subsequent commits when re-shown.
            panel.in_flight_seq = None;
        }
        let mut should_dismiss_tooltip = false;
        if !visible {
            let surface_key = panel.wayland.surface_key();
            self.clear_held_repeat_for_surface(&surface_key);
            let cleared_hover = self.hovered_panel_id.as_deref() == Some(panel_id);
            if cleared_hover {
                self.hovered_panel_id = None;
                self.hovered_panel_surface = None;
            }
            let matched_tooltip_source = self.tooltip_source_panel_id.as_deref() == Some(panel_id);
            if panel_id != TOOLTIP_SURFACE_ID && (cleared_hover || matched_tooltip_source) {
                should_dismiss_tooltip = true;
            }
            if panel_id == LUAU_PANEL_SURFACE_ID {
                let _ = self
                    .popups
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .dismiss();
            } else if panel_id == LUAU_MODAL_SURFACE_ID {
                let _ = self.active_modal.clear();
            }
        }
        panel.driver.set_visible(visible);
        let output_size = panel.output.as_ref().map_or(
            (DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT),
            OutputInfo::logical_size,
        );
        let floating = self.latest_snapshot.config.bar.floating;
        let rect = if !visible
            && panel_id == TOOLTIP_SURFACE_ID
            && let Some((x, y, w, h)) = panel.last_geometry
        {
            LogicalRect {
                x: x as f32,
                y: y as f32,
                width: w as f32,
                height: h as f32,
            }
        } else {
            self.compute_panel_rect(&*panel.driver, panel.output.as_ref(), output_size, floating)
        };
        let ctx = self.build_context(
            panel_id,
            panel.output.clone(),
            panel.logical_size,
            panel.scale,
            visible,
        );
        let _ = guard_panel_call(panel_id, "on_context", || {
            panel.driver.on_context(&ctx);
        });
        self.sync_panel_properties(&mut panel, rect);
        self.panels.insert(panel_id.to_owned(), panel);
        if should_dismiss_tooltip {
            self.dismiss_tooltip_at(Instant::now(), false);
        }
        self.refresh_bar_popout_owners();
    }

    fn refresh_bar_popout_owners(&mut self) {
        let owner = self.effective_active_popout_owner();
        let bar_ids: Vec<String> = self
            .panels
            .iter()
            .filter(|(_, p)| p.driver.spec().role == PanelRole::Bar)
            .map(|(id, _)| id.clone())
            .collect();
        for id in bar_ids {
            if let Some(panel) = self.panels.get_mut(&id) {
                let mut ctx = SurfaceContext::new(
                    id.clone(),
                    Arc::clone(&self.latest_snapshot),
                    panel.output.clone(),
                    panel.logical_size,
                    panel.scale,
                    panel.driver.is_visible(),
                );
                ctx.active_popout_owner = owner.clone();
                let _ = guard_panel_call(&id, "on_context", || {
                    panel.driver.on_context(&ctx);
                });
            }
        }
    }

    fn handle_capture_command(&mut self, action: &str, args_json: &str) {
        match action {
            "overlay" | "show" | "open" => {
                // Keep any open Start Menu (`launcher`), bar popout (`luau-panel`), or modal
                // (`luau-modal`) visible beneath `capture-overlay` so users can screenshot or
                // record them. The compositor stacks `capture-overlay` strictly above all other
                // shell panels for rendering, pointer hit-testing, and exclusive keyboard focus,
                // while excluding `capture-overlay` itself from captured frames.
                self.held_repeat = None;

                let mode = serde_json::from_str::<serde_json::Value>(args_json)
                    .ok()
                    .and_then(|v| {
                        v.get("mode")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| "screenshot".to_owned());
                if let Some(panel) = self.panels.get_mut(CAPTURE_OVERLAY_SURFACE_ID) {
                    let _ =
                        guard_panel_call(CAPTURE_OVERLAY_SURFACE_ID, "on_command(show)", || {
                            let _ = panel.driver.on_command("show", &[mode], &self.dispatcher);
                        });
                }
                self.set_panel_visibility(CAPTURE_OVERLAY_SURFACE_ID, true);
            }
            "close-overlay" | "close" | "hide" => {
                self.set_panel_visibility(CAPTURE_OVERLAY_SURFACE_ID, false);
                if let Some(panel) = self.panels.get_mut(CAPTURE_OVERLAY_SURFACE_ID) {
                    let _ =
                        guard_panel_call(CAPTURE_OVERLAY_SURFACE_ID, "on_command(close)", || {
                            let _ = panel.driver.on_command("close", &[], &self.dispatcher);
                        });
                }
            }
            _ => {}
        }
    }

    fn handle_launcher_command(&mut self, action: &str, route: Option<&str>) {
        let id = self.launcher_panel_id.clone();
        match action {
            "toggle" => {
                let was_visible = self.panels.get(&id).is_some_and(|p| p.driver.is_visible());
                if was_visible {
                    self.set_panel_visibility(&id, false);
                    if let Some(panel) = self.panels.get_mut(&id) {
                        let _ = guard_panel_call(&id, "on_command(close)", || {
                            let _ = panel.driver.on_command("close", &[], &self.dispatcher);
                        });
                    }
                } else {
                    let args: Vec<String> = route.into_iter().map(str::to_owned).collect();
                    if let Some(panel) = self.panels.get_mut(&id) {
                        let _ = guard_panel_call(&id, "on_command(show)", || {
                            let _ = panel.driver.on_command("show", &args, &self.dispatcher);
                        });
                    }
                    self.set_panel_visibility(&id, true);
                }
            }
            "show" => {
                let args: Vec<String> = route.into_iter().map(str::to_owned).collect();
                if let Some(panel) = self.panels.get_mut(&id) {
                    let _ = guard_panel_call(&id, "on_command(show)", || {
                        let _ = panel.driver.on_command("show", &args, &self.dispatcher);
                    });
                }
                self.set_panel_visibility(&id, true);
            }
            "close" | "hide" => {
                self.set_panel_visibility(&id, false);
                if let Some(panel) = self.panels.get_mut(&id) {
                    let _ = guard_panel_call(&id, "on_command(close)", || {
                        let _ = panel.driver.on_command("close", &[], &self.dispatcher);
                    });
                }
            }
            "refresh" => {
                self.hub.refresh_launcher();
                if let Some(panel) = self.panels.get_mut(&id) {
                    let _ = guard_panel_call(&id, "on_command(refresh)", || {
                        let _ = panel.driver.on_command("refresh", &[], &self.dispatcher);
                    });
                }
            }
            "pin" => {
                if let Some(item_id) = route
                    && let Err(err) = self.hub.pin_item(item_id)
                {
                    tracing::warn!(item_id, error = %err, "failed to pin item from launcher_command");
                }
            }
            "unpin" => {
                if let Some(item_id) = route
                    && let Err(err) = self.hub.unpin_item(item_id)
                {
                    tracing::warn!(item_id, error = %err, "failed to unpin item from launcher_command");
                }
            }
            other => {
                let args: Vec<String> = route.into_iter().map(str::to_owned).collect();
                if let Some(panel) = self.panels.get_mut(&id) {
                    let _ = guard_panel_call(&id, "on_command", || {
                        let _ = panel.driver.on_command(other, &args, &self.dispatcher);
                    });
                }
            }
        }
    }

    fn handle_bar_command(&mut self, action: &str) {
        let next_hidden = match action {
            "show" => false,
            "hide" => true,
            "toggle" => !self.bar_hidden,
            other => {
                tracing::warn!(action = other, "ignoring unknown bar_command action");
                return;
            }
        };
        self.bar_hidden = next_hidden;
        let bar_ids: Vec<String> = self
            .panels
            .iter()
            .filter(|(_, p)| p.driver.spec().role == PanelRole::Bar)
            .map(|(id, _)| id.clone())
            .collect();
        for id in bar_ids {
            self.set_panel_visibility(&id, !next_hidden);
        }
    }

    fn handle_shell_command(&mut self, seq: u32, target: &str, action: &str, args_json: &str) {
        if target == SYNC_SHELL_COMMAND_TARGET {
            self.dispatch_sync_shell_command(seq, action, args_json);
            return;
        }

        let args = parse_command_args(args_json);
        let result: Result<serde_json::Value, String> = match target {
            "shell" => self.handle_builtin_shell_command(action, &args),
            "settings" => self.handle_settings_command(action, &args),
            "bar" => {
                self.handle_bar_command(action);
                Ok(serde_json::json!({ "bar_hidden": self.bar_hidden }))
            }
            "polkit" | POLKIT_MODAL_EXTENSION_ID => self.handle_polkit_command(action, &args),
            "portal-picker" | PORTAL_PICKER_MODAL_EXTENSION_ID => {
                self.handle_portal_picker_command(action, &args)
            }
            t if crate::hardware_dispatch::is_hardware_command_target(t) => {
                let (queued_tx, queued_rx) = std::sync::mpsc::channel();
                let local_dispatcher = ShellDispatcher::from_mpsc(queued_tx);
                let res = crate::hardware_dispatch::dispatch_hardware_command(
                    &self.hub,
                    &local_dispatcher,
                    t,
                    action,
                    &args,
                );
                drop(local_dispatcher);
                while let Ok(queued_action) = queued_rx.try_recv() {
                    self.handle_action(queued_action);
                }
                res
            }
            t if t == self.launcher_panel_id => {
                self.handle_launcher_command(action, args.first().map(String::as_str));
                let visible = self
                    .panels
                    .get(&self.launcher_panel_id)
                    .is_some_and(|p| p.driver.is_visible());
                Ok(serde_json::json!({ "panel_id": self.launcher_panel_id, "visible": visible }))
            }
            panel_id => match self.panels.get_mut(panel_id) {
                Some(panel) => {
                    match guard_panel_call(panel_id, "on_command", || {
                        panel.driver.on_command(action, &args, &self.dispatcher)
                    }) {
                        Some(res) => res,
                        None => {
                            self.recover_from_panel_panic(panel_id);
                            Err(format!(
                                "panel `{panel_id}` panicked while handling command `{action}`"
                            ))
                        }
                    }
                }
                None => Err(format!("unknown shell panel `{panel_id}`")),
            },
        };

        self.finish_shell_command_reply(seq, target, action, result);
    }

    fn finish_shell_command_reply(
        &self,
        seq: u32,
        target: &str,
        action: &str,
        result: Result<serde_json::Value, String>,
    ) {
        if seq == 0 {
            if let Err(err_msg) = result {
                tracing::debug!(
                    target,
                    action,
                    error = %err_msg,
                    "fire-and-forget shell_command failed"
                );
            }
            return;
        }

        let (ok, payload) = encode_shell_command_reply(result);
        self.wayland.shell_reply(seq, ok, &payload);
    }

    fn dispatch_sync_shell_command(&self, seq: u32, action: &str, args_json: &str) {
        let cmd = match parse_sync_shell_command(action, args_json) {
            Ok(cmd) => cmd,
            Err(err) => {
                self.finish_shell_command_reply(seq, SYNC_SHELL_COMMAND_TARGET, action, Err(err));
                return;
            }
        };

        // Live `calloop` hosts offload disk I/O, Luau reducer evaluation, and `gsettings`/reload
        // hooks onto `ServiceHub`'s blocking worker pool so UI frames never stall, delivering the
        // completed reply back onto the `calloop` thread via `sync_reply_tx`.
        if let Some(reply_tx) = self.sync_reply_tx.clone() {
            let hub = self.hub.clone();
            let action_owned = action.to_owned();
            drop(self.hub.spawn_blocking(move || {
                let result = match catch_unwind(AssertUnwindSafe(|| {
                    let inputs = hub.sync_runtime_inputs();
                    hub.sync()
                        .handle_ipc_command(&cmd, &inputs)
                        .map_err(|err| err.to_string())
                })) {
                    Ok(res) => res,
                    Err(payload) => {
                        let msg = panic_payload_message(payload.as_ref());
                        tracing::error!(
                            panic = %msg,
                            "isolated panic while executing background sync IPC command"
                        );
                        Err(format!("sync command panicked: {msg}"))
                    }
                };

                if seq == 0 {
                    if let Err(err_msg) = result {
                        tracing::debug!(
                            target = SYNC_SHELL_COMMAND_TARGET,
                            action = %action_owned,
                            error = %err_msg,
                            "fire-and-forget sync shell_command failed"
                        );
                    }
                    return;
                }

                let (ok, payload) = encode_shell_command_reply(result);
                if reply_tx
                    .send(DeferredShellReply { seq, ok, payload })
                    .is_err()
                {
                    tracing::debug!(
                        seq,
                        "dropping deferred sync shell_reply because shell event loop shut down"
                    );
                }
            }));
            return;
        }

        // Offline/headless unit tests without a `calloop` reply channel execute synchronously for
        // deterministic, zero-flake assertions.
        let inputs = self.hub.sync_runtime_inputs();
        let result = self
            .hub
            .sync()
            .handle_ipc_command(&cmd, &inputs)
            .map_err(|err| err.to_string());
        self.finish_shell_command_reply(seq, SYNC_SHELL_COMMAND_TARGET, action, result);
    }

    fn handle_polkit_command(
        &mut self,
        action: &str,
        args: &[String],
    ) -> Result<serde_json::Value, String> {
        match action {
            "unlockDrive" | "unlock_drive" | "unlock-drive" => {
                let device = args
                    .first()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "polkit unlockDrive requires <device> [label]".to_owned())?;
                let label = args
                    .get(1)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(device);
                let cookie = self
                    .hub
                    .polkit()
                    .unlock_drive(device, label)
                    .map_err(|err| err.to_string())?;
                if !self.active_modal.is_active(POLKIT_MODAL_EXTENSION_ID) {
                    let modal_args = serde_json::json!({
                        "mode": "drive_unlock",
                        "cookie": cookie,
                        "device": device,
                        "label": label,
                        "message": format!("Unlock {label}"),
                    });
                    open_auto_modal_deadlock_free(
                        POLKIT_MODAL_EXTENSION_ID,
                        modal_args,
                        &self.hub,
                        &self.active_modal,
                        self.extensions.as_ref(),
                        &self.dispatcher,
                        |h| h.polkit().snapshot().active.is_some(),
                    );
                }
                Ok(serde_json::json!({
                    "ok": true,
                    "cookie": cookie,
                    "device": device,
                    "label": label,
                }))
            }
            "status" | "state" | "snapshot" => {
                serde_json::to_value(self.hub.polkit().snapshot()).map_err(|err| err.to_string())
            }
            "cancel" => {
                let cookie = args
                    .first()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| self.hub.polkit().snapshot().active.map(|p| p.cookie));
                let cancelled = cookie
                    .as_deref()
                    .is_some_and(|c| self.hub.polkit().cancel(c));
                Ok(serde_json::json!({
                    "cancelled": cancelled,
                    "cookie": cookie,
                }))
            }
            "open" | "show" => {
                let modal_args = self
                    .hub
                    .polkit()
                    .snapshot()
                    .active
                    .map(|active| match active.kind {
                        PolkitPromptKind::DriveUnlock { device, label } => serde_json::json!({
                            "mode": "drive_unlock",
                            "cookie": active.cookie,
                            "action_id": active.action_id,
                            "message": active.message,
                            "device": device,
                            "label": label,
                        }),
                        PolkitPromptKind::Polkit => serde_json::json!({
                            "mode": "polkit",
                            "cookie": active.cookie,
                            "action_id": active.action_id,
                            "message": active.message,
                        }),
                    })
                    .unwrap_or_else(|| serde_json::json!({}));
                open_auto_modal_deadlock_free(
                    POLKIT_MODAL_EXTENSION_ID,
                    modal_args,
                    &self.hub,
                    &self.active_modal,
                    self.extensions.as_ref(),
                    &self.dispatcher,
                    |_| true,
                );
                Ok(serde_json::json!({
                    "modal_id": POLKIT_MODAL_EXTENSION_ID,
                    "visible": true,
                }))
            }
            "close" | "hide" => {
                close_auto_modal_deadlock_free(
                    POLKIT_MODAL_EXTENSION_ID,
                    "command",
                    &self.hub,
                    &self.active_modal,
                    self.extensions.as_ref(),
                    &self.dispatcher,
                    |_| true,
                );
                Ok(serde_json::json!({
                    "modal_id": POLKIT_MODAL_EXTENSION_ID,
                    "visible": false,
                }))
            }
            other => {
                if let Some(ext_arc) = &self.extensions {
                    let json_args: Vec<serde_json::Value> = args
                        .iter()
                        .map(|a| serde_json::Value::String(a.clone()))
                        .collect();
                    let mut mgr = ext_arc
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if mgr.extension_manifest(POLKIT_MODAL_EXTENSION_ID).is_some() {
                        return mgr
                            .on_ipc(POLKIT_MODAL_EXTENSION_ID, other, json_args)
                            .map_err(|err| err.to_string());
                    }
                }
                Err(format!("unknown polkit command `{other}`"))
            }
        }
    }

    fn handle_portal_picker_command(
        &mut self,
        action: &str,
        args: &[String],
    ) -> Result<serde_json::Value, String> {
        match action {
            "status" | "state" | "snapshot" => {
                serde_json::to_value(self.hub.portal_picker().snapshot())
                    .map_err(|err| err.to_string())
            }
            "cancel" => {
                let request_id = args
                    .first()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| {
                        self.hub
                            .portal_picker()
                            .snapshot()
                            .active
                            .map(|r| r.request_id)
                    });
                let cancelled = request_id
                    .as_deref()
                    .is_some_and(|id| self.hub.portal_picker().cancel(id));
                Ok(serde_json::json!({
                    "cancelled": cancelled,
                    "request_id": request_id,
                }))
            }
            "open" | "show" => {
                let modal_args = self
                    .hub
                    .portal_picker()
                    .snapshot()
                    .active
                    .map(|active| {
                        serde_json::json!({
                            "request_id": active.request_id,
                            "app_id": active.app_id,
                            "allow_monitors": active.allow_monitors,
                            "allow_windows": active.allow_windows,
                            "multiple": active.multiple,
                            "allow_persist": active.allow_persist,
                            "cursor_mode": active.cursor_mode,
                        })
                    })
                    .unwrap_or_else(|| serde_json::json!({}));
                open_auto_modal_deadlock_free(
                    PORTAL_PICKER_MODAL_EXTENSION_ID,
                    modal_args,
                    &self.hub,
                    &self.active_modal,
                    self.extensions.as_ref(),
                    &self.dispatcher,
                    |_| true,
                );
                Ok(serde_json::json!({
                    "modal_id": PORTAL_PICKER_MODAL_EXTENSION_ID,
                    "visible": true,
                }))
            }
            "close" | "hide" => {
                close_auto_modal_deadlock_free(
                    PORTAL_PICKER_MODAL_EXTENSION_ID,
                    "command",
                    &self.hub,
                    &self.active_modal,
                    self.extensions.as_ref(),
                    &self.dispatcher,
                    |_| true,
                );
                Ok(serde_json::json!({
                    "modal_id": PORTAL_PICKER_MODAL_EXTENSION_ID,
                    "visible": false,
                }))
            }
            other => Err(format!("unknown portal-picker command `{other}`")),
        }
    }

    fn handle_builtin_shell_command(
        &mut self,
        action: &str,
        args: &[String],
    ) -> Result<serde_json::Value, String> {
        match action {
            "list" => {
                let summaries: Vec<PanelSummary> = self
                    .panels
                    .values()
                    .map(|panel| {
                        let spec = panel.driver.spec();
                        PanelSummary {
                            panel_id: panel.panel_id.clone(),
                            role: spec.role.as_str().to_owned(),
                            layer: spec.layer.as_str().to_owned(),
                            output_name: panel.output.as_ref().map(|o| o.connector_name.clone()),
                            visible: panel.driver.is_visible(),
                            width: panel.logical_size.0.round().max(0.0) as u32,
                            height: panel.logical_size.1.round().max(0.0) as u32,
                        }
                    })
                    .collect();
                serde_json::to_value(summaries).map_err(|err| err.to_string())
            }
            "show" => {
                let id = args
                    .first()
                    .ok_or_else(|| "missing panel_id argument for `show`".to_owned())?;
                if !self.panels.contains_key(id) {
                    return Err(format!("unknown shell panel `{id}`"));
                }
                self.set_panel_visibility(id, true);
                Ok(serde_json::json!({ "panel_id": id, "visible": true }))
            }
            "hide" => {
                let id = args
                    .first()
                    .ok_or_else(|| "missing panel_id argument for `hide`".to_owned())?;
                if !self.panels.contains_key(id) {
                    return Err(format!("unknown shell panel `{id}`"));
                }
                self.set_panel_visibility(id, false);
                Ok(serde_json::json!({ "panel_id": id, "visible": false }))
            }
            "toggle" => {
                let id = args
                    .first()
                    .ok_or_else(|| "missing panel_id argument for `toggle`".to_owned())?;
                let current = self
                    .panels
                    .get(id)
                    .ok_or_else(|| format!("unknown shell panel `{id}`"))?
                    .driver
                    .is_visible();
                self.set_panel_visibility(id, !current);
                Ok(serde_json::json!({ "panel_id": id, "visible": !current }))
            }
            "reload" => {
                let cfg = self.hub.reload_config();
                let _ = self.hub.reload_theme();
                self.hub.refresh_launcher();
                self.hub.request_monitor_brightness_refresh(true);
                if let Some(ext_arc) = &self.extensions {
                    let mut mgr = ext_arc
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    sync_shell_config_to_extensions(&mut mgr, &cfg);
                }
                self.apply_service_snapshot(Arc::new(self.hub.snapshot()));
                self.refresh_visible_panels();
                Ok(serde_json::json!({ "reloaded": true }))
            }
            other => Err(format!("unknown shell command `{other}`")),
        }
    }

    fn handle_settings_command(
        &mut self,
        action: &str,
        args: &[String],
    ) -> Result<serde_json::Value, String> {
        match action {
            "list-extensions" => {
                let Some(ext_arc) = &self.extensions else {
                    return Ok(serde_json::Value::Array(Vec::new()));
                };
                let shell_cfg = self.hub.snapshot().config;
                let summaries = {
                    let mgr = ext_arc
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    mgr.list_extensions()
                };
                let items: Vec<serde_json::Value> = summaries
                    .into_iter()
                    .map(|ext| {
                        let source = match ext.source {
                            ManifestSource::Bundled => "bundled",
                            ManifestSource::User => "user",
                        };
                        let (enabled, status, error_message, error_traceback) = match &ext.status {
                            ExtensionStatus::Active => (true, "active", None, None),
                            ExtensionStatus::Disabled => (false, "disabled", None, None),
                            ExtensionStatus::Error { message, traceback } => (
                                true,
                                "error",
                                Some(message.clone()),
                                (!traceback.is_empty()).then(|| traceback.clone()),
                            ),
                        };
                        let mut values = ext.manifest.defaults.clone();
                        if let serde_json::Value::Object(overrides) =
                            shell_cfg.extensions.extension_settings_json(&ext.id)
                        {
                            for (k, v) in overrides {
                                values.insert(k, v);
                            }
                        }
                        serde_json::json!({
                            "id": ext.id,
                            "name": ext.manifest.name,
                            "version": ext.manifest.version,
                            "description": ext.manifest.description,
                            "is_bar_widget": ext.manifest.has_kind(ExtensionKind::Bar),
                            "source": source,
                            "dir_path": ext.dir.to_string_lossy().into_owned(),
                            "entry_file": ext.manifest.entry,
                            "enabled": enabled,
                            "status": status,
                            "error_message": error_message,
                            "error_traceback": error_traceback,
                            "schema": ext.manifest.settings_schema,
                            "values": values,
                        })
                    })
                    .collect();
                Ok(serde_json::Value::Array(items))
            }
            "set-extension-enabled" => {
                let ext_id = args
                    .first()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        "set-extension-enabled requires [ext_id, \"true\"|\"false\"]".to_owned()
                    })?;
                let enabled = parse_bool_arg(args.get(1).map(String::as_str)).ok_or_else(|| {
                    "set-extension-enabled requires boolean second argument (\"true\" or \"false\")"
                        .to_owned()
                })?;
                let ext_arc = self
                    .extensions
                    .as_ref()
                    .ok_or_else(|| "extension manager is not available".to_owned())?
                    .clone();
                {
                    let mgr = ext_arc
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if mgr.extension_manifest(ext_id).is_none() {
                        return Err(format!("unknown extension `{ext_id}`"));
                    }
                }
                let updated_cfg = self
                    .hub
                    .update_config(|cfg| {
                        cfg.extensions.set_disabled(ext_id, !enabled);
                    })
                    .map_err(|err| format!("failed to persist shell.toml: {err}"))?;
                {
                    let mut mgr = ext_arc
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    mgr.set_enabled(ext_id, enabled)
                        .map_err(|err| err.to_string())?;
                    if enabled {
                        let persisted = extension_effective_config_json(&updated_cfg, ext_id);
                        if persisted.as_object().is_some_and(|m| !m.is_empty()) {
                            let _ = mgr.on_config_changed(ext_id, persisted);
                        }
                    }
                }
                if !enabled {
                    let dismissed_popup = self
                        .popups
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .dismiss_if_owner(ext_id);
                    if dismissed_popup {
                        self.set_panel_visibility(LUAU_PANEL_SURFACE_ID, false);
                    }
                    if self.active_modal.clear_if_ext(ext_id) {
                        self.set_panel_visibility(LUAU_MODAL_SURFACE_ID, false);
                    }
                }
                self.refresh_visible_panels();
                Ok(serde_json::json!({ "ok": true }))
            }
            "reload-extension" => {
                let ext_id = args
                    .first()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "reload-extension requires [ext_id]".to_owned())?;
                let ext_arc = self
                    .extensions
                    .as_ref()
                    .ok_or_else(|| "extension manager is not available".to_owned())?
                    .clone();
                {
                    let mut mgr = ext_arc
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    mgr.reload_extension(ext_id)
                        .map_err(|err| err.to_string())?;
                    let shell_cfg = self.hub.snapshot().config;
                    if shell_cfg.extensions.is_disabled(ext_id) {
                        let _ = mgr.set_enabled(ext_id, false);
                    } else {
                        let persisted = extension_effective_config_json(&shell_cfg, ext_id);
                        if persisted.as_object().is_some_and(|m| !m.is_empty()) {
                            let _ = mgr.on_config_changed(ext_id, persisted);
                        }
                    }
                }
                self.refresh_visible_panels();
                Ok(serde_json::json!({ "ok": true }))
            }
            "update-extension-setting" => {
                let ext_id = args
                    .first()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        "update-extension-setting requires [ext_id, key, json_value]".to_owned()
                    })?;
                let key = args
                    .get(1)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        "update-extension-setting requires non-empty setting key".to_owned()
                    })?;
                let raw_json = args.get(2).ok_or_else(|| {
                    "update-extension-setting requires JSON value string argument".to_owned()
                })?;
                let parsed_val: serde_json::Value = serde_json::from_str(raw_json)
                    .map_err(|err| format!("invalid JSON setting value `{raw_json}`: {err}"))?;
                let ext_arc = self
                    .extensions
                    .as_ref()
                    .ok_or_else(|| "extension manager is not available".to_owned())?
                    .clone();
                {
                    let mgr = ext_arc
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if mgr.extension_manifest(ext_id).is_none() {
                        return Err(format!("unknown extension `{ext_id}`"));
                    }
                }
                let updated_cfg = self
                    .hub
                    .update_config(|cfg| {
                        let _ =
                            cfg.extensions
                                .set_extension_setting(ext_id, key, parsed_val.clone());
                    })
                    .map_err(|err| format!("failed to persist shell.toml: {err}"))?;
                let new_settings = extension_effective_config_json(&updated_cfg, ext_id);
                {
                    let mut mgr = ext_arc
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    mgr.on_config_changed(ext_id, new_settings)
                        .map_err(|err| err.to_string())?;
                }
                self.refresh_visible_panels();
                Ok(serde_json::json!({ "ok": true }))
            }
            "notifications-status" => {
                let snap = self.hub.notifications().snapshot();
                Ok(serde_json::json!({
                    "dbus_owned": snap.dbus_owned,
                    "owner_name": snap.owner_name,
                    "dnd": snap.dnd,
                    "muted_apps": snap.muted_apps,
                }))
            }
            "set-dnd" => {
                let enabled =
                    parse_bool_arg(args.first().map(String::as_str)).ok_or_else(|| {
                        "set-dnd requires boolean argument (\"true\" or \"false\")".to_owned()
                    })?;
                let _ = self.hub.notifications().set_dnd(enabled);
                let dnd = self.hub.notifications().is_dnd();
                Ok(serde_json::json!({ "ok": true, "dnd": dnd }))
            }
            "send-test-notification" => {
                let id = self.hub.notifications().send_test();
                Ok(serde_json::json!({ "id": id }))
            }
            "idle-status" => {
                let snap = self.hub.idle().snapshot();
                Ok(serde_json::json!({
                    "stay_awake": snap.stay_awake,
                    "active_inhibitors": snap.active_inhibitors,
                }))
            }
            "set-stay-awake" | "power-set-stay-awake" => {
                let enabled =
                    parse_bool_arg(args.first().map(String::as_str)).ok_or_else(|| {
                        format!("{action} requires boolean argument (\"true\" or \"false\")")
                    })?;
                let next = self
                    .hub
                    .set_stay_awake(enabled)
                    .map_err(|err| err.to_string())?;
                Ok(serde_json::json!({ "ok": true, "stay_awake": next.stay_awake }))
            }
            "bar-state" => Ok(serde_json::json!({ "hidden": self.bar_hidden })),
            "clear-command-history" => {
                let cleared = self
                    .hub
                    .clear_command_history()
                    .map_err(|err| format!("failed to clear command history: {err}"))?;
                Ok(serde_json::json!({ "ok": true, "cleared": cleared }))
            }
            "monitors-brightness" => {
                let _ = self.hub.monitors().request_refresh_if_stale();
                let map = self.hub.snapshot().brightness_by_connector;
                serde_json::to_value(&map)
                    .map_err(|err| format!("failed to serialize monitor brightness: {err}"))
            }
            "monitor-set-brightness" => {
                let connector =
                    parse_non_empty_arg(args.first(), "monitor-set-brightness", "connector")?;
                let percent = parse_u32_range_arg(
                    args.get(1),
                    0,
                    100,
                    "monitor-set-brightness requires [connector, percent (0..=100)]",
                )?;
                let updated = self.hub.set_connector_brightness(connector, percent)?;
                serde_json::to_value(&updated)
                    .map_err(|err| format!("failed to serialize brightness update: {err}"))
            }
            a if a.starts_with("network-") => self.handle_settings_network_command(a, args),
            a if a.starts_with("bluetooth-") => self.handle_settings_bluetooth_command(a, args),
            a if a.starts_with("audio-") => self.handle_settings_audio_command(a, args),
            a if a.starts_with("power-") => self.handle_settings_power_command(a, args),
            other => Err(format!("unknown settings command `{other}`")),
        }
    }

    fn block_on_settings_future<F, R>(&self, op_name: &str, fut: F) -> Result<R, String>
    where
        F: Future<Output = R> + Send,
        R: Send,
    {
        let handle = self.hub.runtime_handle();
        let timeout = SETTINGS_IPC_TIMEOUT;
        let outcome = if tokio::runtime::Handle::try_current().is_ok() {
            std::thread::scope(|scope| {
                scope
                    .spawn(move || {
                        catch_unwind(AssertUnwindSafe(|| {
                            handle.block_on(async move { tokio::time::timeout(timeout, fut).await })
                        }))
                    })
                    .join()
                    .unwrap_or_else(Err)
            })
        } else {
            catch_unwind(AssertUnwindSafe(|| {
                handle.block_on(async move { tokio::time::timeout(timeout, fut).await })
            }))
        };
        match outcome {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(_elapsed)) => Err(format!(
                "{op_name} timed out after {}ms",
                timeout.as_millis()
            )),
            Err(_) => Err(format!("{op_name} panicked while executing")),
        }
    }

    fn handle_settings_network_command(
        &mut self,
        action: &str,
        args: &[String],
    ) -> Result<serde_json::Value, String> {
        match action {
            "network-status" => {
                let snapshot = self.hub.network().snapshot();
                let (saved_profiles, dns_servers, mac_address) =
                    if self.hub.is_session_services_running() && snapshot.available {
                        let profiles = self
                            .block_on_settings_future(
                                "network-status.saved-profiles",
                                query_nmcli_saved_profiles(),
                            )
                            .unwrap_or_default();
                        let dns = read_resolv_conf_dns(Path::new("/etc/resolv.conf"));
                        let mac = snapshot.active_iface.as_deref().and_then(|iface| {
                            read_iface_mac_address(Path::new("/sys/class/net"), iface)
                        });
                        (profiles, dns, mac)
                    } else {
                        (Vec::new(), Vec::new(), None)
                    };
                Ok(serde_json::json!({
                    "snapshot": snapshot,
                    "saved_profiles": saved_profiles,
                    "dns_servers": dns_servers,
                    "mac_address": mac_address,
                }))
            }
            "network-set-wifi" => {
                let enabled =
                    parse_bool_arg(args.first().map(String::as_str)).ok_or_else(|| {
                        "network-set-wifi requires boolean argument (\"true\" or \"false\")"
                            .to_owned()
                    })?;
                self.block_on_settings_future(
                    "network-set-wifi",
                    self.hub.network().set_wireless_enabled(enabled),
                )?
                .map_err(|err| err.to_string())?;
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true, "enabled": enabled }))
            }
            "network-scan" => {
                self.block_on_settings_future("network-scan", self.hub.network().request_scan())?
                    .map_err(|err| err.to_string())?;
                Ok(serde_json::json!({ "ok": true }))
            }
            "network-connect" => {
                let ssid = parse_non_empty_arg(args.first(), "network-connect", "ssid")?;
                let passphrase = args.get(1).map(String::as_str).filter(|s| !s.is_empty());
                self.block_on_settings_future(
                    "network-connect",
                    self.hub.network().wifi_connect(ssid, passphrase),
                )?
                .map_err(|err| err.to_string())?;
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true, "ssid": ssid }))
            }
            "network-disconnect" => {
                let iface = args.first().map(|s| s.trim()).filter(|s| !s.is_empty());
                self.block_on_settings_future(
                    "network-disconnect",
                    self.hub.network().disconnect(iface),
                )?
                .map_err(|err| err.to_string())?;
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true }))
            }
            "network-forget" => {
                let ssid = parse_non_empty_arg(args.first(), "network-forget", "ssid")?;
                if ssid.starts_with('-') || ssid.chars().any(char::is_control) {
                    return Err("network-forget invalid ssid".to_owned());
                }
                if !self.hub.is_session_services_running() {
                    return Err("NetworkManager system D-Bus not connected".to_owned());
                }
                let out = self
                    .block_on_settings_future(
                        "network-forget",
                        self.hub.network().wifi_forget(ssid),
                    )?
                    .map_err(|err| err.to_string())?;
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true, "ssid": ssid, "output": out }))
            }
            "network-set-autoconnect" => {
                let uuid = validate_nm_uuid_arg(
                    args.first().map(String::as_str),
                    "network-set-autoconnect",
                )?;
                let autoconnect =
                    parse_bool_arg(args.get(1).map(String::as_str)).ok_or_else(|| {
                        "network-set-autoconnect requires [uuid, \"true\"|\"false\"]".to_owned()
                    })?;
                if !self.hub.is_session_services_running() {
                    return Err("NetworkManager system D-Bus not connected".to_owned());
                }
                let uuid_owned = uuid.to_owned();
                let flag = if autoconnect { "yes" } else { "no" };
                let res = self
                    .block_on_settings_future(
                        "network-set-autoconnect",
                        process_run(ProcessRunSpec {
                            program: "nmcli".to_owned(),
                            args: vec![
                                "connection".to_owned(),
                                "modify".to_owned(),
                                "uuid".to_owned(),
                                uuid_owned,
                                "connection.autoconnect".to_owned(),
                                flag.to_owned(),
                            ],
                            stdin: None,
                            timeout_ms: Some(4_500),
                            cwd: None,
                            env: BTreeMap::new(),
                        }),
                    )?
                    .map_err(|err| err.to_string())?;
                if res.timed_out || res.exit_code != 0 {
                    let msg = if !res.stderr.trim().is_empty() {
                        res.stderr.trim()
                    } else {
                        res.stdout.trim()
                    };
                    return Err(format!(
                        "nmcli connection modify failed (code {}): {msg}",
                        res.exit_code
                    ));
                }
                Ok(serde_json::json!({
                    "ok": true,
                    "uuid": uuid,
                    "autoconnect": autoconnect,
                }))
            }
            "network-vpn-toggle" => {
                let uuid = parse_non_empty_arg(args.first(), "network-vpn-toggle", "uuid")?;
                let active = parse_bool_arg(args.get(1).map(String::as_str)).ok_or_else(|| {
                    "network-vpn-toggle requires [uuid, \"true\"|\"false\"]".to_owned()
                })?;
                if active {
                    self.block_on_settings_future(
                        "network-vpn-toggle",
                        self.hub.network().vpn_connect(uuid),
                    )?
                    .map_err(|err| err.to_string())?;
                } else {
                    self.block_on_settings_future(
                        "network-vpn-toggle",
                        self.hub.network().vpn_disconnect(uuid),
                    )?
                    .map_err(|err| err.to_string())?;
                }
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true, "uuid": uuid, "active": active }))
            }
            other => Err(format!("unknown settings command `{other}`")),
        }
    }

    fn handle_settings_bluetooth_command(
        &mut self,
        action: &str,
        args: &[String],
    ) -> Result<serde_json::Value, String> {
        match action {
            "bluetooth-status" => serde_json::to_value(self.hub.bluetooth().snapshot())
                .map_err(|err| format!("failed to serialize bluetooth snapshot: {err}")),
            "bluetooth-set-powered" => {
                let powered =
                    parse_bool_arg(args.first().map(String::as_str)).ok_or_else(|| {
                        "bluetooth-set-powered requires boolean argument (\"true\" or \"false\")"
                            .to_owned()
                    })?;
                self.block_on_settings_future(
                    "bluetooth-set-powered",
                    self.hub.bluetooth().set_powered(powered),
                )?
                .map_err(|err| err.to_string())?;
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true, "powered": powered }))
            }
            "bluetooth-set-discoverable" => {
                let discoverable =
                    parse_bool_arg(args.first().map(String::as_str)).ok_or_else(|| {
                        "bluetooth-set-discoverable requires boolean argument (\"true\" or \"false\")"
                            .to_owned()
                    })?;
                self.block_on_settings_future(
                    "bluetooth-set-discoverable",
                    self.hub.bluetooth().set_discoverable(discoverable),
                )?
                .map_err(|err| err.to_string())?;
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true, "discoverable": discoverable }))
            }
            "bluetooth-set-discovery" => {
                let discovering =
                    parse_bool_arg(args.first().map(String::as_str)).ok_or_else(|| {
                        "bluetooth-set-discovery requires boolean argument (\"true\" or \"false\")"
                            .to_owned()
                    })?;
                self.block_on_settings_future(
                    "bluetooth-set-discovery",
                    self.hub.bluetooth().set_discovery(discovering),
                )?
                .map_err(|err| err.to_string())?;
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true, "discovering": discovering }))
            }
            "bluetooth-connect" => {
                let addr = parse_bluetooth_addr_arg(args.first(), "bluetooth-connect")?;
                self.block_on_settings_future(
                    "bluetooth-connect",
                    self.hub.bluetooth().connect(&addr),
                )?
                .map_err(|err| err.to_string())?;
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true, "address": addr }))
            }
            "bluetooth-disconnect" => {
                let addr = parse_bluetooth_addr_arg(args.first(), "bluetooth-disconnect")?;
                self.block_on_settings_future(
                    "bluetooth-disconnect",
                    self.hub.bluetooth().disconnect(&addr),
                )?
                .map_err(|err| err.to_string())?;
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true, "address": addr }))
            }
            "bluetooth-pair" => {
                let addr = parse_bluetooth_addr_arg(args.first(), "bluetooth-pair")?;
                self.block_on_settings_future("bluetooth-pair", self.hub.bluetooth().pair(&addr))?
                    .map_err(|err| err.to_string())?;
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true, "address": addr }))
            }
            "bluetooth-trust" => {
                let addr = parse_bluetooth_addr_arg(args.first(), "bluetooth-trust")?;
                let trusted = parse_bool_arg(args.get(1).map(String::as_str)).ok_or_else(|| {
                    "bluetooth-trust requires [address, \"true\"|\"false\"]".to_owned()
                })?;
                self.block_on_settings_future(
                    "bluetooth-trust",
                    self.hub.bluetooth().set_trusted(&addr, trusted),
                )?
                .map_err(|err| err.to_string())?;
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true, "address": addr, "trusted": trusted }))
            }
            "bluetooth-remove" => {
                let addr = parse_bluetooth_addr_arg(args.first(), "bluetooth-remove")?;
                self.block_on_settings_future(
                    "bluetooth-remove",
                    self.hub.bluetooth().remove(&addr),
                )?
                .map_err(|err| err.to_string())?;
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true, "address": addr }))
            }
            other => Err(format!("unknown settings command `{other}`")),
        }
    }

    fn handle_settings_audio_command(
        &mut self,
        action: &str,
        args: &[String],
    ) -> Result<serde_json::Value, String> {
        let live = self.hub.pipewire().is_live();
        match action {
            "audio-status" => serde_json::to_value(self.hub.pipewire().snapshot())
                .map_err(|err| format!("failed to serialize audio snapshot: {err}")),
            "audio-set-default-sink" => {
                let id = parse_u32_arg(args.first(), "audio-set-default-sink requires [id]")?;
                if live {
                    self.block_on_settings_future(
                        "audio-set-default-sink",
                        self.hub.pipewire().set_default_sink(id),
                    )?
                    .map_err(|err| err.to_string())?;
                } else {
                    let mut snap = self.hub.pipewire().snapshot();
                    snap.default_sink_id = Some(id);
                    for sink in &mut snap.sinks {
                        sink.is_default = sink.id == id;
                    }
                    self.hub.pipewire().set_snapshot(snap);
                }
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true, "id": id }))
            }
            "audio-set-default-source" => {
                let id = parse_u32_arg(args.first(), "audio-set-default-source requires [id]")?;
                if live {
                    self.block_on_settings_future(
                        "audio-set-default-source",
                        self.hub.pipewire().set_default_source(id),
                    )?
                    .map_err(|err| err.to_string())?;
                } else {
                    let mut snap = self.hub.pipewire().snapshot();
                    snap.default_source_id = Some(id);
                    for src in &mut snap.sources {
                        src.is_default = src.id == id;
                    }
                    self.hub.pipewire().set_snapshot(snap);
                }
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true, "id": id }))
            }
            "audio-set-volume" => {
                let id = parse_u32_arg(args.first(), "audio-set-volume requires [id, volume]")?;
                let volume = parse_volume_arg(args.get(1), "audio-set-volume")?;
                if live {
                    self.block_on_settings_future(
                        "audio-set-volume",
                        self.hub.pipewire().set_volume(id, volume),
                    )?
                    .map_err(|err| err.to_string())?;
                } else {
                    apply_offline_pipewire_volume(&self.hub, id, volume);
                }
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true, "id": id, "volume": volume }))
            }
            "audio-set-muted" => {
                let id = parse_u32_arg(args.first(), "audio-set-muted requires [id, bool]")?;
                let muted = parse_bool_arg(args.get(1).map(String::as_str)).ok_or_else(|| {
                    "audio-set-muted requires [id, \"true\"|\"false\"]".to_owned()
                })?;
                if live {
                    self.block_on_settings_future(
                        "audio-set-muted",
                        self.hub.pipewire().set_muted(id, muted),
                    )?
                    .map_err(|err| err.to_string())?;
                } else {
                    apply_offline_pipewire_mute(&self.hub, id, muted);
                }
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true, "id": id, "muted": muted }))
            }
            "audio-set-stream-volume" => {
                let id = parse_u32_arg(
                    args.first(),
                    "audio-set-stream-volume requires [id, volume]",
                )?;
                let volume = parse_volume_arg(args.get(1), "audio-set-stream-volume")?;
                if live {
                    self.block_on_settings_future(
                        "audio-set-stream-volume",
                        self.hub.pipewire().set_stream_volume(id, volume),
                    )?
                    .map_err(|err| err.to_string())?;
                } else {
                    apply_offline_pipewire_volume(&self.hub, id, volume);
                }
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true, "id": id, "volume": volume }))
            }
            "audio-set-stream-muted" => {
                let id = parse_u32_arg(args.first(), "audio-set-stream-muted requires [id, bool]")?;
                let muted = parse_bool_arg(args.get(1).map(String::as_str)).ok_or_else(|| {
                    "audio-set-stream-muted requires [id, \"true\"|\"false\"]".to_owned()
                })?;
                if live {
                    self.block_on_settings_future(
                        "audio-set-stream-muted",
                        self.hub.pipewire().set_stream_muted(id, muted),
                    )?
                    .map_err(|err| err.to_string())?;
                } else {
                    apply_offline_pipewire_mute(&self.hub, id, muted);
                }
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true, "id": id, "muted": muted }))
            }
            "audio-test-sound" => {
                if !live {
                    return Ok(serde_json::json!({ "ok": true, "played": false }));
                }
                let played = play_audio_test_sound_detached(&self.hub);
                Ok(serde_json::json!({ "ok": true, "played": played }))
            }
            other => Err(format!("unknown settings command `{other}`")),
        }
    }

    fn handle_settings_power_command(
        &mut self,
        action: &str,
        args: &[String],
    ) -> Result<serde_json::Value, String> {
        match action {
            "power-status" => {
                let power = self.hub.power().snapshot();
                let idle_snap = self.hub.idle().snapshot();
                let idle_monitor = self.hub.idle().monitor_status();
                Ok(serde_json::json!({
                    "power": power,
                    "charge_limit_supported": power.charge_limit.supported,
                    "charge_limit_enabled": power.charge_limit.enabled,
                    "charge_limit_pct": power.charge_limit.percent,
                    "stay_awake": idle_snap.stay_awake,
                    "active_inhibitors": idle_snap.app_inhibitors,
                    "idle_monitor": idle_monitor,
                }))
            }
            "power-set-profile" => {
                let profile = parse_non_empty_arg(args.first(), "power-set-profile", "profile")?;
                if profile.len() > 64
                    || profile.starts_with('-')
                    || profile.chars().any(char::is_control)
                {
                    return Err(format!("invalid power profile `{profile}`"));
                }
                if self.hub.is_session_services_running() {
                    self.block_on_settings_future(
                        "power-set-profile",
                        self.hub.power().set_power_profile(profile),
                    )?
                    .map_err(|err| err.to_string())?;
                } else {
                    let mut snap = self.hub.power().snapshot();
                    if !snap.power_profiles.available {
                        return Err("power-profiles-daemon is offline".to_owned());
                    }
                    if !snap.power_profiles.profiles.is_empty()
                        && !snap.power_profiles.profiles.iter().any(|p| p == profile)
                    {
                        return Err(format!("unknown power profile `{profile}`"));
                    }
                    snap.power_profiles.active_profile = profile.to_owned();
                    self.hub.power().set_snapshot(snap);
                }
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true, "profile": profile }))
            }
            "power-set-charge-limit" => {
                let enabled =
                    parse_bool_arg(args.first().map(String::as_str)).ok_or_else(|| {
                        "power-set-charge-limit requires [\"true\"|\"false\", percent (50..=95)]"
                            .to_owned()
                    })?;
                let pct = parse_u8_range_arg(
                    args.get(1),
                    MIN_CHARGE_LIMIT_PERCENT,
                    MAX_CHARGE_LIMIT_PERCENT,
                    "power-set-charge-limit requires percent in 50..=95",
                )?;
                let power = self.hub.power().clone();
                let updated = self
                    .block_on_settings_future(
                        "power-set-charge-limit",
                        self.hub
                            .spawn_blocking(move || power.set_charge_limit(enabled, Some(pct))),
                    )?
                    .map_err(|err| format!("power charge limit task failed: {err}"))?
                    .map_err(|err| err.to_string())?;
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true, "charge_limit": updated }))
            }
            other => Err(format!("unknown settings command `{other}`")),
        }
    }

    fn next_timeout(&self, now: Instant) -> Option<Duration> {
        let mut earliest: Option<Instant> = None;
        if let Some(held) = &self.held_repeat {
            earliest = Some(held.next_fire);
        }
        if let Some(tt_deadline) = self.tooltips.next_deadline() {
            earliest = Some(earliest.map_or(tt_deadline, |prev| prev.min(tt_deadline)));
        }
        earliest.map(|deadline| deadline.saturating_duration_since(now))
    }

    fn tick_timers(&mut self, now: Instant) {
        self.tick_timers_at(now);
    }

    fn tick_timers_at(&mut self, now: Instant) {
        if let Some(held) = &mut self.held_repeat
            && now >= held.next_fire
        {
            let repeat_info = self.wayland.repeat_info();
            if repeat_info.rate_hz > 0 {
                let surface_key = held.surface_key.clone();
                let ev = held.event.clone();
                let target_panel_id = self
                    .wayland
                    .panel_id_for_surface(&surface_key)
                    .map(str::to_owned);
                let target_alive = target_panel_id
                    .as_deref()
                    .and_then(|id| self.panels.get(id))
                    .is_some_and(|panel| panel.driver.is_visible());

                if target_alive && let Some(panel_id) = target_panel_id {
                    let interval = Duration::from_secs_f64(1.0 / (repeat_info.rate_hz as f64));
                    held.next_fire = now + interval;
                    let panicked = if let Some(panel) = self.panels.get_mut(&panel_id) {
                        guard_panel_call(&panel_id, "on_key(repeat)", || {
                            let _ = panel.driver.on_key(ev, true, true, &self.dispatcher);
                        })
                        .is_none()
                    } else {
                        false
                    };
                    if panicked {
                        self.held_repeat = None;
                        self.recover_from_panel_panic(&panel_id);
                    }
                } else {
                    self.held_repeat = None;
                }
            } else {
                self.held_repeat = None;
            }
        }

        let hover_alive = self.is_tooltip_hover_alive();
        let has_active_tooltip = self.tooltips.pending_or_visible_request().is_some();
        if self.tooltips.is_visible() {
            if hover_alive {
                if let Some(req) = self.tooltips.visible_request() {
                    self.tooltips.hover_heartbeat(&req.owner_id, now);
                }
                let cmd = self.tooltips.watchdog_tick(now, true);
                self.apply_tooltip_command(cmd);
            } else {
                let cmd = self.tooltips.watchdog_tick(now, false);
                self.apply_tooltip_command(cmd);
            }
        } else if has_active_tooltip && self.tooltip_source_panel_id.is_some() && !hover_alive {
            let cmd = self.tooltips.watchdog_tick(now, false);
            self.apply_tooltip_command(cmd);
        } else if let Some(tt_deadline) = self.tooltips.next_deadline()
            && now >= tt_deadline
        {
            let cmd = self.tooltips.tick(now);
            self.apply_tooltip_command(cmd);
        }
    }

    fn commit_pending_frames(&mut self) {
        let now = Instant::now();
        let mut panicked_panels = Vec::new();
        for panel in self.panels.values_mut() {
            let panel_id = panel.panel_id.clone();
            let visible = guard_panel_call(&panel_id, "is_visible", || panel.driver.is_visible())
                .unwrap_or(false);
            if !visible || panel.in_flight_seq.is_some() {
                continue;
            }
            let needs_frame =
                guard_panel_call(&panel_id, "needs_frame", || panel.driver.needs_frame())
                    .unwrap_or(false);
            if !needs_frame {
                continue;
            }
            let dt = now
                .saturating_duration_since(panel.last_frame_time)
                .as_secs_f64()
                .clamp(0.0, 0.05);
            panel.last_frame_time = now;

            let step_result = guard_panel_call(&panel_id, "step_frame", || {
                panel.driver.step_frame(dt, &self.dispatcher)
            });
            match step_result {
                Some(Ok(Some(meta))) => {
                    if panel.driver.take_ring_reattach() {
                        panel
                            .wayland
                            .attach_ring(panel.driver.ring_fd(), panel.driver.ring_byte_size());
                    }
                    sync_panel_input_region(panel);
                    panel.wayland.commit_frame(&meta);
                    panel.in_flight_seq = Some(meta.frame_seq);
                }
                Some(Ok(None)) => {}
                Some(Err(err)) => {
                    tracing::warn!(
                        panel_id = %panel.panel_id,
                        error = %err,
                        "failed to step panel frame"
                    );
                }
                None => {
                    panicked_panels.push(panel_id);
                }
            }
        }
        for panel_id in panicked_panels {
            self.recover_from_panel_panic(&panel_id);
        }
        self.sync_focused_panel_text_input();
    }

    fn sync_focused_panel_text_input(&mut self) {
        let Some(panel_id) = self
            .focused_ime_panel
            .as_deref()
            .or(self.focused_keyboard_panel.as_deref())
            .map(str::to_owned)
        else {
            return;
        };

        let ime_state = match self.panels.get(&panel_id) {
            Some(panel) => {
                let visible =
                    guard_panel_call(&panel_id, "is_visible", || panel.driver.is_visible())
                        .unwrap_or(false);
                if visible {
                    guard_panel_call(&panel_id, "ime_state", || panel.driver.ime_state())
                        .unwrap_or_default()
                } else {
                    PanelImeState::default()
                }
            }
            None => PanelImeState::default(),
        };

        let _ = self.wayland.sync_text_input(
            ime_state.enabled,
            ime_state.secure,
            ime_state.cursor_rect,
        );
    }

    fn shutdown(&mut self) {
        self.held_repeat = None;
        self.hovered_panel_id = None;
        self.hovered_panel_surface = None;
        self.tooltip_source_panel_id = None;
        self.focused_keyboard_panel = None;
        self.focused_ime_panel = None;
        self.hub.stop();
        let panels: Vec<MountedPanel> = std::mem::take(&mut self.panels).into_values().collect();
        for panel in panels {
            let key = panel.wayland.surface_key();
            self.wayland.unregister_surface(&key);
            drop(panel.wayland);
        }
    }
}

struct ShowTooltipParams {
    owner: String,
    text: String,
    anchor_rect: Option<LogicalRect>,
    monitor_name: Option<String>,
    monitor_global_id: Option<u32>,
    is_panel: bool,
}

fn is_valid_anchor_rect(rect: LogicalRect) -> bool {
    rect.x.is_finite()
        && rect.y.is_finite()
        && rect.width.is_finite()
        && rect.height.is_finite()
        && rect.width > 0.0
        && rect.height > 0.0
}

fn parse_bool_arg(raw: Option<&str>) -> Option<bool> {
    match raw?.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn parse_non_empty_arg<'a>(
    raw: Option<&'a String>,
    action: &str,
    field: &str,
) -> Result<&'a str, String> {
    raw.map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{action} requires non-empty `{field}` argument"))
}

fn parse_u32_arg(raw: Option<&String>, err_msg: &str) -> Result<u32, String> {
    raw.map(|s| s.trim())
        .and_then(|s| s.parse::<u32>().ok())
        .ok_or_else(|| err_msg.to_owned())
}

fn parse_u32_range_arg(
    raw: Option<&String>,
    min: u32,
    max: u32,
    err_msg: &str,
) -> Result<u32, String> {
    let val = parse_u32_arg(raw, err_msg)?;
    if val < min || val > max {
        return Err(err_msg.to_owned());
    }
    Ok(val)
}

fn parse_u8_range_arg(raw: Option<&String>, min: u8, max: u8, err_msg: &str) -> Result<u8, String> {
    let val = raw
        .map(|s| s.trim())
        .and_then(|s| s.parse::<u8>().ok())
        .ok_or_else(|| err_msg.to_owned())?;
    if val < min || val > max {
        return Err(err_msg.to_owned());
    }
    Ok(val)
}

fn parse_volume_arg(raw: Option<&String>, action: &str) -> Result<f64, String> {
    let parsed = raw
        .map(|s| s.trim())
        .and_then(|s| s.parse::<f64>().ok())
        .ok_or_else(|| format!("{action} requires finite volume in {VOLUME_MIN}..={VOLUME_MAX}"))?;
    if !parsed.is_finite() || !(VOLUME_MIN..=VOLUME_MAX).contains(&parsed) {
        return Err(format!(
            "{action} volume must be finite and within {VOLUME_MIN}..={VOLUME_MAX}"
        ));
    }
    Ok(parsed)
}

fn parse_bluetooth_addr_arg(raw: Option<&String>, action: &str) -> Result<String, String> {
    let raw_str = parse_non_empty_arg(raw, action, "address")?;
    validate_bluetooth_address(raw_str).map_err(|err| err.to_string())
}

fn validate_nm_uuid_arg<'a>(raw: Option<&'a str>, action: &str) -> Result<&'a str, String> {
    let trimmed = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{action} requires non-empty `uuid` argument"))?;
    if trimmed.len() > 128
        || trimmed.starts_with('-')
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!("{action} invalid connection UUID `{trimmed}`"));
    }
    Ok(trimmed)
}

fn apply_offline_pipewire_volume(hub: &ServiceHub, id: u32, volume: f64) {
    let pct = volume_to_percent(volume);
    let mut snap = hub.pipewire().snapshot();
    for sink in &mut snap.sinks {
        if sink.id == id {
            sink.volume = volume;
            sink.volume_pct = pct;
        }
    }
    for src in &mut snap.sources {
        if src.id == id {
            src.volume = volume;
            src.volume_pct = pct;
        }
    }
    for stream in &mut snap.streams {
        if stream.id == id {
            stream.volume = volume;
            stream.volume_pct = pct;
        }
    }
    hub.pipewire().set_snapshot(snap);
}

fn apply_offline_pipewire_mute(hub: &ServiceHub, id: u32, muted: bool) {
    let mut snap = hub.pipewire().snapshot();
    for sink in &mut snap.sinks {
        if sink.id == id {
            sink.muted = muted;
        }
    }
    for src in &mut snap.sources {
        if src.id == id {
            src.muted = muted;
        }
    }
    for stream in &mut snap.streams {
        if stream.id == id {
            stream.muted = muted;
        }
    }
    hub.pipewire().set_snapshot(snap);
}

fn play_audio_test_sound_detached(hub: &ServiceHub) -> bool {
    const CANDIDATE_SOUNDS: &[&str] = &[
        "/usr/share/sounds/freedesktop/stereo/audio-volume-change.oga",
        "/usr/share/sounds/freedesktop/stereo/bell.oga",
        "/usr/share/sounds/freedesktop/stereo/complete.oga",
        "/usr/share/sounds/freedesktop/stereo/message.oga",
    ];
    let Some(sound_path) = CANDIDATE_SOUNDS
        .iter()
        .map(Path::new)
        .find(|path| path.is_file())
        .map(Path::to_path_buf)
    else {
        return false;
    };
    drop(hub.spawn_blocking(move || {
        let mut played = false;
        for program in ["pw-play", "paplay"] {
            let mut cmd = Command::new(program);
            cmd.arg(&sound_path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .env_remove("WAYLAND_SOCKET")
                .process_group(0);
            if let Ok(mut child) = cmd.spawn() {
                let deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) => break,
                        Ok(None) if Instant::now() < deadline => {
                            std::thread::sleep(Duration::from_millis(25));
                        }
                        _ => {
                            let _ = child.kill();
                            let _ = child.wait();
                            break;
                        }
                    }
                }
                played = true;
                break;
            }
        }
        if !played {
            tracing::debug!("audio-test-sound: neither pw-play nor paplay available");
        }
    }));
    true
}

async fn query_nmcli_saved_profiles() -> Vec<serde_json::Value> {
    let Ok(res) = process_run(ProcessRunSpec {
        program: "nmcli".to_owned(),
        args: vec![
            "-t".to_owned(),
            "-f".to_owned(),
            "UUID,NAME,TYPE,AUTOCONNECT".to_owned(),
            "connection".to_owned(),
            "show".to_owned(),
        ],
        stdin: None,
        timeout_ms: Some(1_500),
        cwd: None,
        env: BTreeMap::new(),
    })
    .await
    else {
        return Vec::new();
    };
    if res.timed_out || res.exit_code != 0 {
        return Vec::new();
    }
    parse_nmcli_saved_profiles(&res.stdout)
}

fn split_nmcli_terse_fields(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut chars = line.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                current.push(next);
            }
        } else if ch == ':' {
            fields.push(std::mem::take(&mut current));
        } else {
            current.push(ch);
        }
    }
    fields.push(current);
    fields
}

fn parse_nmcli_saved_profiles(stdout: &str) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let fields = split_nmcli_terse_fields(trimmed);
        if fields.len() < 4 {
            continue;
        }
        let uuid = fields[0].trim();
        let name = fields[1].trim();
        let kind = fields[2].trim();
        if uuid.is_empty() || kind == "loopback" {
            continue;
        }
        let autoconnect = matches!(
            fields[3].trim().to_ascii_lowercase().as_str(),
            "yes" | "true" | "1"
        );
        out.push(serde_json::json!({
            "uuid": uuid,
            "name": if name.is_empty() { uuid } else { name },
            "kind": kind,
            "autoconnect": autoconnect,
        }));
    }
    out
}

fn read_resolv_conf_dns(path: &Path) -> Vec<String> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut dns = Vec::new();
    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        if matches!(parts.next(), Some("nameserver"))
            && let Some(addr) = parts.next()
            && !dns.iter().any(|existing| existing == addr)
        {
            dns.push(addr.to_owned());
        }
    }
    dns
}

fn read_iface_mac_address(sys_net_root: &Path, iface: &str) -> Option<String> {
    let trimmed = iface.trim();
    if trimmed.is_empty() || trimmed.contains('/') || trimmed.contains("..") {
        return None;
    }
    let raw = std::fs::read_to_string(sys_net_root.join(trimmed).join("address")).ok()?;
    let mac = raw.trim().to_ascii_uppercase();
    if mac.is_empty() || mac == "00:00:00:00:00:00" {
        None
    } else {
        Some(mac)
    }
}

fn settings_socket_path() -> PathBuf {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    settings_socket_path_with(runtime_dir.as_deref())
}

fn settings_socket_path_with(xdg_runtime_dir: Option<&Path>) -> PathBuf {
    match xdg_runtime_dir.filter(|p| !p.as_os_str().is_empty()) {
        Some(dir) => dir.join(SETTINGS_SOCKET_NAME),
        None => PathBuf::from("/tmp").join(SETTINGS_SOCKET_NAME),
    }
}

fn resolve_settings_binary() -> String {
    let env_override = std::env::var("KYLVER_SETTINGS_BIN").ok();
    let current_exe = std::env::current_exe().ok();
    resolve_settings_binary_with(env_override.as_deref(), current_exe.as_deref())
}

fn resolve_settings_binary_with(env_override: Option<&str>, current_exe: Option<&Path>) -> String {
    if let Some(bin) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return bin.to_owned();
    }
    if let Some(sibling) = current_exe
        .and_then(Path::parent)
        .map(|dir| dir.join(SETTINGS_BIN_NAME))
        .filter(|path| path.is_file())
    {
        return sibling.to_string_lossy().into_owned();
    }
    SETTINGS_BIN_NAME.to_owned()
}

fn try_focus_running_settings(socket_path: &Path, page: Option<&str>) -> bool {
    let Ok(mut stream) = UnixStream::connect(socket_path) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(SETTINGS_SOCKET_TIMEOUT));
    let _ = stream.set_read_timeout(Some(SETTINGS_SOCKET_TIMEOUT));
    let payload = serde_json::json!({
        "op": "focus",
        "page": page,
    });
    let Ok(mut bytes) = serde_json::to_vec(&payload) else {
        return false;
    };
    bytes.push(b'\n');
    if stream.write_all(&bytes).is_err() || stream.flush().is_err() {
        return false;
    }
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let Ok(n) = reader.read_line(&mut line) else {
        return false;
    };
    if n == 0 {
        return false;
    }
    serde_json::from_str::<serde_json::Value>(line.trim())
        .ok()
        .and_then(|v| v.get("ok").and_then(serde_json::Value::as_bool))
        .unwrap_or(false)
}

fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_owned()
    }
}

fn guard_panel_call<R>(panel_id: &str, op: &str, f: impl FnOnce() -> R) -> Option<R> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(val) => Some(val),
        Err(payload) => {
            let msg = panic_payload_message(payload.as_ref());
            tracing::error!(
                panel_id = %panel_id,
                operation = op,
                panic = %msg,
                "isolated panic inside shell panel driver; keeping kylver-shell alive"
            );
            None
        }
    }
}

fn sync_panel_input_region(panel: &mut MountedPanel) {
    let Some(raw) = guard_panel_call(&panel.panel_id, "input_region", || {
        panel.driver.input_region()
    }) else {
        return;
    };
    let next = raw.map(|rects| {
        rects
            .into_iter()
            .filter_map(LogicalRect::to_protocol_input_rect)
            .collect::<Vec<_>>()
    });
    if panel.last_input_region != next {
        panel.wayland.set_input_region(next.as_deref());
        panel.last_input_region = next;
    }
}

fn parse_command_args(args_json: &str) -> Vec<String> {
    let trimmed = args_json.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    match serde_json::from_str::<serde_json::Value>(trimmed) {
        Ok(serde_json::Value::Array(items)) => items
            .into_iter()
            .map(|v| match v {
                serde_json::Value::String(s) => s,
                other => other.to_string(),
            })
            .collect(),
        Ok(serde_json::Value::String(s)) => vec![s],
        Ok(serde_json::Value::Null) => Vec::new(),
        Ok(other) => vec![other.to_string()],
        Err(_) => vec![trimmed.to_owned()],
    }
}

fn parse_sync_shell_command(action: &str, args_json: &str) -> Result<SyncCommand, String> {
    if action != SYNC_SHELL_COMMAND_ACTION {
        return Err(format!("unknown sync command action `{action}`"));
    }
    let cmd: SyncCommand = serde_json::from_str(args_json.trim())
        .map_err(|err| format!("invalid sync command payload: {err}"))?;
    cmd.validate().map_err(str::to_owned)?;
    Ok(cmd)
}

fn encode_shell_command_reply(result: Result<serde_json::Value, String>) -> (bool, String) {
    match result {
        Ok(val) => {
            let payload = serde_json::to_string(&val).unwrap_or_else(|_| "{}".to_owned());
            (true, payload)
        }
        Err(err_msg) => {
            let payload = serde_json::json!({ "error": err_msg }).to_string();
            (false, payload)
        }
    }
}

static HOST_SPAWNED_CHILDREN: Mutex<Vec<Child>> = Mutex::new(Vec::new());

fn reap_host_children() {
    let mut guard = HOST_SPAWNED_CHILDREN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain_mut(|child| matches!(child.try_wait(), Ok(None)));
}

fn build_detached_app_command(
    program: &str,
    args: &[String],
    terminal: bool,
    wayland_display: Option<&str>,
    xwayland_display: Option<&str>,
) -> Result<Command, String> {
    if program.trim().is_empty() {
        return Err("empty program name".to_owned());
    }
    let mut cmd = if terminal {
        let (term_bin, term_args) = detect_terminal_command()
            .ok_or_else(|| "no terminal emulator found in $TERMINAL or $PATH".to_owned())?;
        let mut c = Command::new(term_bin);
        c.args(term_args).arg(program).args(args);
        c
    } else {
        let mut c = Command::new(program);
        c.args(args);
        c
    };
    // Strip `kylver-shell`'s private pre-authenticated `WAYLAND_SOCKET` env var so launched apps
    // (including `kylver-settings`) always open a fresh client connection via `WAYLAND_DISPLAY`
    // instead of attempting to reuse or clobber `kylver-shell`'s Wayland FD, and explicitly export
    // Kylver's live XWayland `DISPLAY` so X11 apps (Steam, Proton, legacy X11 tools) work on VT
    // and never leak an outer host `DISPLAY` in nested mode.
    cmd.env("XDG_SESSION_TYPE", "wayland")
        .env("MOZ_ENABLE_WAYLAND", "1")
        .env("ELECTRON_OZONE_PLATFORM_HINT", "auto")
        .env_remove("WAYLAND_SOCKET")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    // Do not leak Kylver's compositor-scoped `RUST_LOG` filter (e.g. `kylver=info,...` from
    // `mise.toml`) into launched Rust apps such as Discord Phoenix, which would otherwise silence
    // the app's own diagnostics and crash/error logs.
    if std::env::var("RUST_LOG")
        .ok()
        .is_some_and(|v| v.starts_with("kylver="))
    {
        cmd.env_remove("RUST_LOG");
    }
    if let Some(wd) = wayland_display.filter(|s| !s.is_empty()) {
        cmd.env("WAYLAND_DISPLAY", wd);
    }
    if let Some(xd) = xwayland_display.filter(|s| !s.is_empty()) {
        cmd.env("DISPLAY", xd);
    } else {
        cmd.env_remove("DISPLAY");
    }
    Ok(cmd)
}

static SCOPE_LAUNCH_COUNTER: AtomicU64 = AtomicU64::new(1);

fn resolve_desktop_app_launch(
    snapshot: &ShellSnapshot,
    desktop_id: &str,
) -> Option<(String, String, Vec<String>, bool)> {
    let needle = desktop_id.trim();
    if needle.is_empty() {
        return None;
    }

    if let Some(app) = snapshot.launcher.apps.iter().find(|app| {
        app.desktop_id == needle || app.id == needle || app.desktop_id.eq_ignore_ascii_case(needle)
    }) {
        let argv = parse_exec_argv(&app.exec);
        let (program, args) = argv.split_first()?;
        if program.trim().is_empty() {
            return None;
        }
        return Some((
            app.desktop_id.clone(),
            program.clone(),
            args.to_vec(),
            app.terminal,
        ));
    }

    for item_id in &snapshot.launcher.menu_tree.order {
        let Some(item) = snapshot.launcher.menu_tree.items.get(item_id) else {
            continue;
        };
        if item.kind != MenuKind::App {
            continue;
        }
        let item_desktop_id = if !item.app_id.trim().is_empty() {
            item.app_id.trim()
        } else {
            item.id
                .strip_prefix("apps.")
                .unwrap_or(item.id.as_str())
                .trim()
        };
        if (item_desktop_id == needle
            || item.id == needle
            || item_desktop_id.eq_ignore_ascii_case(needle))
            && let LauncherActionKind::LaunchApp { exec, terminal, .. } = &item.action_kind
        {
            let argv = parse_exec_argv(exec);
            let (program, args) = argv.split_first()?;
            if program.trim().is_empty() {
                return None;
            }
            return Some((
                item_desktop_id.to_owned(),
                program.clone(),
                args.to_vec(),
                *terminal,
            ));
        }
    }

    None
}

fn sanitize_systemd_scope_unit(desktop_id: &str, seq: u64) -> String {
    let mut slug = String::new();
    for ch in desktop_id.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            slug.push(ch);
        } else {
            slug.push('_');
        }
        if slug.len() >= 48 {
            break;
        }
    }
    let slug = slug.trim_matches(|c| c == '.' || c == '-' || c == '_');
    let slug = if slug.is_empty() { "desktop" } else { slug };
    format!("app-kylver-{slug}-{}-{seq}.scope", std::process::id())
}

fn is_systemd_user_active() -> bool {
    let runtime_dir = match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => return false,
    };
    let has_systemd_socket = runtime_dir.join("systemd/private").exists();
    if !has_systemd_socket {
        return false;
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| dir.join("systemd-run").is_file())
}

fn build_scoped_desktop_app_command(
    desktop_id: &str,
    program: &str,
    args: &[String],
    terminal: bool,
    wayland_display: Option<&str>,
    xwayland_display: Option<&str>,
    use_systemd_scope: bool,
) -> Result<Command, String> {
    if !use_systemd_scope {
        return build_detached_app_command(
            program,
            args,
            terminal,
            wayland_display,
            xwayland_display,
        );
    }
    if program.trim().is_empty() {
        return Err("empty program name".to_owned());
    }

    let seq = SCOPE_LAUNCH_COUNTER.fetch_add(1, Ordering::Relaxed);
    let unit_name = sanitize_systemd_scope_unit(desktop_id, seq);

    let mut cmd = Command::new("systemd-run");
    cmd.args([
        "--user",
        "--scope",
        "--quiet",
        "--collect",
        &format!("--unit={unit_name}"),
        "--",
    ]);

    if terminal {
        let (term_bin, term_args) = detect_terminal_command()
            .ok_or_else(|| "no terminal emulator found in $TERMINAL or $PATH".to_owned())?;
        cmd.arg(term_bin).args(term_args).arg(program).args(args);
    } else {
        cmd.arg(program).args(args);
    }

    cmd.env("XDG_SESSION_TYPE", "wayland")
        .env("MOZ_ENABLE_WAYLAND", "1")
        .env("ELECTRON_OZONE_PLATFORM_HINT", "auto")
        .env_remove("WAYLAND_SOCKET")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    if std::env::var("RUST_LOG")
        .ok()
        .is_some_and(|v| v.starts_with("kylver="))
    {
        cmd.env_remove("RUST_LOG");
    }
    if let Some(wd) = wayland_display.filter(|s| !s.is_empty()) {
        cmd.env("WAYLAND_DISPLAY", wd);
    }
    if let Some(xd) = xwayland_display.filter(|s| !s.is_empty()) {
        cmd.env("DISPLAY", xd);
    } else {
        cmd.env_remove("DISPLAY");
    }
    Ok(cmd)
}

fn spawn_desktop_app_scoped(
    desktop_id: &str,
    program: &str,
    args: &[String],
    terminal: bool,
    wayland_display: Option<&str>,
    xwayland_display: Option<&str>,
) -> Result<(), String> {
    if is_systemd_user_active()
        && let Ok(mut scoped_cmd) = build_scoped_desktop_app_command(
            desktop_id,
            program,
            args,
            terminal,
            wayland_display,
            xwayland_display,
            true,
        )
    {
        match scoped_cmd.spawn() {
            Ok(child) => {
                let mut guard = HOST_SPAWNED_CHILDREN
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.retain_mut(|existing| matches!(existing.try_wait(), Ok(None)));
                guard.push(child);
                return Ok(());
            }
            Err(err) => {
                tracing::debug!(
                    desktop_id,
                    program,
                    error = %err,
                    "systemd-run --user --scope launch failed; falling back to direct spawn"
                );
            }
        }
    }

    spawn_detached_app(program, args, terminal, wayland_display, xwayland_display)
}

fn spawn_detached_app(
    program: &str,
    args: &[String],
    terminal: bool,
    wayland_display: Option<&str>,
    xwayland_display: Option<&str>,
) -> Result<(), String> {
    let mut cmd =
        build_detached_app_command(program, args, terminal, wayland_display, xwayland_display)?;
    let child = cmd
        .spawn()
        .map_err(|err| format!("failed to spawn `{program}`: {err}"))?;
    let mut guard = HOST_SPAWNED_CHILDREN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain_mut(|existing| matches!(existing.try_wait(), Ok(None)));
    guard.push(child);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, VecDeque};

    use rune::{Color, Cx, El, Key, el, text};

    use super::*;
    use crate::cutout::NotchSpec;
    use crate::overlay_host::{
        BarSection, BarWidgetAnchor, TOOLTIP_INITIAL_DELAY, TOOLTIP_WARM_WINDOW,
        TOOLTIP_WATCHDOG_INTERVAL, TooltipRequest, estimate_tooltip_size,
    };
    use crate::panel_runtime::RunePanelComponent;
    use crate::surface::SurfaceSpec;

    type RecordedInputRegion = (String, Option<Vec<(i32, i32, i32, i32)>>);

    #[derive(Default)]
    struct MockRecords {
        created_panels: Vec<String>,
        created_panel_outputs: Vec<(String, Option<u32>)>,
        destroyed_panels: Vec<String>,
        ring_attachments: Vec<String>,
        commits: Vec<(String, FrameCommitMeta)>,
        geometries: Vec<(String, (i32, i32, u32, u32))>,
        exclusive_zones: Vec<(String, Option<(BarEdge, u32)>)>,
        keyboard_modes: Vec<(String, KeyboardMode)>,
        visibilities: Vec<(String, bool)>,
        input_regions: Vec<RecordedInputRegion>,
        shell_replies: Vec<(u32, bool, String)>,
        capture_requests: Vec<(String, String)>,
        quit_session_calls: usize,
        night_light_calls: Vec<(bool, u32, String)>,
        dpms_calls: Vec<(DpmsMode, Option<String>)>,
        lock_calls: usize,
        keyboard_layout_switches: Vec<i32>,
        keyboard_layout_indices: Vec<u32>,
        activity_snapshots: Vec<String>,
        app_catalogs: Vec<String>,
        idle_timeouts: Vec<(IdleNotificationKind, u32)>,
        cleared_idle_timeouts: Vec<IdleNotificationKind>,
        text_input_syncs: Vec<PanelImeState>,
    }

    struct MockPanelHandle {
        panel_id: String,
        surface_key: SurfaceKey,
        records: Arc<Mutex<MockRecords>>,
    }

    impl PanelTransport for MockPanelHandle {
        fn surface_key(&self) -> SurfaceKey {
            self.surface_key.clone()
        }

        fn attach_ring(&self, _memfd: BorrowedFd<'_>, _byte_size: u32) {
            self.records
                .lock()
                .expect("records lock")
                .ring_attachments
                .push(self.panel_id.clone());
        }

        fn set_geometry(&self, x: i32, y: i32, width: u32, height: u32) {
            self.records
                .lock()
                .expect("records lock")
                .geometries
                .push((self.panel_id.clone(), (x, y, width, height)));
        }

        fn set_exclusive_zone(&self, zone: Option<(BarEdge, u32)>) {
            self.records
                .lock()
                .expect("records lock")
                .exclusive_zones
                .push((self.panel_id.clone(), zone));
        }

        fn set_keyboard_interactivity(&self, mode: KeyboardMode) {
            self.records
                .lock()
                .expect("records lock")
                .keyboard_modes
                .push((self.panel_id.clone(), mode));
        }

        fn set_visible(&self, visible: bool) {
            self.records
                .lock()
                .expect("records lock")
                .visibilities
                .push((self.panel_id.clone(), visible));
        }

        fn set_input_region(&self, rects: Option<&[(i32, i32, i32, i32)]>) {
            self.records
                .lock()
                .expect("records lock")
                .input_regions
                .push((
                    self.panel_id.clone(),
                    rects.map(<[(i32, i32, i32, i32)]>::to_vec),
                ));
        }

        fn commit_frame(&self, meta: &FrameCommitMeta) {
            self.records
                .lock()
                .expect("records lock")
                .commits
                .push((self.panel_id.clone(), *meta));
        }
    }

    impl Drop for MockPanelHandle {
        fn drop(&mut self) {
            self.records
                .lock()
                .expect("records lock")
                .destroyed_panels
                .push(self.panel_id.clone());
        }
    }

    struct MockHostTransport {
        next_surface_id: u64,
        events: VecDeque<WaylandEvent>,
        surface_to_panel: HashMap<SurfaceKey, String>,
        repeat_info: KeyRepeatInfo,
        quit_session_supported: bool,
        records: Arc<Mutex<MockRecords>>,
    }

    impl MockHostTransport {
        fn new() -> (Self, Arc<Mutex<MockRecords>>) {
            let records = Arc::new(Mutex::new(MockRecords::default()));
            (
                Self {
                    next_surface_id: 1,
                    events: VecDeque::new(),
                    surface_to_panel: HashMap::new(),
                    repeat_info: KeyRepeatInfo {
                        rate_hz: 20,
                        delay_ms: 50,
                    },
                    quit_session_supported: true,
                    records: Arc::clone(&records),
                },
                records,
            )
        }

        fn push_event(&mut self, event: WaylandEvent) {
            self.events.push_back(event);
        }

        fn register_wayland_surface(&mut self, surface_id: ObjectId, panel_id: impl Into<String>) {
            self.surface_to_panel
                .insert(SurfaceKey::Wayland(surface_id), panel_id.into());
        }
    }

    impl HostTransport for MockHostTransport {
        fn drain_events(&mut self) -> Vec<WaylandEvent> {
            self.events.drain(..).collect()
        }

        fn panel_id_for_surface(&self, surface_key: &SurfaceKey) -> Option<&str> {
            self.surface_to_panel.get(surface_key).map(String::as_str)
        }

        fn unregister_surface(&mut self, surface_key: &SurfaceKey) {
            self.surface_to_panel.remove(surface_key);
        }

        fn repeat_info(&self) -> KeyRepeatInfo {
            self.repeat_info
        }

        fn create_panel(
            &mut self,
            panel_id: String,
            output_global_name: Option<u32>,
            _role: PanelRole,
            _layer: SurfaceLayer,
        ) -> Result<Box<dyn PanelTransport>, WaylandClientError> {
            let key = SurfaceKey::Mock(self.next_surface_id);
            self.next_surface_id += 1;
            self.surface_to_panel.insert(key.clone(), panel_id.clone());
            {
                let mut rec = self.records.lock().expect("records lock");
                rec.created_panels.push(panel_id.clone());
                rec.created_panel_outputs
                    .push((panel_id.clone(), output_global_name));
            }
            Ok(Box::new(MockPanelHandle {
                panel_id,
                surface_key: key,
                records: Arc::clone(&self.records),
            }))
        }

        fn switch_workspace(&self, _workspace_id: u32) {}
        fn cycle_layout(&self) {}
        fn set_layout(&self, _layout_id: &str) {}
        fn focus_window(&self, _window_id: u64) {}
        fn close_window(&self, _window_id: u64) {}
        fn toggle_float(&self, _window_id: u64) {}
        fn reload_theme(&self) {}

        fn shell_reply(&self, seq: u32, ok: bool, json_payload: &str) {
            self.records
                .lock()
                .expect("records lock")
                .shell_replies
                .push((seq, ok, json_payload.to_owned()));
        }

        fn capture_request(&self, action: &str, args_json: &str) {
            self.records
                .lock()
                .expect("records lock")
                .capture_requests
                .push((action.to_owned(), args_json.to_owned()));
        }

        fn quit_session(&self) -> bool {
            self.records
                .lock()
                .expect("records lock")
                .quit_session_calls += 1;
            self.quit_session_supported
        }

        fn set_night_light(&self, enabled: bool, temperature_k: u32, mode: &str) -> bool {
            self.records
                .lock()
                .expect("records lock")
                .night_light_calls
                .push((enabled, temperature_k, mode.to_owned()));
            true
        }

        fn set_dpms(&self, mode: DpmsMode, output_name: Option<&str>) -> bool {
            self.records
                .lock()
                .expect("records lock")
                .dpms_calls
                .push((mode, output_name.map(str::to_owned)));
            true
        }

        fn request_lock(&self) -> bool {
            self.records.lock().expect("records lock").lock_calls += 1;
            true
        }

        fn switch_keyboard_layout(&mut self, delta: i32) -> bool {
            self.records
                .lock()
                .expect("records lock")
                .keyboard_layout_switches
                .push(delta);
            true
        }

        fn set_keyboard_layout_index(&mut self, index: u32) -> bool {
            self.records
                .lock()
                .expect("records lock")
                .keyboard_layout_indices
                .push(index);
            true
        }

        fn sync_activity_snapshot(&self, json_payload: &str) -> bool {
            self.records
                .lock()
                .expect("records lock")
                .activity_snapshots
                .push(json_payload.to_owned());
            true
        }

        fn sync_app_catalog_fd(&self, memfd: BorrowedFd<'_>, byte_size: u32) -> bool {
            use std::io::Read as _;
            let owned = memfd.try_clone_to_owned().expect("clone catalog memfd");
            let mut file = File::from(owned);
            file.seek(SeekFrom::Start(0)).expect("rewind catalog memfd");
            let mut buf = vec![0_u8; byte_size as usize];
            file.read_exact(&mut buf).expect("read catalog memfd bytes");
            let json = String::from_utf8(buf).expect("valid utf8 catalog json");
            self.records
                .lock()
                .expect("records lock")
                .app_catalogs
                .push(json);
            true
        }

        fn register_idle_timeout(&mut self, kind: IdleNotificationKind, timeout_ms: u32) -> bool {
            self.records
                .lock()
                .expect("records lock")
                .idle_timeouts
                .push((kind, timeout_ms));
            true
        }

        fn clear_idle_timeout(&mut self, kind: IdleNotificationKind) {
            self.records
                .lock()
                .expect("records lock")
                .cleared_idle_timeouts
                .push(kind);
        }

        fn sync_text_input(
            &mut self,
            enabled: bool,
            secure: bool,
            cursor_rect: Option<[i32; 4]>,
        ) -> bool {
            self.records
                .lock()
                .expect("records lock")
                .text_input_syncs
                .push(PanelImeState {
                    enabled,
                    secure,
                    cursor_rect,
                });
            true
        }
    }

    #[derive(Default)]
    struct MockPanelState {
        label: String,
        commands: Vec<String>,
        key_hits: usize,
    }

    fn mock_panel_view(state: &MockPanelState, _cx: &mut Cx<MockPanelState>) -> El {
        el().w_full()
            .h_full()
            .child(text(&state.label).color(Color::WHITE))
    }

    fn build_mock_panel(spec: SurfaceSpec, label: &str) -> Box<dyn PanelDriver> {
        let panel = RunePanelComponent::new(
            spec,
            MockPanelState {
                label: label.to_owned(),
                commands: Vec::new(),
                key_hits: 0,
            },
            mock_panel_view,
        )
        .expect("build mock rune panel")
        .with_on_key(|s, _ev, _tx| {
            s.key_hits += 1;
            true
        })
        .with_on_command(|s, action, args, _disp| {
            s.commands.push(format!("{action}:{args:?}"));
            s.label = format!("cmd:{action}");
            Ok(serde_json::json!({ "handled": action, "args": args }))
        });
        Box::new(panel)
    }

    fn new_test_host(
        cutouts: DisplayCutouts,
    ) -> (HostRuntime<MockHostTransport>, Arc<Mutex<MockRecords>>) {
        new_test_host_with_hub(
            ServiceHub::offline(),
            cutouts,
            PathBuf::from("/tmp/stay-awake"),
        )
    }

    fn new_test_host_with_hub(
        hub: ServiceHub,
        cutouts: DisplayCutouts,
        stay_awake_path: PathBuf,
    ) -> (HostRuntime<MockHostTransport>, Arc<Mutex<MockRecords>>) {
        let snap = Arc::new(hub.snapshot());
        let slices = snap.slices;
        let idle_daemon = IdleDaemon::new(&snap.config.idle, stay_awake_path);
        let (transport, records) = MockHostTransport::new();
        let runtime = HostRuntime {
            hub,
            wayland: transport,
            dispatcher: ShellDispatcher::noop(),
            sync_reply_tx: None,
            bar_factory: Some(Box::new(|out, _disp| {
                let spec =
                    SurfaceSpec::bar(format!("bar:{}", out.connector_name), BarEdge::Top, 30.0);
                Ok(build_mock_panel(spec, &out.connector_name))
            })),
            cutouts,
            bar_anchors: Arc::new(BarAnchorRegistry::new()),
            popups: Arc::new(Mutex::new(PopupCoordinator::new())),
            active_modal: ActiveModalState::new(),
            extensions: None,
            tooltips: Arc::new(TooltipManager::new()),
            idle_daemon,
            launcher_panel_id: DEFAULT_LAUNCHER_PANEL_ID.to_owned(),
            outputs: BTreeMap::new(),
            panels: BTreeMap::new(),
            latest_snapshot: snap,
            last_slices: slices,
            last_activity_snapshot: None,
            last_app_catalog: None,
            activity_pipewire_ready: true,
            activity_media_ready: true,
            activity_tray_ready: true,
            bar_hidden: false,
            held_repeat: None,
            hovered_panel_id: None,
            hovered_panel_surface: None,
            tooltip_source_panel_id: None,
            focused_keyboard_panel: None,
            focused_ime_panel: None,
            should_quit: false,
            session_quit_requested: false,
            settings_socket_override: None,
            settings_bin_override: None,
            launched_desktop_apps: None,
        };
        (runtime, records)
    }

    #[test]
    fn parses_shell_command_args_variants() {
        assert!(parse_command_args("").is_empty());
        assert!(parse_command_args("null").is_empty());
        assert_eq!(parse_command_args(r#"["a", "b"]"#), vec!["a", "b"]);
        assert_eq!(parse_command_args(r#""apps""#), vec!["apps"]);
        assert_eq!(parse_command_args("raw-arg"), vec!["raw-arg"]);
    }

    #[test]
    fn shell_host_builder_wires_dispatcher_and_anchors_without_wayland() {
        let hub = ServiceHub::offline();
        let host = ShellHost::new(hub)
            .with_cutouts(DisplayCutouts::empty())
            .with_launcher_panel_id("launcher");
        assert!(host.bar_anchors().is_empty());
        let dispatcher = host.dispatcher();
        dispatcher.dispatch(ShellAction::CycleLayout);
        dispatcher.dispatch(ShellAction::Quit);
        let rx = host.action_rx.expect("action channel present");
        assert_eq!(rx.try_recv().expect("action 1"), ShellAction::CycleLayout);
        assert_eq!(rx.try_recv().expect("action 2"), ShellAction::Quit);
    }

    #[test]
    fn host_runtime_handles_shell_command_gpu_reset_and_frame_done_hide_show_without_deadlock() {
        let (mut host, records) = new_test_host(DisplayCutouts::empty());
        let mut launcher_spec = SurfaceSpec::launcher("launcher");
        launcher_spec.initially_visible = true;
        host.mount_panel(build_mock_panel(launcher_spec, "Launcher Initial"), None)
            .expect("mount launcher");

        // 1. Initial frame commit sets in_flight_seq = Some(1).
        host.commit_pending_frames();
        assert_eq!(records.lock().expect("lock").commits.len(), 1);
        let first_seq = records.lock().expect("lock").commits[0].1.frame_seq;
        assert_eq!(first_seq, 1);

        // Stale frame_done for an unrelated seq must NOT unblock commits.
        host.wayland.push_event(WaylandEvent::PanelFrameDone {
            panel_id: "launcher".to_owned(),
            slot_idx: 0,
            frame_seq: 999,
        });
        host.process_wayland_events();
        assert_eq!(host.panels["launcher"].in_flight_seq, Some(1));

        // Matching frame_done clears in_flight_seq cleanly.
        host.wayland.push_event(WaylandEvent::PanelFrameDone {
            panel_id: "launcher".to_owned(),
            slot_idx: 0,
            frame_seq: 1,
        });
        host.process_wayland_events();
        assert_eq!(host.panels["launcher"].in_flight_seq, None);

        // 2. shell_command -> shell_reply for list, panel command, and unknown panel.
        host.wayland.push_event(WaylandEvent::ShellCommand {
            seq: 10,
            target: "shell".to_owned(),
            action: "list".to_owned(),
            args_json: String::new(),
        });
        host.wayland.push_event(WaylandEvent::ShellCommand {
            seq: 11,
            target: "launcher".to_owned(),
            action: "show".to_owned(),
            args_json: r#"["apps"]"#.to_owned(),
        });
        host.wayland.push_event(WaylandEvent::ShellCommand {
            seq: 12,
            target: "missing-panel".to_owned(),
            action: "ping".to_owned(),
            args_json: String::new(),
        });
        host.process_wayland_events();

        let replies = records.lock().expect("lock").shell_replies.clone();
        assert_eq!(replies.len(), 3);
        assert_eq!(replies[0].0, 10);
        assert!(replies[0].1);
        assert!(replies[0].2.contains("\"launcher\""));
        assert_eq!(replies[1].0, 11);
        assert!(replies[1].1);
        assert_eq!(replies[2].0, 12);
        assert!(!replies[2].1);

        // 3. Commit frame 2 (leaves in_flight_seq = Some(2)), then hide + show WITHOUT frame_done:
        // must clear in_flight_seq so frame 3 commits immediately without deadlock!
        host.commit_pending_frames();
        assert_eq!(records.lock().expect("lock").commits.len(), 2);
        assert!(host.panels["launcher"].in_flight_seq.is_some());

        host.set_panel_visibility("launcher", false);
        assert_eq!(host.panels["launcher"].in_flight_seq, None);
        host.set_panel_visibility("launcher", true);
        host.commit_pending_frames();
        assert_eq!(
            records.lock().expect("lock").commits.len(),
            3,
            "re-showing a panel hidden while a frame was in flight must not deadlock"
        );

        // 4. gpu_reset clears in_flight_seq and forces a full 0..max_seen_row atlas resync.
        host.wayland.push_event(WaylandEvent::GpuReset);
        host.process_wayland_events();
        assert_eq!(host.panels["launcher"].in_flight_seq, None);
        host.commit_pending_frames();
        let commits = records.lock().expect("lock").commits.clone();
        assert_eq!(commits.len(), 4);
        assert_eq!(commits[3].1.atlas_dirty_y_start, 0);
        assert!(
            commits[3].1.atlas_dirty_y_end > 0,
            "gpu_reset must upload full R8 atlas rows 0..max_seen_row"
        );
    }

    #[test]
    fn host_runtime_output_lifecycle_deduplicates_bars_and_clears_repeat_on_remove_or_hide() {
        let (mut host, records) = new_test_host(DisplayCutouts::empty());
        let dp1 = OutputInfo::new(7, "DP-1", 1920.0, 1080.0, 1.0, 120_000);

        // Duplicate Added events for the same output global must only mount one bar.
        host.wayland
            .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Added(
                dp1.clone(),
            )));
        host.wayland
            .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Added(
                dp1.clone(),
            )));
        host.process_wayland_events();
        assert_eq!(host.panels.len(), 1);
        assert_eq!(records.lock().expect("lock").created_panels.len(), 1);

        // Record an anchor on DP-1 and start a held key repeat on its bar surface.
        host.bar_anchors.record(BarWidgetAnchor {
            owner_id: "clock".to_owned(),
            monitor_name: "DP-1".to_owned(),
            monitor_global_id: Some(7),
            section: BarSection::Center,
            order: 0,
            rect: LogicalRect {
                x: 900.0,
                y: 0.0,
                width: 80.0,
                height: 30.0,
            },
            has_panel: false,
        });
        let surface_key = host.panels["bar:DP-1"].wayland.surface_key();
        host.handle_keyboard_key(
            surface_key.clone(),
            30,
            KeyEvent::from(Key::Text("a".to_owned())),
            true,
            true,
        );
        assert!(host.held_repeat.is_some());

        // Hiding the panel clears its held repeat timer immediately.
        host.set_panel_visibility("bar:DP-1", false);
        assert!(host.held_repeat.is_none());

        // Re-show and update output resolution -> bar geometry updates cleanly.
        host.set_panel_visibility("bar:DP-1", true);
        let dp1_4k = OutputInfo::new(7, "DP-1", 2560.0, 1440.0, 1.5, 144_000);
        host.wayland
            .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Updated(
                dp1_4k,
            )));
        host.process_wayland_events();
        assert_eq!(host.panels["bar:DP-1"].logical_size, (2560.0, 30.0));

        // Re-arm held repeat, then unplug DP-1 -> panel destroyed, anchors cleared, repeat cleared.
        host.handle_keyboard_key(
            surface_key,
            30,
            KeyEvent::from(Key::Text("a".to_owned())),
            true,
            true,
        );
        assert!(host.held_repeat.is_some());
        host.wayland
            .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Removed {
                global_name: 7,
                connector_name: "DP-1".to_owned(),
            }));
        host.process_wayland_events();
        assert!(host.panels.is_empty());
        assert!(host.bar_anchors.is_empty());
        assert!(host.held_repeat.is_none());
        assert_eq!(
            records.lock().expect("lock").destroyed_panels,
            vec!["bar:DP-1".to_owned()]
        );
    }

    #[test]
    fn host_runtime_tooltip_watchdog_advances_without_busy_spin() {
        let (mut host, _records) = new_test_host(DisplayCutouts::empty());
        let t0 = Instant::now();
        let req = TooltipRequest {
            owner_id: "ws-1".to_owned(),
            text: "Workspace 1".to_owned(),
            anchor_rect: LogicalRect {
                x: 20.0,
                y: 0.0,
                width: 30.0,
                height: 30.0,
            },
            bar_edge: BarEdge::Top,
            is_panel: false,
            monitor_size: (1920.0, 1080.0),
            monitor_global_id: Some(1),
        };

        let _ = host.tooltips.hover_enter(req, t0);
        assert!(!host.tooltips.is_visible());

        // Reveal after initial 400ms delay.
        let t_show = t0 + TOOLTIP_INITIAL_DELAY;
        host.tick_timers(t_show);
        assert!(host.tooltips.is_visible());
        assert_eq!(host.next_timeout(t_show), Some(TOOLTIP_WATCHDOG_INTERVAL));

        // Watchdog fires at +100ms -> transitions to Cooldown (400ms) instead of spinning at 0ms!
        let t_watchdog = t_show + TOOLTIP_WATCHDOG_INTERVAL;
        host.tick_timers(t_watchdog);
        assert!(!host.tooltips.is_visible());
        assert_eq!(host.next_timeout(t_watchdog), Some(TOOLTIP_WARM_WINDOW));

        // Cooldown expires at +400ms -> Idle (`next_timeout == None`, 0% CPU).
        let t_idle = t_watchdog + TOOLTIP_WARM_WINDOW;
        host.tick_timers(t_idle);
        assert_eq!(host.next_timeout(t_idle), None);
    }

    #[test]
    fn compute_panel_rect_preserves_floating_margins_on_bottom_and_right_bars_with_cutouts() {
        let mut cutouts = DisplayCutouts::empty();
        cutouts.insert(NotchSpec {
            connector: "eDP-1".to_owned(),
            height: 40.0,
            width: 180.0,
            edge: BarEdge::Bottom,
            notch_floor: None,
        });
        cutouts.insert(NotchSpec {
            connector: "eDP-2".to_owned(),
            height: 44.0,
            width: 180.0,
            edge: BarEdge::Right,
            notch_floor: None,
        });
        let (host, _records) = new_test_host(cutouts);

        // Floating bottom bar on an output WITHOUT cutout keeps its outer floating_margin_y (6px).
        let dp1 = OutputInfo::new(1, "DP-1", 1920.0, 1080.0, 1.0, 60_000);
        let bottom_bar = build_mock_panel(
            SurfaceSpec::bar("bar:DP-1", BarEdge::Bottom, 30.0),
            "bottom",
        );
        let rect_no_cutout =
            host.compute_panel_rect(&*bottom_bar, Some(&dp1), (1920.0, 1080.0), true);
        assert_eq!(
            rect_no_cutout,
            LogicalRect {
                x: 8.0,
                y: 1080.0 - 30.0 - 6.0,
                width: 1904.0,
                height: 30.0,
            }
        );

        // Floating bottom bar on eDP-1 (40px bottom cutout) grows by +10px inward while keeping 6px outer margin.
        let edp1 = OutputInfo::new(2, "eDP-1", 1920.0, 1080.0, 1.0, 60_000);
        let rect_with_cutout =
            host.compute_panel_rect(&*bottom_bar, Some(&edp1), (1920.0, 1080.0), true);
        assert_eq!(
            rect_with_cutout,
            LogicalRect {
                x: 8.0,
                y: 1080.0 - 40.0 - 6.0,
                width: 1904.0,
                height: 40.0,
            }
        );

        // Floating right bar without cutout keeps outer floating_margin_x (8px); with 44px cutout grows inward by +12px.
        let right_bar = build_mock_panel(
            SurfaceSpec::bar("bar:DP-1-r", BarEdge::Right, 32.0),
            "right",
        );
        let right_no_cutout =
            host.compute_panel_rect(&*right_bar, Some(&dp1), (1920.0, 1080.0), true);
        assert_eq!(
            right_no_cutout,
            LogicalRect {
                x: 1920.0 - 32.0 - 8.0,
                y: 6.0,
                width: 32.0,
                height: 1068.0,
            }
        );
        let edp2 = OutputInfo::new(3, "eDP-2", 1920.0, 1080.0, 1.0, 60_000);
        let right_with_cutout =
            host.compute_panel_rect(&*right_bar, Some(&edp2), (1920.0, 1080.0), true);
        assert_eq!(
            right_with_cutout,
            LogicalRect {
                x: 1920.0 - 44.0 - 8.0,
                y: 6.0,
                width: 44.0,
                height: 1068.0,
            }
        );
    }

    #[test]
    fn settings_shell_commands_cover_all_ten_contract_actions_and_persist_shell_toml() {
        use std::os::unix::net::UnixListener;

        use kylver_luau::NoopHostBridge;
        use kylver_services::{ServicePaths, ShellConfig};
        use tempfile::TempDir;

        let tmp = TempDir::new().expect("tempdir");
        let ext_root = tmp.path().join("extensions");

        // 1. Healthy bar widget extension with settings_schema + on_config_changed hook.
        let good_dir = ext_root.join("good-clock");
        std::fs::create_dir_all(&good_dir).expect("mkdir good");
        std::fs::write(
            good_dir.join("manifest.toml"),
            r#"
id = "test.clock"
name = "Test Clock"
version = "1.2.3"
description = "Clock widget"
kinds = ["bar"]

[defaults]
format = "24h"
show_seconds = false

[[settings_schema]]
key = "format"
label = "Time format"
type = "enum"
options = [
  { value = "24h", label = "24-hour" },
  { value = "12h", label = "12-hour" },
]
"#,
        )
        .expect("write good manifest");
        std::fs::write(
            good_dir.join("init.luau"),
            r#"
local M = {}
function M.init()
    return { format = "24h", updates = 0 }
end
function M.on_config_changed(state, cfg)
    state.format = cfg.format or state.format
    state.updates = state.updates + 1
end
function M.render_bar(state, _ctx)
    return ui.text(state.format)
end
return M
"#,
        )
        .expect("write good script");

        // 2. Broken extension isolated into Error status.
        let bad_dir = ext_root.join("broken-ext");
        std::fs::create_dir_all(&bad_dir).expect("mkdir bad");
        std::fs::write(
            bad_dir.join("manifest.toml"),
            r#"
id = "test.broken"
name = "Broken Ext"
version = "0.0.1"
kinds = ["service"]
"#,
        )
        .expect("write bad manifest");
        std::fs::write(bad_dir.join("init.luau"), "syntax error !!!").expect("write bad script");

        let mut mgr =
            ExtensionManager::with_dirs(Arc::new(NoopHostBridge), Some(ext_root.clone()), None);
        let _ = mgr.discover_and_load();
        let ext_mgr = Arc::new(Mutex::new(mgr));

        let hub = ServiceHub::with_paths(ServicePaths::in_dir(tmp.path()));
        let snap = Arc::new(hub.snapshot());
        let slices = snap.slices;
        let idle_daemon = IdleDaemon::new(&snap.config.idle, PathBuf::from("/tmp/stay-awake"));
        let (transport, records) = MockHostTransport::new();
        let mut host = HostRuntime {
            hub: hub.clone(),
            wayland: transport,
            dispatcher: ShellDispatcher::noop(),
            sync_reply_tx: None,
            bar_factory: None,
            cutouts: DisplayCutouts::empty(),
            bar_anchors: Arc::new(BarAnchorRegistry::new()),
            popups: Arc::new(Mutex::new(PopupCoordinator::new())),
            active_modal: ActiveModalState::new(),
            extensions: Some(Arc::clone(&ext_mgr)),
            tooltips: Arc::new(TooltipManager::new()),
            idle_daemon,
            launcher_panel_id: DEFAULT_LAUNCHER_PANEL_ID.to_owned(),
            outputs: BTreeMap::new(),
            panels: BTreeMap::new(),
            latest_snapshot: snap,
            last_slices: slices,
            last_activity_snapshot: None,
            last_app_catalog: None,
            activity_pipewire_ready: true,
            activity_media_ready: true,
            activity_tray_ready: true,
            bar_hidden: false,
            held_repeat: None,
            hovered_panel_id: None,
            hovered_panel_surface: None,
            tooltip_source_panel_id: None,
            focused_keyboard_panel: None,
            focused_ime_panel: None,
            should_quit: false,
            session_quit_requested: false,
            settings_socket_override: None,
            settings_bin_override: None,
            launched_desktop_apps: None,
        };

        let dispatch = |host: &mut HostRuntime<MockHostTransport>,
                        seq: u32,
                        action: &str,
                        args: &[&str]|
         -> (bool, serde_json::Value) {
            let args_json = serde_json::to_string(&args).expect("serialize args");
            host.wayland.push_event(WaylandEvent::ShellCommand {
                seq,
                target: "settings".to_owned(),
                action: action.to_owned(),
                args_json,
            });
            host.process_wayland_events();
            let replies = records.lock().expect("records lock");
            let last = replies.shell_replies.last().expect("shell reply");
            assert_eq!(last.0, seq);
            (
                last.1,
                serde_json::from_str(&last.2).expect("valid JSON reply"),
            )
        };

        // 1. list-extensions
        let (ok, list) = dispatch(&mut host, 1, "list-extensions", &[]);
        assert!(ok);
        let arr = list.as_array().expect("extensions array");
        assert_eq!(arr.len(), 2);
        let clock = arr
            .iter()
            .find(|e| e["id"] == "test.clock")
            .expect("test.clock entry");
        assert_eq!(clock["name"], "Test Clock");
        assert_eq!(clock["version"], "1.2.3");
        assert_eq!(clock["description"], "Clock widget");
        assert_eq!(clock["is_bar_widget"], true);
        assert_eq!(clock["source"], "bundled");
        assert_eq!(clock["entry_file"], "init.luau");
        assert_eq!(clock["enabled"], true);
        assert_eq!(clock["status"], "active");
        assert_eq!(clock["error_message"], serde_json::Value::Null);
        assert_eq!(clock["schema"].as_array().expect("schema").len(), 1);
        assert_eq!(clock["values"]["format"], "24h");

        let broken = arr
            .iter()
            .find(|e| e["id"] == "test.broken")
            .expect("test.broken entry");
        assert_eq!(broken["status"], "error");
        assert!(broken["error_message"].as_str().is_some());

        // 2. update-extension-setting -> persists to shell.toml + calls on_config_changed
        let (ok, upd) = dispatch(
            &mut host,
            2,
            "update-extension-setting",
            &["test.clock", "format", "\"12h\""],
        );
        assert!(ok, "update-extension-setting failed: {upd}");
        assert_eq!(upd, serde_json::json!({ "ok": true }));
        let saved_cfg = ShellConfig::load_from_path(&tmp.path().join("config/shell.toml"))
            .expect("load shell.toml");
        assert_eq!(
            saved_cfg.extensions.extension_settings_json("test.clock")["format"],
            "12h"
        );
        let (ok, list_after) = dispatch(&mut host, 3, "list-extensions", &[]);
        assert!(ok);
        let updated_clock = list_after
            .as_array()
            .expect("arr")
            .iter()
            .find(|e| e["id"] == "test.clock")
            .expect("test.clock");
        assert_eq!(updated_clock["values"]["format"], "12h");

        // 3. set-extension-enabled -> persists disabled in shell.toml + calls set_enabled
        let (ok, dis) = dispatch(
            &mut host,
            4,
            "set-extension-enabled",
            &["test.clock", "false"],
        );
        assert!(ok);
        assert_eq!(dis, serde_json::json!({ "ok": true }));
        let saved_cfg = ShellConfig::load_from_path(&tmp.path().join("config/shell.toml"))
            .expect("load shell.toml");
        assert!(saved_cfg.extensions.is_disabled("test.clock"));
        assert!(matches!(
            ext_mgr.lock().expect("lock").extension_status("test.clock"),
            Some(ExtensionStatus::Disabled)
        ));

        let (ok, en) = dispatch(
            &mut host,
            5,
            "set-extension-enabled",
            &["test.clock", "true"],
        );
        assert!(ok);
        assert_eq!(en, serde_json::json!({ "ok": true }));
        assert!(matches!(
            ext_mgr.lock().expect("lock").extension_status("test.clock"),
            Some(ExtensionStatus::Active)
        ));

        // 4. reload-extension
        let (ok, rel) = dispatch(&mut host, 6, "reload-extension", &["test.clock"]);
        assert!(ok);
        assert_eq!(rel, serde_json::json!({ "ok": true }));

        // 5. notifications-status + 6. set-dnd + 7. send-test-notification
        let (ok, nstat) = dispatch(&mut host, 7, "notifications-status", &[]);
        assert!(ok);
        assert_eq!(nstat["dbus_owned"], false);
        assert_eq!(nstat["dnd"], false);
        assert!(nstat["muted_apps"].is_array());

        let (ok, dnd_on) = dispatch(&mut host, 8, "set-dnd", &["true"]);
        assert!(ok);
        assert_eq!(dnd_on, serde_json::json!({ "ok": true, "dnd": true }));

        let (ok, nstat2) = dispatch(&mut host, 9, "notifications-status", &[]);
        assert!(ok);
        assert_eq!(nstat2["dnd"], true);

        let (ok, test_notif) = dispatch(&mut host, 10, "send-test-notification", &[]);
        assert!(ok);
        assert!(test_notif["id"].as_u64().is_some_and(|id| id > 0));

        // 8. idle-status + 9. set-stay-awake
        let (ok, istat) = dispatch(&mut host, 11, "idle-status", &[]);
        assert!(ok);
        assert_eq!(
            istat,
            serde_json::json!({ "stay_awake": false, "active_inhibitors": 0 })
        );

        let (ok, awake) = dispatch(&mut host, 12, "set-stay-awake", &["true"]);
        assert!(ok);
        assert_eq!(awake, serde_json::json!({ "ok": true, "stay_awake": true }));

        let (ok, istat2) = dispatch(&mut host, 13, "idle-status", &[]);
        assert!(ok);
        assert_eq!(istat2["stay_awake"], true);

        // 10. bar-state
        let (ok, bstat) = dispatch(&mut host, 14, "bar-state", &[]);
        assert!(ok);
        assert_eq!(bstat, serde_json::json!({ "hidden": false }));

        host.handle_bar_command("hide");
        let (ok, bstat2) = dispatch(&mut host, 15, "bar-state", &[]);
        assert!(ok);
        assert_eq!(bstat2, serde_json::json!({ "hidden": true }));

        // Bonus: ShellAction::OpenSettings focuses a running settings instance over Unix socket.
        let sock_path = tmp.path().join("kylver-settings.sock");
        let listener = UnixListener::bind(&sock_path).expect("bind mock settings sock");
        let receiver = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut line = String::new();
            reader.read_line(&mut line).expect("read line");
            let _ = stream.write_all(b"{\"ok\":true}\n");
            line
        });
        host.settings_socket_override = Some(sock_path);
        host.handle_action(ShellAction::OpenSettings(Some("bar".to_owned())));
        let line = receiver.join().expect("receiver finished");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(line.trim()).expect("json"),
            serde_json::json!({ "op": "focus", "page": "bar" })
        );
    }

    #[test]
    fn host_runtime_isolates_panicking_panel_driver_and_keeps_siblings_alive() {
        struct PanickingDriver {
            spec: SurfaceSpec,
            visible: bool,
            panic_on_step: bool,
            ring_file: std::fs::File,
        }

        impl PanickingDriver {
            fn new(panel_id: &str, panic_on_step: bool) -> Self {
                let mut spec = SurfaceSpec::launcher(panel_id);
                spec.initially_visible = true;
                let tmp = tempfile::tempfile().expect("tmp memfd stand-in");
                Self {
                    spec,
                    visible: true,
                    panic_on_step,
                    ring_file: tmp,
                }
            }
        }

        impl PanelDriver for PanickingDriver {
            fn spec(&self) -> &SurfaceSpec {
                &self.spec
            }
            fn ring_fd(&self) -> BorrowedFd<'_> {
                use std::os::fd::AsFd;
                self.ring_file.as_fd()
            }
            fn ring_byte_size(&self) -> u32 {
                4096
            }
            fn take_ring_reattach(&mut self) -> bool {
                false
            }
            fn is_visible(&self) -> bool {
                self.visible
            }
            fn set_visible(&mut self, visible: bool) {
                self.visible = visible;
            }
            fn set_viewport(&mut self, _size: (f32, f32), _scale: f32) {}
            fn on_context(&mut self, _ctx: &SurfaceContext) {}
            fn on_pointer_move(&mut self, _x: f32, _y: f32) {}
            fn on_pointer_leave(&mut self) {}
            fn on_pointer_button(
                &mut self,
                _x: f32,
                _y: f32,
                _button: rune::PointerButton,
                _pressed: bool,
            ) {
                panic!("simulated widget pointer panic");
            }
            fn on_pointer_scroll(&mut self, _x: f32, _y: f32, _dx: f32, _dy: f32) {}
            fn on_keyboard_enter(&mut self) {}
            fn on_keyboard_leave(&mut self) {}
            fn on_key(
                &mut self,
                _event: KeyEvent,
                _pressed: bool,
                _repeat: bool,
                _dispatcher: &ShellDispatcher,
            ) -> bool {
                panic!("simulated widget key panic");
            }
            fn on_modifiers(&mut self, _mods: rune::Mods, _state: rune::KeyModifierState) {}
            fn on_command(
                &mut self,
                _action: &str,
                _args: &[String],
                _dispatcher: &ShellDispatcher,
            ) -> Result<serde_json::Value, String> {
                panic!("simulated widget command panic");
            }
            fn on_gpu_reset(&mut self) {}
            fn on_frame_done(&mut self, _slot_idx: u32, _frame_seq: u32) {}
            fn needs_frame(&self) -> bool {
                self.visible
            }
            fn step_frame(
                &mut self,
                _dt: f64,
                _dispatcher: &ShellDispatcher,
            ) -> Result<Option<FrameCommitMeta>, PanelRuntimeError> {
                if self.panic_on_step {
                    panic!("simulated widget render panic");
                }
                Ok(None)
            }
        }

        let (mut host, records) = new_test_host(DisplayCutouts::empty());

        // Mount a healthy sibling bar and a panicking `luau-panel`.
        let bar_spec = SurfaceSpec::bar("bar:DP-1", BarEdge::Top, 30.0);
        host.mount_panel(build_mock_panel(bar_spec, "Healthy Bar"), None)
            .expect("mount healthy bar");
        host.mount_panel(
            Box::new(PanickingDriver::new(LUAU_PANEL_SURFACE_ID, true)),
            None,
        )
        .expect("mount panicking luau-panel");

        // Stepping frames must catch the `luau-panel` panic, hide it to prevent panic loops,
        // and still commit the healthy bar's frame!
        host.commit_pending_frames();
        assert!(
            !host.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible(),
            "panicking luau-panel must be hidden automatically to avoid panic loops"
        );
        assert!(
            records
                .lock()
                .expect("records lock")
                .commits
                .iter()
                .any(|(id, _)| id == "bar:DP-1"),
            "healthy sibling bar must still commit frames after another panel panics"
        );

        // Sending a shell_command to a panicking panel must return an error reply instead of crashing.
        host.wayland.push_event(WaylandEvent::ShellCommand {
            seq: 42,
            target: LUAU_PANEL_SURFACE_ID.to_owned(),
            action: "boom".to_owned(),
            args_json: String::new(),
        });
        host.process_wayland_events();
        let replies = records.lock().expect("records lock").shell_replies.clone();
        assert!(
            replies
                .iter()
                .any(|(seq, ok, body)| *seq == 42 && !ok && body.contains("panicked")),
            "expected error shell_reply for panicking panel command, got {replies:?}"
        );
    }

    #[test]
    fn detached_app_command_strips_private_wayland_socket_and_exports_xwayland_display() {
        let cmd = build_detached_app_command("steam", &[], false, Some("wayland-1"), Some(":0"))
            .expect("build detached command with xwayland");
        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(
            envs.iter()
                .any(|(k, v)| *k == std::ffi::OsStr::new("WAYLAND_SOCKET") && v.is_none()),
            "spawned apps from kylver-shell must strip WAYLAND_SOCKET"
        );
        assert!(
            envs.iter()
                .any(|(k, v)| *k == std::ffi::OsStr::new("DISPLAY")
                    && *v == Some(std::ffi::OsStr::new(":0"))),
            "spawned apps must receive Kylver's XWayland DISPLAY"
        );
        assert!(
            envs.iter()
                .any(|(k, v)| *k == std::ffi::OsStr::new("WAYLAND_DISPLAY")
                    && *v == Some(std::ffi::OsStr::new("wayland-1"))),
            "spawned apps must receive Kylver's WAYLAND_DISPLAY"
        );

        let cmd_no_x = build_detached_app_command(
            "kylver-settings",
            &["appearance".to_owned()],
            false,
            Some("wayland-1"),
            None,
        )
        .expect("build detached command without xwayland");
        assert!(
            cmd_no_x
                .get_envs()
                .any(|(k, v)| k == std::ffi::OsStr::new("DISPLAY") && v.is_none()),
            "when XWayland is unavailable, DISPLAY must be cleared instead of leaking a host DISPLAY"
        );
    }

    #[test]
    fn host_runtime_quit_session_forwards_to_transport_without_premature_exit_and_falls_back_on_v1()
    {
        // 1. Compositor supports v2 `quit_session`: must forward request without prematurely
        // setting `should_quit`, preventing supervisor respawn races before compositor shutdown.
        let (mut host_v2, records_v2) = new_test_host(DisplayCutouts::empty());
        host_v2.wayland.quit_session_supported = true;
        host_v2.handle_action(ShellAction::QuitSession);

        assert_eq!(
            records_v2.lock().expect("records lock").quit_session_calls,
            1
        );
        assert!(host_v2.session_quit_requested);
        assert!(
            !host_v2.should_quit,
            "v2 quit_session must wait for compositor disconnect instead of exiting prematurely"
        );

        // 2. Older v1 / unbound compositor: `quit_session()` returns false -> fall back to local exit.
        let (mut host_v1, records_v1) = new_test_host(DisplayCutouts::empty());
        host_v1.wayland.quit_session_supported = false;
        host_v1.handle_action(ShellAction::QuitSession);

        assert_eq!(
            records_v1.lock().expect("records lock").quit_session_calls,
            1
        );
        assert!(!host_v1.session_quit_requested);
        assert!(
            host_v1.should_quit,
            "v1 fallback must set should_quit when quit_session cannot be sent"
        );

        // 3. `ShellAction::Quit` retains local shell exit behavior without invoking `quit_session`.
        let (mut host_local, records_local) = new_test_host(DisplayCutouts::empty());
        host_local.handle_action(ShellAction::Quit);
        assert_eq!(
            records_local
                .lock()
                .expect("records lock")
                .quit_session_calls,
            0
        );
        assert!(!host_local.session_quit_requested);
        assert!(host_local.should_quit);
    }

    #[test]
    fn host_runtime_set_night_light_forwards_to_transport() {
        let (mut host, records) = new_test_host(DisplayCutouts::empty());
        host.handle_action(ShellAction::SetNightLight {
            enabled: true,
            temperature_k: 3400,
            mode: "manual".to_owned(),
        });
        assert_eq!(
            records.lock().expect("records lock").night_light_calls,
            vec![(true, 3400, "manual".to_owned())]
        );
    }

    #[test]
    fn shell_host_event_loop_exits_cleanly_on_calloop_signal_pipe_event() {
        use crate::signals::ReceivedSignal;

        let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
        let bar_spec = SurfaceSpec::bar("bar:DP-1", BarEdge::Top, 30.0);
        runtime
            .mount_panel(build_mock_panel(bar_spec, "DP-1"), None)
            .expect("mount bar panel");
        assert_eq!(runtime.panels.len(), 1);

        let mut event_loop: EventLoop<HostRuntime<MockHostTransport>> =
            EventLoop::try_new().expect("create event loop");
        let (watcher, trigger) = ShutdownSignalWatcher::new_pipe_only().expect("pipe-only watcher");
        register_signal_source(&event_loop.handle(), Arc::new(watcher))
            .expect("register signal source");

        let sender_thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            trigger
                .trigger(ReceivedSignal::Term)
                .expect("trigger SIGTERM on pipe");
        });

        let mut flushes = 0usize;
        let result = run_event_loop(&mut event_loop, &mut runtime, || {
            flushes += 1;
            Ok(())
        });
        sender_thread.join().expect("signal sender thread finished");

        assert!(
            result.is_ok(),
            "ShellHost event loop must exit cleanly with Ok(()) on POSIX signal: {result:?}"
        );
        assert!(runtime.should_quit);
        assert!(
            runtime.panels.is_empty(),
            "runtime.shutdown() must tear down mounted panels on signal exit"
        );
        assert_eq!(
            records.lock().expect("records lock").destroyed_panels,
            vec!["bar:DP-1".to_owned()]
        );
        assert!(
            flushes >= 1,
            "final Wayland flush must execute during signal shutdown"
        );
    }

    #[test]
    fn shell_host_event_loop_exits_cleanly_on_compositor_disconnect_after_quit_session() {
        let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
        let (action_tx, action_rx) = channel::channel::<ShellAction>();
        let mut event_loop: EventLoop<HostRuntime<MockHostTransport>> =
            EventLoop::try_new().expect("create event loop");
        event_loop
            .handle()
            .insert_source(
                action_rx,
                |event, _, rt: &mut HostRuntime<MockHostTransport>| match event {
                    ChannelEvent::Msg(action) => rt.handle_action(action),
                    ChannelEvent::Closed => rt.should_quit = true,
                },
            )
            .expect("insert action source");

        action_tx
            .send(ShellAction::QuitSession)
            .expect("queue QuitSession");

        let mut flush_calls = 0usize;
        let result = run_event_loop(&mut event_loop, &mut runtime, || {
            flush_calls += 1;
            if flush_calls == 1 {
                // Simulate compositor closing the Wayland socket right after receiving quit_session.
                Err(wayland_client::backend::WaylandError::Io(
                    std::io::Error::new(std::io::ErrorKind::BrokenPipe, "compositor exited"),
                ))
            } else {
                Ok(())
            }
        });

        assert!(
            result.is_ok(),
            "compositor disconnect after QuitSession must return Ok(()): {result:?}"
        );
        assert_eq!(records.lock().expect("records lock").quit_session_calls, 1);
        assert!(runtime.session_quit_requested);
        assert!(!runtime.should_quit);
    }

    #[test]
    fn shell_host_event_loop_dispatch_error_after_quit_session_returns_ok_and_shuts_down() {
        use std::io::Write;
        use std::os::unix::net::UnixStream;

        let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
        let bar_spec = SurfaceSpec::bar("bar:DP-1", BarEdge::Top, 30.0);
        runtime
            .mount_panel(build_mock_panel(bar_spec, "DP-1"), None)
            .expect("mount bar panel");
        assert_eq!(runtime.panels.len(), 1);

        let (action_tx, action_rx) = channel::channel::<ShellAction>();
        let (disconnect_read, mut disconnect_write) = UnixStream::pair().expect("socketpair");
        disconnect_read
            .set_nonblocking(true)
            .expect("nonblocking read end");

        let mut event_loop: EventLoop<HostRuntime<MockHostTransport>> =
            EventLoop::try_new().expect("create event loop");
        event_loop
            .handle()
            .insert_source(
                action_rx,
                |event, _, rt: &mut HostRuntime<MockHostTransport>| match event {
                    ChannelEvent::Msg(action) => rt.handle_action(action),
                    ChannelEvent::Closed => rt.should_quit = true,
                },
            )
            .expect("insert action source");
        event_loop
            .handle()
            .insert_source(
                Generic::new(disconnect_read, Interest::READ, Mode::Level),
                |_, _, _: &mut HostRuntime<MockHostTransport>| -> std::io::Result<PostAction> {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "compositor disconnected",
                    ))
                },
            )
            .expect("insert failing dispatch source");

        action_tx
            .send(ShellAction::QuitSession)
            .expect("queue QuitSession");

        let mut flush_calls = 0usize;
        let result = run_event_loop(&mut event_loop, &mut runtime, || {
            flush_calls += 1;
            if flush_calls == 1 {
                // Trigger the dispatch BrokenPipe error on the next iteration after QuitSession.
                disconnect_write
                    .write_all(b"X")
                    .expect("wake failing dispatch source");
            }
            Ok(())
        });

        assert!(
            result.is_ok(),
            "dispatch error after QuitSession must exit cleanly with Ok(()): {result:?}"
        );
        assert!(runtime.session_quit_requested);
        assert!(!runtime.should_quit);
        assert!(
            runtime.panels.is_empty(),
            "runtime.shutdown() must tear down mounted panels on post-QuitSession dispatch error"
        );
        let rec = records.lock().expect("records lock");
        assert_eq!(rec.quit_session_calls, 1);
        assert_eq!(rec.destroyed_panels, vec!["bar:DP-1".to_owned()]);
    }

    #[test]
    fn shell_host_event_loop_dispatch_error_without_quit_session_returns_err_and_shuts_down() {
        use std::io::Write;
        use std::os::unix::net::UnixStream;

        let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
        let bar_spec = SurfaceSpec::bar("bar:DP-1", BarEdge::Top, 30.0);
        runtime
            .mount_panel(build_mock_panel(bar_spec, "DP-1"), None)
            .expect("mount bar panel");
        assert_eq!(runtime.panels.len(), 1);

        let (disconnect_read, mut disconnect_write) = UnixStream::pair().expect("socketpair");
        disconnect_read
            .set_nonblocking(true)
            .expect("nonblocking read end");
        disconnect_write
            .write_all(b"X")
            .expect("wake failing dispatch source");

        let mut event_loop: EventLoop<HostRuntime<MockHostTransport>> =
            EventLoop::try_new().expect("create event loop");
        event_loop
            .handle()
            .insert_source(
                Generic::new(disconnect_read, Interest::READ, Mode::Level),
                |_, _, _: &mut HostRuntime<MockHostTransport>| -> std::io::Result<PostAction> {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "compositor disconnected",
                    ))
                },
            )
            .expect("insert failing dispatch source");

        let result = run_event_loop(&mut event_loop, &mut runtime, || Ok(()));

        assert!(
            matches!(result, Err(ShellHostError::EventLoop(_))),
            "unexpected dispatch error without QuitSession must return Err(ShellHostError::EventLoop(_)): {result:?}"
        );
        assert!(!runtime.session_quit_requested);
        assert!(!runtime.should_quit);
        assert!(
            runtime.panels.is_empty(),
            "runtime.shutdown() must still tear down mounted panels on dispatch error"
        );
        let rec = records.lock().expect("records lock");
        assert_eq!(rec.quit_session_calls, 0);
        assert_eq!(rec.destroyed_panels, vec!["bar:DP-1".to_owned()]);
    }

    #[test]
    fn shell_host_event_loop_continues_on_wayland_flush_would_block() {
        let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
        let (action_tx, action_rx) = channel::channel::<ShellAction>();
        let mut event_loop: EventLoop<HostRuntime<MockHostTransport>> =
            EventLoop::try_new().expect("create event loop");
        event_loop
            .handle()
            .insert_source(
                action_rx,
                |event, _, rt: &mut HostRuntime<MockHostTransport>| match event {
                    ChannelEvent::Msg(action) => rt.handle_action(action),
                    ChannelEvent::Closed => rt.should_quit = true,
                },
            )
            .expect("insert action source");

        action_tx
            .send(ShellAction::QuitSession)
            .expect("queue QuitSession");

        let mut flush_calls = 0usize;
        let result = run_event_loop(&mut event_loop, &mut runtime, || {
            flush_calls += 1;
            match flush_calls {
                1 => {
                    // Simulate temporary send-buffer backpressure; loop must continue, not exit.
                    action_tx
                        .send(ShellAction::RequestRedraw)
                        .expect("queue follow-up action");
                    Err(wayland_client::backend::WaylandError::Io(
                        std::io::Error::new(std::io::ErrorKind::WouldBlock, "send buffer full"),
                    ))
                }
                2 => Err(wayland_client::backend::WaylandError::Io(
                    std::io::Error::new(std::io::ErrorKind::BrokenPipe, "compositor exited"),
                )),
                _ => Ok(()),
            }
        });

        assert!(
            result.is_ok(),
            "WouldBlock followed by post-QuitSession disconnect must return Ok(()): {result:?}"
        );
        assert!(
            flush_calls >= 2,
            "run_event_loop must continue after WouldBlock instead of breaking on first flush"
        );
        assert_eq!(records.lock().expect("records lock").quit_session_calls, 1);
    }

    #[test]
    fn polkit_auto_modal_opens_and_reentrant_cancel_clears_without_deadlock() {
        use kylver_luau::NoopHostBridge;
        use kylver_services::polkit::PolkitIdentity;

        let tmp = tempfile::TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("kylver.polkit");
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "kylver.polkit"
name = "Auth Prompt"
version = "1.0.0"
kinds = ["modal"]
capabilities = ["ui", "ipc"]

[modal]
placement = "center"
width = 420.0
dismiss_on_escape = false
dismiss_on_outside_click = false
"#,
        )
        .expect("write manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local M = {}
function M.init()
    return { opened = 0, closed = 0, last_reason = "" }
end
function M.on_open(state, _args, _ctx)
    state.opened = state.opened + 1
    return { cancel = false }
end
function M.on_close(state, reason)
    state.closed = state.closed + 1
    state.last_reason = tostring(reason)
end
function M.on_ipc(state, action, _args)
    if action == "stats" then
        return { opened = state.opened, closed = state.closed, last_reason = state.last_reason }
    end
    return "unknown"
end
return M
"#,
        )
        .expect("write script");

        let hub = ServiceHub::offline();
        let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
            Arc::new(NoopHostBridge),
            Some(tmp.path().to_path_buf()),
            None,
        )));
        {
            let mut mgr = ext_mgr.lock().expect("lock ext_mgr");
            assert!(mgr.discover_and_load().is_empty());
        }

        let mut host = ShellHost::new(hub.clone()).with_extensions(Arc::clone(&ext_mgr));
        host.attach_polkit_auto_modal();
        let active_modal = host.active_modal();
        let action_rx = host.action_rx.take().expect("action_rx");

        // 1. Enqueuing a Polkit prompt auto-opens kylver.polkit and dispatches ShowPanel("luau-modal").
        let _reply_rx = hub.polkit().enqueue_test_prompt(
            "cookie-auto-1",
            "org.freedesktop.policykit.exec",
            "Authenticate to install packages",
            "dialog-password",
            vec![PolkitIdentity {
                kind: "unix-user".to_owned(),
                uid: Some(1000),
                username: "alice".to_owned(),
            }],
        );

        let modal = active_modal.get().expect("kylver.polkit must auto-open");
        assert_eq!(modal.ext_id, POLKIT_MODAL_EXTENSION_ID);
        assert_eq!(modal.args["cookie"], serde_json::json!("cookie-auto-1"));
        assert_eq!(modal.args["mode"], serde_json::json!("polkit"));
        assert!(!modal.spec.dismiss_on_escape);

        let mut actions = Vec::new();
        while let Ok(act) = action_rx.try_recv() {
            actions.push(act);
        }
        assert!(
            actions
                .iter()
                .any(|a| matches!(a, ShellAction::ShowPanel(id) if id == LUAU_MODAL_SURFACE_ID)),
            "expected ShowPanel(luau-modal), got {actions:?}"
        );

        // 2. Simulate a re-entrant cancel while ExtensionManager's mutex is ALREADY held on this thread.
        // Must offload to spawn_blocking and complete cleanly without deadlocking once the lock drops!
        {
            let _held_guard = ext_mgr.lock().expect("hold ext_mgr lock");
            assert!(hub.polkit().cancel("cookie-auto-1"));
        }

        let deadline = Instant::now() + Duration::from_secs(2);
        while active_modal.is_open() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !active_modal.is_open(),
            "active_modal must clear cleanly after re-entrant cancel"
        );

        let mut close_actions = Vec::new();
        while let Ok(act) = action_rx.try_recv() {
            close_actions.push(act);
        }
        assert!(
            close_actions
                .iter()
                .any(|a| matches!(a, ShellAction::HidePanel(id) if id == LUAU_MODAL_SURFACE_ID)),
            "expected HidePanel(luau-modal), got {close_actions:?}"
        );

        let stats = ext_mgr
            .lock()
            .expect("lock ext_mgr")
            .on_ipc(POLKIT_MODAL_EXTENSION_ID, "stats", Vec::new())
            .expect("ipc stats");
        assert_eq!(stats["opened"], serde_json::json!(1));
        assert_eq!(stats["closed"], serde_json::json!(1));
        assert_eq!(stats["last_reason"], serde_json::json!("polkit-cleared"));

        hub.stop();
    }

    #[test]
    fn portal_picker_auto_modal_opens_and_closes_on_cancel() {
        use kylver_services::portal_picker::{
            PortalCandidate, PortalPickerRequest, PortalSourceKind,
        };

        let hub = ServiceHub::offline();
        let mut host = ShellHost::new(hub.clone());
        host.attach_portal_picker_auto_modal();
        let active_modal = host.active_modal();
        let action_rx = host.action_rx.take().expect("action_rx");

        let req = PortalPickerRequest {
            request_id: "req-auto-1".to_owned(),
            app_id: "org.mozilla.firefox".to_owned(),
            allow_monitors: true,
            allow_windows: true,
            multiple: false,
            allow_persist: true,
            cursor_mode: 2,
            candidates: vec![PortalCandidate {
                id: "mon:DP-1".to_owned(),
                kind: PortalSourceKind::Monitor,
                title: "DP-1".to_owned(),
                subtitle: "2560×1440".to_owned(),
                app_id: None,
                width: 2560,
                height: 1440,
                thumbnail_path: None,
            }],
        };
        let _reply_rx = hub.portal_picker().enqueue_test_request(req);

        let modal = active_modal
            .get()
            .expect("kylver.portal-picker must auto-open");
        assert_eq!(modal.ext_id, PORTAL_PICKER_MODAL_EXTENSION_ID);
        assert_eq!(modal.args["request_id"], serde_json::json!("req-auto-1"));
        assert_eq!(
            modal.args["app_id"],
            serde_json::json!("org.mozilla.firefox")
        );

        let mut open_actions = Vec::new();
        while let Ok(act) = action_rx.try_recv() {
            open_actions.push(act);
        }
        assert!(
            open_actions
                .iter()
                .any(|a| matches!(a, ShellAction::ShowPanel(id) if id == LUAU_MODAL_SURFACE_ID)),
            "expected ShowPanel(luau-modal), got {open_actions:?}"
        );

        assert!(hub.portal_picker().cancel("req-auto-1"));
        assert!(!active_modal.is_open());

        let mut close_actions = Vec::new();
        while let Ok(act) = action_rx.try_recv() {
            close_actions.push(act);
        }
        assert!(
            close_actions
                .iter()
                .any(|a| matches!(a, ShellAction::HidePanel(id) if id == LUAU_MODAL_SURFACE_ID)),
            "expected HidePanel(luau-modal), got {close_actions:?}"
        );

        hub.stop();
    }

    #[test]
    fn handle_shell_command_routes_polkit_unlock_drive_and_portal_picker() {
        use kylver_services::portal_picker::PortalPickerRequest;

        let (mut runtime, records) = new_test_host(DisplayCutouts::empty());

        // 1. polkit unlockDrive <device> [label]
        runtime.handle_shell_command(
            1,
            "polkit",
            "unlockDrive",
            r#"["/dev/nvme0n1p3", "Backup"]"#,
        );
        {
            let rec = records.lock().expect("records");
            let (seq, ok, payload) = rec.shell_replies.last().expect("unlockDrive reply");
            assert_eq!(*seq, 1);
            assert!(*ok, "unlockDrive should succeed: {payload}");
            let parsed: serde_json::Value = serde_json::from_str(payload).expect("json");
            assert_eq!(
                parsed["cookie"],
                serde_json::json!("drive-unlock:/dev/nvme0n1p3")
            );
            assert_eq!(parsed["label"], serde_json::json!("Backup"));
        }
        assert!(runtime.active_modal.is_active(POLKIT_MODAL_EXTENSION_ID));
        assert!(runtime.hub.polkit().snapshot().active.is_some());

        // 2. polkit cancel clears active drive unlock
        runtime.handle_shell_command(2, "polkit", "cancel", "[]");
        {
            let rec = records.lock().expect("records");
            let (seq, ok, payload) = rec.shell_replies.last().expect("polkit cancel reply");
            assert_eq!(*seq, 2);
            assert!(*ok);
            let parsed: serde_json::Value = serde_json::from_str(payload).expect("json");
            assert_eq!(parsed["cancelled"], serde_json::json!(true));
        }
        assert!(runtime.hub.polkit().snapshot().active.is_none());

        // 3. portal-picker status & cancel
        let _rx = runtime
            .hub
            .portal_picker()
            .enqueue_test_request(PortalPickerRequest {
                request_id: "cmd-pick-1".to_owned(),
                app_id: "obs".to_owned(),
                allow_monitors: true,
                allow_windows: true,
                multiple: false,
                allow_persist: false,
                cursor_mode: 1,
                candidates: vec![],
            });
        runtime.handle_shell_command(3, "portal-picker", "status", "[]");
        {
            let rec = records.lock().expect("records");
            let (seq, ok, payload) = rec.shell_replies.last().expect("portal status reply");
            assert_eq!(*seq, 3);
            assert!(*ok);
            let parsed: serde_json::Value = serde_json::from_str(payload).expect("json");
            assert_eq!(parsed["queue_len"], serde_json::json!(1));
        }
        runtime.handle_shell_command(4, "portal-picker", "cancel", "[]");
        {
            let rec = records.lock().expect("records");
            let (seq, ok, payload) = rec.shell_replies.last().expect("portal cancel reply");
            assert_eq!(*seq, 4);
            assert!(*ok);
            let parsed: serde_json::Value = serde_json::from_str(payload).expect("json");
            assert_eq!(parsed["cancelled"], serde_json::json!(true));
        }
        assert!(runtime.hub.portal_picker().snapshot().active.is_none());
    }

    #[test]
    fn host_runtime_idle_pipeline_dpms_lock_and_config_hot_reload() {
        let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
        runtime.arm_idle_timers();

        {
            let rec = records.lock().expect("records");
            assert_eq!(
                rec.idle_timeouts,
                vec![
                    (IdleNotificationKind::Dim, 150_000),
                    (IdleNotificationKind::Dpms, 300_000),
                    (IdleNotificationKind::Lock, 300_000),
                ]
            );
            assert_eq!(
                rec.cleared_idle_timeouts,
                vec![IdleNotificationKind::Suspend]
            );
        }

        // Equal dpms/lock timeout emits Lock then DpmsOff via HostTransport.
        runtime.wayland.push_event(WaylandEvent::IdleChanged {
            kind: IdleNotificationKind::Dpms,
            idled: true,
        });
        runtime.process_wayland_events();
        {
            let rec = records.lock().expect("records");
            assert_eq!(rec.lock_calls, 1);
            assert_eq!(rec.dpms_calls, vec![(DpmsMode::Off, None)]);
        }

        // LockStateChanged & DpmsChanged update IdleService live lock status.
        runtime.wayland.push_event(WaylandEvent::LockStateChanged {
            locked: true,
            secure: true,
        });
        runtime.wayland.push_event(WaylandEvent::DpmsChanged {
            output_name: "eDP-1".to_owned(),
            powered: false,
        });
        runtime.process_wayland_events();
        let lock_stat = runtime.hub.idle().lock_status();
        assert!(lock_stat.locked);
        assert!(lock_stat.secure);
        assert!(!lock_stat.dpms_on);

        // SimulateUserActivity wakes DPMS without unlocking AND re-arms ext-idle-notify-v1 timers.
        records.lock().expect("records").idle_timeouts.clear();
        runtime.handle_action(ShellAction::SimulateUserActivity);
        assert_eq!(
            records.lock().expect("records").dpms_calls,
            vec![(DpmsMode::Off, None), (DpmsMode::On, None)]
        );
        assert_eq!(
            records.lock().expect("records").idle_timeouts,
            vec![
                (IdleNotificationKind::Dim, 150_000),
                (IdleNotificationKind::Dpms, 300_000),
                (IdleNotificationKind::Lock, 300_000),
            ]
        );

        // Explicit RequestLock and SetDpms actions flow through HostTransport.
        runtime.handle_action(ShellAction::RequestLock);
        runtime.handle_action(ShellAction::SetDpms {
            mode: DpmsMode::Toggle,
            output_name: Some("eDP-1".to_owned()),
        });
        {
            let rec = records.lock().expect("records");
            assert_eq!(rec.lock_calls, 2);
            assert_eq!(
                rec.dpms_calls.last(),
                Some(&(DpmsMode::Toggle, Some("eDP-1".to_owned())))
            );
        }

        // Config hot-reload re-arms ext-idle-notify-v1 timers with new deadlines.
        records.lock().expect("records").idle_timeouts.clear();
        let mut next_snap = (*runtime.latest_snapshot).clone();
        next_snap.config.idle.screensaver_secs = 45;
        next_snap.config.idle.dpms_secs = 90;
        next_snap.config.idle.lock_secs = 120;
        next_snap.config.idle.suspend_secs = 600;
        next_snap.slices.config += 1;
        runtime.apply_service_snapshot(Arc::new(next_snap));
        assert_eq!(
            records.lock().expect("records").idle_timeouts,
            vec![
                (IdleNotificationKind::Dim, 45_000),
                (IdleNotificationKind::Dpms, 90_000),
                (IdleNotificationKind::Lock, 120_000),
                (IdleNotificationKind::Suspend, 600_000),
            ]
        );

        // Inhibited -> uninhibited transition re-arms ext-idle-notify-v1 timers for a fresh cycle.
        records.lock().expect("records").idle_timeouts.clear();
        let mut inhibited_snap = (*runtime.latest_snapshot).clone();
        inhibited_snap.idle.stay_awake = true;
        inhibited_snap.slices.idle += 1;
        runtime.apply_service_snapshot(Arc::new(inhibited_snap));
        assert!(
            records.lock().expect("records").idle_timeouts.is_empty(),
            "entering inhibited state does not re-arm timers"
        );

        let mut uninhibited_snap = (*runtime.latest_snapshot).clone();
        uninhibited_snap.idle.stay_awake = false;
        uninhibited_snap.slices.idle += 1;
        runtime.apply_service_snapshot(Arc::new(uninhibited_snap));
        assert_eq!(
            records.lock().expect("records").idle_timeouts,
            vec![
                (IdleNotificationKind::Dim, 45_000),
                (IdleNotificationKind::Dpms, 90_000),
                (IdleNotificationKind::Lock, 120_000),
                (IdleNotificationKind::Suspend, 600_000),
            ]
        );

        // Unplugging AC while already suspend-idled re-arms timers so auto-suspend can fire.
        runtime.wayland.push_event(WaylandEvent::IdleChanged {
            kind: IdleNotificationKind::Suspend,
            idled: true,
        });
        runtime.process_wayland_events();
        records.lock().expect("records").idle_timeouts.clear();

        let mut battery_snap = (*runtime.latest_snapshot).clone();
        battery_snap.power.on_battery = true;
        battery_snap.slices.power += 1;
        runtime.apply_service_snapshot(Arc::new(battery_snap));
        assert_eq!(
            records.lock().expect("records").idle_timeouts,
            vec![
                (IdleNotificationKind::Dim, 45_000),
                (IdleNotificationKind::Dpms, 90_000),
                (IdleNotificationKind::Lock, 120_000),
                (IdleNotificationKind::Suspend, 600_000),
            ]
        );
    }

    #[test]
    fn host_runtime_routes_ime_and_touch_and_syncs_focused_panel_text_input() {
        use std::os::unix::net::UnixStream;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use rune::{TextEdit, TextStyle, TouchPhase, col, text_input};
        use wayland_client::protocol::{wl_compositor, wl_registry};
        use wayland_client::{Dispatch, EventQueue, Proxy};

        struct ImePanelState {
            query: TextEdit,
            taps: Arc<AtomicUsize>,
            committed: Arc<Mutex<String>>,
        }

        fn ime_panel_view(state: &ImePanelState, _cx: &mut Cx<ImePanelState>) -> El {
            col()
                .w_full()
                .h_full()
                .gap(8.0)
                .child(
                    text_input(&state.query, TextStyle::new(14.0, 400.0))
                        .single_line()
                        .key("host-query")
                        .w(240.0)
                        .h(32.0)
                        .on_edit(|s: &mut ImePanelState| &mut s.query),
                )
                .child(el().key("host-touch-btn").w(120.0).h(32.0).on_press(
                    |s: &mut ImePanelState| {
                        s.taps.fetch_add(1, Ordering::SeqCst);
                    },
                ))
        }

        // Synthesize a real Wayland ObjectId for surface routing.
        let (client_sock, _server_sock) = UnixStream::pair().expect("socketpair");
        let conn = Connection::from_socket(client_sock).expect("wayland connection");
        let queue: EventQueue<WaylandShellState> = conn.new_event_queue();
        let qh = queue.handle();
        let mut wl = WaylandShellState::new(qh.clone());
        let registry = conn.display().get_registry(&qh, ());
        <WaylandShellState as Dispatch<wl_registry::WlRegistry, ()>>::event(
            &mut wl,
            &registry,
            wl_registry::Event::Global {
                name: 1,
                interface: "wl_compositor".to_owned(),
                version: 4,
            },
            &(),
            &conn,
            &qh,
        );
        // Create surface via compositor proxy bound into wl.
        let panel_surface = registry
            .bind::<wl_compositor::WlCompositor, _, _>(1, 4, &qh, ())
            .create_surface(&qh, ());
        let surface_id = panel_surface.id();

        let (mut host, records) = new_test_host(DisplayCutouts::empty());
        let taps = Arc::new(AtomicUsize::new(0));
        let committed = Arc::new(Mutex::new(String::new()));
        let mut query = TextEdit::new("");
        query.focused = true;
        let spec = SurfaceSpec::rect(
            "launcher",
            PanelRole::Launcher,
            SurfaceLayer::Overlay,
            LogicalRect {
                x: 0.0,
                y: 0.0,
                width: 320.0,
                height: 120.0,
            },
        );
        let mut panel = RunePanelComponent::new(
            spec,
            ImePanelState {
                query,
                taps: Arc::clone(&taps),
                committed: Arc::clone(&committed),
            },
            ime_panel_view,
        )
        .expect("build ime panel")
        .with_on_action_drain(|s, _disp| {
            *s.committed.lock().expect("committed lock") = s.query.text.clone();
        });
        panel.set_visible(true);
        host.mount_panel(Box::new(panel), None)
            .expect("mount ime panel");
        host.wayland
            .register_wayland_surface(surface_id.clone(), "launcher");

        // Initial layout frame establishes caret rect, then IME enter triggers immediate sync.
        host.commit_pending_frames();
        if let Some(p) = host.panels.get_mut("launcher") {
            p.in_flight_seq = None;
        }
        host.wayland.push_event(WaylandEvent::KeyboardEnter {
            surface_id: surface_id.clone(),
        });
        host.wayland.push_event(WaylandEvent::ImeFocus {
            surface_id: surface_id.clone(),
            entered: true,
        });
        host.process_wayland_events();
        host.commit_pending_frames();
        if let Some(p) = host.panels.get_mut("launcher") {
            p.in_flight_seq = None;
        }

        {
            let syncs = &records.lock().expect("records").text_input_syncs;
            assert!(
                syncs
                    .iter()
                    .any(|s| s.enabled && !s.secure && s.cursor_rect.is_some()),
                "focused text_input panel must sync enabled=true with cursor_rect; got {syncs:?}"
            );
        }

        // Deliver preedit -> delete_surrounding (clears preedit safely without corrupting CJK
        // text) -> commit -> post-commit delete_surrounding (preserves "東京") through HostRuntime.
        host.wayland.push_event(WaylandEvent::ImePreedit {
            surface_id: surface_id.clone(),
            text: Some("とう".to_owned()),
            cursor_begin: 0,
            cursor_end: 6,
        });
        host.wayland.push_event(WaylandEvent::ImeDeleteSurrounding {
            surface_id: surface_id.clone(),
            before_length: u32::MAX,
            after_length: 0,
        });
        host.wayland.push_event(WaylandEvent::ImeCommit {
            surface_id: surface_id.clone(),
            text: "東京".to_owned(),
        });
        host.process_wayland_events();
        host.commit_pending_frames();
        if let Some(p) = host.panels.get_mut("launcher") {
            p.in_flight_seq = None;
        }
        assert_eq!(committed.lock().expect("committed").as_str(), "東京");

        host.wayland.push_event(WaylandEvent::ImeDeleteSurrounding {
            surface_id: surface_id.clone(),
            before_length: 6,
            after_length: 0,
        });
        host.process_wayland_events();
        host.commit_pending_frames();
        if let Some(p) = host.panels.get_mut("launcher") {
            p.in_flight_seq = None;
        }
        assert_eq!(
            committed.lock().expect("committed").as_str(),
            "東京",
            "post-commit delete_surrounding_text must not corrupt multi-byte CJK text"
        );

        // Tap the button at (40, 56) via wl_touch.
        host.wayland.push_event(WaylandEvent::Touch {
            surface_id: surface_id.clone(),
            id: 0,
            phase: TouchPhase::Started,
            x: 40.0,
            y: 56.0,
            time_ms: 100,
        });
        host.process_wayland_events();
        host.commit_pending_frames();
        if let Some(p) = host.panels.get_mut("launcher") {
            p.in_flight_seq = None;
        }
        host.wayland.push_event(WaylandEvent::Touch {
            surface_id,
            id: 0,
            phase: TouchPhase::Ended,
            x: 40.0,
            y: 56.0,
            time_ms: 130,
        });
        host.process_wayland_events();
        host.commit_pending_frames();
        assert_eq!(
            taps.load(Ordering::SeqCst),
            1,
            "HostRuntime must route wl_touch events to the touched panel driver"
        );
    }

    #[test]
    fn host_runtime_forwards_keyboard_layout_actions_to_transport() {
        let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
        runtime.handle_action(ShellAction::SwitchKeyboardLayout(1));
        runtime.handle_action(ShellAction::SwitchKeyboardLayout(-1));
        runtime.handle_action(ShellAction::SetKeyboardLayoutIndex(2));

        let rec = records.lock().expect("records");
        assert_eq!(rec.keyboard_layout_switches, vec![1, -1]);
        assert_eq!(rec.keyboard_layout_indices, vec![2]);
    }

    #[test]
    fn host_runtime_tooltip_lifecycle_uses_real_output_anchors_warm_handoff_click_and_watchdog() {
        // Verify ShellHost::tooltips() returns the exact shared Arc<TooltipManager>.
        let host_builder = ShellHost::new(ServiceHub::offline());
        let shared_tt_a = host_builder.tooltips();
        let shared_tt_b = host_builder.tooltips();
        assert!(Arc::ptr_eq(&shared_tt_a, &shared_tt_b));

        let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
        let dp1 = OutputInfo::new(7, "DP-1", 2560.0, 1440.0, 1.5, 144_000);
        runtime
            .wayland
            .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Added(
                dp1.clone(),
            )));
        runtime.process_wayland_events();
        runtime
            .mount_panel(build_mock_panel(SurfaceSpec::tooltip(), "Tooltip"), None)
            .expect("mount bar-tooltip");

        assert!(
            !runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible(),
            "bar-tooltip must start hidden"
        );

        let bar_key = runtime.panels["bar:DP-1"].wayland.surface_key();
        // Record two real bar anchors near the right edge of the 2560x1440 monitor so clamping
        // proves real output dimensions are used instead of hardcoded 1440x900.
        let right_anchor = LogicalRect {
            x: 2470.0,
            y: 0.0,
            width: 72.0,
            height: 30.0,
        };
        let neighbor_anchor = LogicalRect {
            x: 2390.0,
            y: 0.0,
            width: 72.0,
            height: 30.0,
        };
        runtime.bar_anchors.record(BarWidgetAnchor {
            owner_id: "kylver.power".to_owned(),
            monitor_name: "DP-1".to_owned(),
            monitor_global_id: Some(7),
            section: BarSection::Right,
            order: 1,
            rect: right_anchor,
            has_panel: true,
        });
        runtime.bar_anchors.record(BarWidgetAnchor {
            owner_id: "kylver.audio".to_owned(),
            monitor_name: "DP-1".to_owned(),
            monitor_global_id: Some(7),
            section: BarSection::Right,
            order: 0,
            rect: neighbor_anchor,
            has_panel: true,
        });

        let t0 = Instant::now();
        runtime.handle_pointer_move_at(bar_key.clone(), 2500.0, 15.0, t0);
        assert_eq!(runtime.hovered_panel_id.as_deref(), Some("bar:DP-1"));

        // 1. ShowTooltip schedules the 400ms initial delay — must NOT become visible immediately.
        runtime.handle_show_tooltip_at(
            ShowTooltipParams {
                owner: "kylver.power".to_owned(),
                text: "Power & Battery (92%)".to_owned(),
                anchor_rect: None,
                monitor_name: Some("DP-1".to_owned()),
                monitor_global_id: Some(7),
                is_panel: false,
            },
            t0,
        );
        assert!(!runtime.tooltips.is_visible());
        assert!(!runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
        assert_eq!(runtime.next_timeout(t0), Some(TOOLTIP_INITIAL_DELAY));

        // 2. Advancing to t0 + 400ms shows bar-tooltip at the exact clamped 2560x1440 geometry.
        let t_show = t0 + TOOLTIP_INITIAL_DELAY;
        runtime.tick_timers_at(t_show);
        assert!(runtime.tooltips.is_visible());
        assert!(runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());

        let expected_req = TooltipRequest {
            owner_id: "kylver.power".to_owned(),
            text: "Power & Battery (92%)".to_owned(),
            anchor_rect: right_anchor,
            bar_edge: BarEdge::Top,
            is_panel: false,
            monitor_size: (2560.0, 1440.0),
            monitor_global_id: Some(7),
        };
        let expected_rect = compute_request_tooltip_rect(
            &expected_req,
            estimate_tooltip_size(&expected_req.text),
            TOOLTIP_OFFSET_PX,
        );
        assert!(
            expected_rect.x > 2000.0,
            "tooltip on 2560x1440 right-edge anchor must stay past 2000px (not clamped to 1440)"
        );
        let expected_geom = expected_rect.to_protocol_geometry();
        {
            let rec = records.lock().expect("records");
            let last_tt_geom = rec
                .geometries
                .iter()
                .rev()
                .find(|(id, _)| id == TOOLTIP_SURFACE_ID)
                .map(|(_, g)| *g);
            assert_eq!(last_tt_geom, Some(expected_geom));
            let last_tt_vis = rec
                .visibilities
                .iter()
                .rev()
                .find(|(id, _)| id == TOOLTIP_SURFACE_ID)
                .map(|(_, v)| *v);
            assert_eq!(last_tt_vis, Some(true));
        }
        assert_eq!(
            runtime.panels[TOOLTIP_SURFACE_ID].logical_size,
            (expected_rect.width, expected_rect.height)
        );
        assert_eq!(runtime.panels[TOOLTIP_SURFACE_ID].scale, 1.5);

        // 3. Stationary pointer (ZERO PointerMove events): tooltip must stay visible at +100ms
        // AND +500ms without self-destructing or busy-spinning.
        for step in 1..=5 {
            let t_tick = t_show + TOOLTIP_WATCHDOG_INTERVAL * step;
            runtime.tick_timers_at(t_tick);
            assert!(
                runtime.tooltips.is_visible(),
                "stationary hover must keep tooltip visible at +{}ms with zero PointerMove events",
                step * 100
            );
            assert!(runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
            assert_eq!(
                runtime.next_timeout(t_tick),
                Some(TOOLTIP_WATCHDOG_INTERVAL)
            );
        }

        // 4. Warm handoff: PointerLeave hides bar-tooltip while keeping the 400ms warm window,
        // then hovering neighbor widget within 400ms reveals immediately in 0ms!
        let t_leave = t_show + Duration::from_millis(520);
        runtime.handle_pointer_leave_at(bar_key.clone(), t_leave);
        assert!(!runtime.tooltips.is_visible());
        assert!(!runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
        assert!(runtime.hovered_panel_id.is_none());

        let t_neighbor = t_leave + Duration::from_millis(150);
        runtime.handle_pointer_move_at(bar_key.clone(), 2420.0, 15.0, t_neighbor);
        runtime.handle_show_tooltip_at(
            ShowTooltipParams {
                owner: "kylver.audio".to_owned(),
                text: "Volume 65%".to_owned(),
                anchor_rect: None,
                monitor_name: Some("DP-1".to_owned()),
                monitor_global_id: Some(7),
                is_panel: false,
            },
            t_neighbor,
        );
        assert!(
            runtime.tooltips.is_visible(),
            "warm handoff within 400ms must reveal neighbor tooltip in 0ms"
        );
        assert!(runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
        let neighbor_expected = compute_request_tooltip_rect(
            &TooltipRequest {
                owner_id: "kylver.audio".to_owned(),
                text: "Volume 65%".to_owned(),
                anchor_rect: neighbor_anchor,
                bar_edge: BarEdge::Top,
                is_panel: false,
                monitor_size: (2560.0, 1440.0),
                monitor_global_id: Some(7),
            },
            estimate_tooltip_size("Volume 65%"),
            TOOLTIP_OFFSET_PX,
        )
        .to_protocol_geometry();
        {
            let rec = records.lock().expect("records");
            let last_tt_geom = rec
                .geometries
                .iter()
                .rev()
                .find(|(id, _)| id == TOOLTIP_SURFACE_ID)
                .map(|(_, g)| *g);
            assert_eq!(last_tt_geom, Some(neighbor_expected));
        }

        // 5. PointerButton { pressed: true } dismisses immediately and clears warm handoff.
        let t_click = t_neighbor + Duration::from_millis(20);
        runtime.handle_pointer_button_at(
            bar_key.clone(),
            2420.0,
            15.0,
            PointerButton::Primary,
            true,
            t_click,
        );
        assert!(!runtime.tooltips.is_visible());
        assert!(!runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());

        // 6. Stale hover watchdog: after revealing, if hovered_panel_id becomes None, watchdog
        // hides bar-tooltip at +100ms.
        let t_rehover = t_click + Duration::from_millis(50);
        runtime.handle_pointer_move_at(bar_key.clone(), 2420.0, 15.0, t_rehover);
        runtime.handle_show_tooltip_at(
            ShowTooltipParams {
                owner: "kylver.audio".to_owned(),
                text: "Volume 65%".to_owned(),
                anchor_rect: None,
                monitor_name: Some("DP-1".to_owned()),
                monitor_global_id: Some(7),
                is_panel: false,
            },
            t_rehover,
        );
        let t_reopen = t_rehover + TOOLTIP_INITIAL_DELAY;
        runtime.tick_timers_at(t_reopen);
        assert!(runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());

        runtime.hovered_panel_id = None;
        runtime.hovered_panel_surface = None;
        runtime.tick_timers_at(t_reopen + TOOLTIP_WATCHDOG_INTERVAL);
        assert!(
            !runtime.tooltips.is_visible(),
            "stale hover watchdog must hide tooltip when hovered_panel_id is None"
        );
        assert!(!runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());

        // 7. Phantom Pending cancellation: if hover is lost while Pending (before 400ms elapses),
        // tick_timers_at must cancel Pending via watchdog_tick(now, false) and NEVER reveal.
        let t_pending =
            t_reopen + TOOLTIP_WATCHDOG_INTERVAL + TOOLTIP_WARM_WINDOW + Duration::from_millis(50);
        runtime.tick_timers_at(t_pending);
        runtime.handle_pointer_move_at(bar_key, 2420.0, 15.0, t_pending);
        runtime.handle_show_tooltip_at(
            ShowTooltipParams {
                owner: "kylver.audio".to_owned(),
                text: "Volume 65%".to_owned(),
                anchor_rect: None,
                monitor_name: Some("DP-1".to_owned()),
                monitor_global_id: Some(7),
                is_panel: false,
            },
            t_pending,
        );
        assert!(runtime.tooltips.pending_or_visible_request().is_some());
        assert!(!runtime.tooltips.is_visible());

        // Lose hover before the 400ms reveal deadline without PointerLeave.
        runtime.hovered_panel_id = None;
        runtime.hovered_panel_surface = None;
        runtime.tick_timers_at(t_pending + TOOLTIP_INITIAL_DELAY);
        assert!(
            !runtime.tooltips.is_visible(),
            "lost hover during Pending phase must cancel tooltip instead of revealing a phantom"
        );
        assert!(runtime.tooltips.pending_or_visible_request().is_none());
        assert!(!runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
    }

    #[test]
    fn host_runtime_tooltip_enforces_cross_panel_ownership_and_ignores_stale_pointer_leave() {
        let (mut runtime, _records) = new_test_host(DisplayCutouts::empty());
        let dp1 = OutputInfo::new(7, "DP-1", 1920.0, 1080.0, 1.0, 60_000);
        let dp2 = OutputInfo::new(9, "DP-2", 2560.0, 1440.0, 1.0, 144_000);
        runtime
            .wayland
            .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Added(dp1)));
        runtime
            .wayland
            .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Added(dp2)));
        runtime.process_wayland_events();
        runtime
            .mount_panel(build_mock_panel(SurfaceSpec::tooltip(), "Tooltip"), None)
            .expect("mount bar-tooltip");

        let mut popout_spec = SurfaceSpec::rect(
            LUAU_PANEL_SURFACE_ID,
            PanelRole::Panel,
            SurfaceLayer::Overlay,
            LogicalRect {
                x: 800.0,
                y: 36.0,
                width: 300.0,
                height: 200.0,
            },
        );
        popout_spec.initially_visible = true;
        runtime
            .mount_panel(build_mock_panel(popout_spec, "Popout"), None)
            .expect("mount luau-panel");

        let bar1_key = runtime.panels["bar:DP-1"].wayland.surface_key();
        let bar2_key = runtime.panels["bar:DP-2"].wayland.surface_key();
        let popout_key = runtime.panels[LUAU_PANEL_SURFACE_ID].wayland.surface_key();

        // 1. Reveal a tooltip owned by `bar:DP-1`.
        let t0 = Instant::now();
        runtime.handle_pointer_move_at(bar1_key.clone(), 40.0, 15.0, t0);
        runtime.handle_show_tooltip_at(
            ShowTooltipParams {
                owner: "ws-1".to_owned(),
                text: "Workspace 1".to_owned(),
                anchor_rect: Some(LogicalRect {
                    x: 20.0,
                    y: 0.0,
                    width: 40.0,
                    height: 30.0,
                }),
                monitor_name: Some("DP-1".to_owned()),
                monitor_global_id: Some(7),
                is_panel: false,
            },
            t0,
        );
        let t_show = t0 + TOOLTIP_INITIAL_DELAY;
        runtime.tick_timers_at(t_show);
        assert!(runtime.tooltips.is_visible());
        assert_eq!(runtime.tooltip_source_panel_id.as_deref(), Some("bar:DP-1"));

        // 2. Moving pointer onto a DIFFERENT panel (`luau-panel`) must dismiss `bar:DP-1`'s
        // tooltip instead of heartbeating the wrong panel's tooltip.
        let t_cross = t_show + Duration::from_millis(50);
        runtime.handle_pointer_move_at(popout_key, 100.0, 50.0, t_cross);
        assert!(
            !runtime.tooltips.is_visible(),
            "PointerMove on a different panel must dismiss the previous panel's tooltip"
        );
        assert!(!runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
        assert_eq!(
            runtime.hovered_panel_id.as_deref(),
            Some(LUAU_PANEL_SURFACE_ID)
        );

        // 3. Hover `bar:DP-2` within the warm window -> opens `bar:DP-2`'s tooltip immediately.
        let t_bar2 = t_cross + Duration::from_millis(50);
        runtime.handle_pointer_move_at(bar2_key, 100.0, 15.0, t_bar2);
        runtime.handle_show_tooltip_at(
            ShowTooltipParams {
                owner: "ws-2".to_owned(),
                text: "Workspace 2".to_owned(),
                anchor_rect: Some(LogicalRect {
                    x: 80.0,
                    y: 0.0,
                    width: 40.0,
                    height: 30.0,
                }),
                monitor_name: Some("DP-2".to_owned()),
                monitor_global_id: Some(9),
                is_panel: false,
            },
            t_bar2,
        );
        assert!(runtime.tooltips.is_visible());
        assert_eq!(runtime.tooltip_source_panel_id.as_deref(), Some("bar:DP-2"));

        // 4. Delayed/out-of-order PointerLeave for `bar:DP-1` must NOT clobber `bar:DP-2`'s hover
        // or dismiss `bar:DP-2`'s active tooltip.
        let t_stale_leave = t_bar2 + Duration::from_millis(20);
        runtime.handle_pointer_leave_at(bar1_key, t_stale_leave);
        assert_eq!(runtime.hovered_panel_id.as_deref(), Some("bar:DP-2"));
        assert!(
            runtime.tooltips.is_visible(),
            "stale PointerLeave from an unrelated panel must not dismiss the active panel's tooltip"
        );
        assert!(runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());

        // 5. Hiding `bar:DP-2` immediately dismisses its owned tooltip.
        runtime.set_panel_visibility("bar:DP-2", false);
        assert!(!runtime.tooltips.is_visible());
        assert!(!runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
    }

    #[test]
    fn host_runtime_tooltip_rebinds_across_outputs_and_survives_hot_unplug() {
        let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
        let dp1 = OutputInfo::new(7, "DP-1", 1920.0, 1080.0, 1.0, 60_000);
        let dp2 = OutputInfo::new(9, "DP-2", 2560.0, 1440.0, 1.5, 144_000);
        runtime
            .wayland
            .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Added(dp1)));
        runtime
            .wayland
            .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Added(dp2)));
        runtime.process_wayland_events();
        runtime
            .mount_panel(build_mock_panel(SurfaceSpec::tooltip(), "Tooltip"), None)
            .expect("mount bar-tooltip");

        // Record clock anchors on both DP-1 and DP-2 with distinct coordinates.
        let dp1_clock = LogicalRect {
            x: 920.0,
            y: 0.0,
            width: 80.0,
            height: 30.0,
        };
        let dp2_clock = LogicalRect {
            x: 2200.0,
            y: 0.0,
            width: 80.0,
            height: 30.0,
        };
        runtime.bar_anchors.record(BarWidgetAnchor {
            owner_id: "kylver.clock".to_owned(),
            monitor_name: "DP-1".to_owned(),
            monitor_global_id: Some(7),
            section: BarSection::Center,
            order: 0,
            rect: dp1_clock,
            has_panel: false,
        });
        runtime.bar_anchors.record(BarWidgetAnchor {
            owner_id: "kylver.clock".to_owned(),
            monitor_name: "DP-2".to_owned(),
            monitor_global_id: Some(9),
            section: BarSection::Center,
            order: 0,
            rect: dp2_clock,
            has_panel: false,
        });

        let bar1_key = runtime.panels["bar:DP-1"].wayland.surface_key();
        let bar2_key = runtime.panels["bar:DP-2"].wayland.surface_key();
        let rings_before_rebind = records
            .lock()
            .expect("records")
            .ring_attachments
            .iter()
            .filter(|id| id.as_str() == TOOLTIP_SURFACE_ID)
            .count();

        // 1. Hover `bar:DP-2` and emit ShowTooltip WITHOUT explicit monitor_name/monitor_global_id:
        // hovered-monitor anchor precedence must select DP-2's anchor (x > 2000) AND rebind
        // `bar-tooltip` to `output_global_name == Some(9)` with ring reattachment.
        let t0 = Instant::now();
        runtime.handle_pointer_move_at(bar2_key, 2240.0, 15.0, t0);
        runtime.handle_show_tooltip_at(
            ShowTooltipParams {
                owner: "kylver.clock".to_owned(),
                text: "Sunday, Dec 13".to_owned(),
                anchor_rect: None,
                monitor_name: None,
                monitor_global_id: None,
                is_panel: false,
            },
            t0,
        );
        let t_show_dp2 = t0 + TOOLTIP_INITIAL_DELAY;
        runtime.tick_timers_at(t_show_dp2);

        assert!(runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
        assert_eq!(
            runtime.panels[TOOLTIP_SURFACE_ID].output_global_name,
            Some(9)
        );
        assert_eq!(runtime.panels[TOOLTIP_SURFACE_ID].scale, 1.5);
        {
            let rec = records.lock().expect("records");
            assert_eq!(
                rec.created_panel_outputs
                    .iter()
                    .rev()
                    .find(|(id, _)| id == TOOLTIP_SURFACE_ID)
                    .map(|(_, gid)| *gid),
                Some(Some(9)),
                "bar-tooltip must rebind via create_panel to DP-2 (global 9)"
            );
            let rings_after_rebind = rec
                .ring_attachments
                .iter()
                .filter(|id| id.as_str() == TOOLTIP_SURFACE_ID)
                .count();
            assert_eq!(
                rings_after_rebind,
                rings_before_rebind + 1,
                "rebinding bar-tooltip must re-attach memfd ring to new Wayland panel"
            );
            let last_geom = rec
                .geometries
                .iter()
                .rev()
                .find(|(id, _)| id == TOOLTIP_SURFACE_ID)
                .map(|(_, g)| *g)
                .expect("dp2 tooltip geometry");
            assert!(
                last_geom.0 > 2000,
                "hovered-monitor anchor precedence must pick DP-2 anchor, got x={}",
                last_geom.0
            );
        }

        // 2. Hot-unplug DP-2 while `bar-tooltip` is pinned to DP-2: `bar-tooltip` must NOT be
        // removed from `self.panels`; it must dismiss and rebind back to unpinned (`None`).
        runtime
            .wayland
            .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Removed {
                global_name: 9,
                connector_name: "DP-2".to_owned(),
            }));
        runtime.process_wayland_events();

        assert!(
            runtime.panels.contains_key(TOOLTIP_SURFACE_ID),
            "bar-tooltip must survive hot-unplug of its pinned output"
        );
        assert!(!runtime.panels.contains_key("bar:DP-2"));
        assert!(!runtime.tooltips.is_visible());
        assert!(!runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
        assert_eq!(runtime.panels[TOOLTIP_SURFACE_ID].output_global_name, None);
        assert_eq!(
            records
                .lock()
                .expect("records")
                .created_panel_outputs
                .iter()
                .rev()
                .find(|(id, _)| id == TOOLTIP_SURFACE_ID)
                .map(|(_, gid)| *gid),
            Some(None),
            "bar-tooltip must rebind unpinned (None) after DP-2 removal"
        );

        // 3. Tooltips continue working on remaining monitor DP-1 and rebind cleanly to global 7.
        let t_dp1 = t_show_dp2 + TOOLTIP_WARM_WINDOW + Duration::from_millis(50);
        runtime.handle_pointer_move_at(bar1_key, 960.0, 15.0, t_dp1);
        runtime.handle_show_tooltip_at(
            ShowTooltipParams {
                owner: "kylver.clock".to_owned(),
                text: "Sunday, Dec 13".to_owned(),
                anchor_rect: None,
                monitor_name: None,
                monitor_global_id: None,
                is_panel: false,
            },
            t_dp1,
        );
        runtime.tick_timers_at(t_dp1 + TOOLTIP_INITIAL_DELAY);
        assert!(runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
        assert_eq!(
            runtime.panels[TOOLTIP_SURFACE_ID].output_global_name,
            Some(7)
        );

        // 4. Compositor PanelClosed for `bar-tooltip` must also keep `bar-tooltip` mounted and
        // rebound unpinned rather than deleting it permanently.
        runtime.wayland.push_event(WaylandEvent::PanelClosed {
            panel_id: TOOLTIP_SURFACE_ID.to_owned(),
        });
        runtime.process_wayland_events();
        assert!(runtime.panels.contains_key(TOOLTIP_SURFACE_ID));
        assert!(!runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
        assert_eq!(runtime.panels[TOOLTIP_SURFACE_ID].output_global_name, None);
    }

    #[test]
    fn host_runtime_hardware_shell_commands_suppress_seq0_reply_and_drain_session_actions() {
        use kylver_services::{AudioDevice, PipeWireSnapshot};

        let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
        runtime.hub.pipewire().set_snapshot(PipeWireSnapshot {
            available: true,
            sinks: vec![AudioDevice {
                id: 11,
                name: "alsa_output.test".to_owned(),
                description: "Speakers".to_owned(),
                volume: 0.50,
                volume_pct: 50,
                muted: false,
                is_default: true,
                active_port: None,
                profile: None,
                state: "running".to_owned(),
            }],
            default_sink_id: Some(11),
            ..PipeWireSnapshot::default()
        });
        runtime.hub.sync_service_snapshots();

        // Mount a mock `luau-modal` surface that captures `(action, args)` passed to `on_command`.
        type ModalCommandRecord = (String, Vec<String>);
        let modal_calls: Arc<Mutex<Vec<ModalCommandRecord>>> = Arc::new(Mutex::new(Vec::new()));
        let modal_calls_cb = Arc::clone(&modal_calls);
        let modal_spec = SurfaceSpec::rect(
            LUAU_MODAL_SURFACE_ID,
            PanelRole::Modal,
            SurfaceLayer::Overlay,
            LogicalRect {
                x: 0.0,
                y: 0.0,
                width: 1440.0,
                height: 900.0,
            },
        );
        let modal_driver = RunePanelComponent::new(
            modal_spec,
            MockPanelState {
                label: "modal".to_owned(),
                commands: Vec::new(),
                key_hits: 0,
            },
            mock_panel_view,
        )
        .expect("build modal")
        .with_on_command(move |_s, action, args, _disp| {
            modal_calls_cb
                .lock()
                .expect("modal_calls")
                .push((action.to_owned(), args.to_vec()));
            Ok(serde_json::json!({ "visible": true }))
        });
        runtime
            .mount_panel(Box::new(modal_driver), None)
            .expect("mount luau-modal");

        // 1. Fire-and-forget seq=0 hardware audio step updates PipeWire with ZERO shell_reply.
        runtime.wayland.push_event(WaylandEvent::ShellCommand {
            seq: 0,
            target: "audio".to_owned(),
            action: "volume-step".to_owned(),
            args_json: "[5]".to_owned(),
        });
        runtime.process_wayland_events();
        assert_eq!(
            runtime
                .hub
                .snapshot()
                .pipewire
                .default_sink()
                .map(|s| s.volume_pct),
            Some(55)
        );
        assert!(
            records.lock().expect("records").shell_replies.is_empty(),
            "seq=0 fire-and-forget hardware command must not send shell_reply"
        );

        // 2. Non-zero seq=42 sends full JSON shell_reply while mutating PipeWire.
        runtime.wayland.push_event(WaylandEvent::ShellCommand {
            seq: 42,
            target: "audio".to_owned(),
            action: "volume-step".to_owned(),
            args_json: "[5]".to_owned(),
        });
        runtime.process_wayland_events();
        assert_eq!(
            runtime
                .hub
                .snapshot()
                .pipewire
                .default_sink()
                .map(|s| s.volume_pct),
            Some(60)
        );
        {
            let rec = records.lock().expect("records");
            assert_eq!(rec.shell_replies.len(), 1);
            assert_eq!(rec.shell_replies[0].0, 42);
            assert!(rec.shell_replies[0].1);
            let parsed: serde_json::Value =
                serde_json::from_str(&rec.shell_replies[0].2).expect("valid json reply");
            assert_eq!(parsed["volume_pct"], serde_json::json!(60));
        }

        // 2b. Non-zero seq=99 with invalid hardware args emits shell_reply(99, false, {"error": ...}).
        runtime.wayland.push_event(WaylandEvent::ShellCommand {
            seq: 99,
            target: "audio".to_owned(),
            action: "volume-step".to_owned(),
            args_json: r#"["NaN"]"#.to_owned(),
        });
        runtime.process_wayland_events();
        {
            let rec = records.lock().expect("records");
            let last = rec.shell_replies.last().expect("error reply");
            assert_eq!(last.0, 99);
            assert!(!last.1);
            let parsed: serde_json::Value =
                serde_json::from_str(&last.2).expect("valid error json");
            assert!(
                parsed["error"].as_str().is_some_and(|e| !e.is_empty()),
                "invalid hardware command must return non-empty error payload, got {parsed}"
            );
        }

        // 3. seq=0 `session` `logout` drains its enqueued RequestSessionAction immediately on the
        // same turn and opens `menu.confirm` with structured JSON args (with ZERO shell_reply).
        records.lock().expect("records").shell_replies.clear();
        runtime.wayland.push_event(WaylandEvent::ShellCommand {
            seq: 0,
            target: "session".to_owned(),
            action: "logout".to_owned(),
            args_json: "[]".to_owned(),
        });
        runtime.process_wayland_events();
        assert!(
            records.lock().expect("records").shell_replies.is_empty(),
            "seq=0 session logout must not emit shell_reply"
        );
        assert!(
            runtime.panels[LUAU_MODAL_SURFACE_ID].driver.is_visible(),
            "luau-modal must be shown immediately on same turn"
        );
        {
            let calls = modal_calls.lock().expect("modal_calls");
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].0, "open");
            assert_eq!(calls[0].1.len(), 2);
            assert_eq!(calls[0].1[0], MENU_CONFIRM_MODAL_ID);
            let modal_args: serde_json::Value =
                serde_json::from_str(&calls[0].1[1]).expect("valid modal args JSON");
            assert_eq!(modal_args["mode"], serde_json::json!("confirm"));
            assert_eq!(modal_args["session_action"], serde_json::json!("logout"));
            assert_eq!(modal_args["countdown_secs"], serde_json::json!(0));
        }

        // 4. seq=0 `session` `lock` drains RequestLock immediately and calls request_lock().
        runtime.wayland.push_event(WaylandEvent::ShellCommand {
            seq: 0,
            target: "session".to_owned(),
            action: "lock".to_owned(),
            args_json: "[]".to_owned(),
        });
        runtime.process_wayland_events();
        assert_eq!(records.lock().expect("records").lock_calls, 1);
        assert!(records.lock().expect("records").shell_replies.is_empty());
    }

    #[test]
    fn host_runtime_session_actions_dismiss_overlays_open_confirm_modal_lock_and_logout() {
        use crate::overlay_host::{PopoutKind, PopupCardSpec};

        let (mut runtime, records) = new_test_host(DisplayCutouts::empty());

        // Mount StartMenu (visible), luau-panel (visible + active popout), and luau-modal (hidden).
        let mut launcher_spec = SurfaceSpec::launcher(DEFAULT_LAUNCHER_PANEL_ID);
        launcher_spec.initially_visible = true;
        runtime
            .mount_panel(build_mock_panel(launcher_spec, "StartMenu"), None)
            .expect("mount launcher");

        let mut popout_spec = SurfaceSpec::rect(
            LUAU_PANEL_SURFACE_ID,
            PanelRole::Panel,
            SurfaceLayer::Overlay,
            LogicalRect {
                x: 1000.0,
                y: 36.0,
                width: 320.0,
                height: 240.0,
            },
        );
        popout_spec.initially_visible = true;
        runtime
            .mount_panel(build_mock_panel(popout_spec, "Popout"), None)
            .expect("mount luau-panel");
        let _ = runtime.popups.lock().expect("popups lock").request_popout(
            PopoutKind::Card(PopupCardSpec {
                owner_id: "kylver.power".to_owned(),
                panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
                section: BarSection::Right,
                anchor_rect: LogicalRect {
                    x: 1360.0,
                    y: 0.0,
                    width: 48.0,
                    height: 30.0,
                },
                size: (320.0, 240.0),
                max_height: None,
                bar_edge: BarEdge::Top,
                bar_thickness: 30.0,
                gaps_out: 8.0,
                monitor_size: (1440.0, 900.0),
                monitor_global_id: None,
                outside_click_dismiss: true,
            }),
            false,
            Instant::now(),
        );

        type ModalCommandRecord = (String, Vec<String>);
        let modal_calls: Arc<Mutex<Vec<ModalCommandRecord>>> = Arc::new(Mutex::new(Vec::new()));
        let modal_calls_cb = Arc::clone(&modal_calls);
        let modal_spec = SurfaceSpec::rect(
            LUAU_MODAL_SURFACE_ID,
            PanelRole::Modal,
            SurfaceLayer::Overlay,
            LogicalRect {
                x: 0.0,
                y: 0.0,
                width: 1440.0,
                height: 900.0,
            },
        );
        let modal_driver = RunePanelComponent::new(
            modal_spec,
            MockPanelState {
                label: "modal".to_owned(),
                commands: Vec::new(),
                key_hits: 0,
            },
            mock_panel_view,
        )
        .expect("build modal")
        .with_on_command(move |_s, action, args, _disp| {
            modal_calls_cb
                .lock()
                .expect("modal_calls")
                .push((action.to_owned(), args.to_vec()));
            if args.first().map(String::as_str) == Some("unknown.modal") {
                return Err("unknown modal `unknown.modal`".to_owned());
            }
            Ok(serde_json::json!({ "visible": true }))
        });
        runtime
            .mount_panel(Box::new(modal_driver), None)
            .expect("mount luau-modal");

        // 0. OpenModal returning Err must keep `luau-modal` hidden with KeyboardMode::None.
        runtime.handle_action(ShellAction::OpenModal {
            modal_id: "unknown.modal".to_owned(),
            args: serde_json::json!({}),
        });
        assert!(
            !runtime.panels[LUAU_MODAL_SURFACE_ID].driver.is_visible(),
            "failed OpenModal must keep luau-modal hidden"
        );
        assert_eq!(
            records
                .lock()
                .expect("records")
                .keyboard_modes
                .iter()
                .rev()
                .find(|(id, _)| id == LUAU_MODAL_SURFACE_ID)
                .map(|(_, m)| *m),
            Some(KeyboardMode::None),
            "failed OpenModal must keep luau-modal at KeyboardMode::None"
        );
        // Re-show StartMenu + popout for the confirmation modal test below.
        runtime.set_panel_visibility(DEFAULT_LAUNCHER_PANEL_ID, true);
        runtime.set_panel_visibility(LUAU_PANEL_SURFACE_ID, true);
        let _ = runtime.popups.lock().expect("popups lock").request_popout(
            PopoutKind::Card(PopupCardSpec {
                owner_id: "kylver.power".to_owned(),
                panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
                section: BarSection::Right,
                anchor_rect: LogicalRect {
                    x: 1360.0,
                    y: 0.0,
                    width: 48.0,
                    height: 30.0,
                },
                size: (320.0, 240.0),
                max_height: None,
                bar_edge: BarEdge::Top,
                bar_thickness: 30.0,
                gaps_out: 8.0,
                monitor_size: (1440.0, 900.0),
                monitor_global_id: None,
                outside_click_dismiss: true,
            }),
            false,
            Instant::now(),
        );
        modal_calls.lock().expect("modal_calls").clear();

        assert!(
            runtime.panels[DEFAULT_LAUNCHER_PANEL_ID]
                .driver
                .is_visible()
        );
        assert!(runtime.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible());
        assert!(
            runtime
                .popups
                .lock()
                .expect("popups")
                .active_popout_owner()
                .is_some()
        );

        // 1. RequestSessionAction(Reboot, false) dismisses StartMenu + popout and opens
        // `menu.confirm` with structured JSON args.
        runtime.handle_action(ShellAction::RequestSessionAction {
            action: SessionPowerAction::Reboot,
            skip_confirm: false,
        });
        assert!(
            !runtime.panels[DEFAULT_LAUNCHER_PANEL_ID]
                .driver
                .is_visible(),
            "StartMenu must be dismissed before opening confirmation modal"
        );
        assert!(
            !runtime.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible(),
            "active bar popout must be dismissed before opening confirmation modal"
        );
        assert!(
            runtime
                .popups
                .lock()
                .expect("popups")
                .active_popout_owner()
                .is_none(),
            "PopupCoordinator must be cleared before opening confirmation modal"
        );
        assert!(
            runtime.panels[LUAU_MODAL_SURFACE_ID].driver.is_visible(),
            "luau-modal must become visible"
        );
        {
            let calls = modal_calls.lock().expect("modal_calls");
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].0, "open");
            assert_eq!(calls[0].1[0], MENU_CONFIRM_MODAL_ID);
            let parsed: serde_json::Value =
                serde_json::from_str(&calls[0].1[1]).expect("valid confirm args JSON");
            assert_eq!(parsed["mode"], serde_json::json!("confirm"));
            assert_eq!(parsed["session_action"], serde_json::json!("reboot"));
            assert_eq!(parsed["countdown_secs"], serde_json::json!(0));
        }

        // 2. RequestSessionAction(Lock, false) calls request_lock() directly without opening a modal.
        runtime.handle_action(ShellAction::RequestSessionAction {
            action: SessionPowerAction::Lock,
            skip_confirm: false,
        });
        assert_eq!(records.lock().expect("records").lock_calls, 1);
        assert_eq!(
            modal_calls.lock().expect("modal_calls").len(),
            1,
            "Lock must never open a confirmation modal"
        );

        // 3. ExecuteSessionAction(Logout) invokes quit_session() via compositor protocol.
        runtime.handle_action(ShellAction::ExecuteSessionAction(
            SessionPowerAction::Logout,
        ));
        assert_eq!(records.lock().expect("records").quit_session_calls, 1);
        assert!(runtime.session_quit_requested);

        // 4. RequestSessionAction(Logout, skip_confirm: true) bypasses confirmation modal.
        runtime.handle_action(ShellAction::RequestSessionAction {
            action: SessionPowerAction::Logout,
            skip_confirm: true,
        });
        assert_eq!(records.lock().expect("records").quit_session_calls, 2);
        assert_eq!(modal_calls.lock().expect("modal_calls").len(), 1);

        // 5. Configuring `confirm_countdown_secs` forwards it into `menu.confirm` JSON args.
        let mut cfg_snap = (*runtime.latest_snapshot).clone();
        let _ = cfg_snap.config.extensions.set_extension_setting(
            "kylver.menu-dialog",
            "confirm_countdown_secs",
            serde_json::json!(15),
        );
        cfg_snap.slices.config += 1;
        runtime.apply_service_snapshot(Arc::new(cfg_snap));
        runtime.handle_action(ShellAction::RequestSessionAction {
            action: SessionPowerAction::Shutdown,
            skip_confirm: false,
        });
        {
            let calls = modal_calls.lock().expect("modal_calls");
            assert_eq!(calls.len(), 2);
            let parsed: serde_json::Value =
                serde_json::from_str(&calls[1].1[1]).expect("valid shutdown confirm JSON");
            assert_eq!(parsed["mode"], serde_json::json!("confirm"));
            assert_eq!(parsed["session_action"], serde_json::json!("shutdown"));
            assert_eq!(parsed["countdown_secs"], serde_json::json!(15));
        }

        // 6. Setting `confirm_power_actions = false` executes destructive actions immediately.
        let mut no_confirm_snap = (*runtime.latest_snapshot).clone();
        let _ = no_confirm_snap.config.extensions.set_extension_setting(
            "kylver.menu-dialog",
            "confirm_power_actions",
            serde_json::json!(false),
        );
        no_confirm_snap.slices.config += 1;
        runtime.apply_service_snapshot(Arc::new(no_confirm_snap));
        runtime.handle_action(ShellAction::RequestSessionAction {
            action: SessionPowerAction::Reboot,
            skip_confirm: false,
        });
        assert_eq!(
            modal_calls.lock().expect("modal_calls").len(),
            2,
            "confirm_power_actions=false must bypass confirmation modal"
        );
        // Wait briefly for the spawned Tokio task to record the offline power action.
        let deadline = Instant::now() + Duration::from_secs(2);
        while runtime.hub.power().recorded_session_actions().is_empty() && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            runtime.hub.power().take_recorded_session_actions(),
            vec![SessionPowerAction::Reboot]
        );

        // 7. ExecuteSessionAction(Logout) falls back to `should_quit = true` when compositor
        // transport does not support `quit_session()`.
        let (mut fallback_runtime, fallback_records) = new_test_host(DisplayCutouts::empty());
        fallback_runtime.wayland.quit_session_supported = false;
        fallback_runtime.handle_action(ShellAction::ExecuteSessionAction(
            SessionPowerAction::Logout,
        ));
        assert_eq!(
            fallback_records.lock().expect("records").quit_session_calls,
            1
        );
        assert!(!fallback_runtime.session_quit_requested);
        assert!(
            fallback_runtime.should_quit,
            "ExecuteSessionAction(Logout) must set should_quit=true when quit_session() returns false"
        );
    }

    #[test]
    fn copy_to_clipboard_action_records_in_offline_clipboard_history() {
        let (mut runtime, _records) = new_test_host(DisplayCutouts::empty());
        assert!(runtime.hub.clipboard().list().is_empty());

        runtime.handle_action(ShellAction::CopyToClipboard {
            text: "42".to_owned(),
            feedback: "Copied 42".to_owned(),
        });

        let deadline = Instant::now() + Duration::from_secs(2);
        while runtime.hub.clipboard().list().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let entries = runtime.hub.clipboard().list();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].text.as_deref(), Some("42"));
    }

    #[test]
    fn launcher_confirm_power_actions_false_bypasses_modal_without_extension_override() {
        let (mut runtime, _records) = new_test_host(DisplayCutouts::empty());
        type ModalCommandRecord = (String, Vec<String>);
        let modal_calls: Arc<Mutex<Vec<ModalCommandRecord>>> = Arc::new(Mutex::new(Vec::new()));
        let modal_calls_cb = Arc::clone(&modal_calls);
        let modal_spec = SurfaceSpec::rect(
            LUAU_MODAL_SURFACE_ID,
            PanelRole::Modal,
            SurfaceLayer::Overlay,
            LogicalRect {
                x: 0.0,
                y: 0.0,
                width: 420.0,
                height: 280.0,
            },
        );
        let modal_driver = RunePanelComponent::new(
            modal_spec,
            MockPanelState {
                label: "modal".to_owned(),
                commands: Vec::new(),
                key_hits: 0,
            },
            mock_panel_view,
        )
        .expect("build modal")
        .with_on_command(move |_s, action, args, _disp| {
            modal_calls_cb
                .lock()
                .expect("modal_calls")
                .push((action.to_owned(), args.to_vec()));
            Ok(serde_json::json!({ "visible": true }))
        });
        runtime
            .mount_panel(Box::new(modal_driver), None)
            .expect("mount luau-modal");

        // With default `launcher.confirm_power_actions = true` and no extension override,
        // destructive actions open `menu.confirm`.
        runtime.handle_action(ShellAction::RequestSessionAction {
            action: SessionPowerAction::Reboot,
            skip_confirm: false,
        });
        assert_eq!(modal_calls.lock().expect("modal_calls").len(), 1);

        // Setting `[launcher] confirm_power_actions = false` with no extension override must
        // bypass the confirmation modal and execute directly.
        let mut cfg_snap = (*runtime.latest_snapshot).clone();
        cfg_snap.config.launcher.confirm_power_actions = false;
        cfg_snap.slices.config += 1;
        runtime.apply_service_snapshot(Arc::new(cfg_snap));

        runtime.handle_action(ShellAction::RequestSessionAction {
            action: SessionPowerAction::Reboot,
            skip_confirm: false,
        });
        assert_eq!(
            modal_calls.lock().expect("modal_calls").len(),
            1,
            "launcher.confirm_power_actions=false must bypass confirmation modal"
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        while runtime.hub.power().recorded_session_actions().is_empty() && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            runtime.hub.power().take_recorded_session_actions(),
            vec![SessionPowerAction::Reboot]
        );
    }

    #[test]
    fn run_command_records_history_and_clear_command_history_clears_it() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let paths = kylver_services::ServicePaths::in_dir(tmp.path());
        let hist_path = paths
            .command_history
            .clone()
            .expect("in_dir command_history path");
        let hub = ServiceHub::with_paths(paths);
        let (mut host, _records) = new_test_host_with_hub(
            hub.clone(),
            DisplayCutouts::empty(),
            tmp.path().join("stay-awake"),
        );

        host.handle_action(ShellAction::RunCommand {
            command: "true --wp09-4-test".to_owned(),
            terminal: false,
        });

        let deadline = Instant::now() + Duration::from_secs(2);
        while hub.snapshot().launcher.command_history.is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }

        let snap = hub.snapshot();
        assert_eq!(snap.launcher.command_history.entries.len(), 1);
        assert_eq!(
            snap.launcher.command_history.entries[0].command,
            "true --wp09-4-test"
        );
        assert!(!snap.launcher.command_history.entries[0].terminal);
        assert!(hist_path.is_file());

        let cleared = host
            .handle_settings_command("clear-command-history", &[])
            .expect("clear-command-history");
        assert_eq!(cleared, serde_json::json!({ "ok": true, "cleared": 1 }));
        assert!(hub.snapshot().launcher.command_history.is_empty());
        assert!(
            kylver_services::CommandHistoryStore::load_from_path(&hist_path).is_empty(),
            "clear-command-history must persist cleared store"
        );
    }

    #[test]
    fn handle_settings_command_dispatches_network_bluetooth_audio_power_and_validates_args() {
        use kylver_services::bluetooth::{BluetoothAdapter, BluetoothDevice, BluetoothSnapshot};
        use kylver_services::network::{ConnectivityState, NetworkKind, NetworkSnapshot};
        use kylver_services::pipewire::{
            AudioDevice, AudioStream, AudioStreamDirection, MicPeakSnapshot, PipeWireSnapshot,
        };
        use kylver_services::power::{PowerProfileSnapshot, PowerSnapshot};

        let tmp = tempfile::TempDir::new().expect("tempdir");
        let hub = ServiceHub::offline();

        // Seed realistic offline snapshots for Network, Bluetooth, Audio, and Power.
        hub.network().set_snapshot(NetworkSnapshot {
            available: false,
            wireless_enabled: true,
            connectivity: ConnectivityState::Full,
            active_kind: NetworkKind::Wifi,
            active_iface: Some("wlan0".to_owned()),
            active_ssid: Some("Kylver-5G".to_owned()),
            signal_strength: 85,
            ..NetworkSnapshot::default()
        });
        hub.bluetooth().set_snapshot(BluetoothSnapshot {
            available: true,
            adapters: vec![BluetoothAdapter {
                path: "/org/bluez/hci0".to_owned(),
                alias: "kylver-bt".to_owned(),
                powered: true,
                discovering: false,
                discoverable: false,
            }],
            devices: vec![BluetoothDevice {
                path: "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF".to_owned(),
                address: "AA:BB:CC:DD:EE:FF".to_owned(),
                name: "Headphones".to_owned(),
                alias: "Headphones".to_owned(),
                paired: true,
                trusted: false,
                connected: false,
                ..BluetoothDevice::default()
            }],
        });
        hub.pipewire().set_snapshot(PipeWireSnapshot {
            available: true,
            sinks: vec![
                AudioDevice {
                    id: 42,
                    name: "sink.speakers".to_owned(),
                    description: "Speakers".to_owned(),
                    volume: 0.7,
                    volume_pct: 70,
                    muted: false,
                    is_default: true,
                    active_port: None,
                    profile: None,
                    state: "running".to_owned(),
                },
                AudioDevice {
                    id: 43,
                    name: "sink.headphones".to_owned(),
                    description: "Headphones".to_owned(),
                    volume: 0.5,
                    volume_pct: 50,
                    muted: false,
                    is_default: false,
                    active_port: None,
                    profile: None,
                    state: "idle".to_owned(),
                },
            ],
            sources: vec![AudioDevice {
                id: 52,
                name: "source.mic".to_owned(),
                description: "Mic".to_owned(),
                volume: 0.8,
                volume_pct: 80,
                muted: false,
                is_default: true,
                active_port: None,
                profile: None,
                state: "running".to_owned(),
            }],
            streams: vec![AudioStream {
                id: 61,
                name: "firefox".to_owned(),
                description: "Firefox".to_owned(),
                app_name: Some("Firefox".to_owned()),
                sec_pid: None,
                direction: AudioStreamDirection::Playback,
                volume: 1.0,
                volume_pct: 100,
                muted: false,
                state: "running".to_owned(),
            }],
            default_sink_id: Some(42),
            default_source_id: Some(52),
            mic_peak: MicPeakSnapshot {
                active: true,
                dbfs: -25.0,
                normalized: 0.66,
                node_id: Some(70),
                recorder_app: Some("OBS".to_owned()),
            },
            ..PipeWireSnapshot::default()
        });

        let bat_dir = tmp.path().join("power_supply/BAT0");
        std::fs::create_dir_all(&bat_dir).expect("mkdir BAT0");
        std::fs::write(bat_dir.join("charge_control_end_threshold"), "80\n")
            .expect("write threshold");
        hub.power().set_snapshot(PowerSnapshot {
            available: true,
            power_profiles: PowerProfileSnapshot {
                available: true,
                active_profile: "balanced".to_owned(),
                profiles: vec![
                    "power-saver".to_owned(),
                    "balanced".to_owned(),
                    "performance".to_owned(),
                ],
            },
            ..PowerSnapshot::default()
        });
        hub.power().set_charge_limit_paths(
            tmp.path().join("power_supply"),
            Some(tmp.path().join("charge-limit.json")),
        );
        hub.sync_service_snapshots();

        let (mut host, _records) = new_test_host_with_hub(
            hub.clone(),
            DisplayCutouts::empty(),
            tmp.path().join("stay-awake"),
        );
        let args = |xs: &[&str]| -> Vec<String> { xs.iter().map(|s| (*s).to_owned()).collect() };

        // 1. Network status + offline write commands + arg validation.
        let net_status = host
            .handle_settings_command("network-status", &[])
            .expect("network-status");
        assert_eq!(net_status["snapshot"]["active_ssid"], "Kylver-5G");
        assert!(net_status["saved_profiles"].is_array());
        assert!(net_status["dns_servers"].is_array());

        assert!(
            host.handle_settings_command("network-set-wifi", &args(&["not-a-bool"]))
                .is_err()
        );
        assert!(
            host.handle_settings_command("network-set-wifi", &args(&["true"]))
                .is_err()
        );
        assert!(host.handle_settings_command("network-scan", &[]).is_err());
        assert!(
            host.handle_settings_command("network-connect", &[])
                .is_err()
        );
        assert!(
            host.handle_settings_command("network-connect", &args(&["MyWifi", "secret"]))
                .is_err()
        );
        assert!(
            host.handle_settings_command("network-disconnect", &args(&["wlan0"]))
                .is_err()
        );
        assert!(host.handle_settings_command("network-forget", &[]).is_err());
        assert!(
            host.handle_settings_command("network-forget", &args(&["-bad"]))
                .is_err()
        );
        assert!(
            host.handle_settings_command("network-forget", &args(&["MyWifi"]))
                .is_err()
        );
        assert!(
            host.handle_settings_command("network-set-autoconnect", &args(&["-bad", "true"]))
                .is_err()
        );
        assert!(
            host.handle_settings_command("network-set-autoconnect", &args(&["uuid-1", "maybe"]))
                .is_err()
        );
        assert!(
            host.handle_settings_command("network-set-autoconnect", &args(&["uuid-1", "true"]))
                .is_err()
        );
        assert!(
            host.handle_settings_command("network-vpn-toggle", &args(&["wg-1", "nope"]))
                .is_err()
        );
        assert!(
            host.handle_settings_command("network-vpn-toggle", &args(&["wg-1", "true"]))
                .is_err()
        );

        // 2. Bluetooth status + discoverable optimistic mutation + validation.
        let bt_status = host
            .handle_settings_command("bluetooth-status", &[])
            .expect("bluetooth-status");
        assert_eq!(bt_status["adapters"][0]["discoverable"], false);

        let bt_disc = host
            .handle_settings_command("bluetooth-set-discoverable", &args(&["true"]))
            .expect("bluetooth-set-discoverable offline optimistic");
        assert_eq!(
            bt_disc,
            serde_json::json!({ "ok": true, "discoverable": true })
        );
        assert!(
            hub.bluetooth()
                .snapshot()
                .default_adapter()
                .expect("adapter")
                .discoverable
        );

        assert!(
            host.handle_settings_command("bluetooth-set-powered", &args(&["bad"]))
                .is_err()
        );
        assert!(
            host.handle_settings_command("bluetooth-set-powered", &args(&["false"]))
                .is_err()
        );
        assert!(
            host.handle_settings_command("bluetooth-set-discovery", &args(&["true"]))
                .is_err()
        );
        assert!(
            host.handle_settings_command("bluetooth-connect", &args(&["invalid-mac"]))
                .is_err()
        );
        assert!(
            host.handle_settings_command("bluetooth-connect", &args(&["AA:BB:CC:DD:EE:FF"]))
                .is_err()
        );
        assert!(
            host.handle_settings_command("bluetooth-disconnect", &args(&["AA:BB:CC:DD:EE:FF"]))
                .is_err()
        );
        assert!(
            host.handle_settings_command("bluetooth-pair", &args(&["AA:BB:CC:DD:EE:FF"]))
                .is_err()
        );
        assert!(
            host.handle_settings_command(
                "bluetooth-trust",
                &args(&["AA:BB:CC:DD:EE:FF", "notbool"])
            )
            .is_err()
        );
        assert!(
            host.handle_settings_command("bluetooth-trust", &args(&["AA:BB:CC:DD:EE:FF", "true"]))
                .is_err()
        );
        assert!(
            host.handle_settings_command("bluetooth-remove", &args(&["AA:BB:CC:DD:EE:FF"]))
                .is_err()
        );

        // 3. Audio status + offline optimistic mutations + arg validation.
        let audio_status = host
            .handle_settings_command("audio-status", &[])
            .expect("audio-status");
        assert_eq!(audio_status["default_sink_id"], 42);
        assert_eq!(audio_status["mic_peak"]["active"], true);

        host.handle_settings_command("audio-set-default-sink", &args(&["43"]))
            .expect("set default sink");
        assert_eq!(hub.pipewire().snapshot().default_sink_id, Some(43));

        host.handle_settings_command("audio-set-default-source", &args(&["52"]))
            .expect("set default source");
        assert_eq!(hub.pipewire().snapshot().default_source_id, Some(52));

        host.handle_settings_command("audio-set-volume", &args(&["43", "0.85"]))
            .expect("set volume");
        assert_eq!(
            hub.pipewire()
                .snapshot()
                .sinks
                .iter()
                .find(|s| s.id == 43)
                .expect("sink 43")
                .volume_pct,
            85
        );

        host.handle_settings_command("audio-set-muted", &args(&["43", "true"]))
            .expect("set muted");
        assert!(
            hub.pipewire()
                .snapshot()
                .sinks
                .iter()
                .find(|s| s.id == 43)
                .expect("sink 43")
                .muted
        );

        host.handle_settings_command("audio-set-stream-volume", &args(&["61", "0.4"]))
            .expect("set stream volume");
        host.handle_settings_command("audio-set-stream-muted", &args(&["61", "true"]))
            .expect("set stream muted");
        let stream61 = hub
            .pipewire()
            .snapshot()
            .streams
            .into_iter()
            .find(|s| s.id == 61)
            .expect("stream 61");
        assert_eq!(stream61.volume_pct, 40);
        assert!(stream61.muted);

        let test_snd = host
            .handle_settings_command("audio-test-sound", &[])
            .expect("audio-test-sound offline");
        assert_eq!(test_snd, serde_json::json!({ "ok": true, "played": false }));

        // Reject NaN / Inf / negative / >1.5 audio volumes and non-numeric IDs.
        for bad in ["NaN", "inf", "-0.1", "1.6", "abc"] {
            assert!(
                host.handle_settings_command("audio-set-volume", &args(&["42", bad]))
                    .is_err(),
                "volume `{bad}` must be rejected"
            );
        }
        assert!(
            host.handle_settings_command("audio-set-default-sink", &args(&["not-u32"]))
                .is_err()
        );

        // 4. Power & Idle status, profile, charge limit, stay-awake + validation.
        let pstat = host
            .handle_settings_command("power-status", &[])
            .expect("power-status");
        assert_eq!(pstat["charge_limit_supported"], true);
        assert_eq!(pstat["charge_limit_pct"], 80);
        assert_eq!(pstat["stay_awake"], false);
        assert!(pstat["idle_monitor"].is_object());

        host.handle_settings_command("power-set-profile", &args(&["performance"]))
            .expect("power-set-profile");
        assert_eq!(
            hub.power().snapshot().power_profiles.active_profile,
            "performance"
        );
        assert!(
            host.handle_settings_command("power-set-profile", &args(&["unknown-profile"]))
                .is_err()
        );

        let cl_resp = host
            .handle_settings_command("power-set-charge-limit", &args(&["true", "85"]))
            .expect("power-set-charge-limit");
        assert_eq!(cl_resp["charge_limit"]["percent"], 85);
        assert_eq!(
            std::fs::read_to_string(bat_dir.join("charge_control_end_threshold"))
                .expect("read threshold")
                .trim(),
            "85"
        );
        assert!(
            host.handle_settings_command("power-set-charge-limit", &args(&["true", "30"]))
                .is_err()
        );
        assert!(
            host.handle_settings_command("power-set-charge-limit", &args(&["true", "99"]))
                .is_err()
        );

        let stay = host
            .handle_settings_command("power-set-stay-awake", &args(&["true"]))
            .expect("power-set-stay-awake");
        assert_eq!(stay, serde_json::json!({ "ok": true, "stay_awake": true }));
        assert!(hub.idle().snapshot().stay_awake);

        // 5. Helper parsers for nmcli saved profiles, resolv.conf DNS, and sysfs MAC.
        let parsed = parse_nmcli_saved_profiles(
            "uuid-1:Home\\:5G:802-11-wireless:yes\nuuid-2:lo:loopback:yes\nuuid-3:Work VPN:wireguard:no\n",
        );
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0]["name"], "Home:5G");
        assert_eq!(parsed[0]["autoconnect"], true);
        assert_eq!(parsed[1]["kind"], "wireguard");
        assert_eq!(parsed[1]["autoconnect"], false);

        let resolv = tmp.path().join("resolv.conf");
        std::fs::write(
            &resolv,
            "# comment\nnameserver 1.1.1.1\nnameserver 9.9.9.9\nnameserver 1.1.1.1\n",
        )
        .expect("write resolv.conf");
        assert_eq!(
            read_resolv_conf_dns(&resolv),
            vec!["1.1.1.1".to_owned(), "9.9.9.9".to_owned()]
        );

        let net_iface = tmp.path().join("sys_net/wlan0");
        std::fs::create_dir_all(&net_iface).expect("mkdir sys_net");
        std::fs::write(net_iface.join("address"), "dc:a6:32:10:22:33\n").expect("write mac");
        assert_eq!(
            read_iface_mac_address(&tmp.path().join("sys_net"), "wlan0").as_deref(),
            Some("DC:A6:32:10:22:33")
        );
        assert_eq!(
            read_iface_mac_address(&tmp.path().join("sys_net"), "../etc"),
            None
        );
    }

    #[test]
    fn activity_snapshot_builds_from_pipewire_media_and_tray_and_deduplicates_syncs() {
        use kylver_services::{
            MprisPlayer, PipeWireNode, PipeWireSnapshot, TrayItem, TraySnapshot, TrayStatus,
        };

        let tmp = tempfile::tempdir().expect("tempdir");
        let hub = ServiceHub::offline();
        let (mut host, records) = new_test_host_with_hub(
            hub.clone(),
            DisplayCutouts::empty(),
            tmp.path().join("stay-awake"),
        );

        // Initial connect push always sends once (even when empty).
        host.sync_activity_snapshot_if_changed(true);
        assert_eq!(
            records.lock().expect("lock").activity_snapshots.len(),
            1,
            "initial sync_activity_snapshot must be pushed on connect"
        );
        let initial: ActivitySnapshot =
            serde_json::from_str(&records.lock().expect("lock").activity_snapshots[0])
                .expect("valid JSON");
        assert_eq!(initial, ActivitySnapshot::default());

        // Redundant non-forced check with unchanged data emits nothing.
        host.sync_activity_snapshot_if_changed(false);
        assert_eq!(records.lock().expect("lock").activity_snapshots.len(), 1);

        // Populate PipeWire (running audio + running video + idle audio), MPRIS (Playing + Paused),
        // and SNI tray item.
        hub.pipewire().set_snapshot(PipeWireSnapshot {
            available: true,
            nodes: vec![
                PipeWireNode {
                    id: 1,
                    name: "pw-audio".to_owned(),
                    description: "Audio".to_owned(),
                    media_class: "Stream/Output/Audio".to_owned(),
                    app_name: Some("Firefox".to_owned()),
                    sec_pid: Some(1111),
                    state: "running".to_owned(),
                    is_active_playback: true,
                    is_active_audio_capture: false,
                    is_active_video_stream: false,
                    is_recording_mic: false,
                },
                PipeWireNode {
                    id: 2,
                    name: "pw-video".to_owned(),
                    description: "Camera".to_owned(),
                    media_class: "Stream/Input/Video".to_owned(),
                    app_name: Some("OBS".to_owned()),
                    sec_pid: Some(2222),
                    state: "running".to_owned(),
                    is_active_playback: false,
                    is_active_audio_capture: false,
                    is_active_video_stream: true,
                    is_recording_mic: false,
                },
                PipeWireNode {
                    id: 3,
                    name: "pw-idle".to_owned(),
                    description: "Idle".to_owned(),
                    media_class: "Stream/Output/Audio".to_owned(),
                    app_name: Some("IdleApp".to_owned()),
                    sec_pid: Some(9999),
                    state: "idle".to_owned(),
                    is_active_playback: false,
                    is_active_audio_capture: false,
                    is_active_video_stream: false,
                    is_recording_mic: false,
                },
            ],
            ..PipeWireSnapshot::default()
        });
        let _ = hub.media().set_players(
            vec![
                MprisPlayer {
                    bus_name: "org.mpris.MediaPlayer2.spotify".to_owned(),
                    key: "spotify".to_owned(),
                    identity: "Spotify".to_owned(),
                    desktop_entry: Some("com.spotify.Client".to_owned()),
                    owner_pid: Some(3333),
                    playback_status: PlaybackStatus::Playing,
                    title: "Track".to_owned(),
                    artist: "Artist".to_owned(),
                    album: String::new(),
                    art_url: None,
                    track_id: None,
                    length_us: None,
                    position_us: None,
                    position_updated_at_ms: None,
                    can_play: true,
                    can_pause: true,
                    can_go_next: true,
                    can_go_previous: true,
                    can_seek: false,
                    can_control: true,
                    is_proxy: false,
                    has_active_audio_stream: false,
                },
                MprisPlayer {
                    bus_name: "org.mpris.MediaPlayer2.vlc".to_owned(),
                    key: "vlc".to_owned(),
                    identity: "VLC".to_owned(),
                    desktop_entry: Some("vlc".to_owned()),
                    owner_pid: Some(4444),
                    playback_status: PlaybackStatus::Paused,
                    title: "Paused".to_owned(),
                    artist: String::new(),
                    album: String::new(),
                    art_url: None,
                    track_id: None,
                    length_us: None,
                    position_us: None,
                    position_updated_at_ms: None,
                    can_play: true,
                    can_pause: true,
                    can_go_next: false,
                    can_go_previous: false,
                    can_seek: false,
                    can_control: true,
                    is_proxy: false,
                    has_active_audio_stream: false,
                },
            ],
            true,
        );
        hub.tray().set_snapshot(TraySnapshot {
            available: true,
            watcher_hosted: true,
            items: vec![TrayItem {
                service_key: ":1.55/StatusNotifierItem".to_owned(),
                bus_name: ":1.55".to_owned(),
                owner_pid: Some(5555),
                object_path: "/StatusNotifierItem".to_owned(),
                id: "discord".to_owned(),
                title: "Discord".to_owned(),
                status: TrayStatus::Active,
                icon_name: None,
                icon_theme_path: None,
                icon_path: None,
                is_symbolic: false,
                pixmap: None,
                tooltip_title: None,
                tooltip_description: None,
                item_is_menu: false,
                menu_path: None,
            }],
        });
        hub.sync_service_snapshots();

        host.apply_service_snapshot(Arc::new(hub.snapshot()));
        assert_eq!(records.lock().expect("lock").activity_snapshots.len(), 2);
        let latest: ActivitySnapshot =
            serde_json::from_str(&records.lock().expect("lock").activity_snapshots[1])
                .expect("valid JSON");
        assert_eq!(latest.active_media_pids, vec![1111, 2222, 3333]);
        assert!(
            latest
                .active_media_app_names
                .contains(&"firefox".to_owned())
        );
        assert!(latest.active_media_app_names.contains(&"obs".to_owned()));
        assert!(
            latest
                .active_media_app_names
                .contains(&"com.spotify.client".to_owned())
        );
        assert!(
            latest
                .active_media_app_names
                .contains(&"spotify".to_owned())
        );
        assert!(!latest.active_media_app_names.contains(&"vlc".to_owned()));
        assert!(
            !latest
                .active_media_app_names
                .contains(&"idleapp".to_owned())
        );
        // Both Playing AND Paused MPRIS players + SNI tray owners are in dbus_service_pids.
        assert_eq!(latest.dbus_service_pids, vec![3333, 4444, 5555]);

        // Re-applying same snapshot does not emit a duplicate message.
        host.apply_service_snapshot(Arc::new(hub.snapshot()));
        assert_eq!(records.lock().expect("lock").activity_snapshots.len(), 2);
    }

    #[test]
    fn initial_activity_snapshot_waits_until_pipewire_media_and_tray_are_ready() {
        use kylver_services::{PipeWireSnapshot, TraySnapshot};

        let tmp = tempfile::tempdir().expect("tempdir");
        let hub = ServiceHub::offline();
        let (mut host, records) = new_test_host_with_hub(
            hub.clone(),
            DisplayCutouts::empty(),
            tmp.path().join("stay-awake"),
        );

        // Verify real startup readiness calculation against `SliceRevisions::initial()` (revs = 1):
        // live session services must start `(false, false, false)` until discovery reports.
        let (pw_ready, media_ready, tray_ready) =
            initial_activity_service_readiness(true, &hub.snapshot(), SliceRevisions::initial());
        assert!(
            !pw_ready && !media_ready && !tray_ready,
            "initial SliceRevisions (1) must NOT mark live services ready before discovery"
        );
        // Offline / non-live hubs are immediately ready.
        assert_eq!(
            initial_activity_service_readiness(false, &hub.snapshot(), SliceRevisions::initial()),
            (true, true, true)
        );

        host.activity_pipewire_ready = pw_ready;
        host.activity_media_ready = media_ready;
        host.activity_tray_ready = tray_ready;

        // Initial connect must NOT push a premature empty snapshot before services report!
        host.sync_activity_snapshot_if_changed(true);
        assert!(
            records.lock().expect("lock").activity_snapshots.is_empty(),
            "must hold initial sync_activity_snapshot until PipeWire, Media, and Tray are ready"
        );

        // 1. PipeWire reports -> still waiting on Media and Tray.
        hub.pipewire().set_snapshot(PipeWireSnapshot {
            available: true,
            ..PipeWireSnapshot::default()
        });
        hub.sync_service_snapshots();
        host.apply_service_snapshot(Arc::new(hub.snapshot()));
        assert!(records.lock().expect("lock").activity_snapshots.is_empty());

        // 2. Media reports -> still waiting on Tray.
        let _ = hub.media().set_players(Vec::new(), true);
        hub.sync_service_snapshots();
        host.apply_service_snapshot(Arc::new(hub.snapshot()));
        assert!(records.lock().expect("lock").activity_snapshots.is_empty());

        // 3. Tray reports -> all three ready; initial ActivitySnapshot is pushed!
        hub.tray().set_snapshot(TraySnapshot {
            available: true,
            watcher_hosted: true,
            items: Vec::new(),
        });
        hub.sync_service_snapshots();
        host.apply_service_snapshot(Arc::new(hub.snapshot()));
        assert_eq!(
            records.lock().expect("lock").activity_snapshots.len(),
            1,
            "once PipeWire, Media, and Tray have all reported, initial ActivitySnapshot must push"
        );
    }

    #[test]
    fn app_catalog_builds_from_launcher_deduplicates_syncs_and_dispatches_launch_desktop_app() {
        use kylver_services::launcher::{AppBadge, DesktopApp, PinStore, build_kylver_menu_tree};

        let tmp = tempfile::tempdir().expect("tempdir");
        let hub = ServiceHub::offline();
        let (mut host, records) = new_test_host_with_hub(
            hub.clone(),
            DisplayCutouts::empty(),
            tmp.path().join("stay-awake"),
        );

        let firefox = DesktopApp {
            id: "apps.org.mozilla.firefox".to_owned(),
            desktop_id: "org.mozilla.firefox".to_owned(),
            name: "Firefox".to_owned(),
            generic_name: "Web Browser".to_owned(),
            comment: "Browse the web".to_owned(),
            exec: "/usr/bin/firefox --new-window".to_owned(),
            raw_exec: "/usr/bin/firefox --new-window %u".to_owned(),
            icon_name: "firefox".to_owned(),
            icon_path: Some(PathBuf::from(
                "/usr/share/icons/hicolor/128x128/apps/firefox.png",
            )),
            keywords: vec!["internet".to_owned(), "browser".to_owned()],
            categories: vec!["Network".to_owned()],
            terminal: false,
            startup_wm_class: Some("firefox".to_owned()),
            badge: AppBadge::None,
            desktop_file: PathBuf::from("/usr/share/applications/org.mozilla.firefox.desktop"),
        };
        let htop = DesktopApp {
            id: "apps.htop".to_owned(),
            desktop_id: "htop".to_owned(),
            name: "htop".to_owned(),
            generic_name: "Process Viewer".to_owned(),
            comment: "Show System Processes".to_owned(),
            exec: "htop".to_owned(),
            raw_exec: "htop".to_owned(),
            icon_name: "htop".to_owned(),
            icon_path: None,
            keywords: vec!["system".to_owned(), "monitor".to_owned()],
            categories: vec!["System".to_owned()],
            terminal: true,
            startup_wm_class: None,
            badge: AppBadge::Tui,
            desktop_file: PathBuf::from("/usr/share/applications/htop.desktop"),
        };

        let mut snap = (*host.latest_snapshot).clone();
        snap.launcher.apps = vec![firefox.clone(), htop.clone()];
        snap.launcher.pins = PinStore::from_ids(vec!["apps.org.mozilla.firefox".to_owned()]);
        snap.launcher.menu_tree = build_kylver_menu_tree::<&str>(&snap.launcher.apps, &[]);
        snap.slices.launcher = snap.slices.launcher.wrapping_add(1);
        host.apply_service_snapshot(Arc::new(snap.clone()));

        // First launcher update pushes synced catalog over sync_app_catalog_fd.
        assert_eq!(records.lock().expect("lock").app_catalogs.len(), 1);
        let parsed: Vec<AppCatalogWireEntry> =
            serde_json::from_str(&records.lock().expect("lock").app_catalogs[0])
                .expect("valid catalog JSON");
        assert_eq!(parsed.len(), 2);
        // Sorted deterministically by desktop_id: htop then org.mozilla.firefox.
        assert_eq!(parsed[0].desktop_id, "htop");
        assert!(!parsed[0].pinned);
        assert_eq!(parsed[0].exec_basename, "htop");
        assert_eq!(parsed[0].exec_argv, vec!["htop"]);

        assert_eq!(parsed[1].desktop_id, "org.mozilla.firefox");
        assert_eq!(parsed[1].name, "Firefox");
        assert_eq!(parsed[1].generic_name, "Web Browser");
        assert_eq!(parsed[1].app_id, "firefox");
        assert_eq!(parsed[1].exec_basename, "firefox");
        assert_eq!(
            parsed[1].exec_argv,
            vec!["/usr/bin/firefox", "--new-window"]
        );
        assert_eq!(
            parsed[1].icon_path.as_deref(),
            Some("/usr/share/icons/hicolor/128x128/apps/firefox.png")
        );
        assert!(parsed[1].pinned);

        // Unchanged catalog on a subsequent Launcher slice bump is deduplicated (not resent).
        let mut same_snap = snap.clone();
        same_snap.slices.launcher = same_snap.slices.launcher.wrapping_add(1);
        host.apply_service_snapshot(Arc::new(same_snap));
        assert_eq!(
            records.lock().expect("lock").app_catalogs.len(),
            1,
            "unchanged app catalog must not be resent"
        );

        // Mutating pins changes catalog -> resent once.
        let mut updated_snap = snap.clone();
        updated_snap.launcher.pins = PinStore::from_ids(vec![
            "apps.org.mozilla.firefox".to_owned(),
            "apps.htop".to_owned(),
        ]);
        updated_snap.slices.launcher = updated_snap.slices.launcher.wrapping_add(2);
        host.apply_service_snapshot(Arc::new(updated_snap));
        assert_eq!(records.lock().expect("lock").app_catalogs.len(), 2);

        // Verify systemd-run --user --scope command builder and direct fallback builder.
        let scoped = build_scoped_desktop_app_command(
            "org.mozilla.firefox",
            "/usr/bin/firefox",
            &["--new-window".to_owned()],
            false,
            Some("wayland-1"),
            Some(":0"),
            true,
        )
        .expect("build scoped command");
        assert_eq!(scoped.get_program(), "systemd-run");
        let scoped_args: Vec<String> = scoped
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(scoped_args.contains(&"--user".to_owned()));
        assert!(scoped_args.contains(&"--scope".to_owned()));
        assert!(
            scoped_args
                .iter()
                .any(|a| a.starts_with("--unit=app-kylver-org.mozilla.firefox-")
                    && a.ends_with(".scope"))
        );
        assert!(scoped_args.ends_with(&[
            "--".to_owned(),
            "/usr/bin/firefox".to_owned(),
            "--new-window".to_owned()
        ]));

        let direct = build_scoped_desktop_app_command(
            "org.mozilla.firefox",
            "/usr/bin/firefox",
            &["--new-window".to_owned()],
            false,
            Some("wayland-1"),
            None,
            false,
        )
        .expect("build direct fallback command");
        assert_eq!(direct.get_program(), "/usr/bin/firefox");

        // WaylandEvent::LaunchDesktopApp resolves and dispatches the matching desktop app cleanly.
        let launched = Arc::new(Mutex::new(Vec::new()));
        host.launched_desktop_apps = Some(Arc::clone(&launched));
        host.wayland.push_event(WaylandEvent::LaunchDesktopApp {
            desktop_id: "org.mozilla.firefox".to_owned(),
            target_workspace: 3,
        });
        host.wayland.push_event(WaylandEvent::LaunchDesktopApp {
            desktop_id: "htop".to_owned(),
            target_workspace: 2,
        });
        host.wayland.push_event(WaylandEvent::LaunchDesktopApp {
            desktop_id: "nonexistent.app".to_owned(),
            target_workspace: 1,
        });
        host.process_wayland_events();

        let launched_guard = launched.lock().expect("lock");
        assert_eq!(launched_guard.len(), 2);
        assert_eq!(
            launched_guard[0],
            (
                "org.mozilla.firefox".to_owned(),
                3,
                "/usr/bin/firefox".to_owned(),
                vec!["--new-window".to_owned()],
                false,
            )
        );
        assert_eq!(
            launched_guard[1],
            ("htop".to_owned(), 2, "htop".to_owned(), Vec::new(), true)
        );
    }

    #[test]
    fn shell_command_sync_handles_list_status_tone_preview_and_invalid_inherit() {
        use kylver_protocol::ipc::{
            SyncPreviewReport, SyncRunReport, SyncStatusSnapshot, SyncTargetRunOutcome,
            SyncTargetState, SyncToneOverride,
        };
        use kylver_services::ServicePaths;
        use kylver_tokens::ThemeTone;

        let tmp = tempfile::TempDir::new().expect("create tempdir");
        let paths = ServicePaths::in_dir(tmp.path());

        // Create a real hermetically isolated sync plugin under `config/kylver/sync/kylver.test-app/`.
        let plugin_dir = tmp.path().join("config/kylver/sync/kylver.test-app");
        std::fs::create_dir_all(&plugin_dir).expect("mkdir plugin");
        std::fs::write(
            plugin_dir.join("manifest.toml"),
            r#"
id = "kylver.test-app"
name = "Test App"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "terminal"
description = "Hermetic test sync target"
default_mode = "always"

[detect]
binaries = []
paths = []

[permissions]
writes = ["$XDG_CONFIG_HOME/test-app/theme.conf"]
reads = []
gsettings_schemas = []
signals = []
commands = []
"#,
        )
        .expect("write manifest.toml");
        std::fs::write(
            plugin_dir.join("sync.luau"),
            r#"
--!strict
local Sync = {}
function Sync.reduce(ctx: SyncContext): SyncPlan
	return {
		ops = {
			{
				kind = "write",
				path = "$XDG_CONFIG_HOME/test-app/theme.conf",
				content = "tone=" .. ctx.theme.tone .. "\nbg=" .. ctx.theme.surface.base .. "\n",
			},
		},
	}
end
return Sync
"#,
        )
        .expect("write sync.luau");

        let hub = ServiceHub::with_paths(paths);
        let (mut runtime, records) =
            new_test_host_with_hub(hub, DisplayCutouts::empty(), tmp.path().join("stay-awake"));

        let send_sync = |rt: &mut HostRuntime<MockHostTransport>,
                         recs: &Arc<Mutex<MockRecords>>,
                         seq: u32,
                         cmd: &SyncCommand|
         -> (bool, String) {
            let args_json = serde_json::to_string(cmd).expect("serialize SyncCommand");
            rt.wayland.push_event(WaylandEvent::ShellCommand {
                seq,
                target: SYNC_SHELL_COMMAND_TARGET.to_owned(),
                action: SYNC_SHELL_COMMAND_ACTION.to_owned(),
                args_json,
            });
            rt.process_wayland_events();
            let rec = recs.lock().expect("records lock");
            let last = rec.shell_replies.last().expect("expected shell_reply");
            assert_eq!(last.0, seq);
            (last.1, last.2.clone())
        };

        // 1. List discovers our plugin with default tone and never-run status.
        let (ok, payload) = send_sync(&mut runtime, &records, 1, &SyncCommand::List);
        assert!(ok, "List must succeed: {payload}");
        let list_snap: SyncStatusSnapshot =
            serde_json::from_str(&payload).expect("decode SyncStatusSnapshot");
        assert_eq!(list_snap.global_tone, ThemeTone::Default);
        assert_eq!(list_snap.targets.len(), 1);
        assert_eq!(list_snap.targets[0].id, "kylver.test-app");
        assert!(list_snap.targets[0].active);

        // 2. Preview produces unified diff with ZERO disk writes.
        let target_file = tmp.path().join("config/test-app/theme.conf");
        assert!(!target_file.exists());
        let (ok, payload) = send_sync(
            &mut runtime,
            &records,
            2,
            &SyncCommand::Preview {
                target: Some("kylver.test-app".to_owned()),
            },
        );
        assert!(ok, "Preview must succeed: {payload}");
        let preview: SyncPreviewReport =
            serde_json::from_str(&payload).expect("decode SyncPreviewReport");
        assert_eq!(preview.targets.len(), 1);
        assert_eq!(preview.targets[0].files.len(), 1);
        assert!(preview.targets[0].files[0].changed);
        assert!(
            preview.targets[0].files[0]
                .unified_diff
                .contains("+tone=default")
        );
        assert!(!target_file.exists(), "Preview must not write to disk");

        // 3. Global SetTone(Darker) updates global tone and reconciles the active target.
        let (ok, payload) = send_sync(
            &mut runtime,
            &records,
            3,
            &SyncCommand::SetTone {
                target: None,
                tone: SyncToneOverride::Darker,
            },
        );
        assert!(ok, "SetTone(Darker) must succeed: {payload}");
        let run_report: SyncRunReport =
            serde_json::from_str(&payload).expect("decode SyncRunReport");
        assert_eq!(run_report.targets.len(), 1);
        assert_eq!(run_report.targets[0].status, SyncTargetState::Ok);
        assert_eq!(run_report.targets[0].files_written, 1);
        let written = std::fs::read_to_string(&target_file).expect("read synced file");
        assert!(written.contains("tone=darker"));

        // 4. Status reflects updated global tone and synced target status.
        let (ok, payload) = send_sync(&mut runtime, &records, 4, &SyncCommand::Status);
        assert!(ok, "Status must succeed: {payload}");
        let status_snap: SyncStatusSnapshot =
            serde_json::from_str(&payload).expect("decode SyncStatusSnapshot");
        assert_eq!(status_snap.global_tone, ThemeTone::Darker);
        assert_eq!(status_snap.targets[0].effective_tone, ThemeTone::Darker);
        assert_eq!(status_snap.targets[0].status, SyncTargetState::Ok);

        // 5. Invalid global SetTone(Inherit) returns ok=false with a clear error message.
        let (ok, payload) = send_sync(
            &mut runtime,
            &records,
            5,
            &SyncCommand::SetTone {
                target: None,
                tone: SyncToneOverride::Inherit,
            },
        );
        assert!(!ok, "global SetTone(Inherit) must fail");
        let err_val: serde_json::Value = serde_json::from_str(&payload).expect("decode error JSON");
        assert!(
            err_val["error"]
                .as_str()
                .is_some_and(|msg| msg.contains("inherit")),
            "expected inherit diagnostic, got {err_val}"
        );

        // 6. Revert cleanly removes the Kylver-created file and returns SyncTargetRunOutcome.
        let (ok, payload) = send_sync(
            &mut runtime,
            &records,
            6,
            &SyncCommand::Revert {
                target: "kylver.test-app".to_owned(),
            },
        );
        assert!(ok, "Revert must succeed: {payload}");
        let revert: SyncTargetRunOutcome =
            serde_json::from_str(&payload).expect("decode SyncTargetRunOutcome");
        assert_eq!(revert.target_id, "kylver.test-app");
        assert_eq!(revert.status, SyncTargetState::Ok);
        assert_eq!(revert.files_written, 1);
        assert!(
            !target_file.exists(),
            "Revert must remove Kylver-created file"
        );
    }

    #[test]
    fn shell_command_sync_offloads_to_blocking_pool_and_replies_on_calloop_thread() {
        use kylver_protocol::ipc::{SyncStatusSnapshot, SyncToneOverride};
        use kylver_tokens::ThemeTone;

        let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
        let (reply_tx, reply_rx): (Sender<DeferredShellReply>, Channel<DeferredShellReply>) =
            channel::channel();
        runtime.sync_reply_tx = Some(reply_tx);

        let mut event_loop: EventLoop<'_, HostRuntime<MockHostTransport>> =
            EventLoop::try_new().expect("create calloop EventLoop");
        let calloop_thread = std::thread::current().id();
        let reply_thread: Arc<Mutex<Option<std::thread::ThreadId>>> = Arc::new(Mutex::new(None));
        let reply_thread_cb = Arc::clone(&reply_thread);
        event_loop
            .handle()
            .insert_source(
                reply_rx,
                move |event, _, rt: &mut HostRuntime<MockHostTransport>| {
                    if let ChannelEvent::Msg(reply) = event {
                        *reply_thread_cb.lock().expect("reply_thread lock") =
                            Some(std::thread::current().id());
                        rt.wayland.shell_reply(reply.seq, reply.ok, &reply.payload);
                    }
                },
            )
            .expect("insert sync_reply_rx source");

        // 1. Valid command is offloaded to the blocking pool and does NOT send an immediate inline
        //    reply on the calling turn.
        runtime.wayland.push_event(WaylandEvent::ShellCommand {
            seq: 77,
            target: SYNC_SHELL_COMMAND_TARGET.to_owned(),
            action: SYNC_SHELL_COMMAND_ACTION.to_owned(),
            args_json: serde_json::to_string(&SyncCommand::Status).expect("encode Status"),
        });
        runtime.process_wayland_events();
        assert!(
            records
                .lock()
                .expect("records lock")
                .shell_replies
                .is_empty(),
            "offloaded sync command must not block or emit inline reply before calloop dispatch"
        );

        // Drive calloop until the background blocking worker delivers the DeferredShellReply.
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            event_loop
                .dispatch(Some(Duration::from_millis(50)), &mut runtime)
                .expect("dispatch calloop");
            if !records
                .lock()
                .expect("records lock")
                .shell_replies
                .is_empty()
            {
                break;
            }
        }

        assert_eq!(
            *reply_thread.lock().expect("reply_thread lock"),
            Some(calloop_thread),
            "deferred shell_reply must be emitted on the calloop thread"
        );
        {
            let rec = records.lock().expect("records lock");
            assert_eq!(rec.shell_replies.len(), 1);
            assert_eq!(rec.shell_replies[0].0, 77);
            assert!(rec.shell_replies[0].1);
            let snap: SyncStatusSnapshot =
                serde_json::from_str(&rec.shell_replies[0].2).expect("decode SyncStatusSnapshot");
            assert_eq!(snap.global_tone, ThemeTone::Default);
        }

        // 2. Invalid command fails fast on validation without needing a blocking worker round-trip.
        runtime.wayland.push_event(WaylandEvent::ShellCommand {
            seq: 78,
            target: SYNC_SHELL_COMMAND_TARGET.to_owned(),
            action: SYNC_SHELL_COMMAND_ACTION.to_owned(),
            args_json: serde_json::to_string(&SyncCommand::SetTone {
                target: None,
                tone: SyncToneOverride::Inherit,
            })
            .expect("encode invalid SetTone"),
        });
        runtime.process_wayland_events();
        {
            let rec = records.lock().expect("records lock");
            let last = rec
                .shell_replies
                .last()
                .expect("fast validation error reply");
            assert_eq!(last.0, 78);
            assert!(!last.1);
            assert!(last.2.contains("inherit"));
        }
    }

    #[test]
    fn host_monitors_brightness_and_dpms_wake_refresh_stale_ddc_on_demand() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let drm_dir = tmp.path().join("drm");
        let bl_dir = tmp.path().join("backlight");
        std::fs::create_dir_all(drm_dir.join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");
        std::fs::create_dir_all(&bl_dir).expect("mkdir backlight");

        let transport = Arc::new(kylver_services::InMemoryDdcTransport::new().with_bus(7, 65));
        let ttl = Duration::from_millis(45);
        let monitors = kylver_services::MonitorBrightnessService::with_deps(
            drm_dir,
            bl_dir,
            transport.clone(),
            ttl,
            Duration::from_millis(40),
            Duration::from_millis(15),
            None,
        );
        let hub = ServiceHub::offline_with_monitors(monitors);
        let (mut host, _records) = new_test_host_with_hub(
            hub.clone(),
            DisplayCutouts::empty(),
            tmp.path().join("stay-awake"),
        );

        hub.update_compositor_snapshot(kylver_protocol::ipc::CompositorSnapshot {
            outputs: vec![kylver_protocol::ipc::OutputSummary {
                name: "DP-1".to_owned(),
                width: 2560,
                height: 1440,
                internal: false,
                focused: true,
                ..kylver_protocol::ipc::OutputSummary::default()
            }],
            ..kylver_protocol::ipc::CompositorSnapshot::default()
        });
        let init_deadline = Instant::now() + Duration::from_secs(2);
        while hub
            .snapshot()
            .brightness_by_connector
            .get("DP-1")
            .is_none_or(|b| !b.available || b.percent != 65)
            && Instant::now() < init_deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(transport.get_calls(), vec![7]);

        // Idle across 3x TTL: zero background reads.
        std::thread::sleep(ttl * 3);
        assert_eq!(transport.get_calls(), vec![7]);

        // Opening Settings -> Displays (`monitors-brightness`) lazily refreshes stale DP-1.
        transport.set_bus_value(7, 38);
        let _ = host
            .handle_settings_command("monitors-brightness", &[])
            .expect("monitors-brightness");
        let settings_deadline = Instant::now() + Duration::from_secs(2);
        while hub
            .snapshot()
            .brightness_by_connector
            .get("DP-1")
            .map(|b| b.percent)
            != Some(38)
            && Instant::now() < settings_deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(transport.get_calls(), vec![7, 7]);

        // Immediate repeat query within TTL produces no extra read.
        let second = host
            .handle_settings_command("monitors-brightness", &[])
            .expect("fresh monitors-brightness");
        assert_eq!(second["DP-1"]["percent"], 38);
        std::thread::sleep(Duration::from_millis(15));
        assert_eq!(transport.get_calls(), vec![7, 7]);

        // DPMS off invalidates cache without reading; DPMS wake refreshes even before TTL elapses.
        host.wayland.push_event(WaylandEvent::DpmsChanged {
            output_name: "DP-1".to_owned(),
            powered: false,
        });
        host.process_wayland_events();
        assert_eq!(transport.get_calls(), vec![7, 7]);

        transport.set_bus_value(7, 91);
        host.wayland.push_event(WaylandEvent::DpmsChanged {
            output_name: "DP-1".to_owned(),
            powered: true,
        });
        host.process_wayland_events();
        let wake_deadline = Instant::now() + Duration::from_secs(2);
        while hub
            .snapshot()
            .brightness_by_connector
            .get("DP-1")
            .map(|b| b.percent)
            != Some(91)
            && Instant::now() < wake_deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(transport.get_calls(), vec![7, 7, 7]);

        hub.stop();
    }

    #[test]
    fn capture_overlay_preserves_open_start_menu_bar_popup_and_modal() {
        use crate::overlay_host::{PopoutKind, PopupCardSpec};
        type RecordedCommands = Arc<Mutex<Vec<(String, Vec<String>)>>>;

        let (mut runtime, records) = new_test_host(DisplayCutouts::empty());

        let launcher_commands: RecordedCommands = Arc::new(Mutex::new(Vec::new()));
        let launcher_cmds_cb = Arc::clone(&launcher_commands);
        let launcher_driver = RunePanelComponent::new(
            SurfaceSpec::launcher(DEFAULT_LAUNCHER_PANEL_ID),
            MockPanelState::default(),
            mock_panel_view,
        )
        .expect("launcher driver")
        .with_on_command(move |_state, action, args, _disp| {
            launcher_cmds_cb
                .lock()
                .expect("launcher_commands lock")
                .push((action.to_owned(), args.to_vec()));
            Ok(serde_json::json!({ "ok": true }))
        });
        runtime
            .mount_panel(Box::new(launcher_driver), None)
            .expect("mount launcher");

        let popup_spec = SurfaceSpec {
            panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
            role: PanelRole::Panel,
            layer: SurfaceLayer::Top,
            placement: crate::surface::SurfacePlacement::FullScreen,
            exclusive_zone: None,
            keyboard_mode: KeyboardMode::OnDemand,
            initially_visible: false,
            glass_blur_px: 16,
            glass_opacity_u8: 238,
        };
        let popup_driver =
            RunePanelComponent::new(popup_spec, MockPanelState::default(), mock_panel_view)
                .expect("popup driver");
        runtime
            .mount_panel(Box::new(popup_driver), None)
            .expect("mount luau-panel");

        let modal_spec = SurfaceSpec {
            panel_id: LUAU_MODAL_SURFACE_ID.to_owned(),
            role: PanelRole::Modal,
            layer: SurfaceLayer::Overlay,
            placement: crate::surface::SurfacePlacement::FullScreen,
            exclusive_zone: None,
            keyboard_mode: KeyboardMode::Exclusive,
            initially_visible: false,
            glass_blur_px: 18,
            glass_opacity_u8: 238,
        };
        let modal_driver =
            RunePanelComponent::new(modal_spec, MockPanelState::default(), mock_panel_view)
                .expect("modal driver");
        runtime
            .mount_panel(Box::new(modal_driver), None)
            .expect("mount luau-modal");

        let capture_commands: RecordedCommands = Arc::new(Mutex::new(Vec::new()));
        let capture_cmds_cb = Arc::clone(&capture_commands);
        let capture_driver = RunePanelComponent::new(
            SurfaceSpec::capture_overlay(),
            MockPanelState::default(),
            mock_panel_view,
        )
        .expect("capture overlay driver")
        .with_on_command(move |_state, action, args, _disp| {
            capture_cmds_cb
                .lock()
                .expect("capture_commands lock")
                .push((action.to_owned(), args.to_vec()));
            Ok(serde_json::json!({ "ok": true }))
        });
        runtime
            .mount_panel(Box::new(capture_driver), None)
            .expect("mount capture-overlay");

        // Open Start Menu, an anchored bar popup, and a modal before starting capture.
        runtime.handle_launcher_command("show", None);
        runtime.set_panel_visibility(LUAU_PANEL_SURFACE_ID, true);
        let _ = runtime.popups.lock().expect("popups lock").request_popout(
            PopoutKind::Card(PopupCardSpec {
                owner_id: "kylver.audio".to_owned(),
                panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
                section: BarSection::Right,
                anchor_rect: LogicalRect {
                    x: 1320.0,
                    y: 0.0,
                    width: 48.0,
                    height: 30.0,
                },
                size: (320.0, 260.0),
                max_height: None,
                bar_edge: BarEdge::Top,
                bar_thickness: 30.0,
                gaps_out: 8.0,
                monitor_size: (1440.0, 900.0),
                monitor_global_id: None,
                outside_click_dismiss: true,
            }),
            false,
            Instant::now(),
        );
        runtime.set_panel_visibility(LUAU_MODAL_SURFACE_ID, true);

        // Simulate an active key repeat on Start Menu right before capture starts.
        let launcher_key = runtime.panels[DEFAULT_LAUNCHER_PANEL_ID]
            .wayland
            .surface_key();
        runtime.held_repeat = Some(HeldRepeatKey {
            surface_key: launcher_key,
            raw_keycode: 30,
            event: KeyEvent::from(Key::Text("a".to_owned())),
            next_fire: Instant::now() + Duration::from_millis(50),
        });

        records.lock().expect("records").visibilities.clear();
        records.lock().expect("records").keyboard_modes.clear();
        launcher_commands.lock().expect("launcher_commands").clear();

        // 1. Compositor triggers screenshot capture overlay (`Print` / `Mod+Shift+S`).
        runtime.wayland.push_event(WaylandEvent::CaptureCommand {
            action: "overlay".to_owned(),
            args_json: r#"{"mode":"screenshot"}"#.to_owned(),
        });
        runtime.process_wayland_events();

        assert!(
            runtime.panels[CAPTURE_OVERLAY_SURFACE_ID]
                .driver
                .is_visible(),
            "capture-overlay must become visible"
        );
        assert!(
            runtime.panels[DEFAULT_LAUNCHER_PANEL_ID]
                .driver
                .is_visible(),
            "Start Menu (launcher) must stay visible when screenshot capture starts"
        );
        assert!(
            runtime.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible(),
            "bar popup (luau-panel) must stay visible when screenshot capture starts"
        );
        assert_eq!(
            runtime.popups.lock().expect("popups").active_popout_owner(),
            Some("kylver.audio"),
            "PopupCoordinator must keep the active bar popout open during capture"
        );
        assert!(
            runtime.panels[LUAU_MODAL_SURFACE_ID].driver.is_visible(),
            "luau-modal must stay visible when screenshot capture starts"
        );
        assert!(
            runtime.held_repeat.is_none(),
            "opening capture-overlay must clear any held key repeat from underlying panels"
        );
        assert!(
            launcher_commands
                .lock()
                .expect("launcher_commands")
                .is_empty(),
            "launcher must not receive close command when capture-overlay opens"
        );
        {
            let rec = records.lock().expect("records");
            assert!(
                !rec.visibilities
                    .iter()
                    .any(|(id, vis)| id == DEFAULT_LAUNCHER_PANEL_ID && !*vis),
                "launcher must never emit set_visible(false) when capture starts: {:?}",
                rec.visibilities
            );
            assert!(
                !rec.visibilities
                    .iter()
                    .any(|(id, vis)| id == LUAU_PANEL_SURFACE_ID && !*vis),
                "luau-panel must never emit set_visible(false) when capture starts: {:?}",
                rec.visibilities
            );
            assert!(
                rec.visibilities
                    .contains(&(CAPTURE_OVERLAY_SURFACE_ID.to_owned(), true)),
                "capture-overlay must emit set_visible(true)"
            );
            assert!(
                rec.keyboard_modes.contains(&(
                    CAPTURE_OVERLAY_SURFACE_ID.to_owned(),
                    KeyboardMode::Exclusive
                )),
                "capture-overlay must request KeyboardMode::Exclusive while visible"
            );
        }
        assert_eq!(
            *capture_commands.lock().expect("capture_commands"),
            vec![("show".to_owned(), vec!["screenshot".to_owned()])]
        );

        // 2. Cancelling capture hides capture-overlay with KeyboardMode::None and leaves Start
        //    Menu, bar popup, and modal cleanly visible and usable.
        records.lock().expect("records").visibilities.clear();
        records.lock().expect("records").keyboard_modes.clear();
        runtime.handle_action(ShellAction::CloseCaptureOverlay);

        assert!(
            !runtime.panels[CAPTURE_OVERLAY_SURFACE_ID]
                .driver
                .is_visible(),
            "cancelling capture must hide capture-overlay"
        );
        assert!(
            runtime.panels[DEFAULT_LAUNCHER_PANEL_ID]
                .driver
                .is_visible(),
            "Start Menu must remain visible after cancelling capture"
        );
        assert!(
            runtime.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible(),
            "bar popup must remain visible after cancelling capture"
        );
        assert_eq!(
            runtime.popups.lock().expect("popups").active_popout_owner(),
            Some("kylver.audio"),
            "active popout owner must remain intact after cancelling capture"
        );
        {
            let rec = records.lock().expect("records");
            assert!(
                rec.visibilities
                    .contains(&(CAPTURE_OVERLAY_SURFACE_ID.to_owned(), false)),
                "capture-overlay must emit set_visible(false) on cancel"
            );
            assert!(
                rec.keyboard_modes
                    .contains(&(CAPTURE_OVERLAY_SURFACE_ID.to_owned(), KeyboardMode::None)),
                "capture-overlay must drop to KeyboardMode::None on cancel"
            );
        }
        assert_eq!(
            *capture_commands.lock().expect("capture_commands"),
            vec![
                ("show".to_owned(), vec!["screenshot".to_owned()]),
                ("close".to_owned(), Vec::new()),
            ]
        );

        // 3. Start Menu remains cleanly dismissible after capture cancels.
        runtime.handle_launcher_command("close", None);
        assert!(
            !runtime.panels[DEFAULT_LAUNCHER_PANEL_ID]
                .driver
                .is_visible(),
            "Start Menu must close cleanly after capture ends"
        );
        assert_eq!(
            records
                .lock()
                .expect("records")
                .keyboard_modes
                .iter()
                .rev()
                .find(|(id, _)| id == DEFAULT_LAUNCHER_PANEL_ID)
                .map(|(_, m)| *m),
            Some(KeyboardMode::None),
            "closing Start Menu must release exclusive keyboard mode"
        );
    }

    #[test]
    fn capture_overlay_completion_keeps_start_menu_visible_for_screenshot() {
        let (mut runtime, records) = new_test_host(DisplayCutouts::empty());

        let launcher_driver = RunePanelComponent::new(
            SurfaceSpec::launcher(DEFAULT_LAUNCHER_PANEL_ID),
            MockPanelState::default(),
            mock_panel_view,
        )
        .expect("launcher driver");
        runtime
            .mount_panel(Box::new(launcher_driver), None)
            .expect("mount launcher");

        let capture_driver = RunePanelComponent::new(
            SurfaceSpec::capture_overlay(),
            MockPanelState::default(),
            mock_panel_view,
        )
        .expect("capture driver");
        runtime
            .mount_panel(Box::new(capture_driver), None)
            .expect("mount capture-overlay");

        // Open Start Menu, then open screenshot overlay via ShellAction.
        runtime.handle_launcher_command("show", None);
        runtime.handle_action(ShellAction::OpenCaptureOverlay(Some(
            "screenshot".to_owned(),
        )));
        assert!(
            runtime.panels[DEFAULT_LAUNCHER_PANEL_ID]
                .driver
                .is_visible()
        );
        assert!(
            runtime.panels[CAPTURE_OVERLAY_SURFACE_ID]
                .driver
                .is_visible()
        );

        // Complete screenshot (exact sequence emitted by `CaptureOverlayState::commit_capture`):
        // CloseCaptureOverlay followed by CaptureRequest("screenshot", ...).
        let payload = r#"{"kind":"screenshot","target":{"kind":"full-screen"},"include_cursor":false,"copy_to_clipboard":true,"save_path":null}"#;
        runtime.handle_action(ShellAction::CloseCaptureOverlay);
        runtime.handle_action(ShellAction::CaptureRequest {
            action: "screenshot".to_owned(),
            args_json: payload.to_owned(),
        });

        assert!(
            !runtime.panels[CAPTURE_OVERLAY_SURFACE_ID]
                .driver
                .is_visible(),
            "capture-overlay must be hidden before compositor captures screenshot"
        );
        assert!(
            runtime.panels[DEFAULT_LAUNCHER_PANEL_ID]
                .driver
                .is_visible(),
            "Start Menu must stay visible when CaptureRequest runs so it appears in the screenshot"
        );
        assert_eq!(
            runtime.panels[DEFAULT_LAUNCHER_PANEL_ID].last_keyboard_mode,
            Some(KeyboardMode::Exclusive),
            "Start Menu retains KeyboardMode::Exclusive so compositor restores keyboard focus cleanly"
        );
        assert_eq!(
            runtime.panels[CAPTURE_OVERLAY_SURFACE_ID].last_keyboard_mode,
            Some(KeyboardMode::None),
            "capture-overlay must drop to KeyboardMode::None on completion"
        );
        assert_eq!(
            records.lock().expect("records").capture_requests,
            vec![("screenshot".to_owned(), payload.to_owned())]
        );

        // Toggling Start Menu afterwards closes it cleanly.
        runtime.handle_launcher_command("toggle", None);
        assert!(
            !runtime.panels[DEFAULT_LAUNCHER_PANEL_ID]
                .driver
                .is_visible()
        );
    }

    #[test]
    fn host_syncs_and_deduplicates_custom_panel_input_region() {
        let (mut runtime, records) = new_test_host(DisplayCutouts::empty());

        // 1. Standard panel without custom input region must never emit `set_input_region`.
        let standard_driver = RunePanelComponent::new(
            SurfaceSpec::launcher(DEFAULT_LAUNCHER_PANEL_ID),
            MockPanelState::default(),
            mock_panel_view,
        )
        .expect("launcher driver");
        runtime
            .mount_panel(Box::new(standard_driver), None)
            .expect("mount standard panel");
        assert!(
            records.lock().expect("records").input_regions.is_empty(),
            "panels using default full-surface input must not emit redundant set_input_region"
        );

        // 2. Full-screen notification panel with custom input region emits empty region on mount
        //    (click-through before layout), exact card rect after step_frame, deduplicates
        //    unchanged frames, and resets to empty when hidden.
        #[derive(Default)]
        struct ToastLikeState {
            visible: bool,
            card_count: usize,
        }

        fn toast_like_view(state: &ToastLikeState, _cx: &mut Cx<ToastLikeState>) -> El {
            let mut root = el().key("toast-root").w_full().h_full();
            for idx in 0..state.card_count {
                let y = 52.0 + (idx as f32) * 100.0;
                root = root.child(
                    el().key(format!("toast-card-{idx}"))
                        .absolute(1046.0, y)
                        .size(380.0, 90.0)
                        .fill(Color::WHITE),
                );
            }
            root
        }

        let spec = SurfaceSpec {
            panel_id: "notifications-toast".to_owned(),
            role: PanelRole::Notification,
            layer: SurfaceLayer::Overlay,
            placement: crate::surface::SurfacePlacement::FullScreen,
            exclusive_zone: None,
            keyboard_mode: KeyboardMode::None,
            initially_visible: false,
            glass_blur_px: 14,
            glass_opacity_u8: 236,
        };
        let toast_driver = RunePanelComponent::new(
            spec,
            ToastLikeState {
                visible: false,
                card_count: 1,
            },
            toast_like_view,
        )
        .expect("toast driver")
        .with_on_show(|s| s.visible = true)
        .with_on_hide(|s| s.visible = false)
        .with_input_region_fn(|state, _spec, elements| {
            if !state.visible {
                return Some(Vec::new());
            }
            let rects = elements
                .iter()
                .filter(|e| {
                    !e.exiting
                        && e.key
                            .as_deref()
                            .is_some_and(|k| k.starts_with("toast-card-"))
                })
                .map(|e| LogicalRect::from_array(e.rect))
                .collect();
            Some(rects)
        });

        runtime
            .mount_panel(Box::new(toast_driver), None)
            .expect("mount toast panel");
        assert_eq!(
            records.lock().expect("records").input_regions,
            vec![("notifications-toast".to_owned(), Some(Vec::new()))],
            "custom-input panel must install an empty click-through region on mount"
        );

        // Show & commit frame -> input region updates to exact laid-out toast card rect.
        runtime.set_panel_visibility("notifications-toast", true);
        runtime.commit_pending_frames();
        {
            let rec = records.lock().expect("records");
            assert_eq!(
                rec.input_regions,
                vec![
                    ("notifications-toast".to_owned(), Some(Vec::new())),
                    (
                        "notifications-toast".to_owned(),
                        Some(vec![(1046, 52, 380, 90)])
                    ),
                ],
                "committing a frame must sync the exact laid-out card rect to wl_surface input region"
            );
        }

        // Complete frame_done and re-commit with identical layout -> deduplicated (no extra call).
        if let Some(panel) = runtime.panels.get_mut("notifications-toast") {
            let seq = panel.in_flight_seq.take().expect("in-flight frame");
            panel.driver.on_frame_done(0, seq);
            panel.driver.on_pointer_move(1100.0, 80.0);
        }
        runtime.commit_pending_frames();
        assert_eq!(
            records.lock().expect("records").input_regions.len(),
            2,
            "unchanged card layout must not emit duplicate set_input_region calls"
        );

        // Hiding resets input region back to empty click-through.
        runtime.set_panel_visibility("notifications-toast", false);
        assert_eq!(
            records.lock().expect("records").input_regions.last(),
            Some(&("notifications-toast".to_owned(), Some(Vec::new()))),
            "hiding panel must clear its wl_surface input region back to empty"
        );
    }

    #[test]
    fn luau_panel_guards_prevent_empty_fullscreen_show_and_clear_input_on_panic() {
        use crate::overlay_host::{PopoutKind, PopupCardSpec};

        let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
        let panel_spec = SurfaceSpec {
            panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
            role: PanelRole::Panel,
            layer: SurfaceLayer::Top,
            placement: crate::surface::SurfacePlacement::FullScreen,
            exclusive_zone: None,
            keyboard_mode: KeyboardMode::OnDemand,
            initially_visible: false,
            glass_blur_px: 16,
            glass_opacity_u8: 238,
        };
        let panel_driver =
            RunePanelComponent::new(panel_spec, false, |_, _| rune::el().w_full().h_full())
                .expect("luau-panel driver")
                .with_on_show(|vis| *vis = true)
                .with_on_hide(|vis| *vis = false)
                .with_input_region_fn(
                    |vis, _spec, _els| if *vis { None } else { Some(Vec::new()) },
                );
        runtime
            .mount_panel(Box::new(panel_driver), None)
            .expect("mount luau-panel");

        // On mount while hidden, custom-input luau-panel starts with empty click-through region.
        assert_eq!(
            records.lock().expect("records").input_regions.last(),
            Some(&(LUAU_PANEL_SURFACE_ID.to_owned(), Some(Vec::new())))
        );

        // 1. ShowPanel / TogglePanel / SetPanelVisibility(true) with NO active PopupCoordinator
        //    entry must keep luau-panel hidden and click-through!
        for action in [
            ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()),
            ShellAction::TogglePanel(LUAU_PANEL_SURFACE_ID.to_owned()),
            ShellAction::SetPanelVisibility {
                id: LUAU_PANEL_SURFACE_ID.to_owned(),
                visible: true,
            },
        ] {
            runtime.handle_action(action);
            assert!(
                !runtime.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible(),
                "luau-panel must remain hidden when PopupCoordinator has no active popout"
            );
            assert_eq!(
                records.lock().expect("records").input_regions.last(),
                Some(&(LUAU_PANEL_SURFACE_ID.to_owned(), Some(Vec::new())))
            );
        }

        // 2. With an active popout, ShowPanel succeeds and full-surface input region is restored;
        //    DismissPopout hides luau-panel and restores empty click-through input region.
        let _ = runtime.popups.lock().expect("popups").request_popout(
            PopoutKind::Card(PopupCardSpec {
                owner_id: "kylver.tray".to_owned(),
                panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
                section: BarSection::Right,
                anchor_rect: LogicalRect::from_array([1200.0, 0.0, 48.0, 30.0]),
                size: (320.0, 260.0),
                max_height: None,
                bar_edge: BarEdge::Top,
                bar_thickness: 30.0,
                gaps_out: 8.0,
                monitor_size: (1440.0, 900.0),
                monitor_global_id: None,
                outside_click_dismiss: true,
            }),
            false,
            Instant::now(),
        );
        runtime.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
        assert!(runtime.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible());
        assert_eq!(
            records.lock().expect("records").input_regions.last(),
            Some(&(LUAU_PANEL_SURFACE_ID.to_owned(), None)),
            "active luau-panel must accept backdrop + card input"
        );

        runtime.handle_action(ShellAction::DismissPopout);
        assert!(!runtime.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible());
        assert_eq!(
            records.lock().expect("records").input_regions.last(),
            Some(&(LUAU_PANEL_SURFACE_ID.to_owned(), Some(Vec::new()))),
            "DismissPopout must restore empty click-through input region"
        );

        // 3. Panic recovery on an active luau-panel must also clear input_region to empty!
        let _ = runtime.popups.lock().expect("popups").request_popout(
            PopoutKind::Card(PopupCardSpec {
                owner_id: "kylver.tray".to_owned(),
                panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
                section: BarSection::Right,
                anchor_rect: LogicalRect::from_array([1200.0, 0.0, 48.0, 30.0]),
                size: (320.0, 260.0),
                max_height: None,
                bar_edge: BarEdge::Top,
                bar_thickness: 30.0,
                gaps_out: 8.0,
                monitor_size: (1440.0, 900.0),
                monitor_global_id: None,
                outside_click_dismiss: true,
            }),
            false,
            Instant::now(),
        );
        runtime.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
        assert_eq!(
            records.lock().expect("records").input_regions.last(),
            Some(&(LUAU_PANEL_SURFACE_ID.to_owned(), None))
        );
        runtime.recover_from_panel_panic(LUAU_PANEL_SURFACE_ID);
        assert!(!runtime.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible());
        assert!(runtime.popups.lock().expect("popups").active().is_none());
        assert_eq!(
            records.lock().expect("records").input_regions.last(),
            Some(&(LUAU_PANEL_SURFACE_ID.to_owned(), Some(Vec::new()))),
            "panic recovery must install empty click-through input region"
        );
    }

    #[test]
    fn bar_display_mode_live_switching_mounts_unmounts_and_releases_exclusive_zones() {
        use kylver_protocol::ipc::{CompositorSnapshot, OutputSummary};
        use kylver_services::{ServicePaths, ShellConfig};
        use tempfile::TempDir;

        let tmp = TempDir::new().expect("tempdir");
        let paths = ServicePaths::in_dir(tmp.path());
        let cfg_path = paths.shell_config.clone().expect("shell_config path");
        let hub = ServiceHub::with_paths(paths);
        let (mut host, records) =
            new_test_host_with_hub(hub.clone(), DisplayCutouts::empty(), tmp.path().join("sa"));

        let dp1 = OutputInfo::new(1, "DP-1", 1920.0, 1080.0, 1.0, 60_000);
        let dp2 = OutputInfo::new(2, "DP-2", 2560.0, 1440.0, 1.0, 120_000);
        host.handle_output_change(OutputChangeEvent::Added(dp1));
        host.handle_output_change(OutputChangeEvent::Added(dp2));
        hub.update_compositor_snapshot(CompositorSnapshot {
            outputs: vec![
                OutputSummary {
                    name: "DP-1".to_owned(),
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080,
                    enabled: true,
                    focused: true,
                    ..OutputSummary::default()
                },
                OutputSummary {
                    name: "DP-2".to_owned(),
                    x: 1920,
                    y: 0,
                    width: 2560,
                    height: 1440,
                    enabled: true,
                    ..OutputSummary::default()
                },
            ],
            ..CompositorSnapshot::default()
        });
        host.apply_service_snapshot(Arc::new(hub.snapshot()));

        // Default `All` mode mounts bars with exclusive zones on both outputs.
        assert!(host.panels.contains_key("bar:DP-1"));
        assert!(host.panels.contains_key("bar:DP-2"));
        {
            let rec = records.lock().expect("records");
            assert!(
                rec.exclusive_zones
                    .contains(&("bar:DP-1".to_owned(), Some((BarEdge::Top, 30))))
            );
            assert!(
                rec.exclusive_zones
                    .contains(&("bar:DP-2".to_owned(), Some((BarEdge::Top, 30))))
            );
        }

        // Switch live to `Primary`: secondary bar unmounts and releases its exclusive zone.
        let mut cfg = ShellConfig::default();
        cfg.bar.display_mode = BarDisplayMode::Primary;
        cfg.save_atomic(&cfg_path).expect("save primary config");
        host.handle_shell_command(1, "shell", "reload", "[]");

        assert!(host.panels.contains_key("bar:DP-1"));
        assert!(!host.panels.contains_key("bar:DP-2"));
        {
            let rec = records.lock().expect("records");
            assert!(rec.destroyed_panels.contains(&"bar:DP-2".to_owned()));
            assert_eq!(
                rec.exclusive_zones
                    .iter()
                    .rev()
                    .find(|(id, _)| id == "bar:DP-2"),
                Some(&("bar:DP-2".to_owned(), None)),
                "disabling bar on secondary output must explicitly release its exclusive zone"
            );
            assert_eq!(
                rec.created_panels
                    .iter()
                    .filter(|id| id.as_str() == "bar:DP-1")
                    .count(),
                1,
                "primary bar must not be recreated when switching All -> Primary"
            );
        }

        // Switch live to `Output("DP-2")`: primary bar unmounts + releases zone, DP-2 mounts.
        cfg.bar.display_mode = BarDisplayMode::Output;
        cfg.bar.display_output = Some("DP-2".to_owned());
        cfg.save_atomic(&cfg_path).expect("save output config");
        let _ = hub.reload_config();
        host.apply_service_snapshot(Arc::new(hub.snapshot()));

        assert!(!host.panels.contains_key("bar:DP-1"));
        assert!(host.panels.contains_key("bar:DP-2"));
        {
            let rec = records.lock().expect("records");
            assert!(rec.destroyed_panels.contains(&"bar:DP-1".to_owned()));
            assert_eq!(
                rec.exclusive_zones
                    .iter()
                    .rev()
                    .find(|(id, _)| id == "bar:DP-1"),
                Some(&("bar:DP-1".to_owned(), None)),
                "unmounting DP-1 bar must release its exclusive zone"
            );
            assert_eq!(
                rec.exclusive_zones
                    .iter()
                    .rev()
                    .find(|(id, _)| id == "bar:DP-2"),
                Some(&("bar:DP-2".to_owned(), Some((BarEdge::Top, 30))))
            );
        }

        // Switch back to `All`: both outputs have bars again.
        cfg.bar.display_mode = BarDisplayMode::All;
        cfg.save_atomic(&cfg_path).expect("save all config");
        let _ = hub.reload_config();
        host.apply_service_snapshot(Arc::new(hub.snapshot()));

        assert!(host.panels.contains_key("bar:DP-1"));
        assert!(host.panels.contains_key("bar:DP-2"));
    }

    #[test]
    fn bar_display_mode_hotplug_primary_promotion_and_disconnected_target_fallback() {
        use kylver_protocol::ipc::{CompositorSnapshot, OutputSummary};
        use kylver_services::{ServicePaths, ShellConfig};
        use tempfile::TempDir;

        let tmp = TempDir::new().expect("tempdir");
        let paths = ServicePaths::in_dir(tmp.path());
        let cfg_path = paths.shell_config.clone().expect("shell_config path");

        let mut cfg = ShellConfig::default();
        cfg.bar.display_mode = BarDisplayMode::Primary;
        cfg.save_atomic(&cfg_path).expect("save primary config");

        let hub = ServiceHub::with_paths(paths);
        let (mut host, records) =
            new_test_host_with_hub(hub.clone(), DisplayCutouts::empty(), tmp.path().join("sa"));

        // Startup in Primary mode with DP-1, then hotplug DP-2 -> only DP-1 gets a bar.
        let dp1 = OutputInfo::new(1, "DP-1", 1920.0, 1080.0, 1.0, 60_000);
        let dp2 = OutputInfo::new(2, "DP-2", 2560.0, 1440.0, 1.0, 60_000);
        host.handle_output_change(OutputChangeEvent::Added(dp1.clone()));
        host.handle_output_change(OutputChangeEvent::Added(dp2));
        assert!(host.panels.contains_key("bar:DP-1"));
        assert!(!host.panels.contains_key("bar:DP-2"));

        // Disconnect primary DP-1 -> remaining DP-2 is promoted and gets a bar immediately.
        host.handle_output_change(OutputChangeEvent::Removed {
            global_name: 1,
            connector_name: "DP-1".to_owned(),
        });
        assert!(!host.panels.contains_key("bar:DP-1"));
        assert!(host.panels.contains_key("bar:DP-2"));

        // Reconnect DP-1 at (0, 0) via CompositorSnapshot -> DP-1 reclaims primary, DP-2 releases zone.
        host.handle_output_change(OutputChangeEvent::Added(dp1));
        hub.update_compositor_snapshot(CompositorSnapshot {
            outputs: vec![
                OutputSummary {
                    name: "DP-1".to_owned(),
                    x: 0,
                    y: 0,
                    enabled: true,
                    ..OutputSummary::default()
                },
                OutputSummary {
                    name: "DP-2".to_owned(),
                    x: 1920,
                    y: 0,
                    enabled: true,
                    ..OutputSummary::default()
                },
            ],
            ..CompositorSnapshot::default()
        });
        host.apply_service_snapshot(Arc::new(hub.snapshot()));
        assert!(host.panels.contains_key("bar:DP-1"));
        assert!(!host.panels.contains_key("bar:DP-2"));
        assert_eq!(
            records
                .lock()
                .expect("records")
                .exclusive_zones
                .iter()
                .rev()
                .find(|(id, _)| id == "bar:DP-2"),
            Some(&("bar:DP-2".to_owned(), None))
        );

        // Switch to Output mode targeting currently disconnected HDMI-A-1 -> gracefully falls back to DP-1.
        cfg.bar.display_mode = BarDisplayMode::Output;
        cfg.bar.display_output = Some("HDMI-A-1".to_owned());
        cfg.save_atomic(&cfg_path).expect("save output config");
        let _ = hub.reload_config();
        host.apply_service_snapshot(Arc::new(hub.snapshot()));
        assert!(host.panels.contains_key("bar:DP-1"));
        assert!(!host.panels.contains_key("bar:DP-2"));

        // Hotplug HDMI-A-1 -> bar moves from fallback DP-1 to HDMI-A-1 and releases DP-1 exclusive zone.
        let hdmi = OutputInfo::new(3, "HDMI-A-1", 1920.0, 1080.0, 1.0, 60_000);
        host.handle_output_change(OutputChangeEvent::Added(hdmi));
        assert!(!host.panels.contains_key("bar:DP-1"));
        assert!(host.panels.contains_key("bar:HDMI-A-1"));
        assert_eq!(
            records
                .lock()
                .expect("records")
                .exclusive_zones
                .iter()
                .rev()
                .find(|(id, _)| id == "bar:DP-1"),
            Some(&("bar:DP-1".to_owned(), None))
        );

        // Unplug HDMI-A-1 -> falls back to primary DP-1 immediately.
        host.handle_output_change(OutputChangeEvent::Removed {
            global_name: 3,
            connector_name: "HDMI-A-1".to_owned(),
        });
        assert!(!host.panels.contains_key("bar:HDMI-A-1"));
        assert!(host.panels.contains_key("bar:DP-1"));
    }

    #[test]
    fn bar_display_mode_primary_change_and_focus_independence() {
        use kylver_protocol::ipc::{CompositorSnapshot, OutputSummary};
        use kylver_services::{ServicePaths, ShellConfig};
        use tempfile::TempDir;

        let tmp = TempDir::new().expect("tempdir");
        let paths = ServicePaths::in_dir(tmp.path());
        let cfg_path = paths.shell_config.clone().expect("shell_config path");
        let mut cfg = ShellConfig::default();
        cfg.bar.display_mode = BarDisplayMode::Primary;
        cfg.save_atomic(&cfg_path).expect("save primary config");

        let hub = ServiceHub::with_paths(paths);
        let (mut host, records) =
            new_test_host_with_hub(hub.clone(), DisplayCutouts::empty(), tmp.path().join("sa"));

        host.handle_output_change(OutputChangeEvent::Added(OutputInfo::new(
            1, "DP-1", 1920.0, 1080.0, 1.0, 60_000,
        )));
        host.handle_output_change(OutputChangeEvent::Added(OutputInfo::new(
            2, "DP-2", 2560.0, 1440.0, 1.0, 60_000,
        )));

        // Moving pointer/window focus to DP-2 must NOT move the Primary bar off DP-1.
        host.wayland
            .push_event(WaylandEvent::StateSnapshot(Box::new(CompositorSnapshot {
                outputs: vec![
                    OutputSummary {
                        name: "DP-1".to_owned(),
                        x: 0,
                        y: 0,
                        enabled: true,
                        focused: false,
                        ..OutputSummary::default()
                    },
                    OutputSummary {
                        name: "DP-2".to_owned(),
                        x: 1920,
                        y: 0,
                        enabled: true,
                        focused: true,
                        ..OutputSummary::default()
                    },
                ],
                ..CompositorSnapshot::default()
            })));
        host.process_wayland_events();
        assert!(host.panels.contains_key("bar:DP-1"));
        assert!(!host.panels.contains_key("bar:DP-2"));

        // Rearranging DP-2 to origin (0, 0) promotes DP-2 to primary -> DP-1 releases exclusive zone.
        host.wayland
            .push_event(WaylandEvent::StateSnapshot(Box::new(CompositorSnapshot {
                outputs: vec![
                    OutputSummary {
                        name: "DP-2".to_owned(),
                        x: 0,
                        y: 0,
                        enabled: true,
                        focused: true,
                        ..OutputSummary::default()
                    },
                    OutputSummary {
                        name: "DP-1".to_owned(),
                        x: 2560,
                        y: 0,
                        enabled: true,
                        focused: false,
                        ..OutputSummary::default()
                    },
                ],
                ..CompositorSnapshot::default()
            })));
        host.process_wayland_events();
        assert!(!host.panels.contains_key("bar:DP-1"));
        assert!(host.panels.contains_key("bar:DP-2"));
        assert_eq!(
            records
                .lock()
                .expect("records")
                .exclusive_zones
                .iter()
                .rev()
                .find(|(id, _)| id == "bar:DP-1"),
            Some(&("bar:DP-1".to_owned(), None))
        );

        // Disabling DP-2 in compositor snapshot promotes DP-1 back to primary cleanly.
        host.wayland
            .push_event(WaylandEvent::StateSnapshot(Box::new(CompositorSnapshot {
                outputs: vec![
                    OutputSummary {
                        name: "DP-2".to_owned(),
                        x: 0,
                        y: 0,
                        enabled: false,
                        ..OutputSummary::default()
                    },
                    OutputSummary {
                        name: "DP-1".to_owned(),
                        x: 2560,
                        y: 0,
                        enabled: true,
                        ..OutputSummary::default()
                    },
                ],
                ..CompositorSnapshot::default()
            })));
        host.process_wayland_events();
        assert!(host.panels.contains_key("bar:DP-1"));
        assert!(!host.panels.contains_key("bar:DP-2"));
    }

    #[test]
    fn bar_display_mode_unmount_cleans_popups_anchors_tooltips_and_respects_bar_hidden() {
        use kylver_services::{ServicePaths, ShellConfig};
        use tempfile::TempDir;

        use crate::overlay_host::{PopoutKind, PopupCardSpec};

        let tmp = TempDir::new().expect("tempdir");
        let paths = ServicePaths::in_dir(tmp.path());
        let cfg_path = paths.shell_config.clone().expect("shell_config path");
        let hub = ServiceHub::with_paths(paths);
        let (mut host, _records) =
            new_test_host_with_hub(hub.clone(), DisplayCutouts::empty(), tmp.path().join("sa"));

        // Mount overlay panels alongside two per-output bars.
        let mut popup_spec = SurfaceSpec::launcher(LUAU_PANEL_SURFACE_ID);
        popup_spec.role = PanelRole::Panel;
        popup_spec.initially_visible = false;
        host.mount_panel(build_mock_panel(popup_spec, "LuauPanel"), None)
            .expect("mount luau-panel");
        host.mount_panel(build_mock_panel(SurfaceSpec::tooltip(), "Tooltip"), None)
            .expect("mount tooltip");

        host.handle_output_change(OutputChangeEvent::Added(OutputInfo::new(
            1, "DP-1", 1920.0, 1080.0, 1.0, 60_000,
        )));
        host.handle_output_change(OutputChangeEvent::Added(OutputInfo::new(
            2, "DP-2", 2560.0, 1440.0, 1.0, 60_000,
        )));

        // Record bar anchor, open popup, hover bar:DP-2, and show tooltip on DP-2.
        host.bar_anchors.record(BarWidgetAnchor {
            owner_id: "kylver.clock".to_owned(),
            monitor_name: "DP-2".to_owned(),
            monitor_global_id: Some(2),
            section: BarSection::Center,
            order: 0,
            rect: LogicalRect::from_array([1200.0, 0.0, 120.0, 30.0]),
            has_panel: true,
        });
        let now = Instant::now();
        let _ = host.popups.lock().expect("popups").request_popout(
            PopoutKind::Card(PopupCardSpec {
                owner_id: "kylver.clock".to_owned(),
                panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
                section: BarSection::Center,
                anchor_rect: LogicalRect::from_array([1200.0, 0.0, 120.0, 30.0]),
                size: (300.0, 260.0),
                max_height: None,
                bar_edge: BarEdge::Top,
                bar_thickness: 30.0,
                gaps_out: 8.0,
                monitor_size: (2560.0, 1440.0),
                monitor_global_id: Some(2),
                outside_click_dismiss: true,
            }),
            false,
            now,
        );
        host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
        assert!(host.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible());

        let bar2_key = host.panels["bar:DP-2"].wayland.surface_key();
        host.handle_pointer_move_at(bar2_key, 1220.0, 15.0, now);
        host.handle_show_tooltip_at(
            ShowTooltipParams {
                owner: "kylver.clock".to_owned(),
                text: "Clock on DP-2".to_owned(),
                anchor_rect: None,
                monitor_name: Some("DP-2".to_owned()),
                monitor_global_id: Some(2),
                is_panel: false,
            },
            now,
        );
        host.tick_timers(now + TOOLTIP_INITIAL_DELAY + Duration::from_millis(5));
        assert!(host.panels[TOOLTIP_SURFACE_ID].driver.is_visible());

        // Switch to Primary -> bar:DP-2 unmounts and cleans anchors, popup, hover, and tooltip.
        let mut cfg = ShellConfig::default();
        cfg.bar.display_mode = BarDisplayMode::Primary;
        cfg.save_atomic(&cfg_path).expect("save primary config");
        let _ = hub.reload_config();
        host.apply_service_snapshot(Arc::new(hub.snapshot()));

        assert!(!host.panels.contains_key("bar:DP-2"));
        assert!(
            host.bar_anchors
                .anchors_for_monitor(Some("DP-2"), Some(2))
                .is_empty(),
            "unmounted bar anchors must be cleared"
        );
        assert!(
            host.popups.lock().expect("popups").active().is_none(),
            "popout anchored to unmounted bar must be dismissed"
        );
        assert!(
            !host.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible(),
            "luau-panel must hide when its host bar unmounts"
        );
        assert_eq!(host.hovered_panel_id, None);
        assert!(!host.panels[TOOLTIP_SURFACE_ID].driver.is_visible());

        // Hide the status bar, then switch back to All -> newly mounted bar:DP-2 must stay hidden.
        host.handle_bar_command("hide");
        assert!(!host.panels["bar:DP-1"].driver.is_visible());
        cfg.bar.display_mode = BarDisplayMode::All;
        cfg.save_atomic(&cfg_path).expect("save all config");
        let _ = hub.reload_config();
        host.apply_service_snapshot(Arc::new(hub.snapshot()));

        assert!(host.panels.contains_key("bar:DP-2"));
        assert!(!host.panels["bar:DP-2"].driver.is_visible());
        assert_eq!(host.panels["bar:DP-2"].last_exclusive_zone, None);

        // Showing the bar reveals both bars and restores exclusive zones.
        host.handle_bar_command("show");
        assert!(host.panels["bar:DP-1"].driver.is_visible());
        assert!(host.panels["bar:DP-2"].driver.is_visible());
        assert_eq!(
            host.panels["bar:DP-2"].last_exclusive_zone,
            Some((BarEdge::Top, 30))
        );
    }

    #[test]
    fn fallback_bar_tooltip_anchor_ignores_shadow_bleed_surface_inflation_on_top_and_bottom() {
        use std::time::Duration;

        use tempfile::TempDir;

        let tmp = TempDir::new().expect("tempdir");
        let hub = ServiceHub::offline();
        let dp1 = OutputInfo::new(1, "DP-1", 1920.0, 1080.0, 1.0, 60_000);

        for edge in [BarEdge::Top, BarEdge::Bottom] {
            let mut cfg = hub.snapshot().config;
            cfg.bar.position = edge;
            cfg.bar.floating = false;
            hub.set_config(cfg);

            let (mut host, _records) =
                new_test_host_with_hub(hub.clone(), DisplayCutouts::empty(), tmp.path().join("sa"));
            host.handle_output_change(OutputChangeEvent::Added(dp1.clone()));

            // Mount a bar whose surface geometry is expanded by 46px of transparent shadow bleed
            // (`height = 30 + 46 = 76px`) while its visible exclusive zone stays strictly 30px.
            let mut bar_spec = SurfaceSpec::bar("bar:DP-1", edge, 30.0);
            bar_spec.exclusive_zone = Some((edge, 30));
            let bar_driver = RunePanelComponent::new(
                bar_spec,
                edge,
                |_edge: &BarEdge, _cx: &mut rune::Cx<BarEdge>| rune::el().w_full().h_full(),
            )
            .expect("create bleed bar")
            .with_geometry_fn(|e, _spec, output_size, _floating| match *e {
                BarEdge::Top => LogicalRect {
                    x: 0.0,
                    y: 0.0,
                    width: output_size.0,
                    height: 76.0,
                },
                BarEdge::Bottom => LogicalRect {
                    x: 0.0,
                    y: output_size.1 - 76.0,
                    width: output_size.0,
                    height: 76.0,
                },
                _ => unreachable!(),
            })
            .with_exclusive_zone_fn(|e, _spec, visible, floating| {
                (visible && !floating).then_some((*e, 30))
            });
            host.mount_panel(Box::new(bar_driver), Some(dp1.clone()))
                .expect("mount bleed bar");
            host.mount_panel(
                Box::new(
                    RunePanelComponent::new(
                        SurfaceSpec {
                            panel_id: TOOLTIP_SURFACE_ID.to_owned(),
                            role: PanelRole::Hud,
                            layer: SurfaceLayer::Overlay,
                            placement: crate::surface::SurfacePlacement::Rect(LogicalRect {
                                x: 0.0,
                                y: 0.0,
                                width: 120.0,
                                height: 28.0,
                            }),
                            exclusive_zone: None,
                            keyboard_mode: KeyboardMode::None,
                            initially_visible: false,
                            glass_blur_px: 0,
                            glass_opacity_u8: u8::MAX,
                        },
                        (),
                        |_: &(), _cx: &mut rune::Cx<()>| rune::el().w_full().h_full(),
                    )
                    .expect("create tooltip panel"),
                ),
                None,
            )
            .expect("mount tooltip panel");
            // Confirm the mounted bar's surface really is bleed-inflated to 76px.
            assert_eq!(host.panels["bar:DP-1"].logical_size.1, 76.0);

            // Trigger a fallback bar tooltip (no recorded BarAnchorRegistry entry).
            let t0 = std::time::Instant::now();
            host.handle_show_tooltip_at(
                ShowTooltipParams {
                    owner: "kylver.clock".to_owned(),
                    text: "12:00 PM".to_owned(),
                    anchor_rect: None,
                    monitor_name: Some("DP-1".to_owned()),
                    monitor_global_id: Some(1),
                    is_panel: false,
                },
                t0,
            );
            let cmd = host.tooltips.tick(t0 + Duration::from_secs(1));
            host.apply_tooltip_command(cmd);

            let req = host
                .tooltips
                .visible_request()
                .expect("fallback tooltip must become visible");
            assert_eq!(
                req.anchor_rect.height, 30.0,
                "edge={edge:?}: fallback tooltip anchor height must use visible 30px bar thickness, not 76px bleed"
            );
            match edge {
                BarEdge::Top => {
                    assert_eq!(
                        req.anchor_rect.y, 0.0,
                        "Top bar fallback anchor must start at y=0"
                    );
                }
                BarEdge::Bottom => {
                    assert_eq!(
                        req.anchor_rect.y,
                        1080.0 - 30.0,
                        "Bottom bar fallback anchor must sit at y=1050 (not pushed up by 46px bleed)"
                    );
                }
                _ => unreachable!(),
            }
        }
    }
}
