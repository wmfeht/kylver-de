// SPDX-License-Identifier: MIT

//! Session D-Bus control plane (`org.kylver.Compositor`).
//!
//! Runs a lightweight single-threaded background `tokio` runtime that degrades gracefully to an
//! offline no-op whenever `DBUS_SESSION_BUS_ADDRESS` is absent or unreachable so headless and
//! isolated compositor runs never block or fail startup.
//!
//! XDG Desktop Portal settings (`org.freedesktop.impl.portal.Settings`) are served out-of-process
//! by `kylver-portal` (`org.freedesktop.impl.portal.desktop.kylver`), which queries
//! `org.kylver.Compositor.GetAppearanceSettings` and subscribes to
//! `org.kylver.Compositor.AppearanceChanged`.

use std::{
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
use zbus::{Address, Connection, fdo::RequestNameFlags};

use crate::state::KylverState;

/// Well-known session bus name claimed by the compositor control service.
pub const COMPOSITOR_BUS_NAME: &str = "org.kylver.Compositor";

/// D-Bus object path serving [`COMPOSITOR_INTERFACE_NAME`].
pub const COMPOSITOR_OBJECT_PATH: &str = "/org/kylver/Compositor";

/// D-Bus interface name for native compositor control and status queries.
pub const COMPOSITOR_INTERFACE_NAME: &str = "org.kylver.Compositor";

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

/// XDG Desktop Portal `contrast` value indicating higher contrast preference.
pub const CONTRAST_HIGHER: u32 = 1;

/// Upper bound on establishing the background D-Bus session connection.
const DBUS_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// Strongly typed appearance setting value tracked by [`PortalSettings`].
#[derive(Debug, Clone, PartialEq)]
pub enum PortalSettingValue {
    /// Unsigned 32-bit enum setting (`color-scheme`, `contrast`).
    U32(u32),
    /// Normalized sRGB `(r, g, b)` color triple in `[0.0, 1.0]` (`accent-color`).
    Rgb(f64, f64, f64),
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

/// Snapshot of appearance settings derived from [`SemanticTokens`] and published over
/// `org.kylver.Compositor` (`GetAppearanceSettings` / `AppearanceChanged`) for `kylver-portal`.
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

    /// Returns the `org.freedesktop.appearance` / `contrast` preference (`0` = no preference,
    /// `1` = higher contrast).
    #[must_use]
    pub const fn contrast(&self) -> u32 {
        self.contrast
    }

    /// Returns the wire tuple `(color_scheme, accent_color, contrast)` used by
    /// `org.kylver.Compositor.GetAppearanceSettings` and `AppearanceChanged`.
    #[must_use]
    pub const fn as_dbus_tuple(&self) -> (u32, (f64, f64, f64), u32) {
        (self.color_scheme, self.accent_color, self.contrast)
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
/// - `org.freedesktop.appearance` / `contrast`: `1` (higher contrast) when `tokens.name`
///   explicitly identifies a high-contrast theme preset, otherwise `0` (no preference).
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
    let contrast = if is_high_contrast_theme_name(&tokens.name) {
        CONTRAST_HIGHER
    } else {
        CONTRAST_NO_PREFERENCE
    };
    PortalSettings {
        color_scheme,
        accent_color,
        contrast,
    }
}

/// Returns `true` when `name` explicitly denotes a high-contrast theme preset (e.g.
/// `"high-contrast"`, `"kylver-high-contrast"`, `"High Contrast"`, `"kylver_hc"`).
#[must_use]
pub fn is_high_contrast_theme_name(name: &str) -> bool {
    let normalized = name.trim().to_ascii_lowercase().replace(['_', ' '], "-");
    normalized.contains("high-contrast")
        || normalized.contains("highcontrast")
        || normalized.split('-').any(|segment| segment == "hc")
}

fn normalize_rgb_channel(channel: f32) -> f64 {
    if channel.is_finite() {
        let clamped = f64::from(channel.clamp(0.0, 1.0));
        if clamped == 0.0 { 0.0 } else { clamped }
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

mod compositor_interface;

use compositor_interface::CompositorDbusInterface;

/// Non-blocking session D-Bus bridge hosting `org.kylver.Compositor` on a dedicated 1-thread
/// background `tokio` runtime.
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

        let mut bridge = Self {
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
        let Some((address, runtime)) = session_runtime(address) else {
            bridge.startup_settled.store(true, Ordering::Release);
            return bridge;
        };
        let (theme_tx, theme_rx) = tokio_mpsc::unbounded_channel();
        let interface = CompositorDbusInterface {
            snapshot: Arc::clone(&bridge.snapshot),
            portal_settings: Arc::clone(&bridge.portal_settings),
            cmd_tx,
            waker,
        };
        let task = DbusTask {
            last_emitted: initial_portal,
            theme_rx,
            shutdown: Arc::clone(&bridge.shutdown),
            connected: Arc::clone(&bridge.connected),
            startup_settled: Arc::clone(&bridge.startup_settled),
        };
        runtime.spawn(task.run(address, interface));
        bridge.runtime = Some(runtime);
        bridge.theme_tx = Some(theme_tx);
        bridge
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
            if guard.diff(&next).is_empty() {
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
    /// [`SemanticTokens`] back to `org.kylver.Compositor` without blocking the compositor loop.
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

fn session_runtime(address: Option<&str>) -> Option<(Address, tokio::runtime::Runtime)> {
    let Some(raw_addr) = address.map(str::trim).filter(|s| !s.is_empty()) else {
        debug!("DBUS_SESSION_BUS_ADDRESS is unset; D-Bus bridge running in offline no-op mode");
        return None;
    };

    let parsed_addr = match Address::try_from(raw_addr) {
        Ok(addr) => addr,
        Err(err) => {
            warn!(
                address = raw_addr,
                error = %err,
                "invalid DBUS_SESSION_BUS_ADDRESS; D-Bus bridge running in offline no-op mode"
            );
            return None;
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
            return None;
        }
    };
    Some((parsed_addr, runtime))
}

struct DbusTask {
    last_emitted: PortalSettings,
    theme_rx: tokio_mpsc::UnboundedReceiver<PortalSettings>,
    shutdown: Arc<Notify>,
    connected: Arc<AtomicBool>,
    startup_settled: Arc<AtomicBool>,
}

impl DbusTask {
    async fn run(self, address: Address, compositor_iface: CompositorDbusInterface) {
        let Self {
            mut last_emitted,
            mut theme_rx,
            shutdown,
            connected,
            startup_settled,
        } = self;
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

        claim_bus_name(&conn).await;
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
                    if !last_emitted.diff(&next).is_empty() {
                        emit_appearance_changed(&conn, &next).await;
                        last_emitted = next;
                    }
                }
            }
        }

        connected.store(false, Ordering::Release);
        drop(conn);
    }
}

async fn claim_bus_name(conn: &Connection) {
    match conn
        .request_name_with_flags(COMPOSITOR_BUS_NAME, RequestNameFlags::DoNotQueue.into())
        .await
    {
        Ok(_) => {
            info!(
                bus_name = COMPOSITOR_BUS_NAME,
                compositor_path = COMPOSITOR_OBJECT_PATH,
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
}

async fn emit_appearance_changed(conn: &Connection, updated: &PortalSettings) {
    let Ok(iface_ref) = conn
        .object_server()
        .interface::<_, CompositorDbusInterface>(COMPOSITOR_OBJECT_PATH)
        .await
    else {
        debug!("compositor interface not registered when emitting AppearanceChanged");
        return;
    };
    let emitter = iface_ref.signal_emitter();
    let (color_scheme, accent_color, contrast) = updated.as_dbus_tuple();
    if let Err(err) =
        CompositorDbusInterface::appearance_changed(emitter, color_scheme, accent_color, contrast)
            .await
    {
        debug!(
            color_scheme,
            contrast,
            error = %err,
            "failed to emit org.kylver.Compositor.AppearanceChanged"
        );
    }
}

#[cfg(test)]
mod tests;
