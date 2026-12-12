//! Session D-Bus control plane (`org.kylver.Compositor`) and XDG Desktop Portal settings
//! provider (`org.freedesktop.portal.Settings`).
//!
//! Runs a lightweight single-threaded background `tokio` runtime that degrades gracefully to an
//! offline no-op whenever `DBUS_SESSION_BUS_ADDRESS` is absent or unreachable so headless and
//! isolated compositor runs never block or fail startup.

use std::{
    collections::HashMap,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

use kylver_core::{Action, DpmsMode};
use kylver_protocol::ipc::CompositorSnapshot;
use kylver_tokens::SemanticTokens;
use tokio::sync::{Notify, mpsc as tokio_mpsc};
use tracing::{debug, info, warn};
use zbus::{
    Address, Connection,
    fdo::RequestNameFlags,
    zvariant::{OwnedValue, Structure, Value},
};

use crate::state::KylverState;

/// Well-known session bus name claimed by the compositor control service.
pub const COMPOSITOR_BUS_NAME: &str = "org.kylver.Compositor";

/// D-Bus object path serving [`COMPOSITOR_INTERFACE_NAME`].
pub const COMPOSITOR_OBJECT_PATH: &str = "/org/kylver/Compositor";

/// D-Bus interface name for native compositor control and status queries.
pub const COMPOSITOR_INTERFACE_NAME: &str = "org.kylver.Compositor";

/// D-Bus object path serving [`PORTAL_SETTINGS_INTERFACE_NAME`].
pub const PORTAL_OBJECT_PATH: &str = "/org/freedesktop/portal/desktop";

/// XDG Desktop Portal Settings interface name.
pub const PORTAL_SETTINGS_INTERFACE_NAME: &str = "org.freedesktop.portal.Settings";

/// XDG Desktop Portal appearance namespace (`org.freedesktop.appearance`).
pub const APPEARANCE_NAMESPACE: &str = "org.freedesktop.appearance";

/// Appearance key for light/dark preference (`1` = prefer dark, `2` = prefer light).
pub const COLOR_SCHEME_KEY: &str = "color-scheme";

/// Appearance key for accent color (`(ddd)` sRGB triple in `[0.0, 1.0]`).
pub const ACCENT_COLOR_KEY: &str = "accent-color";

/// Appearance key for contrast preference (`0` = no preference, `1` = higher contrast).
pub const CONTRAST_KEY: &str = "contrast";

/// XDG Desktop Portal `color-scheme` value indicating dark preference.
pub const COLOR_SCHEME_PREFER_DARK: u32 = 1;

/// XDG Desktop Portal `color-scheme` value indicating light preference.
pub const COLOR_SCHEME_PREFER_LIGHT: u32 = 2;

/// XDG Desktop Portal `contrast` value indicating no elevated-contrast preference.
pub const CONTRAST_NO_PREFERENCE: u32 = 0;

/// XDG Desktop Portal Settings interface version (`2` supports `ReadOne` + `ReadAll`).
pub const PORTAL_SETTINGS_VERSION: u32 = 2;

/// Upper bound on establishing the background D-Bus session connection.
const DBUS_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// D-Bus errors returned by `org.freedesktop.portal.Settings`.
#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.portal.Error")]
pub enum PortalError {
    /// Underlying `zbus` transport error.
    #[zbus(error)]
    ZBus(zbus::Error),
    /// Requested `(namespace, key)` setting does not exist.
    NotFound(String),
}

/// Strongly typed setting value emitted by `org.freedesktop.portal.Settings`.
#[derive(Debug, Clone, PartialEq)]
pub enum PortalSettingValue {
    /// Unsigned 32-bit enum setting (`color-scheme`, `contrast`).
    U32(u32),
    /// Normalized sRGB `(r, g, b)` color triple in `[0.0, 1.0]` (`accent-color`).
    Rgb(f64, f64, f64),
}

impl PortalSettingValue {
    /// Converts this typed setting into a D-Bus `OwnedValue` (`u` or `(ddd)`).
    #[must_use]
    pub fn to_owned_value(&self) -> OwnedValue {
        match *self {
            Self::U32(v) => OwnedValue::from(v),
            Self::Rgb(r, g, b) => {
                OwnedValue::try_from(Value::Structure(Structure::from((r, g, b))))
                    .unwrap_or_else(|_| OwnedValue::from(0_u32))
            }
        }
    }

    /// Converts this typed setting into a borrowed `zvariant::Value`.
    #[must_use]
    pub fn to_value(&self) -> Value<'static> {
        match *self {
            Self::U32(v) => Value::U32(v),
            Self::Rgb(r, g, b) => Value::Structure(Structure::from((r, g, b))),
        }
    }
}

/// A single key change produced when comparing two [`PortalSettings`] snapshots.
#[derive(Debug, Clone, PartialEq)]
pub struct PortalSettingChange {
    /// Setting namespace (e.g. `"org.freedesktop.appearance"`).
    pub namespace: &'static str,
    /// Setting key (e.g. `"color-scheme"`).
    pub key: &'static str,
    /// New typed setting value.
    pub value: PortalSettingValue,
}

/// Snapshot of XDG Desktop Portal settings derived from [`SemanticTokens`].
#[derive(Debug, Clone, PartialEq)]
pub struct PortalSettings {
    color_scheme: u32,
    accent_color: (f64, f64, f64),
    contrast: u32,
}

impl PortalSettings {
    /// Returns the `org.freedesktop.appearance` / `color-scheme` value (`1` dark, `2` light).
    #[must_use]
    pub const fn color_scheme(&self) -> u32 {
        self.color_scheme
    }

    /// Returns the `org.freedesktop.appearance` / `accent-color` sRGB triple in `[0.0, 1.0]`.
    #[must_use]
    pub const fn accent_color(&self) -> (f64, f64, f64) {
        self.accent_color
    }

    /// Returns the `org.freedesktop.appearance` / `contrast` preference (`0` = no preference).
    #[must_use]
    pub const fn contrast(&self) -> u32 {
        self.contrast
    }

    /// Evaluates `org.freedesktop.portal.Settings.ReadAll(namespaces)` using XDG namespace
    /// globbing semantics (`""` or empty slice matches all; `"prefix.*"` matches namespaces
    /// starting with `"prefix."`).
    #[must_use]
    pub fn read_all(&self, namespaces: &[String]) -> HashMap<String, HashMap<String, OwnedValue>> {
        let mut out = HashMap::new();
        if namespace_matches_any(APPEARANCE_NAMESPACE, namespaces) {
            let mut appearance = HashMap::with_capacity(3);
            appearance.insert(
                COLOR_SCHEME_KEY.to_owned(),
                PortalSettingValue::U32(self.color_scheme).to_owned_value(),
            );
            appearance.insert(
                ACCENT_COLOR_KEY.to_owned(),
                PortalSettingValue::Rgb(
                    self.accent_color.0,
                    self.accent_color.1,
                    self.accent_color.2,
                )
                .to_owned_value(),
            );
            appearance.insert(
                CONTRAST_KEY.to_owned(),
                PortalSettingValue::U32(self.contrast).to_owned_value(),
            );
            out.insert(APPEARANCE_NAMESPACE.to_owned(), appearance);
        }
        out
    }

    /// Looks up a single `(namespace, key)` setting as a typed [`PortalSettingValue`].
    #[must_use]
    pub fn get(&self, namespace: &str, key: &str) -> Option<PortalSettingValue> {
        if namespace != APPEARANCE_NAMESPACE {
            return None;
        }
        match key {
            COLOR_SCHEME_KEY => Some(PortalSettingValue::U32(self.color_scheme)),
            ACCENT_COLOR_KEY => Some(PortalSettingValue::Rgb(
                self.accent_color.0,
                self.accent_color.1,
                self.accent_color.2,
            )),
            CONTRAST_KEY => Some(PortalSettingValue::U32(self.contrast)),
            _ => None,
        }
    }

    /// Evaluates `org.freedesktop.portal.Settings.ReadOne(namespace, key)` returning a single
    /// D-Bus variant `v`.
    #[must_use]
    pub fn read_one(&self, namespace: &str, key: &str) -> Option<OwnedValue> {
        self.get(namespace, key).map(|value| value.to_owned_value())
    }

    /// Evaluates legacy `org.freedesktop.portal.Settings.Read(namespace, key)` (v1 spec),
    /// wrapping the inner value inside a nested variant `v` per the XDG portal v1 contract.
    #[must_use]
    pub fn read_v1(&self, namespace: &str, key: &str) -> Option<OwnedValue> {
        let inner = self.get(namespace, key)?.to_value();
        OwnedValue::try_from(Value::Value(Box::new(inner))).ok()
    }

    /// Computes the minimal list of changed settings between `self` (previous) and `updated`.
    #[must_use]
    pub fn diff(&self, updated: &Self) -> Vec<PortalSettingChange> {
        let mut changes = Vec::new();
        if self.color_scheme != updated.color_scheme {
            changes.push(PortalSettingChange {
                namespace: APPEARANCE_NAMESPACE,
                key: COLOR_SCHEME_KEY,
                value: PortalSettingValue::U32(updated.color_scheme),
            });
        }
        if self.accent_color != updated.accent_color {
            changes.push(PortalSettingChange {
                namespace: APPEARANCE_NAMESPACE,
                key: ACCENT_COLOR_KEY,
                value: PortalSettingValue::Rgb(
                    updated.accent_color.0,
                    updated.accent_color.1,
                    updated.accent_color.2,
                ),
            });
        }
        if self.contrast != updated.contrast {
            changes.push(PortalSettingChange {
                namespace: APPEARANCE_NAMESPACE,
                key: CONTRAST_KEY,
                value: PortalSettingValue::U32(updated.contrast),
            });
        }
        changes
    }
}

/// Pure mapper deriving XDG Desktop Portal appearance settings from [`SemanticTokens`].
///
/// - `org.freedesktop.appearance` / `color-scheme`: `1` (prefer dark) when `!tokens.is_light`,
///   `2` (prefer light) when `tokens.is_light`.
/// - `org.freedesktop.appearance` / `accent-color`: clamped `(r, g, b)` `f64` triple from
///   `tokens.surface.accent`.
/// - `org.freedesktop.appearance` / `contrast`: `0` (no preference).
#[must_use]
pub fn portal_settings_from_tokens(tokens: &SemanticTokens) -> PortalSettings {
    let color_scheme = if tokens.is_light {
        COLOR_SCHEME_PREFER_LIGHT
    } else {
        COLOR_SCHEME_PREFER_DARK
    };
    let accent = tokens.surface.accent;
    let accent_color = (
        normalize_rgb_channel(accent.r),
        normalize_rgb_channel(accent.g),
        normalize_rgb_channel(accent.b),
    );
    PortalSettings {
        color_scheme,
        accent_color,
        contrast: CONTRAST_NO_PREFERENCE,
    }
}

/// Returns `true` when `namespace` matches the XDG Desktop Portal `ReadAll` pattern list.
#[must_use]
pub fn namespace_matches_any(namespace: &str, patterns: &[String]) -> bool {
    if patterns.is_empty() {
        return true;
    }
    patterns.iter().any(|pattern| {
        if pattern.is_empty() || pattern == namespace {
            return true;
        }
        if let Some(prefix_with_dot) = pattern.strip_suffix('*')
            && prefix_with_dot.ends_with('.')
        {
            return namespace.starts_with(prefix_with_dot);
        }
        false
    })
}

fn normalize_rgb_channel(channel: f32) -> f64 {
    if channel.is_finite() {
        f64::from(channel.clamp(0.0, 1.0))
    } else {
        0.0
    }
}

/// Compositor control commands received via D-Bus bridges and drained non-blockingly on the
/// compositor main loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbusCommand {
    /// Switch focus to a 1-based workspace ID.
    SwitchWorkspace(u32),
    /// Cycle the active workspace to the next registered layout plugin.
    CycleLayout,
    /// Activate a named layout plugin on the active workspace.
    SetLayout(String),
    /// Toggle the out-of-process launcher overlay, optionally targeting a route.
    ToggleLauncher(String),
    /// Reload layered TOML theme configuration and broadcast updates.
    ReloadTheme,
    /// Lock the session immediately (`Action::LockSession`).
    LockSession,
    /// Administrative session unlock originating exclusively from trusted `systemd-logind`
    /// (`org.freedesktop.login1.Session.Unlock` / `loginctl unlock-session`).
    ///
    /// Never exposed on the session-bus `org.kylver.Compositor` interface and never honored by
    /// untrusted [`apply_dbus_command`].
    UnlockSession,
    /// System suspend notification (`org.freedesktop.login1.Manager.PrepareForSleep(true)`).
    PrepareForSleep,
    /// System resume notification (`org.freedesktop.login1.Manager.PrepareForSleep(false)`).
    SystemResume,
}

/// Thread-safe wakeup callback invoked by background D-Bus/logind tasks to nudge the compositor's
/// main event loop (e.g. a `calloop::ping::Ping` or `winit` event proxy).
pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

struct CompositorDbusInterface {
    snapshot: Arc<RwLock<CompositorSnapshot>>,
    cmd_tx: mpsc::Sender<DbusCommand>,
    waker: Option<WakeCallback>,
}

impl CompositorDbusInterface {
    fn send_cmd(&self, cmd: DbusCommand) {
        let _ = self.cmd_tx.send(cmd);
        if let Some(ref waker) = self.waker {
            waker();
        }
    }
}

#[zbus::interface(name = "org.kylver.Compositor")]
impl CompositorDbusInterface {
    #[zbus(name = "GetStatusJson")]
    fn get_status_json(&self) -> String {
        let snapshot = self
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        serde_json::to_string(&snapshot).unwrap_or_else(|_| "{}".to_owned())
    }

    #[zbus(name = "SwitchWorkspace")]
    fn switch_workspace(&self, workspace_id: u32) {
        self.send_cmd(DbusCommand::SwitchWorkspace(workspace_id));
    }

    #[zbus(name = "CycleLayout")]
    fn cycle_layout(&self) {
        self.send_cmd(DbusCommand::CycleLayout);
    }

    #[zbus(name = "SetLayout")]
    fn set_layout(&self, layout_id: String) {
        self.send_cmd(DbusCommand::SetLayout(layout_id));
    }

    #[zbus(name = "ToggleLauncher")]
    fn toggle_launcher(&self, route: String) {
        self.send_cmd(DbusCommand::ToggleLauncher(route));
    }

    #[zbus(name = "ReloadTheme")]
    fn reload_theme(&self) {
        self.send_cmd(DbusCommand::ReloadTheme);
    }

    #[zbus(name = "LockSession")]
    fn lock_session(&self) {
        self.send_cmd(DbusCommand::LockSession);
    }
}

mod portal_interface {
    use std::{
        collections::HashMap,
        sync::{Arc, RwLock},
    };

    use zbus::{
        object_server::SignalEmitter,
        zvariant::{OwnedValue, Value},
    };

    use super::{PORTAL_SETTINGS_VERSION, PortalError, PortalSettings};

    pub(super) struct PortalSettingsInterface {
        pub(super) settings: Arc<RwLock<PortalSettings>>,
    }

    #[zbus::interface(name = "org.freedesktop.portal.Settings")]
    impl PortalSettingsInterface {
        #[zbus(name = "ReadAll")]
        fn read_all(
            &self,
            namespaces: Vec<String>,
        ) -> HashMap<String, HashMap<String, OwnedValue>> {
            let settings = self
                .settings
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            settings.read_all(&namespaces)
        }

        #[zbus(name = "ReadOne")]
        fn read_one(&self, namespace: String, key: String) -> Result<OwnedValue, PortalError> {
            let settings = self
                .settings
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            settings
                .read_one(&namespace, &key)
                .ok_or_else(|| PortalError::NotFound(format!("unknown setting {namespace}/{key}")))
        }

        #[zbus(name = "Read")]
        fn read(&self, namespace: String, key: String) -> Result<OwnedValue, PortalError> {
            let settings = self
                .settings
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            settings
                .read_v1(&namespace, &key)
                .ok_or_else(|| PortalError::NotFound(format!("unknown setting {namespace}/{key}")))
        }

        #[zbus(property, name = "version")]
        fn version(&self) -> u32 {
            PORTAL_SETTINGS_VERSION
        }

        #[zbus(signal, name = "SettingChanged")]
        pub(super) async fn setting_changed(
            emitter: &SignalEmitter<'_>,
            namespace: &str,
            key: &str,
            value: Value<'_>,
        ) -> zbus::Result<()>;
    }
}

use portal_interface::PortalSettingsInterface;

/// Non-blocking session D-Bus bridge hosting `org.kylver.Compositor` and
/// `org.freedesktop.portal.Settings` on a dedicated 1-thread background `tokio` runtime.
///
/// When `DBUS_SESSION_BUS_ADDRESS` is unset or unreachable, the bridge degrades cleanly to an
/// offline no-op without blocking compositor startup or failing tests.
pub struct DbusBridge {
    runtime: Option<tokio::runtime::Runtime>,
    shutdown: Arc<Notify>,
    connected: Arc<AtomicBool>,
    startup_settled: Arc<AtomicBool>,
    snapshot: Arc<RwLock<CompositorSnapshot>>,
    portal_settings: Arc<RwLock<PortalSettings>>,
    cmd_rx: mpsc::Receiver<DbusCommand>,
    theme_tx: Option<tokio_mpsc::UnboundedSender<PortalSettings>>,
    last_state_revision: u64,
    last_theme_revision: u64,
}

impl DbusBridge {
    /// Starts the background session D-Bus bridge using `DBUS_SESSION_BUS_ADDRESS` from the
    /// process environment, degrading gracefully to an offline no-op if unavailable.
    #[must_use]
    pub fn try_start(state: &KylverState) -> Self {
        Self::try_start_with_waker(state, None)
    }

    /// Starts the background session D-Bus bridge with an optional wake callback invoked whenever
    /// an inbound D-Bus method queues a [`DbusCommand`].
    #[must_use]
    pub fn try_start_with_waker(state: &KylverState, waker: Option<WakeCallback>) -> Self {
        let address = std::env::var("DBUS_SESSION_BUS_ADDRESS")
            .ok()
            .filter(|v| !v.trim().is_empty());
        let theme_snap = state.theme_store.snapshot();
        Self::try_start_with_address(
            address.as_deref(),
            state.public_compositor_snapshot(),
            &theme_snap.tokens,
            state.state_revision,
            theme_snap.revision,
            waker,
        )
    }

    /// Starts the background D-Bus bridge against an explicit bus address string (or `None` for
    /// immediate offline mode).
    #[must_use]
    pub fn try_start_with_address(
        address: Option<&str>,
        initial_snapshot: CompositorSnapshot,
        initial_tokens: &SemanticTokens,
        state_revision: u64,
        theme_revision: u64,
        waker: Option<WakeCallback>,
    ) -> Self {
        let initial_portal = portal_settings_from_tokens(initial_tokens);
        let snapshot = Arc::new(RwLock::new(initial_snapshot));
        let portal_settings = Arc::new(RwLock::new(initial_portal.clone()));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let shutdown = Arc::new(Notify::new());
        let connected = Arc::new(AtomicBool::new(false));
        let startup_settled = Arc::new(AtomicBool::new(false));

        let Some(raw_addr) = address.map(str::trim).filter(|s| !s.is_empty()) else {
            debug!("DBUS_SESSION_BUS_ADDRESS is unset; D-Bus bridge running in offline no-op mode");
            startup_settled.store(true, Ordering::Release);
            return Self {
                runtime: None,
                shutdown,
                connected,
                startup_settled,
                snapshot,
                portal_settings,
                cmd_rx,
                theme_tx: None,
                last_state_revision: state_revision,
                last_theme_revision: theme_revision,
            };
        };

        let parsed_addr = match Address::try_from(raw_addr) {
            Ok(addr) => addr,
            Err(err) => {
                warn!(
                    address = raw_addr,
                    error = %err,
                    "invalid DBUS_SESSION_BUS_ADDRESS; D-Bus bridge running in offline no-op mode"
                );
                startup_settled.store(true, Ordering::Release);
                return Self {
                    runtime: None,
                    shutdown,
                    connected,
                    startup_settled,
                    snapshot,
                    portal_settings,
                    cmd_rx,
                    theme_tx: None,
                    last_state_revision: state_revision,
                    last_theme_revision: theme_revision,
                };
            }
        };

        let runtime = match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .max_blocking_threads(2)
            .thread_name("kylver-dbus")
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to build tokio runtime for D-Bus bridge; continuing offline"
                );
                startup_settled.store(true, Ordering::Release);
                return Self {
                    runtime: None,
                    shutdown,
                    connected,
                    startup_settled,
                    snapshot,
                    portal_settings,
                    cmd_rx,
                    theme_tx: None,
                    last_state_revision: state_revision,
                    last_theme_revision: theme_revision,
                };
            }
        };

        let (theme_tx, theme_rx) = tokio_mpsc::unbounded_channel();
        let task_snapshot = Arc::clone(&snapshot);
        let task_portal = Arc::clone(&portal_settings);
        let task_shutdown = Arc::clone(&shutdown);
        let task_connected = Arc::clone(&connected);
        let task_settled = Arc::clone(&startup_settled);

        runtime.spawn(async move {
            run_dbus_task(
                parsed_addr,
                task_snapshot,
                task_portal,
                initial_portal,
                cmd_tx,
                waker,
                theme_rx,
                task_shutdown,
                task_connected,
                task_settled,
            )
            .await;
        });

        Self {
            runtime: Some(runtime),
            shutdown,
            connected,
            startup_settled,
            snapshot,
            portal_settings,
            cmd_rx,
            theme_tx: Some(theme_tx),
            last_state_revision: state_revision,
            last_theme_revision: theme_revision,
        }
    }

    /// Returns `true` when the background D-Bus connection is active.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    /// Returns `true` once the initial connection attempt has either succeeded or settled offline.
    #[must_use]
    pub fn is_startup_settled(&self) -> bool {
        self.startup_settled.load(Ordering::Acquire)
    }

    /// Drains all currently queued inbound [`DbusCommand`]s without blocking.
    #[must_use]
    pub fn drain_commands(&self) -> Vec<DbusCommand> {
        let mut cmds = Vec::new();
        while let Ok(cmd) = self.cmd_rx.try_recv() {
            cmds.push(cmd);
        }
        cmds
    }

    /// Updates the cached [`CompositorSnapshot`] served by `org.kylver.Compositor.GetStatusJson`.
    pub fn update_snapshot(&self, snapshot: CompositorSnapshot) {
        let mut guard = self
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = snapshot;
    }

    /// Updates cached portal appearance settings from `tokens` and schedules `SettingChanged`
    /// signal emissions on the background D-Bus task for any changed keys.
    pub fn update_theme(&self, tokens: &SemanticTokens) {
        let next = portal_settings_from_tokens(tokens);
        let changed = {
            let mut guard = self
                .portal_settings
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *guard == next {
                false
            } else {
                *guard = next.clone();
                true
            }
        };
        if changed && let Some(ref tx) = self.theme_tx {
            let _ = tx.send(next);
        }
    }

    /// Drains queued D-Bus commands into `state` and pushes any updated [`CompositorSnapshot`] or
    /// [`SemanticTokens`] back to the D-Bus interfaces without blocking the compositor loop.
    ///
    /// Returns `true` if one or more inbound D-Bus commands were applied.
    pub fn poll(&mut self, state: &mut KylverState) -> bool {
        let _ = state.poll_session_lock();
        let mut handled_any = false;
        while let Ok(cmd) = self.cmd_rx.try_recv() {
            apply_dbus_command(state, cmd);
            handled_any = true;
        }

        if state.state_revision != self.last_state_revision {
            self.last_state_revision = state.state_revision;
            self.update_snapshot(state.public_compositor_snapshot());
        }

        let current_theme_rev = state.theme_store.revision();
        if current_theme_rev != self.last_theme_revision {
            self.last_theme_revision = current_theme_rev;
            let theme_snap = state.theme_store.snapshot();
            self.update_theme(&theme_snap.tokens);
        }

        handled_any
    }
}

impl Drop for DbusBridge {
    fn drop(&mut self) {
        self.shutdown.notify_waiters();
        self.theme_tx = None;
        if let Some(runtime) = self.runtime.take() {
            // Strictly non-blocking shutdown so compositor exit never stalls on D-Bus I/O.
            runtime.shutdown_background();
        }
    }
}

/// Applies a single inbound session-bus [`DbusCommand`] to [`KylverState`].
///
/// While `state.core.is_locked()` is `true`, **all** untrusted session D-Bus commands are
/// rejected immediately. Administrative session unlock (`DbusCommand::UnlockSession`) is **never**
/// executed through this untrusted session-bus entrypoint; only the trusted system-bus
/// [`crate::logind::LogindBridge`] may invoke [`KylverState::admin_unlock_from_logind`].
pub fn apply_dbus_command(state: &mut KylverState, cmd: DbusCommand) {
    if matches!(cmd, DbusCommand::UnlockSession) {
        warn!(
            locked = state.core.is_locked(),
            "rejecting untrusted D-Bus UnlockSession; only trusted systemd-logind may unlock"
        );
        return;
    }
    if state.core.is_locked() {
        debug!(?cmd, "ignoring D-Bus command while session is locked");
        return;
    }
    match cmd {
        DbusCommand::SwitchWorkspace(id) => {
            state.dispatch(Action::SwitchWorkspace(id.max(1)));
        }
        DbusCommand::CycleLayout => {
            state.dispatch(Action::CycleWorkspaceLayout);
        }
        DbusCommand::SetLayout(layout_id) => {
            if let Err(err) = state.set_layout(&layout_id) {
                warn!(layout = %layout_id, error = %err, "D-Bus SetLayout failed");
            }
        }
        DbusCommand::ToggleLauncher(route) => {
            if state.shell.is_connected() {
                state.shell.send_launcher_command("toggle", route.trim());
            } else {
                debug!(
                    route = %route,
                    "D-Bus ToggleLauncher ignored: kylver-shell is not connected"
                );
            }
        }
        DbusCommand::ReloadTheme => {
            let _ = state.reload_theme();
        }
        DbusCommand::LockSession | DbusCommand::PrepareForSleep => {
            state.dispatch(Action::LockSession);
        }
        DbusCommand::SystemResume => {
            state.dispatch(Action::SetDpms(DpmsMode::On));
        }
        DbusCommand::UnlockSession => {}
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal async bridge task receives explicit owned Arc/channel handles"
)]
async fn run_dbus_task(
    address: Address,
    snapshot: Arc<RwLock<CompositorSnapshot>>,
    portal_settings: Arc<RwLock<PortalSettings>>,
    mut last_emitted: PortalSettings,
    cmd_tx: mpsc::Sender<DbusCommand>,
    waker: Option<WakeCallback>,
    mut theme_rx: tokio_mpsc::UnboundedReceiver<PortalSettings>,
    shutdown: Arc<Notify>,
    connected: Arc<AtomicBool>,
    startup_settled: Arc<AtomicBool>,
) {
    let compositor_iface = CompositorDbusInterface {
        snapshot,
        cmd_tx,
        waker,
    };
    let portal_iface = PortalSettingsInterface {
        settings: portal_settings,
    };

    let builder = match zbus::connection::Builder::address(address) {
        Ok(b) => b,
        Err(err) => {
            debug!(error = %err, "failed to create D-Bus connection builder; running offline");
            startup_settled.store(true, Ordering::Release);
            return;
        }
    };
    let builder = match builder.serve_at(COMPOSITOR_OBJECT_PATH, compositor_iface) {
        Ok(b) => b,
        Err(err) => {
            warn!(error = %err, "failed to register org.kylver.Compositor object");
            startup_settled.store(true, Ordering::Release);
            return;
        }
    };
    let builder = match builder.serve_at(PORTAL_OBJECT_PATH, portal_iface) {
        Ok(b) => b,
        Err(err) => {
            warn!(error = %err, "failed to register org.freedesktop.portal.Settings object");
            startup_settled.store(true, Ordering::Release);
            return;
        }
    };

    let conn = match tokio::time::timeout(DBUS_CONNECT_TIMEOUT, builder.build()).await {
        Ok(Ok(conn)) => conn,
        Ok(Err(err)) => {
            debug!(
                error = %err,
                "session D-Bus unreachable; continuing without D-Bus bridge"
            );
            startup_settled.store(true, Ordering::Release);
            return;
        }
        Err(_) => {
            warn!(
                timeout_ms = DBUS_CONNECT_TIMEOUT.as_millis(),
                "timed out connecting to session D-Bus; continuing offline"
            );
            startup_settled.store(true, Ordering::Release);
            return;
        }
    };

    match conn
        .request_name_with_flags(COMPOSITOR_BUS_NAME, RequestNameFlags::DoNotQueue.into())
        .await
    {
        Ok(_) => {
            info!(
                bus_name = COMPOSITOR_BUS_NAME,
                compositor_path = COMPOSITOR_OBJECT_PATH,
                portal_path = PORTAL_OBJECT_PATH,
                "kylver session D-Bus bridge active"
            );
        }
        Err(err) => {
            warn!(
                bus_name = COMPOSITOR_BUS_NAME,
                error = %err,
                "failed to claim well-known D-Bus name; continuing on unique bus name"
            );
        }
    }

    connected.store(true, Ordering::Release);
    startup_settled.store(true, Ordering::Release);

    loop {
        tokio::select! {
            () = shutdown.notified() => {
                debug!("shutting down kylver D-Bus bridge task");
                break;
            }
            maybe_next = theme_rx.recv() => {
                let Some(next) = maybe_next else {
                    break;
                };
                emit_portal_changes(&conn, &last_emitted, &next).await;
                last_emitted = next;
            }
        }
    }

    connected.store(false, Ordering::Release);
    drop(conn);
}

async fn emit_portal_changes(
    conn: &Connection,
    previous: &PortalSettings,
    updated: &PortalSettings,
) {
    let changes = previous.diff(updated);
    if changes.is_empty() {
        return;
    }
    let Ok(iface_ref) = conn
        .object_server()
        .interface::<_, PortalSettingsInterface>(PORTAL_OBJECT_PATH)
        .await
    else {
        debug!("portal settings interface not registered when emitting SettingChanged");
        return;
    };
    let emitter = iface_ref.signal_emitter();
    for change in changes {
        if let Err(err) = PortalSettingsInterface::setting_changed(
            emitter,
            change.namespace,
            change.key,
            change.value.to_value(),
        )
        .await
        {
            debug!(
                namespace = change.namespace,
                key = change.key,
                error = %err,
                "failed to emit org.freedesktop.portal.Settings.SettingChanged"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        fs,
        path::Path,
        time::{Duration, Instant},
    };

    use kylver_tokens::{Rgba, kylver_dark, kylver_light, tokyo_night};

    use super::*;

    fn decode_u32(val: &OwnedValue) -> u32 {
        val.downcast_ref::<u32>()
            .expect("expected D-Bus u32 OwnedValue")
    }

    fn decode_rgb(val: &OwnedValue) -> (f64, f64, f64) {
        let structure = val
            .downcast_ref::<Structure<'_>>()
            .expect("expected D-Bus (ddd) Structure OwnedValue");
        let fields = structure.fields();
        assert_eq!(fields.len(), 3, "accent-color must have exactly 3 fields");
        let r = fields[0].downcast_ref::<f64>().expect("r channel f64");
        let g = fields[1].downcast_ref::<f64>().expect("g channel f64");
        let b = fields[2].downcast_ref::<f64>().expect("b channel f64");
        (r, g, b)
    }

    #[test]
    fn portal_settings_from_tokens_maps_dark_and_light_schemes_and_accent_rgb() {
        let dark = kylver_dark();
        let dark_portal = portal_settings_from_tokens(&dark);
        assert_eq!(dark_portal.color_scheme(), COLOR_SCHEME_PREFER_DARK);
        assert_eq!(dark_portal.contrast(), CONTRAST_NO_PREFERENCE);
        let (r, g, b) = dark_portal.accent_color();
        assert!((r - f64::from(dark.surface.accent.r)).abs() < 1e-6);
        assert!((g - f64::from(dark.surface.accent.g)).abs() < 1e-6);
        assert!((b - f64::from(dark.surface.accent.b)).abs() < 1e-6);

        let light = kylver_light();
        let light_portal = portal_settings_from_tokens(&light);
        assert_eq!(light_portal.color_scheme(), COLOR_SCHEME_PREFER_LIGHT);
        assert_eq!(light_portal.contrast(), CONTRAST_NO_PREFERENCE);
        let (lr, lg, lb) = light_portal.accent_color();
        assert!((lr - f64::from(light.surface.accent.r)).abs() < 1e-6);
        assert!((lg - f64::from(light.surface.accent.g)).abs() < 1e-6);
        assert!((lb - f64::from(light.surface.accent.b)).abs() < 1e-6);

        // Non-finite and out-of-range accent channels clamp safely into [0.0, 1.0].
        let mut clamped_tokens = kylver_dark();
        clamped_tokens.surface.accent = Rgba {
            r: 1.8,
            g: -0.4,
            b: f32::NAN,
            a: 1.0,
        };
        let clamped_portal = portal_settings_from_tokens(&clamped_tokens);
        assert_eq!(clamped_portal.accent_color(), (1.0, 0.0, 0.0));
    }

    #[test]
    fn portal_read_all_read_one_read_v1_and_diff_behave_per_xdg_spec() {
        let dark_portal = portal_settings_from_tokens(&kylver_dark());

        // Empty slice, empty string, exact namespace, and wildcard prefix all match.
        for patterns in [
            vec![],
            vec![String::new()],
            vec![APPEARANCE_NAMESPACE.to_owned()],
            vec!["org.freedesktop.*".to_owned()],
            vec![
                "org.example.other".to_owned(),
                "org.freedesktop.*".to_owned(),
            ],
        ] {
            let map = dark_portal.read_all(&patterns);
            let appearance = map
                .get(APPEARANCE_NAMESPACE)
                .expect("org.freedesktop.appearance must be present");
            assert_eq!(
                decode_u32(appearance.get(COLOR_SCHEME_KEY).expect("color-scheme")),
                COLOR_SCHEME_PREFER_DARK
            );
            assert_eq!(
                decode_u32(appearance.get(CONTRAST_KEY).expect("contrast")),
                CONTRAST_NO_PREFERENCE
            );
            let rgb = decode_rgb(appearance.get(ACCENT_COLOR_KEY).expect("accent-color"));
            assert_eq!(rgb, dark_portal.accent_color());
        }

        // Unrelated namespaces or malformed globs return empty map.
        for non_matching in [
            vec!["org.example.unknown".to_owned()],
            vec!["org.freedesktop2.*".to_owned()],
            vec!["org.freedesktop.appearance.*".to_owned()],
            vec!["org.freedesktop".to_owned()],
        ] {
            assert!(
                dark_portal.read_all(&non_matching).is_empty(),
                "expected empty ReadAll result for {non_matching:?}"
            );
        }

        // ReadOne returns direct variants and None on unknown namespace/key.
        assert_eq!(
            decode_u32(
                &dark_portal
                    .read_one(APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY)
                    .expect("color-scheme")
            ),
            COLOR_SCHEME_PREFER_DARK
        );
        assert_eq!(
            decode_rgb(
                &dark_portal
                    .read_one(APPEARANCE_NAMESPACE, ACCENT_COLOR_KEY)
                    .expect("accent-color")
            ),
            dark_portal.accent_color()
        );
        assert_eq!(
            decode_u32(
                &dark_portal
                    .read_one(APPEARANCE_NAMESPACE, CONTRAST_KEY)
                    .expect("contrast")
            ),
            CONTRAST_NO_PREFERENCE
        );
        assert!(
            dark_portal
                .read_one("org.unknown", COLOR_SCHEME_KEY)
                .is_none()
        );
        assert!(
            dark_portal
                .read_one(APPEARANCE_NAMESPACE, "missing")
                .is_none()
        );

        // Legacy v1 Read wraps the inner value in a nested variant.
        let v1_scheme = dark_portal
            .read_v1(APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY)
            .expect("v1 color-scheme");
        let inner = v1_scheme
            .downcast_ref::<Value<'_>>()
            .expect("Read v1 must wrap inner Value");
        assert_eq!(
            inner.downcast_ref::<u32>().expect("inner u32"),
            COLOR_SCHEME_PREFER_DARK
        );
        assert!(
            dark_portal
                .read_v1(APPEARANCE_NAMESPACE, "missing")
                .is_none()
        );

        // Diff reports only keys that changed.
        assert!(dark_portal.diff(&dark_portal).is_empty());

        let tokyo_portal = portal_settings_from_tokens(&tokyo_night());
        let accent_only = dark_portal.diff(&tokyo_portal);
        assert_eq!(accent_only.len(), 1);
        assert_eq!(accent_only[0].key, ACCENT_COLOR_KEY);

        let light_portal = portal_settings_from_tokens(&kylver_light());
        let scheme_and_accent = dark_portal.diff(&light_portal);
        assert!(
            scheme_and_accent
                .iter()
                .any(|c| c.key == COLOR_SCHEME_KEY && c.value == PortalSettingValue::U32(2))
        );
        assert!(scheme_and_accent.iter().any(|c| c.key == ACCENT_COLOR_KEY));
    }

    #[test]
    fn dbus_bridge_degrades_gracefully_offline_when_bus_absent_or_nonexistent() {
        let dark = kylver_dark();
        let snap = CompositorSnapshot {
            wayland_display: "wayland-test".to_owned(),
            active_workspace: 2,
            active_layout: "kylver.master".to_owned(),
            ..CompositorSnapshot::default()
        };

        // 1. Absent address -> immediate offline no-op, zero runtime spawned.
        let offline = DbusBridge::try_start_with_address(None, snap.clone(), &dark, 1, 1, None);
        assert!(offline.is_startup_settled());
        assert!(!offline.is_connected());
        assert!(offline.drain_commands().is_empty());
        offline.update_snapshot(snap.clone());
        offline.update_theme(&kylver_light());
        drop(offline);

        // 2. Nonexistent socket path -> settles cleanly offline without blocking or panicking.
        let bogus_addr = "unix:path=/tmp/kylver-nonexistent-dbus-test-socket-999999/bus";
        let start = Instant::now();
        let bridge = DbusBridge::try_start_with_address(Some(bogus_addr), snap, &dark, 1, 1, None);
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "DbusBridge::try_start_with_address must never block startup"
        );

        let deadline = Instant::now() + Duration::from_secs(3);
        while !bridge.is_startup_settled() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            bridge.is_startup_settled(),
            "unreachable bus must settle promptly"
        );
        assert!(!bridge.is_connected());
        assert!(bridge.drain_commands().is_empty());

        let drop_start = Instant::now();
        drop(bridge);
        assert!(
            drop_start.elapsed() < Duration::from_millis(250),
            "DbusBridge::drop must be non-blocking"
        );
    }

    #[test]
    fn compositor_dbus_interface_reads_status_and_queues_all_commands() {
        use std::sync::atomic::AtomicUsize;

        let initial = CompositorSnapshot {
            wayland_display: "wayland-dbus-test".to_owned(),
            active_workspace: 3,
            active_layout: "kylver.dwindle".to_owned(),
            theme_name: "tokyo-night".to_owned(),
            ..CompositorSnapshot::default()
        };
        let snapshot = Arc::new(RwLock::new(initial.clone()));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_clone = Arc::clone(&wakes);

        let iface = CompositorDbusInterface {
            snapshot,
            cmd_tx,
            waker: Some(Arc::new(move || {
                wakes_clone.fetch_add(1, Ordering::Relaxed);
            })),
        };

        let status_json = iface.get_status_json();
        let parsed: CompositorSnapshot =
            serde_json::from_str(&status_json).expect("GetStatusJson must return valid JSON");
        assert_eq!(parsed, initial);

        iface.switch_workspace(4);
        iface.cycle_layout();
        iface.set_layout("scroll".to_owned());
        iface.toggle_launcher("apps".to_owned());
        iface.reload_theme();

        let received: Vec<DbusCommand> = cmd_rx.try_iter().collect();
        assert_eq!(
            received,
            vec![
                DbusCommand::SwitchWorkspace(4),
                DbusCommand::CycleLayout,
                DbusCommand::SetLayout("scroll".to_owned()),
                DbusCommand::ToggleLauncher("apps".to_owned()),
                DbusCommand::ReloadTheme,
            ]
        );
        assert_eq!(wakes.load(Ordering::Relaxed), 5);
    }

    #[test]
    fn dbus_bridge_poll_applies_commands_and_syncs_state_and_theme_revisions() {
        use kylver_core::Size;
        use smithay::reexports::wayland_server::Display;

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-dbus-poll-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
            kylver_tokens::ThemeStore::load_from_paths(None, None),
        )
        .expect("init KylverState");

        let mut bridge = DbusBridge::try_start_with_address(
            None,
            state.compositor_snapshot(),
            &state.theme_store.snapshot().tokens,
            state.state_revision,
            state.theme_store.revision(),
            None,
        );

        // Apply commands through apply_dbus_command and verify state updates.
        apply_dbus_command(&mut state, DbusCommand::SwitchWorkspace(4));
        assert_eq!(state.core.active_workspace(), 4);

        let before_layout = state.core.active_layout_id().to_owned();
        apply_dbus_command(&mut state, DbusCommand::CycleLayout);
        if state.core.available_layouts().len() > 1 {
            assert_ne!(state.core.active_layout_id(), before_layout);
        }

        apply_dbus_command(&mut state, DbusCommand::SetLayout(before_layout.clone()));
        assert_eq!(state.core.active_layout_id(), before_layout);

        // ToggleLauncher with no connected shell is a safe no-op.
        apply_dbus_command(&mut state, DbusCommand::ToggleLauncher(String::new()));

        // Theme switch + bridge poll syncs both cached CompositorSnapshot and PortalSettings.
        let _ = state
            .set_theme_preset("kylver-light")
            .expect("set light theme");
        let _ = bridge.poll(&mut state);

        let cached_snap = bridge
            .snapshot
            .read()
            .expect("read cached snapshot")
            .clone();
        assert_eq!(cached_snap.active_workspace, 4);
        assert_eq!(cached_snap.theme_name, "kylver-light");

        let cached_portal = bridge
            .portal_settings
            .read()
            .expect("read cached portal settings")
            .clone();
        assert_eq!(cached_portal.color_scheme(), COLOR_SCHEME_PREFER_LIGHT);
    }

    fn parse_ini_sections(raw: &str) -> HashMap<String, Vec<(String, String)>> {
        let mut sections: HashMap<String, Vec<(String, String)>> = HashMap::new();
        let mut current_section: Option<String> = None;

        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                continue;
            }
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                let name = trimmed[1..trimmed.len() - 1].trim().to_owned();
                sections.entry(name.clone()).or_default();
                current_section = Some(name);
            } else if let Some((k, v)) = trimmed.split_once('=') {
                let section = current_section
                    .as_ref()
                    .expect("key=value entry must appear inside an INI section");
                sections
                    .entry(section.clone())
                    .or_default()
                    .push((k.trim().to_owned(), v.trim().to_owned()));
            }
        }
        sections
    }

    fn ini_values<'a>(
        sections: &'a HashMap<String, Vec<(String, String)>>,
        section: &str,
        key: &str,
    ) -> Vec<&'a str> {
        sections
            .get(section)
            .map(|entries| {
                entries
                    .iter()
                    .filter(|(k, _)| k == key)
                    .map(|(_, v)| v.as_str())
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn systemd_user_units_and_wayland_session_desktop_entry_are_valid() {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("resolve workspace root");

        // 1. systemd/kylver-session.target
        let target_raw = fs::read_to_string(repo_root.join("systemd/kylver-session.target"))
            .expect("read systemd/kylver-session.target");
        let target = parse_ini_sections(&target_raw);
        assert!(target.contains_key("Unit"));
        assert!(
            ini_values(&target, "Unit", "BindsTo").iter().any(|v| v
                .split_whitespace()
                .any(|tok| tok == "graphical-session.target")),
            "kylver-session.target must have BindsTo=graphical-session.target"
        );
        let target_wants: Vec<&str> = ini_values(&target, "Unit", "Wants")
            .into_iter()
            .flat_map(str::split_whitespace)
            .collect();
        assert!(
            target_wants.contains(&"kylver.service"),
            "kylver-session.target must Want kylver.service"
        );
        assert!(
            target_wants.contains(&"kylver-shell.service"),
            "kylver-session.target must Want kylver-shell.service"
        );
        assert!(
            target_wants.contains(&"xdg-desktop-autostart.target"),
            "kylver-session.target must Want xdg-desktop-autostart.target"
        );
        assert!(
            ini_values(&target, "Unit", "Before").iter().any(|v| v
                .split_whitespace()
                .any(|tok| tok == "xdg-desktop-autostart.target")),
            "kylver-session.target must declare Before=xdg-desktop-autostart.target"
        );

        // 2. systemd/kylver.service
        let compositor_raw = fs::read_to_string(repo_root.join("systemd/kylver.service"))
            .expect("read systemd/kylver.service");
        let compositor = parse_ini_sections(&compositor_raw);
        assert!(compositor.contains_key("Unit"));
        assert!(compositor.contains_key("Service"));
        assert_eq!(
            ini_values(&compositor, "Unit", "PartOf"),
            vec!["graphical-session.target"]
        );
        assert_eq!(ini_values(&compositor, "Service", "Type"), vec!["notify"]);
        assert_eq!(
            ini_values(&compositor, "Service", "ExecStart"),
            vec!["/usr/bin/kylver --external-shell"]
        );
        assert!(
            ini_values(&compositor, "Service", "ExecStopPost")
                .iter()
                .any(|v| v.contains("unset-environment") && v.contains("WAYLAND_DISPLAY")),
            "kylver.service must unset session environment variables in ExecStopPost"
        );
        assert_eq!(
            ini_values(&compositor, "Service", "Restart"),
            vec!["on-failure"]
        );
        assert_eq!(ini_values(&compositor, "Service", "RestartSec"), vec!["1s"]);

        // 3. systemd/kylver-shell.service
        let shell_raw = fs::read_to_string(repo_root.join("systemd/kylver-shell.service"))
            .expect("read systemd/kylver-shell.service");
        let shell = parse_ini_sections(&shell_raw);
        assert!(shell.contains_key("Unit"));
        assert!(shell.contains_key("Service"));
        assert_eq!(
            ini_values(&shell, "Unit", "PartOf"),
            vec!["kylver-session.target"]
        );
        assert!(
            ini_values(&shell, "Unit", "After")
                .iter()
                .any(|v| v.split_whitespace().any(|tok| tok == "kylver.service")),
            "kylver-shell.service must declare After=kylver.service"
        );
        assert!(
            ini_values(&shell, "Unit", "BindsTo")
                .iter()
                .any(|v| v.split_whitespace().any(|tok| tok == "kylver.service")),
            "kylver-shell.service must declare BindsTo=kylver.service"
        );
        let shell_conflicts: Vec<&str> = ini_values(&shell, "Unit", "Conflicts")
            .into_iter()
            .flat_map(str::split_whitespace)
            .collect();
        for conflict in [
            "mako.service",
            "dunst.service",
            "swaync.service",
            "hokum.service",
        ] {
            assert!(
                shell_conflicts.contains(&conflict),
                "kylver-shell.service must declare Conflicts with {conflict}"
            );
        }
        assert_eq!(ini_values(&shell, "Service", "Type"), vec!["notify"]);
        assert_eq!(
            ini_values(&shell, "Service", "ExecStart"),
            vec!["/usr/bin/kylver-shell"]
        );
        assert_eq!(ini_values(&shell, "Service", "Restart"), vec!["on-failure"]);
        assert_eq!(ini_values(&shell, "Service", "RestartSec"), vec!["1s"]);
        let shell_envs = ini_values(&shell, "Service", "Environment");
        assert!(
            shell_envs.contains(&"MALLOC_ARENA_MAX=2"),
            "kylver-shell.service must set MALLOC_ARENA_MAX=2"
        );
        assert!(
            shell_envs.contains(&"MALLOC_MMAP_THRESHOLD_=131072"),
            "kylver-shell.service must set MALLOC_MMAP_THRESHOLD_=131072"
        );

        // 4. data/kylver.desktop
        let desktop_raw = fs::read_to_string(repo_root.join("data/kylver.desktop"))
            .expect("read data/kylver.desktop");
        let desktop = parse_ini_sections(&desktop_raw);
        assert!(desktop.contains_key("Desktop Entry"));
        assert_eq!(
            ini_values(&desktop, "Desktop Entry", "Name"),
            vec!["Kylver"]
        );
        assert_eq!(
            ini_values(&desktop, "Desktop Entry", "Exec"),
            vec!["/usr/bin/kylver --session"]
        );
        assert_eq!(
            ini_values(&desktop, "Desktop Entry", "TryExec"),
            vec!["/usr/bin/kylver"]
        );
        assert_eq!(
            ini_values(&desktop, "Desktop Entry", "Type"),
            vec!["Application"]
        );
        assert_eq!(
            ini_values(&desktop, "Desktop Entry", "DesktopNames"),
            vec!["kylver"]
        );

        // 5. data/dbus/*.service.in
        let notif_dbus_raw =
            fs::read_to_string(repo_root.join("data/dbus/org.kylver.Notifications.service.in"))
                .expect("read data/dbus/org.kylver.Notifications.service.in");
        let notif_dbus = parse_ini_sections(&notif_dbus_raw);
        assert_eq!(
            ini_values(&notif_dbus, "D-BUS Service", "Name"),
            vec!["org.freedesktop.Notifications"]
        );
        assert_eq!(
            ini_values(&notif_dbus, "D-BUS Service", "SystemdService"),
            vec!["kylver-shell.service"]
        );

        let comp_dbus_raw =
            fs::read_to_string(repo_root.join("data/dbus/org.kylver.Compositor.service.in"))
                .expect("read data/dbus/org.kylver.Compositor.service.in");
        let comp_dbus = parse_ini_sections(&comp_dbus_raw);
        assert_eq!(
            ini_values(&comp_dbus, "D-BUS Service", "Name"),
            vec!["org.kylver.Compositor"]
        );
        assert_eq!(
            ini_values(&comp_dbus, "D-BUS Service", "SystemdService"),
            vec!["kylver.service"]
        );
    }

    #[test]
    fn dbus_bridge_redacts_status_and_blocks_commands_when_session_locked() {
        use kylver_core::{Action, Size};
        use smithay::reexports::wayland_server::Display;

        use crate::state::KylverState;

        let display = Display::<KylverState>::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "test-dbus-lock".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        let win_id = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: win_id });
        state.dispatch(Action::WindowMetadataChanged {
            id: win_id,
            app_id: "org.kylver.SecretNotes".to_owned(),
            title: "Top Secret Passwords".to_owned(),
        });
        assert_eq!(state.core.active_workspace(), 1);
        let initial_layout = state.core.active_layout_id().to_owned();

        // Start offline D-Bus bridge and verify unlocked snapshot exposes live windows.
        let mut bridge = DbusBridge::try_start_with_address(
            None,
            state.public_compositor_snapshot(),
            &state.theme_store.snapshot().tokens,
            state.state_revision,
            state.theme_store.revision(),
            None,
        );
        {
            let snap = bridge
                .snapshot
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(!snap.locked);
            assert_eq!(snap.windows.len(), 1);
            assert_eq!(snap.focused_window_id, Some(win_id.0));
        }

        // Lock session and poll bridge -> cached GetStatusJson snapshot MUST redact windows,
        // focused_window_id, and overview while marking `locked = true`.
        state.dispatch(Action::LockSession);
        state.dispatch(Action::SessionLockConfirmed);
        let _ = bridge.poll(&mut state);
        {
            let snap = bridge
                .snapshot
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(snap.locked, "D-Bus snapshot must report locked = true");
            assert!(
                snap.windows.is_empty(),
                "D-Bus GetStatusJson must redact all window titles/app_ids while locked"
            );
            assert_eq!(
                snap.focused_window_id, None,
                "D-Bus GetStatusJson must redact focused_window_id while locked"
            );
            assert_eq!(
                snap.overview, None,
                "D-Bus GetStatusJson must redact overview while locked"
            );
        }

        // All mutating D-Bus commands MUST be silently ignored while locked.
        apply_dbus_command(&mut state, DbusCommand::SwitchWorkspace(3));
        apply_dbus_command(&mut state, DbusCommand::CycleLayout);
        apply_dbus_command(&mut state, DbusCommand::SetLayout("floating".to_owned()));
        apply_dbus_command(&mut state, DbusCommand::ToggleLauncher("apps".to_owned()));
        apply_dbus_command(&mut state, DbusCommand::ReloadTheme);
        assert_eq!(
            state.core.active_workspace(),
            1,
            "D-Bus SwitchWorkspace must be blocked while locked"
        );
        assert_eq!(
            state.core.active_layout_id(),
            initial_layout,
            "D-Bus CycleLayout/SetLayout must be blocked while locked"
        );

        // Unlock -> poll restores live window snapshot and re-enables D-Bus commands.
        state.dispatch(Action::SessionUnlocked);
        let _ = bridge.poll(&mut state);
        {
            let snap = bridge
                .snapshot
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(!snap.locked);
            assert_eq!(snap.windows.len(), 1);
            assert_eq!(snap.focused_window_id, Some(win_id.0));
        }
        apply_dbus_command(&mut state, DbusCommand::SwitchWorkspace(2));
        assert_eq!(state.core.active_workspace(), 2);
    }

    #[test]
    fn untrusted_dbus_unlock_is_rejected_and_lock_sleep_commands_work_safely() {
        use std::sync::atomic::AtomicUsize;

        use kylver_core::{Action, DpmsMode, SessionLockPhase, Size};
        use smithay::reexports::wayland_server::Display;

        let display = Display::<KylverState>::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "test-dbus-lock-cmd".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        // CompositorDbusInterface::lock_session queues LockSession and invokes wake callback.
        let snapshot = Arc::new(RwLock::new(state.public_compositor_snapshot()));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_clone = Arc::clone(&wakes);
        let iface = CompositorDbusInterface {
            snapshot,
            cmd_tx,
            waker: Some(Arc::new(move || {
                wakes_clone.fetch_add(1, Ordering::Relaxed);
            })),
        };
        iface.lock_session();
        assert_eq!(cmd_rx.try_recv().ok(), Some(DbusCommand::LockSession));
        assert_eq!(wakes.load(Ordering::Relaxed), 1);

        // Unlocked -> LockSession transitions to Locking.
        assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);
        apply_dbus_command(&mut state, DbusCommand::LockSession);
        assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locking);

        // Security invariant: untrusted session-bus UnlockSession MUST NEVER unlock the session.
        apply_dbus_command(&mut state, DbusCommand::UnlockSession);
        assert!(
            state.core.is_locked(),
            "untrusted apply_dbus_command(UnlockSession) must never bypass session lock"
        );
        state.dispatch(Action::SessionLockConfirmed);
        apply_dbus_command(&mut state, DbusCommand::UnlockSession);
        assert_eq!(
            state.core.session_lock_phase(),
            SessionLockPhase::Locked,
            "untrusted apply_dbus_command(UnlockSession) must remain locked when Locked"
        );

        // SystemResume is ignored via untrusted session D-Bus while locked.
        state.dispatch(Action::SetDpms(DpmsMode::Off));
        assert!(!state.core.is_dpms_on());
        apply_dbus_command(&mut state, DbusCommand::SystemResume);
        assert!(!state.core.is_dpms_on());

        // Once unlocked, SystemResume wakes DPMS and PrepareForSleep triggers LockSession.
        state.dispatch(Action::SessionUnlocked);
        apply_dbus_command(&mut state, DbusCommand::SystemResume);
        assert!(state.core.is_dpms_on());
        apply_dbus_command(&mut state, DbusCommand::PrepareForSleep);
        assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locking);
    }
}
