// SPDX-License-Identifier: MIT

//! GPU-free native Wayland `ext-session-lock-v1` + Linux-PAM session locker runtime.
//!
//! Provides:
//! - [`LockStateMachine`]: Pure, headless-testable state machine enforcing the strict
//!   `is_secure()` invariant (`ext_session_lock_v1::Event::Locked` AND every connected output has
//!   committed at least one rendered lock surface frame).
//! - [`WallpaperBackdrop`]: Bounded still-image wallpaper loader and multi-pass box blur cache
//!   (`MAX_WALLPAPER_FILE_BYTES = 64 MiB`, `MAX_WALLPAPER_DIM = 16384`,
//!   `MAX_WALLPAPER_DECODE_ALLOC = 256 MiB`, video extension guard, LRU eviction).
//! - [`LockShakeAnimation`] and [`PowerConfirmState`]: Pure state helpers for the 320 ms damped
//!   error shake animation and 4-second double-tap confirmation on Reboot/Shutdown pills.
//! - [`NativeSessionLocker`]: Self-contained `calloop` + `WaylandSource` client running on an
//!   isolated `wayland_client::Connection` with `CpuPanelRuntime` (`FontSmoothing::Off`) over
//!   `kylver_rune_surface_v1` `memfd` rings (0 MiB GPU) and an automatic `wl_shm` fallback.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::os::fd::AsFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use calloop::channel;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, LoopHandle, RegistrationToken};
use calloop_wayland_source::WaylandSource;
use kylver_protocol::wayland::client::{
    kylver_rune_surface_manager_v1::KylverRuneSurfaceManagerV1,
    kylver_rune_surface_v1::KylverRuneSurfaceV1,
};
use kylver_services::{
    PamAuthResult, PamAuthWorker, PamAuthenticator, SystemPamAuthenticator,
    duration_until_next_minute,
};
use kylver_tokens::SemanticTokens;
use rustix::io::{FdFlags, fcntl_setfd};
use thiserror::Error;
use wayland_client::backend::ObjectId;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_callback::WlCallback;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_keyboard::WlKeyboard;
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::protocol::wl_pointer::WlPointer;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::protocol::wl_shm::WlShm;
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Proxy, QueueHandle};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1;
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::ExtSessionLockSurfaceV1;
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::ExtSessionLockV1;
use xkbcommon::xkb;

use kylver_protocol::wayland::client::{kylver_rune_surface_manager_v1, kylver_rune_surface_v1};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_keyboard, wl_output, wl_pointer, wl_registry, wl_seat,
};
use wayland_client::{Dispatch, WEnum, delegate_noop};
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_surface_v1, ext_session_lock_v1,
};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};

use crate::panel_runtime::{CpuPanelRuntime, PanelRuntimeError};

mod config;
mod feedback;
mod images;
mod input;
mod media;
mod raster;
mod recovery;
mod registry;
mod render;
mod runtime;
mod shm;
mod state;
mod surface;
mod view;

use shm::ShmFrameBuffer;

pub use config::*;
pub use feedback::*;
pub use images::*;
pub use media::*;
pub use state::*;
pub use view::*;

/// Maximum target output render dimension accepted for blurred wallpaper preparation and lock
/// surface configures.
pub const MAX_TARGET_RENDER_DIM: u32 = 16_384;

/// Default deadline waiting for `kylver_rune_surface_v1.frame_done` before assuming a rejected
/// ring/commit and recovering via gradient-only Rune or `wl_shm` fallback.
pub const DEFAULT_RUNE_FRAME_ACK_TIMEOUT: Duration = Duration::from_secs(2);

/// Returns `true` if `ext_session_lock_surface_v1::Event::Configure` dimensions are non-zero and
/// within [`MAX_TARGET_RENDER_DIM`].
#[must_use]
pub const fn is_valid_lock_configure_dimensions(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && width <= MAX_TARGET_RENDER_DIM && height <= MAX_TARGET_RENDER_DIM
}

/// Maximum XKB keymap payload size read safely from a compositor-provided keymap FD (16 MiB).
const MAX_KEYMAP_BYTES: usize = 16 * 1024 * 1024;

/// Default keyboard repeat rate in characters per second before `wl_keyboard.repeat_info`.
const DEFAULT_KEY_REPEAT_RATE: i32 = 25;

/// Default keyboard repeat initial delay in milliseconds before `wl_keyboard.repeat_info`.
const DEFAULT_KEY_REPEAT_DELAY_MS: i32 = 400;

/// Frame pacing tick (~60 Hz) active ONLY while error shake or power confirmation countdown runs.
const ANIMATION_TICK: Duration = Duration::from_millis(16);

/// Bounded deadline waiting for `wl_display.sync` completion after `unlock_and_destroy`.
const UNLOCK_SYNC_TIMEOUT: Duration = Duration::from_millis(250);

/// Errors returned by [`NativeSessionLocker::run`] and [`NativeSessionLocker::run_with_connection`].
#[derive(Debug, Error)]
pub enum SessionLockError {
    /// PAM authentication service is not configured on this host.
    #[error("PAM authentication service is not configured")]
    MissingPam,
    /// Failed to connect to the Wayland display.
    #[error("failed to connect to Wayland display: {0}")]
    Connect(#[from] wayland_client::ConnectError),
    /// Dispatching or roundtripping the Wayland event queue failed.
    #[error("Wayland dispatch error: {0}")]
    Dispatch(#[from] wayland_client::DispatchError),
    /// Wayland socket I/O error.
    #[error("Wayland backend error: {0}")]
    Backend(#[from] wayland_client::backend::WaylandError),
    /// Required Wayland global was not advertised by the compositor.
    #[error("Wayland compositor does not advertise `{global}`")]
    MissingGlobal {
        /// Name of the missing Wayland global interface.
        global: &'static str,
    },
    /// `calloop` event loop initialization or dispatch error.
    #[error("session lock event loop error: {0}")]
    EventLoop(#[from] calloop::Error),
    /// Failed to spawn the dedicated PAM worker thread.
    #[error("failed to spawn PAM worker thread: {0}")]
    PamWorker(std::io::Error),
    /// Creating or stepping a CPU-only Rune panel runtime failed.
    #[error("lock screen panel runtime error: {0}")]
    PanelRuntime(#[from] PanelRuntimeError),
    /// Compositor emitted `ext_session_lock_v1::Event::Finished` before confirming `Locked`.
    #[error("compositor rejected or finished session lock before locking")]
    CompositorFinishedBeforeLock,
}

// ================================================================================================
// NativeSessionLocker Wayland Client (kylver_rune_surface_v1 + wl_shm fallback)
// ================================================================================================

/// Self-contained GPU-free native Wayland `ext-session-lock-v1` + Linux-PAM session locker.
///
/// Opens an isolated `wayland_client::Connection`, binds `ext_session_lock_manager_v1` and
/// `kylver_rune_surface_manager_v1` (falling back automatically to `wl_shm` when running on a
/// third-party compositor), drives CPU-only [`CpuPanelRuntime`] (`FontSmoothing::Off`) per output,
/// and dispatches submitted credentials off-thread through [`PamAuthWorker`].
#[derive(Clone)]
pub struct NativeSessionLocker {
    state: Arc<Mutex<LockStateMachine>>,
    authenticator: Arc<dyn PamAuthenticator>,
    config: LockRuntimeConfig,
    view_fn: LockViewFn,
    font_setup: Option<LockFontSetupFn>,
    power_executor: LockPowerExecutor,
    media: Arc<LockerMediaHandle>,
    frame_ack_timeout: Duration,
}

impl Default for NativeSessionLocker {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeSessionLocker {
    /// Creates a [`NativeSessionLocker`] using the default system PAM service (`kylver-lock` ->
    /// `login`) and [`LockRuntimeConfig::default`].
    #[must_use]
    pub fn new() -> Self {
        let auth = Arc::new(SystemPamAuthenticator::with_default_service());
        Self::with_authenticator(auth, LockRuntimeConfig::default())
    }

    /// Creates a [`NativeSessionLocker`] with an explicit [`PamAuthenticator`] (for example
    /// [`kylver_services::MockPamAuthenticator`] in headless tests) and [`LockRuntimeConfig`].
    #[must_use]
    pub fn with_authenticator(
        authenticator: Arc<dyn PamAuthenticator>,
        config: LockRuntimeConfig,
    ) -> Self {
        let pam_configured = authenticator.is_configured();
        let media =
            LockerMediaHandle::new(config.lock_config.show_media_widget, config.media.clone());
        Self {
            state: Arc::new(Mutex::new(LockStateMachine::new(pam_configured))),
            authenticator,
            config,
            view_fn: default_lock_view,
            font_setup: None,
            power_executor: Arc::new(dispatch_logind_power_action),
            media,
            frame_ack_timeout: DEFAULT_RUNE_FRAME_ACK_TIMEOUT,
        }
    }

    /// Overrides the Rune view function rendered onto each lock surface (e.g.
    /// `kylver_shell_ui::lock_screen::lock_screen_view`).
    #[must_use]
    pub const fn with_view(mut self, view_fn: LockViewFn) -> Self {
        self.view_fn = view_fn;
        self
    }

    /// Installs a font-registration callback applied to every per-output [`CpuPanelRuntime`].
    #[must_use]
    pub fn with_font_setup(mut self, font_setup: LockFontSetupFn) -> Self {
        self.font_setup = Some(font_setup);
        self
    }

    /// Overrides the executor invoked when a quick power pill triggers (useful for tests).
    #[must_use]
    pub fn with_power_executor(mut self, power_executor: LockPowerExecutor) -> Self {
        self.power_executor = power_executor;
        self
    }

    /// Overrides the timeout waiting for `kylver_rune_surface_v1.frame_done` before triggering
    /// automatic gradient-only / `wl_shm` fallback recovery (useful for deterministic tests).
    #[must_use]
    pub const fn with_frame_ack_timeout(mut self, timeout: Duration) -> Self {
        self.frame_ack_timeout = timeout;
        self
    }

    /// Returns a shared handle to the underlying [`LockStateMachine`].
    #[must_use]
    pub fn state(&self) -> Arc<Mutex<LockStateMachine>> {
        Arc::clone(&self.state)
    }

    /// Returns a snapshot of current lock status.
    #[must_use]
    pub fn status(&self) -> LockStatusSnapshot {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .status_snapshot()
    }

    /// Returns the JSON status payload for IPC / Luau `shell.lock.status()`.
    #[must_use]
    pub fn status_json(&self) -> String {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .status_json()
    }

    /// Returns `"true"` if locked or locking, `"false"` otherwise.
    #[must_use]
    pub fn is_locked_reply(&self) -> &'static str {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_locked_reply()
    }

    /// Connects to the active Wayland display (`WAYLAND_SOCKET` / `WAYLAND_DISPLAY`) on a fresh
    /// isolated [`Connection`] and runs the session lock until authenticated unlock or error.
    ///
    /// # Errors
    /// Returns [`SessionLockError`] if PAM is unconfigured, Wayland connection/globals fail, or
    /// the compositor rejects the session lock before confirming `Locked`.
    pub fn run(&self) -> Result<(), SessionLockError> {
        let conn = Connection::connect_to_env()?;
        let _ = fcntl_setfd(conn.as_fd(), FdFlags::CLOEXEC);
        self.run_with_connection(conn)
    }

    /// Runs the native session locker on an explicit [`wayland_client::Connection`] (enabling
    /// deterministic headless socketpair tests with [`kylver_services::MockPamAuthenticator`]).
    ///
    /// # Errors
    /// Returns [`SessionLockError`] if PAM is unconfigured, required globals are missing, or the
    /// compositor finishes the lock before confirming `Locked`.
    pub fn run_with_connection(&self, conn: Connection) -> Result<(), SessionLockError> {
        self.begin_lock()?;
        let (wake_tx, wake_rx) = channel::channel::<LockerEvent>();
        let pam_wake_tx = wake_tx.clone();
        let pam_worker =
            PamAuthWorker::spawn_with_waker(Arc::clone(&self.authenticator), move || {
                let _ = pam_wake_tx.send(LockerEvent::PamReady);
            })
            .map_err(SessionLockError::PamWorker)?;
        let media_wake_tx = wake_tx;
        self.media.set_waker(Some(Arc::new(move || {
            let _ = media_wake_tx.send(LockerEvent::MediaUpdated);
        })));

        let mut event_queue = conn.new_event_queue::<WaylandLockState>();
        let qh = event_queue.handle();
        let display = conn.display();
        let _registry = display.get_registry(&qh, ());

        let mut event_loop: EventLoop<'static, WaylandLockState> = EventLoop::try_new()?;
        let loop_handle = event_loop.handle();

        let mut state = WaylandLockState::new(self, &conn, loop_handle.clone(), pam_worker);
        state.ensure_default_keymap();

        // Roundtrip 1 discovers globals; Roundtrip 2 receives output metadata & seat capabilities.
        event_queue.roundtrip(&mut state)?;
        event_queue.roundtrip(&mut state)?;

        state.request_surfaces(&qh)?;
        state.register_wake_sources(wake_rx, &qh)?;
        // Wayland socket source.
        WaylandSource::new(conn.clone(), event_queue)
            .insert(loop_handle)
            .map_err(|e| calloop::Error::OtherError(Box::new(e.error)))?;

        state.dispatch_until_exit(&mut event_loop, &qh)?;
        self.media.set_waker(None);
        state.cleanup_globals();
        let _ = conn.flush();

        let rejected = state.rejected_before_lock;
        {
            let mut sm = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sm.clear_outputs();
        }

        if rejected {
            Err(SessionLockError::CompositorFinishedBeforeLock)
        } else {
            Ok(())
        }
    }

    fn begin_lock(&self) -> Result<(), SessionLockError> {
        let pam_ok = self.authenticator.is_configured();
        let mut sm = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        sm.clear_outputs();
        sm.set_pam_configured(pam_ok);
        match sm.request_lock() {
            LockRequestReply::Started | LockRequestReply::AlreadyLocked => {}
            LockRequestReply::MissingPam => return Err(SessionLockError::MissingPam),
            LockRequestReply::Failed => {
                return Err(SessionLockError::CompositorFinishedBeforeLock);
            }
        }
        Ok(())
    }
}

struct OutputInfo {
    output_id: u32,
    name: String,
    width: u32,
    height: u32,
}

impl LockStateMachine {
    /// Registers or updates a connected `wl_output`.
    pub fn on_output_added(&mut self, output_id: u32, name: String, width: u32, height: u32) {
        self.register_output(OutputInfo {
            output_id,
            name,
            width,
            height,
        });
    }
}

impl LockSurfaceState {
    /// Creates a new [`LockSurfaceState`] for a lock output.
    #[must_use]
    pub fn new(
        output_id: u32,
        output_name: String,
        width: u32,
        height: u32,
        is_primary: bool,
        cfg: &LockRuntimeConfig,
        avatar: Option<Arc<RgbaImageBuffer>>,
    ) -> Self {
        let output = OutputInfo {
            output_id,
            name: output_name,
            width,
            height,
        };
        Self::for_output(output, is_primary, cfg, avatar)
    }
}

enum LockerEvent {
    PamReady,
    MediaUpdated,
}

struct OutputSlot {
    global_name: u32,
    wl_output: WlOutput,
    name: String,
    width: u32,
    height: u32,
    scale: i32,
}

enum LockSurfaceBackend {
    Rune {
        rune_surface: KylverRuneSurfaceV1,
        runtime: Box<CpuPanelRuntime<LockSurfaceState>>,
        in_flight_since: Option<Instant>,
        wallpaper_disabled: bool,
    },
    Shm {
        buffers: Vec<ShmFrameBuffer>,
        retired_buffers: Vec<ShmFrameBuffer>,
    },
}

struct LockSurfaceSlot {
    surface: WlSurface,
    lock_surface: ExtSessionLockSurfaceV1,
    fractional_scale: Option<WpFractionalScaleV1>,
    fractional_scale_120: Option<u32>,
    configured_size: Option<(u32, u32)>,
    backend: LockSurfaceBackend,
}

fn effective_scale_120(fractional_scale_120: Option<u32>, integer_scale: i32) -> u32 {
    fractional_scale_120.filter(|&s| s > 0).map_or_else(
        || (integer_scale.max(1) as u32).saturating_mul(120),
        |s| s.clamp(60, 1200),
    )
}

struct WaylandLockState {
    conn: Connection,
    display: wayland_client::protocol::wl_display::WlDisplay,
    loop_handle: LoopHandle<'static, WaylandLockState>,
    shared: Arc<Mutex<LockStateMachine>>,
    config: LockRuntimeConfig,
    view_fn: LockViewFn,
    font_setup: Option<LockFontSetupFn>,
    power_executor: LockPowerExecutor,
    media: Arc<LockerMediaHandle>,
    pam_worker: PamAuthWorker,
    next_pam_req_id: AtomicU64,
    active_pam_req_id: Option<u64>,
    backdrop: WallpaperBackdrop,
    output_wallpapers: LockWallpaperCache,
    avatar: Option<Arc<RgbaImageBuffer>>,

    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    rune_manager: Option<KylverRuneSurfaceManagerV1>,
    fractional_scale_manager: Option<WpFractionalScaleManagerV1>,
    seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    lock_manager: Option<ExtSessionLockManagerV1>,
    session_lock: Option<ExtSessionLockV1>,
    received_locked_event: bool,
    rejected_before_lock: bool,
    unlock_sync_started: Option<Instant>,
    unlock_sync_cb: Option<WlCallback>,
    should_exit: bool,

    outputs: BTreeMap<u32, OutputSlot>,
    surfaces: HashMap<u32, LockSurfaceSlot>,
    surface_id_to_output: HashMap<ObjectId, u32>,
    pointer_output_id: Option<u32>,
    pointer_pos: (f32, f32),

    xkb_context: xkb::Context,
    xkb_keymap: Option<xkb::Keymap>,
    xkb_state: Option<xkb::State>,
    xkb_layout_name: String,
    repeat_rate: i32,
    repeat_delay_ms: i32,
    repeat_key: Option<u32>,
    repeat_timer_token: Option<RegistrationToken>,
    compositor_sends_repeat: bool,

    shake: LockShakeAnimation,
    power_confirm: PowerConfirmState,
    anim_timer_token: Option<RegistrationToken>,
    frame_ack_timeout: Duration,
    frame_ack_timer_token: Option<RegistrationToken>,
    last_frame_at: Instant,
}

fn release_keyboard(kb: WlKeyboard) {
    if kb.version() >= 3 {
        kb.release();
    }
}

fn release_pointer(ptr: WlPointer) {
    if ptr.version() >= 3 {
        ptr.release();
    }
}

delegate_noop!(WaylandLockState: ignore WlCompositor);
delegate_noop!(WaylandLockState: ignore WlShm);
delegate_noop!(WaylandLockState: ignore WlShmPool);
delegate_noop!(WaylandLockState: ignore WlSurface);
delegate_noop!(WaylandLockState: ignore ExtSessionLockManagerV1);
delegate_noop!(WaylandLockState: ignore WpFractionalScaleManagerV1);

impl Dispatch<WlRegistry, ()> for WaylandLockState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        state.registry_event(registry, event, qh);
    }
}

impl Dispatch<WlOutput, u32> for WaylandLockState {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        output_id: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let Some(slot) = state.outputs.get_mut(output_id) else {
            return;
        };
        let mut updated = false;
        let mut scale_changed = false;
        match event {
            wl_output::Event::Name { name } => {
                slot.name = name;
                updated = true;
            }
            wl_output::Event::Mode {
                flags,
                width,
                height,
                ..
            } => {
                if let WEnum::Value(f) = flags
                    && f.contains(wl_output::Mode::Current)
                {
                    slot.width = width.max(0) as u32;
                    slot.height = height.max(0) as u32;
                    updated = true;
                }
            }
            wl_output::Event::Scale { factor } => {
                let next_scale = factor.max(1);
                if slot.scale != next_scale {
                    slot.scale = next_scale;
                    scale_changed = true;
                }
            }
            _ => {}
        }
        if updated {
            let id = slot.global_name;
            let name = slot.name.clone();
            let w = slot.width;
            let h = slot.height;
            state.machine().on_output_added(id, name, w, h);
        }
        if scale_changed
            && let Some(surface_slot) = state.surfaces.get(output_id)
            && surface_slot.configured_size.is_some()
            && surface_slot.fractional_scale_120.is_none()
            && surface_slot.is_rune()
        {
            state.render_and_commit_surface(*output_id, qh);
        }
    }
}

impl Dispatch<WlSeat, ()> for WaylandLockState {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            state.update_capabilities(caps, seat, qh);
        }
    }
}

impl Dispatch<WlKeyboard, ()> for WaylandLockState {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        state.keyboard_event(event, qh);
    }
}

impl Dispatch<WlPointer, ()> for WaylandLockState {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                surface,
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_pos = (surface_x as f32, surface_y as f32);
                if let Some(&id) = state.surface_id_to_output.get(&surface.id()) {
                    state.pointer_output_id = Some(id);
                    let primary_changed = state.machine().on_output_focused(id);
                    state.move_pointer(id, primary_changed, qh);
                }
            }
            wl_pointer::Event::Leave { surface, .. } => state.leave_surface(&surface, qh),
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_pos = (surface_x as f32, surface_y as f32);
                if let Some(id) = state.pointer_output_id {
                    state.move_pointer(id, false, qh);
                }
            }
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(button_state),
                ..
            } => {
                state.pointer_button(button, button_state == wl_pointer::ButtonState::Pressed, qh);
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtSessionLockV1, ()> for WaylandLockState {
    fn event(
        state: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            ext_session_lock_v1::Event::Locked => {
                state.received_locked_event = true;
                state.machine().on_compositor_locked();
                state.repaint_all_surfaces(qh);
            }
            ext_session_lock_v1::Event::Finished => {
                if !state.received_locked_event {
                    state.rejected_before_lock = true;
                }
                state.machine().on_compositor_finished();
                state.destroy_surfaces_after_finished();
                state.should_exit = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, u32> for WaylandLockState {
    fn event(
        state: &mut Self,
        lock_surface: &ExtSessionLockSurfaceV1,
        event: ext_session_lock_surface_v1::Event,
        output_id: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            if !is_valid_lock_configure_dimensions(width, height) {
                tracing::warn!(
                    output_id = *output_id,
                    serial,
                    width,
                    height,
                    "ignoring invalid ext_session_lock_surface_v1 configure dimensions"
                );
                return;
            }
            lock_surface.ack_configure(serial);
            if let Some(slot) = state.surfaces.get_mut(output_id) {
                slot.configured_size = Some((width, height));
            }
            if let Some(out) = state.outputs.get_mut(output_id) {
                out.width = width;
                out.height = height;
                let name = out.name.clone();
                state
                    .machine()
                    .on_output_added(*output_id, name, width, height);
            }
            state.render_and_commit_surface(*output_id, qh);
        }
    }
}

impl Dispatch<KylverRuneSurfaceManagerV1, ()> for WaylandLockState {
    fn event(
        state: &mut Self,
        _: &KylverRuneSurfaceManagerV1,
        event: kylver_rune_surface_manager_v1::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let kylver_rune_surface_manager_v1::Event::GpuReset = event {
            for slot in state.surfaces.values_mut() {
                slot.clear_in_flight(true);
            }
            state.cancel_frame_ack_timer_if_idle();
            state.repaint_all_surfaces(qh);
        }
    }
}

impl Dispatch<WpFractionalScaleV1, u32> for WaylandLockState {
    fn event(
        state: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        output_id: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wp_fractional_scale_v1::Event::PreferredScale { scale } = event else {
            return;
        };
        let integer_scale = state.outputs.get(output_id).map_or(1, |o| o.scale);
        let Some(slot) = state.surfaces.get_mut(output_id) else {
            return;
        };
        let prev = effective_scale_120(slot.fractional_scale_120, integer_scale);
        slot.fractional_scale_120 = (scale > 0).then_some(scale.clamp(60, 1200));
        let next = effective_scale_120(slot.fractional_scale_120, integer_scale);
        if slot.configured_size.is_some() && next != prev && slot.is_rune() {
            state.render_and_commit_surface(*output_id, qh);
        }
    }
}

impl Dispatch<KylverRuneSurfaceV1, u32> for WaylandLockState {
    fn event(
        state: &mut Self,
        _: &KylverRuneSurfaceV1,
        event: kylver_rune_surface_v1::Event,
        output_id: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let kylver_rune_surface_v1::Event::FrameDone {
            slot_idx,
            frame_seq,
        } = event
        {
            let mut needs_next = false;
            if let Some(slot) = state.surfaces.get_mut(output_id)
                && let LockSurfaceBackend::Rune {
                    runtime,
                    in_flight_since,
                    ..
                } = &mut slot.backend
            {
                runtime.on_frame_done(slot_idx, frame_seq);
                if !runtime.has_frame_in_flight() {
                    *in_flight_since = None;
                }
                needs_next = runtime.needs_frame();
            }
            state.cancel_frame_ack_timer_if_idle();
            if needs_next {
                state.render_and_commit_surface(*output_id, qh);
            }
        }
    }
}

impl Dispatch<WlBuffer, Arc<AtomicBool>> for WaylandLockState {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        event: wl_buffer::Event,
        busy: &Arc<AtomicBool>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            busy.store(false, Ordering::Release);
        }
    }
}

impl Dispatch<WlCallback, ()> for WaylandLockState {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.unlock_sync_cb = None;
            state.should_exit = true;
        }
    }
}

#[cfg(test)]
mod tests;
