//! XWayland (`X11`) window manager, override-redirect popup support, and bidirectional
//! Wayland ↔ X11 clipboard bridge for Steam, Proton/DXVK games, and legacy X11 apps.

use std::{
    collections::VecDeque,
    io::Write,
    os::fd::{AsFd, OwnedFd},
    process::Stdio,
    time::{Duration, Instant},
};

use anyhow::Context;
use kylver_core::{Action, Rect, ResizeEdges, WindowId};
use smithay::{
    reexports::{
        calloop::{EventLoop, RegistrationToken},
        wayland_server::{Resource, protocol::wl_surface::WlSurface},
    },
    utils::{Logical, Rectangle, SERIAL_COUNTER},
    wayland::{
        seat::WaylandFocus,
        selection::{
            SelectionTarget,
            data_device::{
                clear_data_device_selection, current_data_device_selection_userdata,
                request_data_device_client_selection, set_data_device_selection,
            },
            primary_selection::{
                clear_primary_selection, current_primary_selection_userdata,
                request_primary_client_selection, set_primary_selection,
            },
        },
        shell::xdg::ToplevelSurface,
        xwayland_keyboard_grab::XWaylandKeyboardGrabHandler,
        xwayland_shell::{XWaylandShellHandler, XWaylandShellState},
    },
    xwayland::{
        X11Surface, X11Wm, XWayland, XWaylandClientData, XWaylandEvent, XwmHandler,
        xwm::{
            Reorder, ResizeEdge, WmWindowProperty, WmWindowType, XwmId,
            settings::Value as XSettingsValue,
        },
    },
};
use tracing::{debug, info, warn};

use crate::{
    cursor_theme::CursorThemeCache,
    focus::FocusTarget,
    session::{CommandRunner, SessionEnvSync, SystemCommandRunner},
    state::{KylverState, SelectionOrigin},
};

/// Standard XSETTINGS unscaled DPI value (`96 DPI * 1024 = 98_304`).
pub const XSETTINGS_UNSCALED_DPI: i32 = 98_304;

/// Policy controlling how the compositor derives the XWayland client buffer scale factor and
/// XSETTINGS DPI hints from active Wayland output scales.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum XWaylandScaleMode {
    /// Rounds the maximum active output scale up to the next integer (`ceil(max_scale_120 / 120.0)`
    /// clamped to `1.0..=4.0`) so X11 applications render crisp HiDPI assets on 1.25x-4.0x outputs.
    #[default]
    Auto,
    /// Passes the exact fractional maximum output scale (`max_scale_120 / 120.0`, clamped to
    /// `1.0..=4.0`) directly to XWayland.
    Native,
    /// Forces legacy `1.0x` unscaled XWayland rendering.
    Unscaled,
}

/// Computes the effective XWayland client scale factor from the maximum active output
/// `max_scale_120` (in 1/120th units) and the configured [`XWaylandScaleMode`].
#[must_use]
pub fn compute_xwayland_scale(max_scale_120: u32, mode: XWaylandScaleMode) -> f64 {
    match mode {
        XWaylandScaleMode::Unscaled => 1.0,
        XWaylandScaleMode::Auto => (f64::from(max_scale_120.max(120)) / 120.0)
            .ceil()
            .clamp(1.0, 4.0),
        XWaylandScaleMode::Native => (f64::from(max_scale_120.max(120)) / 120.0).clamp(1.0, 4.0),
    }
}

/// Computes XSETTINGS DPI hints `(xft_dpi, gdk_window_scaling_factor, gdk_unscaled_dpi)` for an
/// effective XWayland `scale` factor (clamped to `1.0..=4.0`; non-finite values default to `1.0`).
#[must_use]
pub fn xft_dpi_for_scale(scale: f64) -> (i32, i32, i32) {
    let sanitized = if scale.is_finite() {
        scale.clamp(1.0, 4.0)
    } else {
        1.0
    };
    let xft_dpi = (96.0 * sanitized * 1024.0).round() as i32;
    let gdk_scale = (sanitized.round() as i32).clamp(1, 4);
    (xft_dpi, gdk_scale, XSETTINGS_UNSCALED_DPI)
}

/// Unified managed toplevel window backed by either native Wayland (`xdg_toplevel`) or XWayland
/// (`X11Surface`).
#[derive(Debug, Clone)]
pub enum ManagedWindow {
    /// Native Wayland `xdg_toplevel`.
    Wayland(ToplevelSurface),
    /// XWayland-managed `X11Surface` (e.g. Steam, Proton games, legacy X11 apps).
    X11(X11Surface),
}

impl ManagedWindow {
    /// Returns the underlying `wl_surface` when currently associated.
    #[must_use]
    pub fn wl_surface(&self) -> Option<WlSurface> {
        match self {
            Self::Wayland(t) => Some(t.wl_surface().clone()),
            Self::X11(x) => x.wl_surface(),
        }
    }

    /// Returns the native `xdg_toplevel`, if this is a Wayland window.
    #[must_use]
    pub const fn as_wayland(&self) -> Option<&ToplevelSurface> {
        match self {
            Self::Wayland(t) => Some(t),
            Self::X11(_) => None,
        }
    }

    /// Returns the `X11Surface`, if this is an XWayland window.
    #[must_use]
    pub const fn as_x11(&self) -> Option<&X11Surface> {
        match self {
            Self::Wayland(_) => None,
            Self::X11(x) => Some(x),
        }
    }
}

/// Bounded exponential-backoff and sliding-window circuit-breaker policy governing automatic
/// `Xwayland` crash recovery in [`XWaylandSupervisor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XWaylandRestartPolicy {
    /// Backoff delay before the first restart attempt (`500ms` by default).
    pub initial_backoff: Duration,
    /// Upper bound on exponential restart backoff (`8s` by default).
    pub max_backoff: Duration,
    /// Continuous healthy runtime required after readiness before the consecutive failure streak
    /// resets (`30s` by default).
    pub healthy_reset_window: Duration,
    /// Maximum restarts allowed within [`Self::crash_window`] before the circuit breaker opens
    /// (`5` by default). Set to `0` to disable circuit-breaker tripping.
    pub max_restarts_in_window: usize,
    /// Sliding time window used to count recent restarts for circuit-breaker tripping (`60s` by
    /// default).
    pub crash_window: Duration,
}

impl Default for XWaylandRestartPolicy {
    fn default() -> Self {
        Self {
            initial_backoff: Duration::from_millis(500),
            max_backoff: Duration::from_secs(8),
            healthy_reset_window: Duration::from_secs(30),
            max_restarts_in_window: 5,
            crash_window: Duration::from_secs(60),
        }
    }
}

impl XWaylandRestartPolicy {
    /// Computes the bounded exponential backoff delay for 1-based restart `attempt`.
    ///
    /// With default settings this produces `500ms`, `1s`, `2s`, `4s`, `8s`, `8s`, ...
    #[must_use]
    pub fn backoff_for_attempt(&self, attempt: u32) -> Duration {
        let shift = attempt.saturating_sub(1).min(30);
        let factor = 1_u32.checked_shl(shift).unwrap_or(u32::MAX);
        self.initial_backoff
            .saturating_mul(factor)
            .min(self.max_backoff)
    }
}

/// Live lifecycle status tracked by [`XWaylandSupervisor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XWaylandSupervisorStatus {
    /// `Xwayland` was spawned and is awaiting `XWaylandEvent::Ready` / `X11Wm` startup.
    Starting,
    /// `Xwayland` and [`X11Wm`] are active and serving X11 clients.
    Running,
    /// Previous `Xwayland` instance exited unexpectedly; waiting until `restart_at` to respawn.
    BackoffPending {
        /// 1-based consecutive failure attempt number for the current backoff streak.
        attempt: u32,
        /// Monotonic timestamp when the respawn becomes due.
        restart_at: Instant,
    },
    /// Crash-loop circuit breaker opened after reaching the sliding-window restart cap;
    /// automatic respawns are halted.
    CircuitOpen {
        /// Number of restarts already recorded within [`XWaylandRestartPolicy::crash_window`].
        restarts_in_window: usize,
    },
    /// Intentional compositor shutdown is in progress; automatic restarts are permanently
    /// suppressed.
    Shutdown,
}

/// Outcome returned by [`XWaylandSupervisor::record_failure`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XWaylandRestartDecision {
    /// A respawn has been scheduled after the computed exponential `backoff`.
    Scheduled {
        /// 1-based consecutive failure attempt number for the current backoff streak.
        attempt: u32,
        /// Backoff delay before respawning `Xwayland`.
        backoff: Duration,
        /// Monotonic timestamp when the respawn becomes due.
        restart_at: Instant,
    },
    /// The sliding-window restart cap has been reached and automatic restarts are halted.
    CircuitOpened {
        /// Number of restarts already recorded within [`XWaylandRestartPolicy::crash_window`].
        restarts_in_window: usize,
    },
    /// Restart scheduling was suppressed because [`XWaylandSupervisor::shutdown`] was called.
    Suppressed,
}

/// Clock-injected bounded crash-recovery state machine for [`XWaylandHost`].
#[derive(Debug, Clone)]
pub struct XWaylandSupervisor {
    policy: XWaylandRestartPolicy,
    status: XWaylandSupervisorStatus,
    ready_at: Option<Instant>,
    consecutive_failures: u32,
    recent_restarts: VecDeque<Instant>,
    restart_count: u32,
    shutting_down: bool,
}

impl Default for XWaylandSupervisor {
    fn default() -> Self {
        Self::new(XWaylandRestartPolicy::default())
    }
}

impl XWaylandSupervisor {
    /// Creates a new [`XWaylandSupervisor`] in [`XWaylandSupervisorStatus::Starting`] with the
    /// given `policy`.
    #[must_use]
    pub fn new(policy: XWaylandRestartPolicy) -> Self {
        Self {
            policy,
            status: XWaylandSupervisorStatus::Starting,
            ready_at: None,
            consecutive_failures: 0,
            recent_restarts: VecDeque::new(),
            restart_count: 0,
            shutting_down: false,
        }
    }

    /// Returns the active [`XWaylandRestartPolicy`].
    #[must_use]
    pub const fn policy(&self) -> XWaylandRestartPolicy {
        self.policy
    }

    /// Returns the current [`XWaylandSupervisorStatus`].
    #[must_use]
    pub const fn status(&self) -> XWaylandSupervisorStatus {
        self.status
    }

    /// Returns `true` once [`Self::shutdown`] has been called.
    #[must_use]
    pub const fn is_shutting_down(&self) -> bool {
        self.shutting_down
    }

    /// Returns the cumulative number of `Xwayland` respawns recorded by this supervisor.
    #[must_use]
    pub const fn restart_count(&self) -> u32 {
        self.restart_count
    }

    /// Marks the currently spawned `Xwayland` instance as ready and serving [`X11Wm`] at `now`.
    pub fn note_ready(&mut self, now: Instant) {
        if self.shutting_down {
            return;
        }
        self.ready_at = Some(now);
        self.status = XWaylandSupervisorStatus::Running;
    }

    /// Updates healthy-uptime bookkeeping while `Xwayland` is running, resetting the consecutive
    /// failure streak once continuous uptime reaches
    /// [`XWaylandRestartPolicy::healthy_reset_window`].
    pub fn note_healthy_tick(&mut self, now: Instant) {
        if self.shutting_down {
            return;
        }
        if let Some(ready_at) = self.ready_at
            && now.saturating_duration_since(ready_at) >= self.policy.healthy_reset_window
        {
            self.consecutive_failures = 0;
        }
    }

    /// Records an unexpected `Xwayland` startup error, X11WM disconnect, or failed respawn at
    /// `now` and decides whether to schedule a backed-off restart or open the circuit breaker.
    pub fn record_failure(&mut self, now: Instant) -> XWaylandRestartDecision {
        if self.shutting_down {
            self.status = XWaylandSupervisorStatus::Shutdown;
            return XWaylandRestartDecision::Suppressed;
        }

        if let XWaylandSupervisorStatus::CircuitOpen { restarts_in_window } = self.status {
            return XWaylandRestartDecision::CircuitOpened { restarts_in_window };
        }

        if let Some(ready_at) = self.ready_at.take()
            && now.saturating_duration_since(ready_at) >= self.policy.healthy_reset_window
        {
            self.consecutive_failures = 0;
        }

        while let Some(&oldest) = self.recent_restarts.front() {
            if now.saturating_duration_since(oldest) >= self.policy.crash_window {
                let _ = self.recent_restarts.pop_front();
            } else {
                break;
            }
        }

        let restarts_in_window = self.recent_restarts.len();
        if self.policy.max_restarts_in_window > 0
            && restarts_in_window >= self.policy.max_restarts_in_window
        {
            self.status = XWaylandSupervisorStatus::CircuitOpen { restarts_in_window };
            warn!(
                restarts_in_window,
                window_secs = self.policy.crash_window.as_secs(),
                "XWayland crash-loop circuit breaker opened; automatic restarts halted"
            );
            return XWaylandRestartDecision::CircuitOpened { restarts_in_window };
        }

        self.recent_restarts.push_back(now);
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        let attempt = self.consecutive_failures;
        let backoff = self.policy.backoff_for_attempt(attempt);
        let restart_at = now.checked_add(backoff).unwrap_or(now);
        self.status = XWaylandSupervisorStatus::BackoffPending {
            attempt,
            restart_at,
        };
        info!(
            attempt,
            backoff_ms = backoff.as_millis(),
            restarts_in_window = self.recent_restarts.len(),
            "scheduled supervised XWayland restart"
        );
        XWaylandRestartDecision::Scheduled {
            attempt,
            backoff,
            restart_at,
        }
    }

    /// Returns `true` when a scheduled restart backoff timer has elapsed at `now`.
    #[must_use]
    pub fn is_restart_due(&self, now: Instant) -> bool {
        if self.shutting_down {
            return false;
        }
        matches!(
            self.status,
            XWaylandSupervisorStatus::BackoffPending { restart_at, .. } if now >= restart_at
        )
    }

    /// Marks that a replacement `Xwayland` instance has been spawned and is awaiting readiness.
    pub fn note_respawned(&mut self, _now: Instant) {
        if self.shutting_down {
            return;
        }
        self.ready_at = None;
        self.restart_count = self.restart_count.saturating_add(1);
        self.status = XWaylandSupervisorStatus::Starting;
    }

    /// Returns the remaining duration until the next scheduled restart wakeup, or `None` when no
    /// backoff timer is pending.
    #[must_use]
    pub fn next_wakeup(&self, now: Instant) -> Option<Duration> {
        if self.shutting_down {
            return None;
        }
        match self.status {
            XWaylandSupervisorStatus::BackoffPending { restart_at, .. } => {
                Some(restart_at.saturating_duration_since(now))
            }
            _ => None,
        }
    }

    /// Marks the supervisor as shutting down, canceling any pending backoff timer and suppressing
    /// all future restarts.
    pub fn shutdown(&mut self) {
        self.shutting_down = true;
        self.ready_at = None;
        self.status = XWaylandSupervisorStatus::Shutdown;
    }
}

/// Hosts the `Xwayland` child process, its Smithay [`X11Wm`], and bounded crash-recovery
/// supervision on a dedicated `calloop` event loop whose readiness fd can be embedded cleanly
/// into both `drm` (`epoll_wait`) and `nested` (`winit`) backends.
pub struct XWaylandHost {
    event_loop: EventLoop<'static, KylverState>,
    source_token: Option<RegistrationToken>,
    supervisor: XWaylandSupervisor,
}

impl XWaylandHost {
    /// Spawns `Xwayland` with the default [`XWaylandRestartPolicy`] and registers its readiness
    /// handler to bring up [`X11Wm`] automatically.
    ///
    /// # Errors
    /// Returns an error if `Xwayland` is not installed/executable or the calloop registration fails.
    pub fn start(state: &mut KylverState) -> anyhow::Result<Self> {
        Self::start_with_policy(state, XWaylandRestartPolicy::default())
    }

    /// Spawns `Xwayland` with an explicit [`XWaylandRestartPolicy`] and registers its readiness
    /// handler to bring up [`X11Wm`] automatically.
    ///
    /// # Errors
    /// Returns an error if `Xwayland` is not installed/executable or the calloop registration fails.
    pub fn start_with_policy(
        state: &mut KylverState,
        policy: XWaylandRestartPolicy,
    ) -> anyhow::Result<Self> {
        let event_loop: EventLoop<'static, KylverState> =
            EventLoop::try_new().context("failed to create XWayland calloop EventLoop")?;
        state.xwayland_loop_handle = Some(event_loop.handle());
        state.xwayland_needs_restart = false;

        let token = spawn_xwayland_source(&event_loop, state)?;

        Ok(Self {
            event_loop,
            source_token: Some(token),
            supervisor: XWaylandSupervisor::new(policy),
        })
    }

    /// Clones the underlying `epoll` file descriptor for zero-CPU readiness polling in `drm.rs`.
    ///
    /// # Errors
    /// Returns an error if duplicating the poll fd fails.
    pub fn poll_fd(&self) -> anyhow::Result<OwnedFd> {
        self.event_loop
            .as_fd()
            .try_clone_to_owned()
            .context("failed to clone XWayland calloop poll fd")
    }

    /// Returns a read-only view of the bounded [`XWaylandSupervisor`] state machine.
    #[must_use]
    pub const fn supervisor(&self) -> &XWaylandSupervisor {
        &self.supervisor
    }

    /// Returns the remaining duration until the next scheduled XWayland restart attempt, or `None`
    /// when no restart backoff is pending.
    #[must_use]
    pub fn next_wakeup(&self, now: Instant) -> Option<Duration> {
        self.supervisor.next_wakeup(now)
    }

    /// Marks the XWayland host as shutting down so intentional teardown never schedules a restart,
    /// and detaches the active XWayland event source.
    pub fn shutdown(&mut self, state: &mut KylverState) {
        self.supervisor.shutdown();
        state.xwayland_needs_restart = false;
        if let Some(token) = self.source_token.take() {
            self.event_loop.handle().remove(token);
        }
        let _ = self.event_loop.dispatch(Some(Duration::ZERO), state);
        state.xwayland_needs_restart = false;
    }

    /// Drains all pending XWayland / X11WM events without blocking and drives bounded crash
    /// recovery whenever a scheduled restart becomes due.
    pub fn dispatch(&mut self, state: &mut KylverState) {
        if let Err(err) = self.event_loop.dispatch(Some(Duration::ZERO), state) {
            warn!(error = %err, "XWayland event loop dispatch error");
        }

        if self.supervisor.is_shutting_down() {
            state.xwayland_needs_restart = false;
            return;
        }

        let now = Instant::now();

        if state.xwm.is_some() && !state.xwayland_needs_restart {
            match self.supervisor.status() {
                XWaylandSupervisorStatus::Starting => self.supervisor.note_ready(now),
                XWaylandSupervisorStatus::Running => self.supervisor.note_healthy_tick(now),
                XWaylandSupervisorStatus::BackoffPending { .. }
                | XWaylandSupervisorStatus::CircuitOpen { .. }
                | XWaylandSupervisorStatus::Shutdown => {}
            }
        }

        let needs_restart = std::mem::take(&mut state.xwayland_needs_restart);
        if needs_restart
            && matches!(
                self.supervisor.status(),
                XWaylandSupervisorStatus::Starting | XWaylandSupervisorStatus::Running
            )
        {
            self.detach_active_source(state);
            let _ = self.supervisor.record_failure(now);
        }

        if self.supervisor.is_restart_due(now) {
            self.detach_active_source(state);
            match spawn_xwayland_source(&self.event_loop, state) {
                Ok(token) => {
                    self.source_token = Some(token);
                    self.supervisor.note_respawned(now);
                    state.xwayland_restart_count = state.xwayland_restart_count.saturating_add(1);
                    state.push_shell_state_snapshot();
                    info!(
                        restart_count = state.xwayland_restart_count,
                        "respawned XWayland server"
                    );
                }
                Err(err) => {
                    warn!(error = %err, "failed to respawn XWayland server");
                    let _ = self.supervisor.record_failure(now);
                }
            }
        }
    }

    fn detach_active_source(&mut self, state: &mut KylverState) {
        if let Some(token) = self.source_token.take() {
            self.event_loop.handle().remove(token);
            let _ = self.event_loop.dispatch(Some(Duration::ZERO), state);
            state.xwayland_needs_restart = false;
        }
    }
}

fn apply_scaled_x11_cursor(wm: &mut X11Wm, scale_120: u32, theme: &str, size: u32) {
    let mut cursor_cache = CursorThemeCache::from_env();
    let _ = cursor_cache.reload(theme.to_owned(), size);
    let default_cursor =
        cursor_cache.get_for_scale(smithay::input::pointer::CursorIcon::Default, scale_120);
    let cw = u16::try_from(default_cursor.width).unwrap_or(24);
    let ch = u16::try_from(default_cursor.height).unwrap_or(24);
    let hx = u16::try_from(default_cursor.hotspot_x.max(0)).unwrap_or(0);
    let hy = u16::try_from(default_cursor.hotspot_y.max(0)).unwrap_or(0);
    if let Err(err) = wm.set_cursor(
        &default_cursor.argb8888_premul,
        (cw, ch).into(),
        (hx, hy).into(),
    ) {
        debug!(error = %err, "failed to set scaled XWayland root cursor");
    }
}

/// Maximum accepted byte length for a cursor theme identifier.
pub const MAX_CURSOR_THEME_BYTES: usize = 128;

/// Returns `true` if `theme` (after trimming surrounding whitespace) is a safe, valid XCursor
/// theme identifier: non-empty, at most [`MAX_CURSOR_THEME_BYTES`] bytes, containing no control
/// characters, `'='`, `'/'`, or `'\\'`, and not `"."` or `".."`.
#[must_use]
pub fn is_valid_cursor_theme(theme: &str) -> bool {
    let trimmed = theme.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_CURSOR_THEME_BYTES
        || trimmed == "."
        || trimmed == ".."
    {
        return false;
    }
    !trimmed
        .chars()
        .any(|c| c.is_control() || matches!(c, '=' | '/' | '\\'))
}

/// Sanitizes a cursor theme identifier, returning the trimmed value when valid under
/// [`is_valid_cursor_theme`] or `"default"` otherwise.
#[must_use]
pub fn sanitize_cursor_theme(theme: &str) -> &str {
    let trimmed = theme.trim();
    if is_valid_cursor_theme(trimmed) {
        trimmed
    } else {
        "default"
    }
}

/// Asynchronously updates `XCURSOR_THEME` and `XCURSOR_SIZE` in the D-Bus and `systemd --user`
/// activation environments without blocking the compositor event loop.
pub fn sync_cursor_activation_environment(theme: &str, size: u32) {
    let effective_theme = sanitize_cursor_theme(theme);
    let size_str = size.to_string();
    let mut envs = std::collections::BTreeMap::new();
    envs.insert("XCURSOR_THEME".to_owned(), effective_theme.to_owned());
    envs.insert("XCURSOR_SIZE".to_owned(), size_str.clone());

    let runner = SystemCommandRunner;
    let theme_arg = format!("XCURSOR_THEME={effective_theme}");
    let size_arg = format!("XCURSOR_SIZE={size_str}");
    if let Err(err) = runner.spawn_detached(
        "systemctl",
        &[
            "--user",
            "set-environment",
            theme_arg.as_str(),
            size_arg.as_str(),
        ],
        &std::collections::BTreeMap::new(),
    ) {
        debug!(
            theme = effective_theme,
            size,
            error = %err,
            "failed to spawn systemctl --user set-environment for cursor update"
        );
    }
    if let Err(err) = runner.spawn_detached(
        "dbus-update-activation-environment",
        &["--systemd", "XCURSOR_THEME", "XCURSOR_SIZE"],
        &envs,
    ) {
        debug!(
            theme = effective_theme,
            size,
            error = %err,
            "failed to spawn dbus-update-activation-environment for cursor update"
        );
    }
}

/// Maximum duration allowed for a best-effort `xrdb -nocpp -merge` helper before terminating it.
const XRDB_MERGE_TIMEOUT: Duration = Duration::from_secs(2);

/// Poll interval used while waiting for `xrdb -nocpp -merge` to exit within [`XRDB_MERGE_TIMEOUT`].
const XRDB_POLL_INTERVAL: Duration = Duration::from_millis(20);

fn publish_xft_dpi_async(x_display: String, dpi: i32) {
    let payload = format!("Xft.dpi: {dpi}\n");
    if let Err(err) = std::thread::Builder::new()
        .name("kylver-xrdb".to_owned())
        .spawn(move || {
            let mut child = match crate::rlimit::command("xrdb")
                .args(["-nocpp", "-merge"])
                .env("DISPLAY", &x_display)
                .env_remove("WAYLAND_SOCKET")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(child) => child,
                Err(err) => {
                    debug!(error = %err, x_display = %x_display, "xrdb unavailable; skipped Xft.dpi merge");
                    return;
                }
            };
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(payload.as_bytes());
            }
            let deadline = Instant::now() + XRDB_MERGE_TIMEOUT;
            loop {
                match child.try_wait() {
                    Ok(Some(_status)) => break,
                    Ok(None) => {
                        if Instant::now() >= deadline {
                            warn!(
                                x_display = %x_display,
                                timeout_ms = XRDB_MERGE_TIMEOUT.as_millis(),
                                "xrdb -nocpp -merge timed out; terminating stalled child"
                            );
                            let _ = child.kill();
                            let _ = child.wait();
                            break;
                        }
                        std::thread::sleep(XRDB_POLL_INTERVAL);
                    }
                    Err(err) => {
                        debug!(error = %err, x_display = %x_display, "failed polling xrdb child status");
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        })
    {
        debug!(error = %err, "failed to spawn background xrdb helper thread");
    }
}

fn target_xwayland_scale(state: &KylverState) -> f64 {
    let max_scale_120 = state
        .outputs
        .iter()
        .filter(|out| out.is_independent())
        .map(|out| out.info.scale_120.max(60))
        .max()
        .unwrap_or(120);
    compute_xwayland_scale(max_scale_120, state.xwayland_scale_mode)
}

fn x11_surface_bounds(surface: &X11Surface) -> Rect {
    let geo = surface.geometry();
    Rect::new(
        geo.loc.x as f32,
        geo.loc.y as f32,
        geo.size.w.max(1) as f32,
        geo.size.h.max(1) as f32,
    )
}

fn spawn_xwayland_source(
    event_loop: &EventLoop<'static, KylverState>,
    state: &KylverState,
) -> anyhow::Result<RegistrationToken> {
    let loop_handle = event_loop.handle();
    let wm_handle = event_loop.handle();

    let (xcursor_theme, cursor_size_px) = state.effective_cursor_config();
    let xcursor_size = cursor_size_px.to_string();
    let (xwayland, client) = XWayland::spawn(
        &state.display_handle,
        None,
        [
            ("XCURSOR_SIZE", xcursor_size.as_str()),
            ("XCURSOR_THEME", xcursor_theme.as_str()),
        ],
        true,
        Stdio::null(),
        Stdio::null(),
        |_| (),
    )
    .context("failed to spawn Xwayland (is xorg-xwayland installed?)")?;

    let initial_scale = target_xwayland_scale(state);
    if let Some(data) = client.get_data::<XWaylandClientData>() {
        data.compositor_state.set_client_scale(initial_scale);
    }

    let xwayland_client = client.clone();
    let token = loop_handle
        .insert_source(xwayland, move |event, (), state| match event {
            XWaylandEvent::Ready {
                x11_socket,
                display_number,
            } => {
                let display_str = format!(":{display_number}");
                match X11Wm::start_wm(wm_handle.clone(), x11_socket, xwayland_client.clone()) {
                    Ok(wm) => {
                        state.xwm = Some(wm);
                        state.xwayland_display = Some(display_str.clone());
                        state.xwayland_client = Some(xwayland_client.clone());
                        state.xwayland_needs_restart = false;
                        state.last_xwayland_xft_dpi = None;
                        state.sync_xwayland_scale();
                        state.push_shell_state_snapshot();
                        if !state.headless_mode {
                            SessionEnvSync::new().publish_xwayland_display(&display_str);
                        }
                        info!(
                            display = %display_str,
                            "XWayland ready (Steam and X11 apps enabled)"
                        );
                    }
                    Err(err) => {
                        warn!(error = %err, "failed to start Smithay X11Wm");
                        state.xwm = None;
                        state.xwayland_display = None;
                        state.xwayland_client = None;
                        state.last_xwayland_xft_dpi = None;
                        state.xwayland_needs_restart = true;
                        state.push_shell_state_snapshot();
                    }
                }
            }
            XWaylandEvent::Error => {
                warn!("XWayland server exited unexpectedly during startup");
                state.xwm = None;
                state.xwayland_display = None;
                state.xwayland_client = None;
                state.last_xwayland_xft_dpi = None;
                state.xwayland_needs_restart = true;
                state.push_shell_state_snapshot();
            }
        })
        .map_err(|err| anyhow::anyhow!("failed to insert XWayland event source: {err}"))?;

    Ok(token)
}

impl XWaylandShellHandler for KylverState {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell_state
    }

    fn surface_associated(&mut self, _xwm: XwmId, wl_surface: WlSurface, surface: X11Surface) {
        let bounds = x11_surface_bounds(&surface);
        self.update_surface_outputs(&wl_surface, bounds);
        if let Some(&win_id) = self.x11_to_window.get(&surface.window_id()) {
            self.surface_to_window.insert(wl_surface.id(), win_id);
            self.sync_window_output_membership(win_id);
            if !self.core.is_locked() && self.core.focused_window() == Some(win_id) {
                if let Some(xwm) = self.xwm.as_mut() {
                    let _ = xwm.raise_window(&surface);
                }
                if self.shell.exclusive_keyboard_surface().is_none() {
                    let keyboard = self.keyboard.clone();
                    if keyboard.is_grabbed() {
                        keyboard.unset_grab(self);
                    }
                    // Force a fresh `X11Surface::enter` now that `wl_surface` is bound so both X11
                    // `SetInputFocus` / `WM_TAKE_FOCUS` and Wayland `wl_keyboard::enter` are sent.
                    let s1 = SERIAL_COUNTER.next_serial();
                    keyboard.set_focus(self, None, s1);
                    let s2 = SERIAL_COUNTER.next_serial();
                    keyboard.set_focus(self, Some(FocusTarget::X11(surface)), s2);
                }
            }
        }
        self.needs_redraw = true;
    }
}

impl XWaylandKeyboardGrabHandler for KylverState {
    fn keyboard_focus_for_xsurface(&self, surface: &WlSurface) -> Option<Self::KeyboardFocus> {
        if self.core.is_locked() {
            return None;
        }
        if let Some(&win_id) = self.surface_to_window.get(&surface.id())
            && let Some(ManagedWindow::X11(x11)) = self.windows.get(&win_id)
        {
            return Some(FocusTarget::X11(x11.clone()));
        }
        if let Some(or_win) = self
            .override_redirect_windows
            .iter()
            .rev()
            .find(|w| w.wl_surface().as_ref() == Some(surface))
        {
            return Some(FocusTarget::X11(or_win.clone()));
        }
        Some(FocusTarget::Wayland(surface.clone()))
    }
}

impl XwmHandler for KylverState {
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        self.xwm
            .as_mut()
            .expect("X11Wm active during XwmHandler callback")
    }

    fn new_window(&mut self, _xwm: XwmId, window: X11Surface) {
        debug!(x11_id = window.window_id(), "new X11 window created");
    }

    fn new_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        debug!(
            x11_id = window.window_id(),
            "new X11 override-redirect window created"
        );
    }

    fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Err(err) = window.set_mapped(true) {
            warn!(
                x11_id = window.window_id(),
                error = %err,
                "failed to map X11 window"
            );
            return;
        }
        self.register_managed_x11_window(window);
    }

    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let x11_id = window.window_id();
        if let Some(wl) = window.wl_surface() {
            let bounds = x11_surface_bounds(&window);
            self.update_surface_outputs(&wl, bounds);
        }
        if !self
            .override_redirect_windows
            .iter()
            .any(|w| w.window_id() == x11_id)
        {
            self.override_redirect_windows.push(window);
        }
        self.sync_pointer_focus_if_changed(self.elapsed_ms());
        self.needs_redraw = true;
    }

    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        if !window.is_override_redirect() {
            let _ = window.set_mapped(false);
        }
        self.remove_x11_window(&window);
    }

    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.remove_x11_window(&window);
    }

    fn configure_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        let current = window.geometry();
        let req_x = x.unwrap_or(current.loc.x);
        let req_y = y.unwrap_or(current.loc.y);
        let req_w = w
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(current.size.w)
            .max(1);
        let req_h = h
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(current.size.h)
            .max(1);

        if window.is_override_redirect() {
            let _ = window.configure(Rectangle::new((req_x, req_y).into(), (req_w, req_h).into()));
            if let Some(wl) = window.wl_surface() {
                self.update_surface_outputs(
                    &wl,
                    Rect::new(req_x as f32, req_y as f32, req_w as f32, req_h as f32),
                );
            }
            self.sync_pointer_focus_if_changed(self.elapsed_ms());
            self.needs_redraw = true;
            return;
        }

        if let Some(&win_id) = self.x11_to_window.get(&window.window_id()) {
            let allow_client_rect = self.core.is_floating_layout()
                || self.core.window(win_id).is_some_and(|w| w.floating);
            if allow_client_rect {
                let insets = crate::ssd_input::floating_window_ssd_insets(
                    self,
                    win_id,
                    kylver_ssd::SsdNegotiationPolicy::default(),
                );
                let out = self.core.output_size();
                let top = self.core.top_inset();
                let max_w = (out.width as f32).max(1.0);
                let max_h = ((out.height - top).max(1)) as f32;
                let outer_w = (req_w as f32 + insets.left + insets.right).min(max_w);
                let outer_h = (req_h as f32 + insets.top + insets.bottom).min(max_h);
                let outer_x = (req_x as f32 - insets.left).clamp(0.0, (max_w - outer_w).max(0.0));
                let outer_y = (req_y as f32 - insets.top)
                    .clamp(top as f32, (out.height as f32 - outer_h).max(top as f32));
                let outer_rect = Rect::new(outer_x, outer_y, outer_w, outer_h);
                self.dispatch(Action::SetFloatingRect {
                    id: win_id,
                    rect: outer_rect,
                });
                let content_rect = insets.content_rect(outer_rect);
                let content_w = (content_rect.width.round() as i32).max(1);
                let content_h = (content_rect.height.round() as i32).max(1);
                self.dispatch(Action::WindowCommittedSize {
                    id: win_id,
                    size: kylver_core::Size::new(content_w, content_h),
                });
                let x11_rect = Rectangle::new(
                    (content_rect.x.round() as i32, content_rect.y.round() as i32).into(),
                    (content_w, content_h).into(),
                );
                let _ = window.configure(x11_rect);
            } else if let Some(pose) = self.core.window(win_id).map(|w| w.desired_pose.clone()) {
                // Keep compositor's authoritative tiled content geometry so menus align properly.
                let insets = crate::ssd_input::desired_window_content_insets(
                    self,
                    win_id,
                    kylver_ssd::SsdNegotiationPolicy::default(),
                );
                let content_rect = insets.content_rect(pose.rect);
                let rect = Rectangle::new(
                    (content_rect.x.round() as i32, content_rect.y.round() as i32).into(),
                    (
                        (content_rect.width.round() as i32).max(1),
                        (content_rect.height.round() as i32).max(1),
                    )
                        .into(),
                );
                let _ = window.configure(rect);
            }
        } else {
            let _ = window.configure(Rectangle::new((req_x, req_y).into(), (req_w, req_h).into()));
        }
        self.needs_redraw = true;
    }

    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        geometry: Rectangle<i32, Logical>,
        _above: Option<u32>,
    ) {
        if window.is_override_redirect()
            && let Some(wl) = window.wl_surface()
        {
            self.update_surface_outputs(
                &wl,
                Rect::new(
                    geometry.loc.x as f32,
                    geometry.loc.y as f32,
                    geometry.size.w.max(1) as f32,
                    geometry.size.h.max(1) as f32,
                ),
            );
        }
        self.needs_redraw = true;
    }

    fn property_notify(&mut self, _xwm: XwmId, window: X11Surface, property: WmWindowProperty) {
        if matches!(property, WmWindowProperty::Title | WmWindowProperty::Class)
            && let Some(&win_id) = self.x11_to_window.get(&window.window_id())
        {
            let _ = self.sync_window_metadata(win_id);
        }
    }

    fn maximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            self.dispatch(Action::SetMaximized {
                id,
                maximized: true,
            });
        } else {
            let _ = window.set_maximized(true);
            self.sync_x11_geometries();
        }
    }

    fn unmaximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            self.dispatch(Action::SetMaximized {
                id,
                maximized: false,
            });
        } else {
            let _ = window.set_maximized(false);
            self.sync_x11_geometries();
        }
    }

    fn fullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let _ = window.set_fullscreen(true);
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            self.dispatch(Action::SetFullscreen {
                id,
                fullscreen: true,
            });
        }
    }

    fn unfullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let _ = window.set_fullscreen(false);
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            self.dispatch(Action::SetFullscreen {
                id,
                fullscreen: false,
            });
        }
    }

    fn resize_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _button: u32,
        resize_edge: ResizeEdge,
    ) {
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            let pointer = (
                self.pointer_location.x as f32,
                self.pointer_location.y as f32,
            );
            let edges = match resize_edge {
                ResizeEdge::Top => ResizeEdges::TOP,
                ResizeEdge::Bottom => ResizeEdges::BOTTOM,
                ResizeEdge::Left => ResizeEdges::LEFT,
                ResizeEdge::Right => ResizeEdges::RIGHT,
                ResizeEdge::TopLeft => ResizeEdges::TOP_LEFT,
                ResizeEdge::TopRight => ResizeEdges::TOP_RIGHT,
                ResizeEdge::BottomLeft => ResizeEdges::BOTTOM_LEFT,
                ResizeEdge::BottomRight => ResizeEdges::BOTTOM_RIGHT,
            };
            self.dispatch(Action::BeginResize {
                window: id,
                pointer,
                edges: Some(edges),
            });
        }
    }

    fn move_request(&mut self, _xwm: XwmId, window: X11Surface, _button: u32) {
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            let pointer = (
                self.pointer_location.x as f32,
                self.pointer_location.y as f32,
            );
            self.dispatch(Action::BeginMove {
                window: id,
                pointer,
            });
        }
    }

    fn allow_selection_access(&mut self, _xwm: XwmId, _selection: SelectionTarget) -> bool {
        let Some(ref xwayland_client) = self.xwayland_client else {
            return false;
        };
        let Some(focused) = self.keyboard.current_focus() else {
            return false;
        };
        let Some(wl) = focused.wl_surface() else {
            return false;
        };
        self.display_handle
            .get_client(wl.id())
            .ok()
            .is_some_and(|client| client == *xwayland_client)
    }

    fn send_selection(
        &mut self,
        _xwm: XwmId,
        selection: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) {
        if self.core.is_locked() {
            debug!(
                ?selection,
                "blocked X11 selection read while session is locked"
            );
            return;
        }
        match selection {
            SelectionTarget::Clipboard => {
                self.forward_wayland_clipboard_to_x11(mime_type, fd);
            }
            SelectionTarget::Primary => {
                if let Some(owner) = self.primary_selection_owner_client.clone() {
                    self.thaw_frozen_windows_for_client(&owner);
                }
                if let Err(err) = request_primary_client_selection(&self.seat, mime_type, fd) {
                    debug!(?selection, error = %err, "failed to forward Wayland primary selection to X11");
                }
            }
        }
    }

    fn new_selection(&mut self, xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        if self.core.is_locked() {
            debug!(
                ?selection,
                "ignored X11 selection update while session is locked"
            );
            return;
        }
        match selection {
            SelectionTarget::Clipboard => {
                self.clipboard_owner_client = None;
                self.clipboard_owner_source = None;
                self.clipboard_persistence.on_external_selection_taken_over(
                    crate::data_control::offers_sensitive_mime(&mime_types),
                );
                set_data_device_selection(
                    &self.display_handle,
                    &self.seat,
                    mime_types,
                    SelectionOrigin::XWayland(xwm),
                );
            }
            SelectionTarget::Primary => {
                self.primary_selection_owner_client = None;
                self.primary_selection_owner_source = None;
                self.clipboard_persistence
                    .on_external_primary_selection_taken_over();
                set_primary_selection(
                    &self.display_handle,
                    &self.seat,
                    mime_types,
                    SelectionOrigin::XWayland(xwm),
                );
            }
        }
        self.reevaluate_stashed_windows();
    }

    fn cleared_selection(&mut self, xwm: XwmId, selection: SelectionTarget) {
        match selection {
            SelectionTarget::Clipboard => {
                let owns = current_data_device_selection_userdata(&self.seat)
                    .is_some_and(|ud| *ud == SelectionOrigin::XWayland(xwm));
                if owns {
                    self.clipboard_owner_client = None;
                    self.clipboard_owner_source = None;
                    clear_data_device_selection(&self.display_handle, &self.seat);
                    self.clipboard_persistence.on_external_selection_cleared();
                    self.reevaluate_stashed_windows();
                }
            }
            SelectionTarget::Primary => {
                let owns = current_primary_selection_userdata(&self.seat)
                    .is_some_and(|ud| *ud == SelectionOrigin::XWayland(xwm));
                if owns {
                    self.primary_selection_owner_client = None;
                    self.primary_selection_owner_source = None;
                    clear_primary_selection(&self.display_handle, &self.seat);
                    self.reevaluate_stashed_windows();
                }
            }
        }
    }

    fn disconnected(&mut self, xwm: XwmId) {
        warn!("X11Wm disconnected from XWayland");
        if current_data_device_selection_userdata(&self.seat)
            .is_some_and(|ud| *ud == SelectionOrigin::XWayland(xwm))
        {
            clear_data_device_selection(&self.display_handle, &self.seat);
            self.clipboard_persistence.on_external_selection_cleared();
        }
        if current_primary_selection_userdata(&self.seat)
            .is_some_and(|ud| *ud == SelectionOrigin::XWayland(xwm))
        {
            clear_primary_selection(&self.display_handle, &self.seat);
        }
        self.xwm = None;
        self.xwayland_display = None;
        self.xwayland_client = None;
        self.last_xwayland_xft_dpi = None;
        self.xwayland_needs_restart = true;
        self.push_shell_state_snapshot();
        self.override_redirect_windows.clear();
        let x11_ids: Vec<WindowId> = self.x11_to_window.values().copied().collect();
        self.x11_to_window.clear();
        for id in x11_ids {
            self.stash.resume_window(id);
            self.recent_overview_close_requests.remove(&id);
            self.modal_windows.remove(&id);
            self.foreign_toplevels
                .remove(&mut self.foreign_toplevel_list, id);
            if let Some(win) = self.windows.remove(&id)
                && let Some(wl) = win.wl_surface()
            {
                self.surface_to_window.remove(&wl.id());
            }
            self.dispatch(Action::WindowRemoved { id });
        }
    }
}

impl KylverState {
    /// Forwards the active Wayland clipboard selection into an XWayland `send_selection` pipe,
    /// serving [`SelectionOrigin::CompositorPersisted`] payloads directly from
    /// [`Self::clipboard_persistence`] and falling back to [`request_data_device_client_selection`]
    /// for live Wayland client selections. Blocked unconditionally while the session is locked.
    pub(crate) fn forward_wayland_clipboard_to_x11(&mut self, mime_type: String, fd: OwnedFd) {
        if self.core.is_locked() {
            debug!(%mime_type, "blocked X11 clipboard read while session is locked");
            return;
        }
        let persisted_gen =
            current_data_device_selection_userdata(&self.seat).and_then(|ud| match *ud {
                SelectionOrigin::CompositorPersisted(generation) => Some(generation),
                SelectionOrigin::XWayland(_) => None,
            });
        if let Some(generation) = persisted_gen {
            self.on_send_persisted_selection(generation, &mime_type, fd);
        } else {
            if let Some(owner) = self.clipboard_owner_client.clone() {
                self.thaw_frozen_windows_for_client(&owner);
            }
            if let Err(err) = request_data_device_client_selection(&self.seat, mime_type, fd) {
                debug!(
                    selection = ?SelectionTarget::Clipboard,
                    error = %err,
                    "failed to forward Wayland clipboard to X11"
                );
            }
        }
    }

    /// Synchronizes XWayland client scaling (`CompositorClientState::set_client_scale`), XRandR
    /// primary output, `XSETTINGS` (`Xft/DPI`, `Gdk/WindowScalingFactor`, `Gdk/UnscaledDPI`),
    /// scaled X11 root cursor, and (when non-headless) X11 `RESOURCE_MANAGER` `Xft.dpi` from the
    /// active non-mirrored enabled outputs and [`Self::xwayland_scale_mode`].
    pub fn sync_xwayland_scale(&mut self) {
        let scale = target_xwayland_scale(self);
        let (xft_dpi, gdk_scale, gdk_unscaled_dpi) = xft_dpi_for_scale(scale);
        let scale_120_for_cursor = (scale * 120.0).round().clamp(120.0, 480.0) as u32;

        let mut client_scale_changed = false;
        if let Some(ref client) = self.xwayland_client
            && let Some(data) = client.get_data::<XWaylandClientData>()
        {
            let prev_scale = data.compositor_state.client_scale();
            if (prev_scale - scale).abs() > f64::EPSILON {
                data.compositor_state.set_client_scale(scale);
                client_scale_changed = true;
            }
        }

        if client_scale_changed {
            for out in self.outputs.iter() {
                out.wl_output.change_current_state(None, None, None, None);
            }
            self.sync_x11_geometries_force(true);
        }

        let (cursor_theme, cursor_size) = self.effective_cursor_config();
        let primary_wl_output = self.primary_output().map(|out| out.wl_output.clone());
        if let Some(xwm) = self.xwm.as_mut() {
            if let Some(ref primary) = primary_wl_output
                && let Err(err) = xwm.set_randr_primary_output(Some(primary))
            {
                debug!(error = %err, "failed to set XWayland XRandR primary output");
            }
            let settings = [
                ("Xft/DPI".to_owned(), XSettingsValue::Integer(xft_dpi)),
                (
                    "Gdk/WindowScalingFactor".to_owned(),
                    XSettingsValue::Integer(gdk_scale),
                ),
                (
                    "Gdk/UnscaledDPI".to_owned(),
                    XSettingsValue::Integer(gdk_unscaled_dpi),
                ),
            ];
            if let Err(err) = xwm.set_xsettings(settings.into_iter()) {
                debug!(error = %err, "failed to update XWayland XSETTINGS");
            }
            apply_scaled_x11_cursor(xwm, scale_120_for_cursor, &cursor_theme, cursor_size);
        }

        let resource_dpi = (96.0 * scale).round() as i32;
        if !self.headless_mode
            && let Some(display) = self.xwayland_display.clone()
            && self.last_xwayland_xft_dpi != Some(resource_dpi)
        {
            self.last_xwayland_xft_dpi = Some(resource_dpi);
            publish_xft_dpi_async(display, resource_dpi);
        }
    }

    /// Updates the live XWayland root cursor bitmap using the active `(cursor_theme, cursor_size)`
    /// at the primary output's effective scale.
    pub fn sync_xwayland_cursor(&mut self) {
        let scale_120 = self
            .primary_output()
            .map(|out| out.info.scale_120.max(60))
            .unwrap_or_else(|| {
                let scale = target_xwayland_scale(self);
                (scale * 120.0).round().clamp(120.0, 480.0) as u32
            });
        let (cursor_theme, cursor_size) = self.effective_cursor_config();
        if let Some(xwm) = self.xwm.as_mut() {
            apply_scaled_x11_cursor(xwm, scale_120, &cursor_theme, cursor_size);
        }
    }

    fn register_managed_x11_window(&mut self, window: X11Surface) {
        let x11_id = window.window_id();
        if self.x11_to_window.contains_key(&x11_id) {
            return;
        }

        let id = self.core.allocate_window_id();
        let auto_float = should_auto_float_x11(&window);
        let initial_geo = window.geometry();
        let title = window.title();
        let class = window.class();
        let transient_parent = window
            .is_transient_for()
            .and_then(|parent_x11_id| self.x11_to_window.get(&parent_x11_id).copied())
            .filter(|&pid| pid != id && self.core.window(pid).is_some());
        let target_workspace =
            transient_parent.and_then(|pid| self.core.window(pid).map(|w| w.workspace));

        if let Some(wl) = window.wl_surface() {
            let bounds = Rect::new(
                initial_geo.loc.x as f32,
                initial_geo.loc.y as f32,
                initial_geo.size.w.max(1) as f32,
                initial_geo.size.h.max(1) as f32,
            );
            self.update_surface_outputs(&wl, bounds);
            self.surface_to_window.insert(wl.id(), id);
        }

        self.x11_to_window.insert(x11_id, id);
        self.windows.insert(id, ManagedWindow::X11(window));
        info!(
            ?id,
            x11_id,
            %class,
            %title,
            auto_float,
            ?transient_parent,
            ?target_workspace,
            "mapped X11 window"
        );
        let is_target_floating_layout = target_workspace.map_or_else(
            || self.core.is_floating_layout(),
            |ws| self.core.is_workspace_floating_layout(ws),
        );
        let honor_floating_size = auto_float
            || (is_target_floating_layout
                && initial_geo.size.w >= 160
                && initial_geo.size.h >= 120);
        let effective_ws = target_workspace.unwrap_or_else(|| self.core.active_workspace());
        let (pre_maximized, pre_last_maximized_focus) =
            if honor_floating_size && effective_ws == self.core.active_workspace() {
                let pre: Vec<WindowId> = self
                    .core
                    .window_order()
                    .iter()
                    .copied()
                    .filter(|&wid| {
                        self.core
                            .window(wid)
                            .is_some_and(|w| w.workspace == effective_ws && w.maximized)
                    })
                    .collect();
                (pre, self.core.last_maximized_focus(effective_ws))
            } else {
                (Vec::new(), None)
            };

        if let Some(workspace) = target_workspace {
            self.dispatch(Action::WindowAddedOnWorkspace { id, workspace });
        } else {
            self.dispatch(Action::WindowAdded { id });
        }
        let was_focused_after_add = self.core.focused_window() == Some(id);
        self.foreign_toplevels
            .register::<Self>(&mut self.foreign_toplevel_list, id, title, class);
        self.sync_window_output_membership(id);
        let _ = self.sync_window_metadata(id);

        if honor_floating_size {
            let mut restored_maximized = false;
            if !pre_maximized.is_empty() {
                let exited_maximized: Vec<WindowId> = pre_maximized
                    .into_iter()
                    .filter(|&wid| {
                        wid != id
                            && self
                                .core
                                .window(wid)
                                .is_some_and(|w| w.workspace == effective_ws && !w.maximized)
                    })
                    .collect();
                for &mid in &exited_maximized {
                    if Some(mid) == pre_last_maximized_focus {
                        continue;
                    }
                    self.dispatch(Action::SetMaximized {
                        id: mid,
                        maximized: true,
                    });
                    restored_maximized = true;
                }
                if let Some(lmf) = pre_last_maximized_focus
                    && exited_maximized.contains(&lmf)
                {
                    self.dispatch(Action::SetMaximized {
                        id: lmf,
                        maximized: true,
                    });
                    restored_maximized = true;
                }
            }

            let insets = crate::ssd_input::floating_window_ssd_insets(
                self,
                id,
                kylver_ssd::SsdNegotiationPolicy::default(),
            );
            let usable = self.usable_rect_for_window(id);
            let usable_x = usable.x.round() as i32;
            let usable_y = usable.y.round() as i32;
            let max_w = (usable.width.round() as i32).max(200);
            let max_h = (usable.height.round() as i32).max(120);
            let extra_w = (insets.left + insets.right).round() as i32;
            let extra_h = (insets.top + insets.bottom).round() as i32;
            let w = initial_geo
                .size
                .w
                .max(200)
                .saturating_add(extra_w)
                .min(max_w);
            let h = initial_geo
                .size
                .h
                .max(120)
                .saturating_add(extra_h)
                .min(max_h);
            let anchor_rect = transient_parent
                .and_then(|pid| self.core.window(pid).map(|pw| pw.desired_pose.rect))
                .filter(|r| r.width >= 1.0 && r.height >= 1.0)
                .unwrap_or(usable);
            let desired_x = initial_geo.loc.x - insets.left.round() as i32;
            let desired_y = initial_geo.loc.y - insets.top.round() as i32;
            let max_x = (usable_x + max_w - w).max(usable_x);
            let max_y = (usable_y + max_h - h).max(usable_y);
            let x = if initial_geo.loc.x > usable_x && desired_x >= usable_x && desired_x <= max_x {
                desired_x
            } else {
                let centered =
                    (anchor_rect.x + (anchor_rect.width - w as f32) * 0.5).round() as i32;
                centered.clamp(usable_x, max_x)
            };
            let y = if initial_geo.loc.y >= usable_y && desired_y >= usable_y && desired_y <= max_y
            {
                desired_y
            } else {
                let centered =
                    (anchor_rect.y + (anchor_rect.height - h as f32) * 0.5).round() as i32;
                centered.clamp(usable_y, max_y)
            };
            self.dispatch(Action::SetFloatingRect {
                id,
                rect: Rect::new(x as f32, y as f32, w as f32, h as f32),
            });
            if restored_maximized
                && was_focused_after_add
                && !self.core.is_locked()
                && !self.core.is_overview_active()
                && self.core.is_workspace_visible(effective_ws)
            {
                self.dispatch(Action::FocusWindow { id });
            }
        }

        self.sync_x11_geometries();
        if self.core.is_overview_active() && !self.recent_overview_close_requests.is_empty() {
            let _ = self.maybe_rescue_overview_close_modal_for_child(id);
        }
    }

    fn remove_x11_window(&mut self, window: &X11Surface) {
        let x11_id = window.window_id();
        if let Some(wl) = window.wl_surface() {
            self.prune_touch_points_for_surface(&wl.id());
        }
        let prev_or_len = self.override_redirect_windows.len();
        self.override_redirect_windows
            .retain(|w| w.window_id() != x11_id);
        if self.override_redirect_windows.len() != prev_or_len {
            self.sync_pointer_focus_if_changed(self.elapsed_ms());
            self.needs_redraw = true;
            return;
        }

        if let Some(id) = self.x11_to_window.remove(&x11_id) {
            self.stash.resume_window(id);
            self.recent_overview_close_requests.remove(&id);
            self.modal_windows.remove(&id);
            self.foreign_toplevels
                .remove(&mut self.foreign_toplevel_list, id);
            if let Some(win) = self.windows.remove(&id)
                && let Some(wl) = win.wl_surface()
            {
                self.prune_touch_points_for_surface(&wl.id());
                self.surface_to_window.remove(&wl.id());
            }
            info!(?id, x11_id, "unmapped/destroyed X11 window");
            self.dispatch(Action::WindowRemoved { id });
        }
    }

    /// Synchronizes every active-workspace X11 window's authoritative `(x, y, w, h)` geometry and
    /// activation state with XWayland so Steam/X11 override-redirect menus spawn at the exact right
    /// screen coordinates.
    pub fn sync_x11_geometries(&self) {
        self.sync_x11_geometries_force(false);
    }

    fn sync_x11_geometries_force(&self, force_all: bool) {
        let focused = self.core.focused_window();
        if force_all {
            for (&win_id, managed) in &self.windows {
                let ManagedWindow::X11(x11) = managed else {
                    continue;
                };
                let Some(win) = self.core.window(win_id) else {
                    continue;
                };
                let insets = crate::ssd_input::desired_window_content_insets(
                    self,
                    win_id,
                    kylver_ssd::SsdNegotiationPolicy::default(),
                );
                let content_rect = insets.content_rect(win.desired_pose.rect);
                let rect = Rectangle::new(
                    (content_rect.x.round() as i32, content_rect.y.round() as i32).into(),
                    (
                        (content_rect.width.round() as i32).max(1),
                        (content_rect.height.round() as i32).max(1),
                    )
                        .into(),
                );
                let _ = x11.configure(rect);
                let _ = x11.set_activated(focused == Some(win_id));
            }
            return;
        }

        for win in self.core.windows_back_to_front() {
            let Some(ManagedWindow::X11(x11)) = self.windows.get(&win.id) else {
                continue;
            };
            let insets = crate::ssd_input::desired_window_content_insets(
                self,
                win.id,
                kylver_ssd::SsdNegotiationPolicy::default(),
            );
            let content_rect = insets.content_rect(win.desired_pose.rect);
            let rect = Rectangle::new(
                (content_rect.x.round() as i32, content_rect.y.round() as i32).into(),
                (
                    (content_rect.width.round() as i32).max(1),
                    (content_rect.height.round() as i32).max(1),
                )
                    .into(),
            );
            if x11.geometry() != rect {
                let _ = x11.configure(rect);
            }
            let _ = x11.set_activated(focused == Some(win.id));
        }
    }
}

/// Returns `true` for secondary X11 dialogs, splashes, utilities, or fixed-size windows (such as
/// Steam's updater/sign-in/notification dialogs) that should float at their requested size instead
/// of being stretched into a full tiled slot.
#[must_use]
pub fn should_auto_float_x11(window: &X11Surface) -> bool {
    if window.is_popup() {
        return true;
    }
    if matches!(
        window.window_type(),
        Some(
            WmWindowType::Dialog
                | WmWindowType::Splash
                | WmWindowType::Utility
                | WmWindowType::Notification
                | WmWindowType::Toolbar
                | WmWindowType::Menu
                | WmWindowType::PopupMenu
                | WmWindowType::DropdownMenu
                | WmWindowType::Tooltip
        )
    ) {
        return true;
    }
    if let Some(hints) = window.size_hints()
        && let (Some(min), Some(max)) = (hints.min_size, hints.max_size)
        && min.0 > 0
        && min.1 > 0
        && min == max
    {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{
        XWaylandRestartDecision, XWaylandRestartPolicy, XWaylandSupervisor,
        XWaylandSupervisorStatus,
    };

    #[test]
    fn restart_policy_defaults_and_bounded_exponential_backoff() {
        let policy = XWaylandRestartPolicy::default();
        assert_eq!(policy.initial_backoff, Duration::from_millis(500));
        assert_eq!(policy.max_backoff, Duration::from_secs(8));
        assert_eq!(policy.healthy_reset_window, Duration::from_secs(30));
        assert_eq!(policy.max_restarts_in_window, 5);
        assert_eq!(policy.crash_window, Duration::from_secs(60));

        assert_eq!(policy.backoff_for_attempt(0), Duration::from_millis(500));
        assert_eq!(policy.backoff_for_attempt(1), Duration::from_millis(500));
        assert_eq!(policy.backoff_for_attempt(2), Duration::from_secs(1));
        assert_eq!(policy.backoff_for_attempt(3), Duration::from_secs(2));
        assert_eq!(policy.backoff_for_attempt(4), Duration::from_secs(4));
        assert_eq!(policy.backoff_for_attempt(5), Duration::from_secs(8));
        assert_eq!(policy.backoff_for_attempt(6), Duration::from_secs(8));
        assert_eq!(policy.backoff_for_attempt(u32::MAX), Duration::from_secs(8));
    }

    #[test]
    fn supervisor_exponential_backoff_and_healthy_uptime_reset() {
        let policy = XWaylandRestartPolicy {
            max_restarts_in_window: 0,
            ..XWaylandRestartPolicy::default()
        };
        let mut sup = XWaylandSupervisor::new(policy);
        assert_eq!(sup.status(), XWaylandSupervisorStatus::Starting);
        assert_eq!(sup.restart_count(), 0);
        assert!(!sup.is_shutting_down());

        let t0 = Instant::now();
        let mut now = t0;

        let expected = [
            (1_u32, Duration::from_millis(500)),
            (2, Duration::from_secs(1)),
            (3, Duration::from_secs(2)),
            (4, Duration::from_secs(4)),
            (5, Duration::from_secs(8)),
            (6, Duration::from_secs(8)),
        ];

        for (idx, (attempt, expected_backoff)) in expected.into_iter().enumerate() {
            sup.note_ready(now);
            assert_eq!(sup.status(), XWaylandSupervisorStatus::Running);
            assert_eq!(sup.next_wakeup(now), None);

            // Crash well before the 30s healthy reset threshold (29s on last iteration).
            let uptime = if idx + 1 == expected.len() {
                Duration::from_secs(29)
            } else {
                Duration::from_secs(1)
            };
            now += uptime;

            let decision = sup.record_failure(now);
            let expected_restart_at = now + expected_backoff;
            assert_eq!(
                decision,
                XWaylandRestartDecision::Scheduled {
                    attempt,
                    backoff: expected_backoff,
                    restart_at: expected_restart_at,
                }
            );
            assert_eq!(
                sup.status(),
                XWaylandSupervisorStatus::BackoffPending {
                    attempt,
                    restart_at: expected_restart_at,
                }
            );
            assert_eq!(sup.next_wakeup(now), Some(expected_backoff));
            assert!(!sup.is_restart_due(now));

            let half = expected_backoff / 2;
            assert_eq!(sup.next_wakeup(now + half), Some(expected_backoff - half));
            assert!(!sup.is_restart_due(now + half));

            now = expected_restart_at;
            assert_eq!(sup.next_wakeup(now), Some(Duration::ZERO));
            assert!(sup.is_restart_due(now));

            sup.note_respawned(now);
            assert_eq!(sup.status(), XWaylandSupervisorStatus::Starting);
            assert_eq!(sup.restart_count(), attempt);
            assert_eq!(sup.next_wakeup(now), None);
        }

        // Run healthy for >= 30s (exact boundary), then crash: backoff must reset to 500ms.
        sup.note_ready(now);
        now += Duration::from_secs(30);
        let reset_decision = sup.record_failure(now);
        assert_eq!(
            reset_decision,
            XWaylandRestartDecision::Scheduled {
                attempt: 1,
                backoff: Duration::from_millis(500),
                restart_at: now + Duration::from_millis(500),
            }
        );

        // Verify `note_healthy_tick` also resets the failure streak once >= 30s elapsed.
        now += Duration::from_millis(500);
        sup.note_respawned(now);
        sup.note_ready(now);
        now += Duration::from_secs(1);
        assert!(matches!(
            sup.record_failure(now),
            XWaylandRestartDecision::Scheduled { attempt: 2, .. }
        ));
        now += Duration::from_secs(1);
        sup.note_respawned(now);
        sup.note_ready(now);
        sup.note_healthy_tick(now + Duration::from_secs(31));
        now += Duration::from_secs(31);
        assert_eq!(
            sup.record_failure(now),
            XWaylandRestartDecision::Scheduled {
                attempt: 1,
                backoff: Duration::from_millis(500),
                restart_at: now + Duration::from_millis(500),
            }
        );
    }

    #[test]
    fn supervisor_circuit_breaker_caps_at_five_restarts_per_60s_window() {
        let policy = XWaylandRestartPolicy::default();
        let mut sup = XWaylandSupervisor::new(policy);
        let t0 = Instant::now();
        let mut now = t0;

        let expected_backoffs = [
            Duration::from_millis(500),
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(4),
            Duration::from_secs(8),
        ];

        for (idx, expected_backoff) in expected_backoffs.into_iter().enumerate() {
            let attempt = u32::try_from(idx + 1).expect("small attempt index");
            sup.note_ready(now);
            now += Duration::from_secs(1);
            assert_eq!(
                sup.record_failure(now),
                XWaylandRestartDecision::Scheduled {
                    attempt,
                    backoff: expected_backoff,
                    restart_at: now + expected_backoff,
                }
            );
            now += expected_backoff;
            assert!(sup.is_restart_due(now));
            sup.note_respawned(now);
        }
        assert_eq!(sup.restart_count(), 5);

        // 6th failure inside the 60s window trips the circuit breaker (cap = 5 restarts / 60s).
        sup.note_ready(now);
        now += Duration::from_secs(1);
        assert_eq!(
            sup.record_failure(now),
            XWaylandRestartDecision::CircuitOpened {
                restarts_in_window: 5,
            }
        );
        assert_eq!(
            sup.status(),
            XWaylandSupervisorStatus::CircuitOpen {
                restarts_in_window: 5,
            }
        );
        assert_eq!(sup.next_wakeup(now), None);
        assert!(!sup.is_restart_due(now + Duration::from_secs(300)));

        // Circuit breaker remains latched on subsequent failure reports even past 60s.
        assert_eq!(
            sup.record_failure(now + Duration::from_secs(120)),
            XWaylandRestartDecision::CircuitOpened {
                restarts_in_window: 5,
            }
        );
    }

    #[test]
    fn supervisor_sliding_window_expiry_allows_restart_after_60s() {
        let mut sup = XWaylandSupervisor::default();
        let t0 = Instant::now();

        // Record 5 restarts at t0 + 0s, 2s, 5s, 10s, 20s (at cap, not yet tripped).
        let failure_offsets = [0_u64, 2, 5, 10, 20];
        for (idx, offset) in failure_offsets.into_iter().enumerate() {
            let at = t0 + Duration::from_secs(offset);
            let decision = sup.record_failure(at);
            assert!(
                matches!(decision, XWaylandRestartDecision::Scheduled { attempt, .. } if attempt == u32::try_from(idx + 1).expect("small index")),
                "failure {idx} must schedule restart, got {decision:?}"
            );
            let respawn_at = match decision {
                XWaylandRestartDecision::Scheduled { restart_at, .. } => restart_at,
                other => panic!("expected Scheduled decision, got {other:?}"),
            };
            sup.note_respawned(respawn_at);
        }

        // Become ready at t0 + 40s, then crash at t0 + 60s:
        // - uptime is 20s (< 30s healthy reset), so consecutive backoff stays capped at 8s (attempt 6)
        // - oldest restart (at t0) is now 60s old (>= crash_window), so it is pruned (4 remain < 5)
        sup.note_ready(t0 + Duration::from_secs(40));
        let crash_after_expiry = t0 + Duration::from_secs(60);
        assert_eq!(
            sup.record_failure(crash_after_expiry),
            XWaylandRestartDecision::Scheduled {
                attempt: 6,
                backoff: Duration::from_secs(8),
                restart_at: crash_after_expiry + Duration::from_secs(8),
            }
        );

        // Respawn and run healthy past both healthy_reset_window (30s) and all earlier 60s entries.
        let respawn_at = crash_after_expiry + Duration::from_secs(8);
        sup.note_respawned(respawn_at);
        sup.note_ready(respawn_at);
        let later_crash = respawn_at + Duration::from_secs(65);
        assert_eq!(
            sup.record_failure(later_crash),
            XWaylandRestartDecision::Scheduled {
                attempt: 1,
                backoff: Duration::from_millis(500),
                restart_at: later_crash + Duration::from_millis(500),
            }
        );
    }

    #[test]
    fn supervisor_shutdown_suppresses_restarts_and_cancels_pending_backoff() {
        let mut sup = XWaylandSupervisor::default();
        let t0 = Instant::now();

        let scheduled = sup.record_failure(t0);
        assert!(matches!(
            scheduled,
            XWaylandRestartDecision::Scheduled { attempt: 1, .. }
        ));
        assert_eq!(sup.next_wakeup(t0), Some(Duration::from_millis(500)));

        // Intentional shutdown immediately cancels pending backoff and suppresses future failures.
        sup.shutdown();
        assert!(sup.is_shutting_down());
        assert_eq!(sup.status(), XWaylandSupervisorStatus::Shutdown);
        assert_eq!(sup.next_wakeup(t0), None);
        assert!(!sup.is_restart_due(t0 + Duration::from_secs(10)));

        assert_eq!(
            sup.record_failure(t0 + Duration::from_secs(1)),
            XWaylandRestartDecision::Suppressed
        );
        assert_eq!(sup.next_wakeup(t0 + Duration::from_secs(1)), None);
        assert!(!sup.is_restart_due(t0 + Duration::from_secs(10)));

        // Late readiness or respawn notifications after shutdown remain inert.
        sup.note_ready(t0 + Duration::from_secs(2));
        sup.note_respawned(t0 + Duration::from_secs(2));
        assert_eq!(sup.status(), XWaylandSupervisorStatus::Shutdown);
        assert_eq!(sup.restart_count(), 0);
    }

    #[test]
    fn xwayland_host_shutdown_never_schedules_restart_when_xwayland_is_installed() {
        use kylver_core::Size;
        use smithay::reexports::wayland_server::Display;

        use crate::{state::KylverState, xwayland::XWaylandHost};

        if !std::path::Path::new("/usr/bin/Xwayland").exists() {
            return;
        }

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-xwayland-shutdown-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        state.headless_mode = true;

        let mut host = XWaylandHost::start(&mut state).expect("spawn XWaylandHost");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && state.xwayland_display.is_none() {
            display
                .dispatch_clients(&mut state)
                .expect("dispatch Wayland clients");
            host.dispatch(&mut state);
            display.flush_clients().expect("flush Wayland clients");
            std::thread::sleep(Duration::from_millis(10));
        }

        assert_eq!(
            host.supervisor().status(),
            XWaylandSupervisorStatus::Running
        );
        assert_eq!(host.next_wakeup(Instant::now()), None);

        host.shutdown(&mut state);
        assert!(host.supervisor().is_shutting_down());
        assert_eq!(
            host.supervisor().status(),
            XWaylandSupervisorStatus::Shutdown
        );
        assert_eq!(host.next_wakeup(Instant::now()), None);
        assert!(!state.xwayland_needs_restart);

        // Even if a disconnect signal arrives after shutdown, dispatch must never restart.
        state.xwayland_needs_restart = true;
        host.dispatch(&mut state);
        assert_eq!(state.xwayland_restart_count, 0);
        assert_eq!(host.next_wakeup(Instant::now()), None);
        assert!(!state.xwayland_needs_restart);
    }

    #[test]
    fn compute_xwayland_scale_respects_modes_and_clamping() {
        use super::{XWaylandScaleMode, compute_xwayland_scale};

        // Auto mode rounds fractional output scales up to the next integer within 1.0..=4.0.
        assert!((compute_xwayland_scale(60, XWaylandScaleMode::Auto) - 1.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(120, XWaylandScaleMode::Auto) - 1.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(150, XWaylandScaleMode::Auto) - 2.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(180, XWaylandScaleMode::Auto) - 2.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(240, XWaylandScaleMode::Auto) - 2.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(300, XWaylandScaleMode::Auto) - 3.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(480, XWaylandScaleMode::Auto) - 4.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(720, XWaylandScaleMode::Auto) - 4.0).abs() < 1e-9);

        // Native mode preserves exact fractional scale clamped to 1.0..=4.0.
        assert!((compute_xwayland_scale(60, XWaylandScaleMode::Native) - 1.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(120, XWaylandScaleMode::Native) - 1.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(150, XWaylandScaleMode::Native) - 1.25).abs() < 1e-9);
        assert!((compute_xwayland_scale(180, XWaylandScaleMode::Native) - 1.5).abs() < 1e-9);
        assert!((compute_xwayland_scale(240, XWaylandScaleMode::Native) - 2.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(600, XWaylandScaleMode::Native) - 4.0).abs() < 1e-9);

        // Unscaled mode always forces 1.0x.
        assert!((compute_xwayland_scale(120, XWaylandScaleMode::Unscaled) - 1.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(240, XWaylandScaleMode::Unscaled) - 1.0).abs() < 1e-9);
        assert!((compute_xwayland_scale(480, XWaylandScaleMode::Unscaled) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn xft_dpi_for_scale_computes_xsettings_values_and_sanitizes_bounds() {
        use super::{XSETTINGS_UNSCALED_DPI, xft_dpi_for_scale};

        assert_eq!(xft_dpi_for_scale(1.0), (98_304, 1, XSETTINGS_UNSCALED_DPI));
        assert_eq!(
            xft_dpi_for_scale(1.25),
            (122_880, 1, XSETTINGS_UNSCALED_DPI)
        );
        assert_eq!(xft_dpi_for_scale(1.5), (147_456, 2, XSETTINGS_UNSCALED_DPI));
        assert_eq!(xft_dpi_for_scale(2.0), (196_608, 2, XSETTINGS_UNSCALED_DPI));
        assert_eq!(xft_dpi_for_scale(3.0), (294_912, 3, XSETTINGS_UNSCALED_DPI));
        assert_eq!(xft_dpi_for_scale(4.0), (393_216, 4, XSETTINGS_UNSCALED_DPI));

        // Clamping & non-finite safety.
        assert_eq!(xft_dpi_for_scale(0.25), (98_304, 1, XSETTINGS_UNSCALED_DPI));
        assert_eq!(
            xft_dpi_for_scale(10.0),
            (393_216, 4, XSETTINGS_UNSCALED_DPI)
        );
        assert_eq!(
            xft_dpi_for_scale(f64::NAN),
            (98_304, 1, XSETTINGS_UNSCALED_DPI)
        );
        assert_eq!(
            xft_dpi_for_scale(f64::INFINITY),
            (98_304, 1, XSETTINGS_UNSCALED_DPI)
        );
    }
}
