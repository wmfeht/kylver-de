// SPDX-License-Identifier: MIT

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
use zbus::{
    Address, Connection,
    fdo::{RequestNameFlags, RequestNameReply},
};

use crate::state::KylverState;

pub const COMPOSITOR_BUS_NAME: &str = "org.kylver.Compositor";

pub const COMPOSITOR_OBJECT_PATH: &str = "/org/kylver/Compositor";

pub const COMPOSITOR_INTERFACE_NAME: &str = "org.kylver.Compositor";

pub const APPEARANCE_NAMESPACE: &str = "org.freedesktop.appearance";

pub const COLOR_SCHEME_KEY: &str = "color-scheme";

pub const ACCENT_COLOR_KEY: &str = "accent-color";

pub const CONTRAST_KEY: &str = "contrast";

pub const COLOR_SCHEME_PREFER_DARK: u32 = 1;

pub const COLOR_SCHEME_PREFER_LIGHT: u32 = 2;

pub const CONTRAST_NO_PREFERENCE: u32 = 0;

pub const CONTRAST_HIGHER: u32 = 1;

const DBUS_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq)]
pub enum PortalSettingValue {
    U32(u32),
    Rgb(f64, f64, f64),
}

#[derive(Debug, Clone, PartialEq)]
pub struct PortalSettingChange {
    pub namespace: &'static str,
    pub key: &'static str,
    pub value: PortalSettingValue,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PortalSettings {
    color_scheme: u32,
    accent_color: (f64, f64, f64),
    contrast: u32,
}

impl PortalSettings {
    #[must_use]
    pub const fn color_scheme(&self) -> u32 {
        self.color_scheme
    }

    #[must_use]
    pub const fn accent_color(&self) -> (f64, f64, f64) {
        self.accent_color
    }

    #[must_use]
    pub const fn contrast(&self) -> u32 {
        self.contrast
    }

    #[must_use]
    pub const fn as_dbus_tuple(&self) -> (u32, (f64, f64, f64), u32) {
        (self.color_scheme, self.accent_color, self.contrast)
    }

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbusCommand {
    SwitchWorkspace(u32),
    CycleLayout,
    SetLayout(String),
    ToggleLauncher(String),
    ReloadTheme,
    LockSession,
    UnlockSession,
    PrepareForSleep,
    SystemResume,
}

pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

mod compositor_interface;

use compositor_interface::CompositorDbusInterface;

struct DbusStartOptions<'a> {
    address: Option<&'a str>,
    initial_snapshot: CompositorSnapshot,
    initial_tokens: &'a SemanticTokens,
    state_revision: u64,
    theme_revision: u64,
    waker: Option<WakeCallback>,
    replace_existing: bool,
}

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
    #[must_use]
    pub fn try_start(state: &KylverState) -> Self {
        Self::try_start_with_waker(state, None)
    }

    #[must_use]
    pub fn try_start_with_waker(state: &KylverState, waker: Option<WakeCallback>) -> Self {
        let address = std::env::var("DBUS_SESSION_BUS_ADDRESS")
            .ok()
            .filter(|v| !v.trim().is_empty());
        let theme_snap = state.theme_store.snapshot();
        Self::try_start_with_policy(DbusStartOptions {
            address: address.as_deref(),
            initial_snapshot: state.public_compositor_snapshot(),
            initial_tokens: &theme_snap.tokens,
            state_revision: state.state_revision,
            theme_revision: theme_snap.revision,
            waker,
            replace_existing: state.should_publish_activation_env(),
        })
    }

    #[must_use]
    pub fn try_start_with_address(
        address: Option<&str>,
        initial_snapshot: CompositorSnapshot,
        initial_tokens: &SemanticTokens,
        state_revision: u64,
        theme_revision: u64,
        waker: Option<WakeCallback>,
    ) -> Self {
        Self::try_start_with_policy(DbusStartOptions {
            address,
            initial_snapshot,
            initial_tokens,
            state_revision,
            theme_revision,
            waker,
            replace_existing: false,
        })
    }

    fn try_start_with_policy(opts: DbusStartOptions<'_>) -> Self {
        let DbusStartOptions {
            address,
            initial_snapshot,
            initial_tokens,
            state_revision,
            theme_revision,
            waker,
            replace_existing,
        } = opts;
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
            replace_existing,
        };
        runtime.spawn(task.run(address, interface));
        bridge.runtime = Some(runtime);
        bridge.theme_tx = Some(theme_tx);
        bridge
    }

    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn is_startup_settled(&self) -> bool {
        self.startup_settled.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn drain_commands(&self) -> Vec<DbusCommand> {
        let mut cmds = Vec::new();
        while let Ok(cmd) = self.cmd_rx.try_recv() {
            cmds.push(cmd);
        }
        cmds
    }

    pub fn update_snapshot(&self, snapshot: CompositorSnapshot) {
        let mut guard = self
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = snapshot;
    }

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
            let _ = state.request_managed_session_lock();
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
    replace_existing: bool,
}

impl DbusTask {
    async fn run(self, address: Address, compositor_iface: CompositorDbusInterface) {
        let Self {
            mut last_emitted,
            mut theme_rx,
            shutdown,
            connected,
            startup_settled,
            replace_existing,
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

        claim_bus_name(&conn, replace_existing).await;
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

type RequestNameFlagSet = <RequestNameFlags as std::ops::BitOr>::Output;

fn compositor_name_request_flags(replace_existing: bool) -> RequestNameFlagSet {
    let flags = RequestNameFlags::AllowReplacement | RequestNameFlags::DoNotQueue;
    if replace_existing {
        flags | RequestNameFlags::ReplaceExisting
    } else {
        flags
    }
}

async fn claim_bus_name(conn: &Connection, replace_existing: bool) {
    let flags = compositor_name_request_flags(replace_existing);
    match conn
        .request_name_with_flags(COMPOSITOR_BUS_NAME, flags)
        .await
    {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {
            info!(
                bus_name = COMPOSITOR_BUS_NAME,
                compositor_path = COMPOSITOR_OBJECT_PATH,
                replace_existing,
                "kylver session D-Bus bridge active"
            );
        }
        Ok(RequestNameReply::Exists | RequestNameReply::InQueue) => {
            warn!(
                bus_name = COMPOSITOR_BUS_NAME,
                replace_existing,
                "well-known D-Bus name already owned; continuing on unique bus name"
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
