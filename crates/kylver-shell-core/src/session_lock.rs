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

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::f32::consts::TAU;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use calloop::channel;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, LoopHandle, RegistrationToken};
use calloop_wayland_source::WaylandSource;
use chrono::Local;
use image::{GenericImageView, ImageReader, Limits as ImageLimits};
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_protocol::wayland::client::{
    kylver_rune_surface_manager_v1::{self, KylverRuneSurfaceManagerV1},
    kylver_rune_surface_v1::{self, KylverRuneSurfaceV1},
};
use kylver_services::{
    BatterySnapshot, LockConfig, PamAuthResult, PamAuthWorker, PamAuthenticator, SecretBuffer,
    SystemPamAuthenticator, current_display_name, current_username, discover_user_avatar,
    duration_until_next_minute, zeroize_bytes,
};
use kylver_tokens::SemanticTokens;
use rune::{Color, Cx, El, Pixels, TextStyle, col, el, text};
use rustix::fs::{MemfdFlags, memfd_create};
use rustix::io::{FdFlags, fcntl_setfd};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use wayland_client::backend::ObjectId;
use wayland_client::protocol::wl_buffer::{self, WlBuffer};
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_keyboard::{self, KeyState, KeymapFormat, WlKeyboard};
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, Capability, WlSeat};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1;
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::{
    self, ExtSessionLockSurfaceV1,
};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::{
    self, ExtSessionLockV1,
};
use xkbcommon::xkb;

use crate::panel_runtime::{CpuPanelRuntime, PanelRuntimeError};
use crate::wayland::translate_linux_button;

/// Maximum number of password characters accepted in a single entry attempt.
pub const MAX_PASSWORD_CHARS: usize = 256;

/// Maximum masked password dots rendered in the auth card before capping display count.
pub const MAX_DISPLAYED_PASSWORD_DOTS: usize = 32;

/// Maximum wallpaper file size accepted on disk (64 MiB) to guard against image bombs.
pub const MAX_WALLPAPER_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum wallpaper image width or height accepted during decode (16384 px).
pub const MAX_WALLPAPER_DIM: u32 = 16_384;

/// Maximum allocation budget for decoding a wallpaper image (256 MiB).
pub const MAX_WALLPAPER_DECODE_ALLOC: u64 = 256 * 1024 * 1024;

/// Maximum target output render dimension accepted for blurred wallpaper preparation and lock
/// surface configures.
pub const MAX_TARGET_RENDER_DIM: u32 = 16_384;

/// Maximum width in pixels of a pre-blurred lock-screen wallpaper uploaded to Rune's `ImageAtlas`
/// (`<= 480×270` = `<= 518 KiB` RGBA8; GPU scales to native output size via `SurfaceFit::Fill`).
pub const MAX_BLURRED_WALLPAPER_WIDTH: u32 = 480;

/// Maximum height in pixels of a pre-blurred lock-screen wallpaper uploaded to Rune's `ImageAtlas`.
pub const MAX_BLURRED_WALLPAPER_HEIGHT: u32 = 270;

/// Maximum width in pixels of an unblurred (`blur_wallpaper = false`) lock-screen wallpaper
/// uploaded to Rune's `ImageAtlas` so 4K/8K outputs never overflow double-buffered ring budgets.
pub const MAX_UNBLURRED_WALLPAPER_WIDTH: u32 = 1920;

/// Maximum height in pixels of an unblurred (`blur_wallpaper = false`) lock-screen wallpaper
/// uploaded to Rune's `ImageAtlas`.
pub const MAX_UNBLURRED_WALLPAPER_HEIGHT: u32 = 1080;

/// Default deadline waiting for `kylver_rune_surface_v1.frame_done` before assuming a rejected
/// ring/commit and recovering via gradient-only Rune or `wl_shm` fallback.
pub const DEFAULT_RUNE_FRAME_ACK_TIMEOUT: Duration = Duration::from_secs(2);

/// Returns `true` if `ext_session_lock_surface_v1::Event::Configure` dimensions are non-zero and
/// within [`MAX_TARGET_RENDER_DIM`].
#[must_use]
pub const fn is_valid_lock_configure_dimensions(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && width <= MAX_TARGET_RENDER_DIM && height <= MAX_TARGET_RENDER_DIM
}

/// Maximum cached scaled/blurred wallpaper resolutions kept in memory per renderer.
const MAX_WALLPAPER_CACHE_ENTRIES: usize = 8;

/// Maximum avatar image file size accepted on disk (8 MiB).
pub const MAX_AVATAR_FILE_BYTES: u64 = 8 * 1024 * 1024;

/// Maximum avatar image dimension accepted during decode (4096 px).
pub const MAX_AVATAR_DIM: u32 = 4_096;

/// Maximum allocation budget for decoding an avatar image (64 MiB).
pub const MAX_AVATAR_DECODE_ALLOC: u64 = 64 * 1024 * 1024;

/// Duration of the damped horizontal shake animation triggered on failed authentication.
pub const SHAKE_ANIMATION_DURATION: Duration = Duration::from_millis(320);

/// Initial peak horizontal shake displacement in logical pixels.
pub const SHAKE_AMPLITUDE_PX: f32 = 14.0;

/// Confirmation window for second-tap Reboot and Shutdown pills on the lock screen.
pub const POWER_CONFIRM_WINDOW: Duration = Duration::from_secs(4);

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

/// Lifecycle phase of the native session locker state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LockPhase {
    /// Session is unlocked and no lock request is active.
    Unlocked,
    /// Lock has been requested; awaiting compositor `ext_session_lock_v1::Event::Locked`.
    Requesting,
    /// Compositor confirmed lock, awaiting first buffer commit on every connected output.
    LockedPendingSurfaces,
    /// Compositor confirmed lock AND all connected outputs have committed rendered frames.
    LockedSecure,
    /// PAM authentication worker is actively verifying submitted credentials.
    Verifying,
    /// Last authentication attempt failed (wrong password, faillock lockout, or PAM error).
    Failed {
        /// Human-readable error or lockout message displayed to the user.
        message: String,
        /// Consecutive failed attempt count during this lock session.
        retry_count: u32,
    },
    /// Lock attempt failed (e.g. compositor denied lock via `Finished` before `Locked`).
    Error(String),
}

/// Per-output surface readiness record tracked by [`LockStateMachine`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockOutputRecord {
    /// Wayland registry global name (`wl_output` ID).
    pub output_id: u32,
    /// Connector or display name reported by `wl_output.name`.
    pub name: String,
    /// Configured or reported logical output width in pixels.
    pub width: u32,
    /// Configured or reported logical output height in pixels.
    pub height: u32,
    /// `true` once at least one lock-surface frame has been committed for this output.
    pub committed: bool,
    /// `true` if this output currently displays the interactive password auth card.
    pub focused: bool,
}

/// JSON-serializable lock readiness and diagnostics payload exposed to IPC and Luau `shell.lock`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockStatusSnapshot {
    /// `true` whenever a lock is requested, pending surfaces, secure, verifying, or failed.
    pub locked: bool,
    /// `true` ONLY when compositor `Locked` was received AND all outputs committed frames.
    pub secure: bool,
    /// `true` while a lock session is requested or active.
    pub requested: bool,
    /// `true` while PAM verification is currently executing on the worker thread.
    pub authenticating: bool,
    /// Latest failure or runtime error message, if any.
    pub error: Option<String>,
    /// Per-output lock surface commit and focus records.
    pub surfaces: Vec<LockOutputRecord>,
    /// Whether the compositor has emitted `ext_session_lock_v1::Event::Locked`.
    #[serde(rename = "sessionLocked")]
    pub session_locked: bool,
    /// Whether a Linux-PAM policy service is configured on this host.
    #[serde(rename = "passwordPam")]
    pub password_pam: bool,
    /// Consecutive failed authentication attempts in the current lock session.
    #[serde(rename = "failedAttempts")]
    pub failed_attempts: u32,
    /// Short diagnostic label describing the latest state machine transition.
    #[serde(rename = "lastEvent")]
    pub last_event: String,
}

/// Result of calling [`LockStateMachine::request_lock`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockRequestReply {
    /// New lock transition started.
    Started,
    /// Session was already locked or locking (idempotent).
    AlreadyLocked,
    /// PAM password configuration is unavailable (`"missing-pam"`).
    MissingPam,
    /// Lock startup failed before acquiring the Wayland session lock (`"failed"`).
    Failed,
}

impl LockRequestReply {
    /// Wire reply string for IPC lock callers.
    #[must_use]
    pub const fn as_ipc_str(self) -> &'static str {
        match self {
            Self::Started | Self::AlreadyLocked => "ok",
            Self::MissingPam => "missing-pam",
            Self::Failed => "failed",
        }
    }
}

/// High-level action resulting from applying a [`PamAuthResult`] to [`LockStateMachine`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockAuthOutcome {
    /// State machine was not verifying; result ignored.
    Ignored,
    /// Authentication succeeded; caller MUST send `ext_session_lock_v1::unlock_and_destroy`.
    Unlock,
    /// Credentials were denied; stay locked and show failure feedback.
    Failed,
    /// Account is locked out (e.g. `pam_faillock`); stay locked and show lockout message.
    LockedOut,
    /// PAM returned an internal error; stay locked and show error message.
    Error,
}

/// Pure, headless-testable session lock state machine.
///
/// Guarantees that [`Self::is_secure`] never returns `true` until BOTH:
/// 1. [`Self::on_compositor_locked`] has been called (`ext_session_lock_v1::Event::Locked`), AND
/// 2. every known output has committed a rendered lock surface frame via
///    [`Self::on_surface_committed`] (with at least one output present).
pub struct LockStateMachine {
    phase: LockPhase,
    compositor_locked: bool,
    outputs: BTreeMap<u32, LockOutputRecord>,
    focused_output_id: Option<u32>,
    password: SecretBuffer,
    caps_lock: bool,
    pam_configured: bool,
    failed_attempts: u32,
    last_event: String,
    wake_count: u64,
}

impl LockStateMachine {
    /// Creates a new unlocked [`LockStateMachine`].
    #[must_use]
    pub fn new(pam_configured: bool) -> Self {
        Self {
            phase: LockPhase::Unlocked,
            compositor_locked: false,
            outputs: BTreeMap::new(),
            focused_output_id: None,
            password: SecretBuffer::new(),
            caps_lock: false,
            pam_configured,
            failed_attempts: 0,
            last_event: "init".to_owned(),
            wake_count: 0,
        }
    }

    /// Returns the current [`LockPhase`].
    #[must_use]
    pub const fn phase(&self) -> &LockPhase {
        &self.phase
    }

    /// Updates whether PAM password authentication is configured on the host.
    pub fn set_pam_configured(&mut self, configured: bool) {
        self.pam_configured = configured;
    }

    /// Returns `true` whenever a lock is requested or active.
    #[must_use]
    pub const fn is_locked(&self) -> bool {
        matches!(
            self.phase,
            LockPhase::Requesting
                | LockPhase::LockedPendingSurfaces
                | LockPhase::LockedSecure
                | LockPhase::Verifying
                | LockPhase::Failed { .. }
        )
    }

    /// Returns `true` ONLY when compositor `Event::Locked` has been received AND every known
    /// output has committed at least one rendered lock surface frame.
    #[must_use]
    pub fn is_secure(&self) -> bool {
        self.compositor_locked
            && matches!(
                self.phase,
                LockPhase::LockedSecure | LockPhase::Verifying | LockPhase::Failed { .. }
            )
            && !self.outputs.is_empty()
            && self.outputs.values().all(|o| o.committed)
    }

    /// Returns `true` when PAM authentication is currently in flight.
    #[must_use]
    pub const fn is_authenticating(&self) -> bool {
        matches!(self.phase, LockPhase::Verifying)
    }

    /// Returns the number of entered password characters (for rendering masked dots).
    #[must_use]
    pub fn password_char_count(&self) -> usize {
        self.password.char_count()
    }

    /// Returns whether Caps Lock is currently active.
    #[must_use]
    pub const fn caps_lock(&self) -> bool {
        self.caps_lock
    }

    /// Returns the number of consecutive failed auth attempts during this lock session.
    #[must_use]
    pub const fn failed_attempts(&self) -> u32 {
        self.failed_attempts
    }

    /// Returns the currently displayed error/lockout message, if any.
    #[must_use]
    pub fn error_message(&self) -> Option<&str> {
        match &self.phase {
            LockPhase::Failed { message, .. } | LockPhase::Error(message) => Some(message.as_str()),
            _ => None,
        }
    }

    /// Returns the output ID that should display the interactive password card.
    #[must_use]
    pub fn primary_output_id(&self) -> Option<u32> {
        if let Some(focused) = self.focused_output_id
            && self.outputs.contains_key(&focused)
        {
            return Some(focused);
        }
        self.outputs.keys().next().copied()
    }

    /// Returns how many times [`Self::on_wake`] fired while locked.
    #[must_use]
    pub const fn wake_count(&self) -> u64 {
        self.wake_count
    }

    /// Returns `"true"` if locked or locking, `"false"` otherwise.
    #[must_use]
    pub const fn is_locked_reply(&self) -> &'static str {
        if self.is_locked() { "true" } else { "false" }
    }

    /// Builds a structured [`LockStatusSnapshot`].
    #[must_use]
    pub fn status_snapshot(&self) -> LockStatusSnapshot {
        let locked = self.is_locked();
        let secure = self.is_secure();
        let requested = locked;
        let authenticating = self.is_authenticating();
        let primary = self.primary_output_id();
        let surfaces = self
            .outputs
            .values()
            .map(|o| {
                let mut rec = o.clone();
                rec.focused = Some(rec.output_id) == primary;
                rec
            })
            .collect();

        LockStatusSnapshot {
            locked,
            secure,
            requested,
            authenticating,
            error: self.error_message().map(str::to_owned),
            surfaces,
            session_locked: self.compositor_locked,
            password_pam: self.pam_configured,
            failed_attempts: self.failed_attempts,
            last_event: self.last_event.clone(),
        }
    }

    /// Serializes [`Self::status_snapshot`] to JSON.
    #[must_use]
    pub fn status_json(&self) -> String {
        serde_json::to_string(&self.status_snapshot()).unwrap_or_else(|_| {
            r#"{"locked":false,"secure":false,"requested":false,"authenticating":false,"error":"serialization failed","surfaces":[]}"#
                .to_owned()
        })
    }

    /// Requests a session lock transition (`Unlocked | Error -> Requesting`).
    pub fn request_lock(&mut self) -> LockRequestReply {
        if !self.pam_configured {
            self.last_event = "lock-denied: missing-pam".to_owned();
            return LockRequestReply::MissingPam;
        }
        if self.is_locked() {
            return LockRequestReply::AlreadyLocked;
        }

        self.password.clear();
        self.compositor_locked = false;
        self.failed_attempts = 0;
        for out in self.outputs.values_mut() {
            out.committed = false;
        }
        self.phase = LockPhase::Requesting;
        self.last_event = "lock-requested".to_owned();
        LockRequestReply::Started
    }

    /// Records `ext_session_lock_v1::Event::Locked` from the Wayland compositor.
    pub fn on_compositor_locked(&mut self) {
        if !self.is_locked() {
            return;
        }
        self.compositor_locked = true;
        self.last_event = "compositor-locked".to_owned();
        self.reconcile_secure_phase();
    }

    /// Records `ext_session_lock_v1::Event::Finished` from the Wayland compositor.
    ///
    /// - No-op if the session is already unlocked or in an error state.
    /// - If received before `Event::Locked`, transitions cleanly to [`LockPhase::Error`].
    /// - If received after `Event::Locked`, cleans up and transitions to [`LockPhase::Unlocked`].
    pub fn on_compositor_finished(&mut self) {
        if !self.is_locked() {
            return;
        }
        let was_locked = self.compositor_locked;
        self.password.clear();
        self.compositor_locked = false;
        self.failed_attempts = 0;
        for out in self.outputs.values_mut() {
            out.committed = false;
        }
        if was_locked {
            self.phase = LockPhase::Unlocked;
            self.last_event = "compositor-finished".to_owned();
        } else {
            self.phase =
                LockPhase::Error("compositor rejected or finished lock before locking".to_owned());
            self.last_event = "compositor-finished-before-lock".to_owned();
        }
    }

    /// Records a fatal runtime/protocol error (for example missing `ext_session_lock_manager_v1`).
    pub fn on_runtime_error(&mut self, message: impl Into<String>) {
        self.password.clear();
        self.compositor_locked = false;
        self.failed_attempts = 0;
        for out in self.outputs.values_mut() {
            out.committed = false;
        }
        self.phase = LockPhase::Error(message.into());
        self.last_event = "runtime-error".to_owned();
    }

    /// Records that `output_id` committed a rendered lock-surface frame in response to `configure`.
    pub fn on_surface_committed(&mut self, output_id: u32) {
        if let Some(output) = self.outputs.get_mut(&output_id) {
            output.committed = true;
        }
        self.last_event = format!("surface-committed:{output_id}");
        self.reconcile_secure_phase();
    }

    /// Registers or updates a connected `wl_output`.
    pub fn on_output_added(&mut self, output_id: u32, name: String, width: u32, height: u32) {
        let entry = self
            .outputs
            .entry(output_id)
            .or_insert_with(|| LockOutputRecord {
                output_id,
                name: name.clone(),
                width,
                height,
                committed: false,
                focused: false,
            });
        entry.name = name;
        entry.width = width;
        entry.height = height;

        if self.focused_output_id.is_none() {
            self.focused_output_id = Some(output_id);
        }
        self.reconcile_secure_phase();
    }

    /// Removes a disconnected `wl_output` and re-evaluates surface readiness.
    pub fn on_output_removed(&mut self, output_id: u32) {
        self.outputs.remove(&output_id);
        if self.focused_output_id == Some(output_id) {
            self.focused_output_id = self.outputs.keys().next().copied();
        }
        self.reconcile_secure_phase();
    }

    /// Clears all tracked `wl_output` records (called at Wayland lock session start and teardown).
    pub fn clear_outputs(&mut self) {
        self.outputs.clear();
        self.focused_output_id = None;
        self.reconcile_secure_phase();
    }

    /// Moves interactive auth-card focus to `output_id` (e.g. when pointer enters another monitor).
    /// Returns `true` if the active primary output changed.
    pub fn on_output_focused(&mut self, output_id: u32) -> bool {
        if !self.outputs.contains_key(&output_id) {
            return false;
        }
        let prev = self.primary_output_id();
        self.focused_output_id = Some(output_id);
        self.primary_output_id() != prev
    }

    /// Updates Caps Lock indicator state. Returns `true` if the value changed.
    pub fn on_caps_lock_changed(&mut self, active: bool) -> bool {
        if self.caps_lock == active {
            return false;
        }
        self.caps_lock = active;
        true
    }

    /// Handles a printable Unicode character typed on the lock screen.
    /// Returns `true` if visible state changed and requires repaint.
    pub fn on_char(&mut self, ch: char) -> bool {
        if !self.accepts_input() || ch == '\0' || ch.is_control() {
            return false;
        }
        if self.password.char_count() >= MAX_PASSWORD_CHARS {
            return false;
        }
        if matches!(self.phase, LockPhase::Failed { .. }) {
            self.phase = if self.compositor_locked && self.all_outputs_committed() {
                LockPhase::LockedSecure
            } else if self.compositor_locked {
                LockPhase::LockedPendingSurfaces
            } else {
                LockPhase::Requesting
            };
        }
        self.password.push_char(ch);
        true
    }

    /// Removes the last entered UTF-8 password character (zeroizing its bytes).
    /// Returns `true` if visible state changed.
    pub fn on_backspace(&mut self) -> bool {
        if !self.accepts_input() {
            return false;
        }
        self.password.pop_char()
    }

    /// Clears and zeroizes the entered password (`Escape` / `Ctrl+U`).
    /// Returns `true` if visible state changed.
    pub fn on_clear(&mut self) -> bool {
        if !self.accepts_input() {
            return false;
        }
        let had_password = !self.password.is_empty();
        let had_failure = matches!(self.phase, LockPhase::Failed { .. });
        self.password.clear();
        if had_failure {
            self.phase = if self.compositor_locked && self.all_outputs_committed() {
                LockPhase::LockedSecure
            } else if self.compositor_locked {
                LockPhase::LockedPendingSurfaces
            } else {
                LockPhase::Requesting
            };
        }
        had_password || had_failure
    }

    /// Submits the entered password for asynchronous PAM verification.
    ///
    /// Ignores empty submissions and duplicate Enter presses while already [`LockPhase::Verifying`].
    /// Returns `Some(SecretBuffer)` containing the moved password bytes (leaving internal input
    /// empty).
    #[must_use]
    pub fn on_submit(&mut self) -> Option<SecretBuffer> {
        if !self.accepts_input() || self.password.is_empty() {
            return None;
        }
        let secret = self.password.take_secret();
        self.phase = LockPhase::Verifying;
        self.last_event = "auth-verifying".to_owned();
        Some(secret)
    }

    /// Applies the completed [`PamAuthResult`] from the PAM worker thread.
    pub fn on_pam_result(&mut self, result: PamAuthResult) -> LockAuthOutcome {
        if !matches!(self.phase, LockPhase::Verifying) {
            return LockAuthOutcome::Ignored;
        }
        self.password.clear();

        match result {
            PamAuthResult::Authenticated => {
                self.compositor_locked = false;
                self.failed_attempts = 0;
                for out in self.outputs.values_mut() {
                    out.committed = false;
                }
                self.phase = LockPhase::Unlocked;
                self.last_event = "unlocked".to_owned();
                LockAuthOutcome::Unlock
            }
            PamAuthResult::Denied { message } => {
                self.failed_attempts = self.failed_attempts.saturating_add(1);
                let msg = if message.trim().is_empty() {
                    format!("Authentication failed (attempt {})", self.failed_attempts)
                } else {
                    message
                };
                self.phase = LockPhase::Failed {
                    message: msg,
                    retry_count: self.failed_attempts,
                };
                self.last_event = "auth-denied".to_owned();
                LockAuthOutcome::Failed
            }
            PamAuthResult::LockedOut { message } => {
                self.failed_attempts = self.failed_attempts.saturating_add(1);
                let msg = if message.trim().is_empty() {
                    "Account temporarily locked".to_owned()
                } else {
                    message
                };
                self.phase = LockPhase::Failed {
                    message: msg,
                    retry_count: self.failed_attempts,
                };
                self.last_event = "auth-locked-out".to_owned();
                LockAuthOutcome::LockedOut
            }
            PamAuthResult::Error(message) => {
                self.failed_attempts = self.failed_attempts.saturating_add(1);
                let msg = if message.trim().is_empty() {
                    "Authentication error".to_owned()
                } else {
                    message
                };
                self.phase = LockPhase::Failed {
                    message: msg,
                    retry_count: self.failed_attempts,
                };
                self.last_event = "auth-error".to_owned();
                LockAuthOutcome::Error
            }
        }
    }

    /// Handles a lock wake notification (e.g. lid open or display wake).
    /// Returns `true` if locked (caller should repaint surfaces).
    pub fn on_wake(&mut self) -> bool {
        if !self.is_locked() {
            return false;
        }
        self.wake_count = self.wake_count.saturating_add(1);
        self.last_event = "wake".to_owned();
        true
    }

    /// Returns `"ok"` if locked after wake, `"unlocked"` otherwise.
    #[must_use]
    pub fn wake_reply(&mut self) -> &'static str {
        if self.on_wake() { "ok" } else { "unlocked" }
    }

    fn accepts_input(&self) -> bool {
        self.compositor_locked
            && matches!(
                self.phase,
                LockPhase::LockedPendingSurfaces
                    | LockPhase::LockedSecure
                    | LockPhase::Failed { .. }
            )
    }

    fn all_outputs_committed(&self) -> bool {
        !self.outputs.is_empty() && self.outputs.values().all(|o| o.committed)
    }

    fn reconcile_secure_phase(&mut self) {
        if !self.compositor_locked {
            return;
        }
        match self.phase {
            LockPhase::Requesting | LockPhase::LockedPendingSurfaces => {
                if self.all_outputs_committed() {
                    self.phase = LockPhase::LockedSecure;
                    self.last_event = "secure".to_owned();
                } else {
                    self.phase = LockPhase::LockedPendingSurfaces;
                }
            }
            LockPhase::LockedSecure => {
                if !self.all_outputs_committed() {
                    self.phase = LockPhase::LockedPendingSurfaces;
                }
            }
            LockPhase::Verifying
            | LockPhase::Failed { .. }
            | LockPhase::Unlocked
            | LockPhase::Error(_) => {}
        }
    }
}

// ================================================================================================
// Shake Animation & Quick Power Pill Confirmation
// ================================================================================================

/// Damped horizontal shake animation (`320 ms`) triggered when PAM rejects credentials.
#[derive(Clone, Copy, Debug, Default)]
pub struct LockShakeAnimation {
    started_at: Option<Instant>,
}

impl LockShakeAnimation {
    /// Creates an idle shake animation state.
    #[must_use]
    pub const fn new() -> Self {
        Self { started_at: None }
    }

    /// Starts or restarts the shake animation at `now`.
    pub fn trigger(&mut self, now: Instant) {
        self.started_at = Some(now);
    }

    /// Stops any active shake animation immediately.
    pub fn clear(&mut self) {
        self.started_at = None;
    }

    /// Returns `true` if the shake animation is still in progress at `now`.
    #[must_use]
    pub fn is_active(&self, now: Instant) -> bool {
        self.started_at
            .is_some_and(|start| now.saturating_duration_since(start) < SHAKE_ANIMATION_DURATION)
    }

    /// Evaluates the damped horizontal offset in logical pixels at `now`.
    ///
    /// Returns `0.0` once [`SHAKE_ANIMATION_DURATION`] (`320 ms`) has elapsed or when idle.
    #[must_use]
    pub fn offset_at(&self, now: Instant) -> f32 {
        let Some(start) = self.started_at else {
            return 0.0;
        };
        let elapsed = now.saturating_duration_since(start);
        if elapsed >= SHAKE_ANIMATION_DURATION {
            return 0.0;
        }
        let t = elapsed.as_secs_f32() / SHAKE_ANIMATION_DURATION.as_secs_f32();
        let envelope = (-3.6_f32 * t).exp() * (1.0 - t);
        let wave = (t * 3.5 * TAU).sin();
        SHAKE_AMPLITUDE_PX * envelope * wave
    }

    /// Clears internal state if the animation has already completed at `now`.
    /// Returns `true` if the animation just finished.
    pub fn finish_if_elapsed(&mut self, now: Instant) -> bool {
        if let Some(start) = self.started_at
            && now.saturating_duration_since(start) >= SHAKE_ANIMATION_DURATION
        {
            self.started_at = None;
            return true;
        }
        false
    }
}

/// Quick power actions exposed as compact themed pills along the bottom of the lock screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LockPowerAction {
    /// Suspend system to RAM immediately via `org.freedesktop.login1.Manager.Suspend`.
    Suspend,
    /// Reboot system via `org.freedesktop.login1.Manager.Reboot` (requires 2nd tap within 4 s).
    Reboot,
    /// Power off system via `org.freedesktop.login1.Manager.PowerOff` (requires 2nd tap within 4 s).
    Shutdown,
}

impl LockPowerAction {
    /// Returns `true` when this action requires a second confirmation tap within
    /// [`POWER_CONFIRM_WINDOW`] (`4 s`).
    #[must_use]
    pub const fn requires_confirmation(self) -> bool {
        matches!(self, Self::Reboot | Self::Shutdown)
    }

    /// Default resting pill label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Suspend => "Suspend",
            Self::Reboot => "Reboot",
            Self::Shutdown => "Shutdown",
        }
    }

    /// Inline confirmation label shown after the first tap on destructive power pills.
    #[must_use]
    pub const fn confirm_label(self) -> &'static str {
        match self {
            Self::Suspend => "Suspend",
            Self::Reboot => "Click again to reboot",
            Self::Shutdown => "Click again to shut down",
        }
    }

    /// `org.freedesktop.login1.Manager` method name for this power action.
    #[must_use]
    pub const fn logind_method(self) -> &'static str {
        match self {
            Self::Suspend => "Suspend",
            Self::Reboot => "Reboot",
            Self::Shutdown => "PowerOff",
        }
    }
}

/// Result of tapping a quick power pill on the lock screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerTapOutcome {
    /// First tap on Reboot/Shutdown armed the 4-second inline confirmation state.
    Armed(LockPowerAction),
    /// Action is confirmed (or non-destructive Suspend) and should execute immediately.
    Execute(LockPowerAction),
}

/// Pure double-tap confirmation coordinator for Reboot and Shutdown pills (`4 s` window).
#[derive(Clone, Copy, Debug, Default)]
pub struct PowerConfirmState {
    pending: Option<(LockPowerAction, Instant)>,
}

impl PowerConfirmState {
    /// Creates an unarmed confirmation state.
    #[must_use]
    pub const fn new() -> Self {
        Self { pending: None }
    }

    /// Handles a tap on `action` at monotonic timestamp `now`.
    pub fn tap(&mut self, action: LockPowerAction, now: Instant) -> PowerTapOutcome {
        if !action.requires_confirmation() {
            self.pending = None;
            return PowerTapOutcome::Execute(action);
        }
        if let Some((armed, armed_at)) = self.pending
            && armed == action
            && now.saturating_duration_since(armed_at) <= POWER_CONFIRM_WINDOW
        {
            self.pending = None;
            return PowerTapOutcome::Execute(action);
        }
        self.pending = Some((action, now));
        PowerTapOutcome::Armed(action)
    }

    /// Returns the currently armed confirmation action if still within [`POWER_CONFIRM_WINDOW`].
    #[must_use]
    pub fn armed_action(&self, now: Instant) -> Option<LockPowerAction> {
        let (action, armed_at) = self.pending?;
        if now.saturating_duration_since(armed_at) <= POWER_CONFIRM_WINDOW {
            Some(action)
        } else {
            None
        }
    }

    /// Clears an expired confirmation arm at `now`, returning `true` if visible state changed.
    pub fn expire_if_needed(&mut self, now: Instant) -> bool {
        if let Some((_, armed_at)) = self.pending
            && now.saturating_duration_since(armed_at) > POWER_CONFIRM_WINDOW
        {
            self.pending = None;
            return true;
        }
        false
    }

    /// Cancels any armed confirmation immediately, returning `true` if one was active.
    pub fn cancel(&mut self) -> bool {
        self.pending.take().is_some()
    }
}

/// Invokes `org.freedesktop.login1.Manager.{Suspend,Reboot,PowerOff}(true)` asynchronously on a
/// short background thread so the Wayland lock event loop never blocks on system D-Bus.
pub fn dispatch_logind_power_action(action: LockPowerAction) {
    let method = action.logind_method();
    if let Err(err) = thread::Builder::new()
        .name("kylver-lock-power".to_owned())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    tracing::warn!(error = %err, method, "failed to create tokio runtime for logind power action");
                    return;
                }
            };
            rt.block_on(async move {
                let conn = match zbus::Connection::system().await {
                    Ok(c) => c,
                    Err(err) => {
                        tracing::warn!(error = %err, method, "failed to connect to system D-Bus for logind power action");
                        return;
                    }
                };
                let proxy = match zbus::Proxy::new(
                    &conn,
                    "org.freedesktop.login1",
                    "/org/freedesktop/login1",
                    "org.freedesktop.login1.Manager",
                )
                .await
                {
                    Ok(p) => p,
                    Err(err) => {
                        tracing::warn!(error = %err, method, "failed to create logind Manager proxy");
                        return;
                    }
                };
                if let Err(err) = proxy.call_method(method, &(true,)).await {
                    tracing::warn!(error = %err, method, "logind power action call failed");
                }
            });
        })
    {
        tracing::warn!(error = %err, method, "failed to spawn logind power action thread");
    }
}

// ================================================================================================
// Bounded Wallpaper & Avatar Image Loaders
// ================================================================================================

/// Decoded RGBA8 pixel buffer shared between [`WallpaperBackdrop`], user avatars, and Rune UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbaImageBuffer {
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Straight RGBA8 pixel bytes (`width * height * 4`).
    pub rgba: Vec<u8>,
}

impl RgbaImageBuffer {
    /// Converts this RGBA8 image into a [`rune::Pixels`] handle.
    #[must_use]
    pub fn to_rune_pixels(&self) -> Pixels {
        let px = Pixels::new();
        if self.width > 0
            && self.height > 0
            && self.rgba.len()
                == (self.width as usize)
                    .saturating_mul(self.height as usize)
                    .saturating_mul(4)
        {
            px.set(self.width, self.height, self.rgba.clone());
        }
        px
    }
}

/// Returns `true` if `path` has a known video container extension that must be skipped by the
/// still-image wallpaper loader.
#[must_use]
pub fn is_video_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "mp4" | "webm" | "mkv" | "mov" | "avi" | "m4v" | "ogv"
            )
        })
}

/// Pre-blurred or bounded cover-cropped wallpaper RGBA8 cache keyed by `(width, height, blur)`.
///
/// Enforces strict image-bomb limits ([`MAX_WALLPAPER_FILE_BYTES`], [`MAX_WALLPAPER_DIM`],
/// [`MAX_WALLPAPER_DECODE_ALLOC`]), skips video files, keeps blurred wallpapers at compact blur
/// resolution (`<= 480×270`, `< 1 MiB`) so GPU/Rune scales them for free via `SurfaceFit::Fill`,
/// and gracefully degrades to `None` so the lock screen falls back cleanly to a theme gradient.
#[derive(Default)]
pub struct WallpaperBackdrop {
    source_path: Option<PathBuf>,
    decoded: Option<image::DynamicImage>,
    scaled_cache: HashMap<(u32, u32, bool), Arc<RgbaImageBuffer>>,
    cache_order: VecDeque<(u32, u32, bool)>,
}

impl WallpaperBackdrop {
    /// Creates an empty backdrop (always uses theme gradient fallback).
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Loads and caches a still wallpaper image from `path` with strict file-size, dimension, and
    /// decode allocation limits (gracefully degrades to theme gradient on any error or limit).
    #[must_use]
    pub fn from_path(path: Option<PathBuf>) -> Self {
        let Some(p) = path else {
            return Self::empty();
        };
        let Ok(meta) = std::fs::metadata(&p) else {
            return Self::empty();
        };
        if !meta.is_file()
            || meta.len() == 0
            || meta.len() > MAX_WALLPAPER_FILE_BYTES
            || is_video_extension(&p)
        {
            return Self::empty();
        }
        let decoded = decode_bounded_wallpaper(&p);
        Self {
            source_path: Some(p),
            decoded,
            scaled_cache: HashMap::new(),
            cache_order: VecDeque::new(),
        }
    }

    /// Returns `true` if a wallpaper image was successfully decoded within safety limits.
    #[must_use]
    pub const fn is_loaded(&self) -> bool {
        self.decoded.is_some()
    }

    /// Returns the number of cached scaled wallpaper resolutions currently retained.
    #[must_use]
    pub fn cached_resolution_count(&self) -> usize {
        self.scaled_cache.len()
    }

    /// Returns the loaded source path, if any.
    #[must_use]
    pub fn source_path(&self) -> Option<&Path> {
        self.source_path.as_deref()
    }

    /// Returns a blurred, cover-cropped [`RgbaImageBuffer`] prepared for output `(width, height)`
    /// at compact blur resolution (`<= 480×270`, `< 1 MiB` RGBA8).
    pub fn get_or_prepare(&mut self, width: u32, height: u32) -> Option<Arc<RgbaImageBuffer>> {
        self.get_or_prepare_for_mode(width, height, true)
    }

    /// Returns a cover-cropped [`RgbaImageBuffer`] prepared for output `(width, height)`.
    ///
    /// - When `blur == true`, keeps the image at compact blur resolution
    ///   (`<= MAX_BLURRED_WALLPAPER_WIDTH × MAX_BLURRED_WALLPAPER_HEIGHT`, `< 1 MiB`) so Rune's
    ///   `ImageAtlas` never allocates multi-megabyte 4K buffers and the GPU upscales smoothly via
    ///   `SurfaceFit::Fill`.
    /// - When `blur == false`, bounds the image to
    ///   `<= MAX_UNBLURRED_WALLPAPER_WIDTH × MAX_UNBLURRED_WALLPAPER_HEIGHT` preserving aspect
    ///   ratio so 4K/8K displays stay well within double-buffered ring budgets.
    pub fn get_or_prepare_for_mode(
        &mut self,
        width: u32,
        height: u32,
        blur: bool,
    ) -> Option<Arc<RgbaImageBuffer>> {
        if width == 0
            || height == 0
            || width > MAX_TARGET_RENDER_DIM
            || height > MAX_TARGET_RENDER_DIM
        {
            return None;
        }
        let key = (width, height, blur);
        if let Some(existing) = self.scaled_cache.get(&key) {
            return Some(Arc::clone(existing));
        }
        let img = self.decoded.as_ref()?;
        let prepared = if blur {
            Arc::new(build_blurred_wallpaper_rgba(img, width, height)?)
        } else {
            Arc::new(build_unblurred_wallpaper_rgba(img, width, height)?)
        };
        while self.scaled_cache.len() >= MAX_WALLPAPER_CACHE_ENTRIES {
            if let Some(oldest) = self.cache_order.pop_front() {
                self.scaled_cache.remove(&oldest);
            } else {
                break;
            }
        }
        self.scaled_cache.insert(key, Arc::clone(&prepared));
        self.cache_order.push_back(key);
        Some(prepared)
    }
}

fn decode_bounded_wallpaper(path: &Path) -> Option<image::DynamicImage> {
    let mut reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = ImageLimits::default();
    limits.max_image_width = Some(MAX_WALLPAPER_DIM);
    limits.max_image_height = Some(MAX_WALLPAPER_DIM);
    limits.max_alloc = Some(MAX_WALLPAPER_DECODE_ALLOC);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 || w > MAX_WALLPAPER_DIM || h > MAX_WALLPAPER_DIM {
        return None;
    }
    Some(img)
}

fn center_crop_for_aspect(
    img: &image::DynamicImage,
    target_w: u32,
    target_h: u32,
) -> Option<image::DynamicImage> {
    let (src_w, src_h) = img.dimensions();
    if src_w == 0 || src_h == 0 || target_w == 0 || target_h == 0 {
        return None;
    }

    // Center-crop to match target aspect ratio (`Cover`).
    let target_ratio = f64::from(target_w) / f64::from(target_h);
    let src_ratio = f64::from(src_w) / f64::from(src_h);
    let (crop_x, crop_y, crop_w, crop_h) = if src_ratio > target_ratio {
        let cw = ((f64::from(src_h) * target_ratio).round() as u32).clamp(1, src_w);
        ((src_w - cw) / 2, 0, cw, src_h)
    } else {
        let ch = ((f64::from(src_w) / target_ratio).round() as u32).clamp(1, src_h);
        (0, (src_h - ch) / 2, src_w, ch)
    };

    Some(img.crop_imm(crop_x, crop_y, crop_w, crop_h))
}

fn fit_within_bounds_preserving_aspect(
    target_w: u32,
    target_h: u32,
    desired_scale: f64,
    max_w: u32,
    max_h: u32,
) -> (u32, u32) {
    let max_scale = (f64::from(max_w) / f64::from(target_w))
        .min(f64::from(max_h) / f64::from(target_h))
        .min(1.0);
    let scale = desired_scale.min(max_scale);
    let w = ((f64::from(target_w) * scale).round() as u32).clamp(1, max_w.min(target_w));
    let h = ((f64::from(target_h) * scale).round() as u32).clamp(1, max_h.min(target_h));
    (w, h)
}

fn build_blurred_wallpaper_rgba(
    img: &image::DynamicImage,
    target_w: u32,
    target_h: u32,
) -> Option<RgbaImageBuffer> {
    let cropped = center_crop_for_aspect(img, target_w, target_h)?;

    // Downscale to compact blur resolution (`<= 480×270`, `< 1 MiB`) preserving target aspect
    // ratio so the 3-pass separable box blur stays isotropic and Rune uploads a tiny image that
    // the GPU upscales smoothly via `SurfaceFit::Fill` instead of CPU-upscaling to 4K.
    let min_scale = (64.0 / f64::from(target_w)).min(1.0);
    let (small_w, small_h) = fit_within_bounds_preserving_aspect(
        target_w,
        target_h,
        0.25_f64.max(min_scale),
        MAX_BLURRED_WALLPAPER_WIDTH,
        MAX_BLURRED_WALLPAPER_HEIGHT,
    );
    let mut small = cropped
        .resize_exact(small_w, small_h, image::imageops::FilterType::Triangle)
        .to_rgba8();

    box_blur_rgba(&mut small, 4);
    box_blur_rgba(&mut small, 4);
    box_blur_rgba(&mut small, 3);

    let mut rgba = small.into_raw();
    for px in rgba.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }

    Some(RgbaImageBuffer {
        width: small_w,
        height: small_h,
        rgba,
    })
}

fn build_unblurred_wallpaper_rgba(
    img: &image::DynamicImage,
    target_w: u32,
    target_h: u32,
) -> Option<RgbaImageBuffer> {
    let cropped = center_crop_for_aspect(img, target_w, target_h)?;
    let (out_w, out_h) = fit_within_bounds_preserving_aspect(
        target_w,
        target_h,
        1.0,
        MAX_UNBLURRED_WALLPAPER_WIDTH,
        MAX_UNBLURRED_WALLPAPER_HEIGHT,
    );
    let resized = cropped
        .resize_exact(out_w, out_h, image::imageops::FilterType::Triangle)
        .to_rgba8();
    let mut rgba = resized.into_raw();
    for px in rgba.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }

    Some(RgbaImageBuffer {
        width: out_w,
        height: out_h,
        rgba,
    })
}

fn box_blur_rgba(img: &mut image::RgbaImage, radius: usize) {
    let w = img.width() as usize;
    let h = img.height() as usize;
    if w == 0 || h == 0 || radius == 0 {
        return;
    }
    let window = (radius * 2 + 1) as u32;
    let mut temp = vec![0u8; w * h * 4];
    let src = img.as_raw();

    // Horizontal pass.
    for y in 0..h {
        let row = y * w * 4;
        for x in 0..w {
            let mut sum = [0u32; 3];
            for dx in -(radius as isize)..=(radius as isize) {
                let sx = (x as isize + dx).clamp(0, (w - 1) as isize) as usize;
                let idx = row + sx * 4;
                sum[0] += u32::from(src[idx]);
                sum[1] += u32::from(src[idx + 1]);
                sum[2] += u32::from(src[idx + 2]);
            }
            let dst = row + x * 4;
            temp[dst] = (sum[0] / window) as u8;
            temp[dst + 1] = (sum[1] / window) as u8;
            temp[dst + 2] = (sum[2] / window) as u8;
            temp[dst + 3] = 255;
        }
    }

    // Vertical pass.
    let dst: &mut [u8] = img.as_mut();
    for y in 0..h {
        for x in 0..w {
            let mut sum = [0u32; 3];
            for dy in -(radius as isize)..=(radius as isize) {
                let sy = (y as isize + dy).clamp(0, (h - 1) as isize) as usize;
                let idx = (sy * w + x) * 4;
                sum[0] += u32::from(temp[idx]);
                sum[1] += u32::from(temp[idx + 1]);
                sum[2] += u32::from(temp[idx + 2]);
            }
            let out_idx = (y * w + x) * 4;
            dst[out_idx] = (sum[0] / window) as u8;
            dst[out_idx + 1] = (sum[1] / window) as u8;
            dst[out_idx + 2] = (sum[2] / window) as u8;
            dst[out_idx + 3] = 255;
        }
    }
}

/// Decodes and center-crops a user avatar image (e.g. `~/.face` or AccountsService icon) into a
/// square `target_px × target_px` [`RgbaImageBuffer`] with strict size/dimension bounds.
#[must_use]
pub fn load_bounded_avatar(path: &Path, target_px: u32) -> Option<Arc<RgbaImageBuffer>> {
    if target_px == 0 || target_px > 512 || is_video_extension(path) {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_AVATAR_FILE_BYTES {
        return None;
    }
    let mut reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = ImageLimits::default();
    limits.max_image_width = Some(MAX_AVATAR_DIM);
    limits.max_image_height = Some(MAX_AVATAR_DIM);
    limits.max_alloc = Some(MAX_AVATAR_DECODE_ALLOC);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 || w > MAX_AVATAR_DIM || h > MAX_AVATAR_DIM {
        return None;
    }
    let side = w.min(h);
    let cropped = img.crop_imm((w - side) / 2, (h - side) / 2, side, side);
    let resized = cropped
        .resize_exact(target_px, target_px, image::imageops::FilterType::Triangle)
        .to_rgba8();
    Some(Arc::new(RgbaImageBuffer {
        width: target_px,
        height: target_px,
        rgba: resized.into_raw(),
    }))
}

/// Resolves the local system hostname safely without FFI (`gethostname`).
#[must_use]
pub fn current_hostname() -> String {
    for path in ["/proc/sys/kernel/hostname", "/etc/hostname"] {
        if let Ok(raw) = std::fs::read_to_string(path) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !trimmed.contains('\0') {
                return trimmed.to_owned();
            }
        }
    }
    std::env::var("HOSTNAME")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "localhost".to_owned())
}

// ================================================================================================
// Rune Lock Screen View Model & Bridge
// ================================================================================================

/// Compact now-playing media track summary shown in the lock screen top status strip.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockMediaInfo {
    /// Track title (`xesam:title`).
    pub title: String,
    /// Track artist (`xesam:artist`).
    pub artist: String,
    /// `true` if actively playing (controls play/pause indicator).
    pub playing: bool,
}

impl LockMediaInfo {
    /// Formats a compact `"Title — Artist"` (or `"Title"`) status string.
    #[must_use]
    pub fn compact_label(&self) -> String {
        let title = self.title.trim();
        let artist = self.artist.trim();
        if !title.is_empty() && !artist.is_empty() {
            format!("{title} — {artist}")
        } else if !title.is_empty() {
            title.to_owned()
        } else {
            artist.to_owned()
        }
    }
}

/// UI interaction actions emitted by Rune lock screen elements (`on_press`) and drained by
/// [`NativeSessionLocker`] immediately after each frame step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockUiAction {
    /// User clicked the inline submit button on the password input field.
    SubmitPassword,
    /// User tapped one of the bottom quick power pills (Suspend / Reboot / Shutdown).
    PowerTap(LockPowerAction),
    /// User clicked outside the power pills, cancelling any armed Reboot/Shutdown confirmation.
    DismissPowerConfirm,
}

/// Complete per-output reactive view state rendered by a [`LockViewFn`] inside
/// [`CpuPanelRuntime<LockSurfaceState>`].
#[derive(Clone)]
pub struct LockSurfaceState {
    /// Wayland `wl_output` global ID.
    pub output_id: u32,
    /// Output connector name (e.g. `"eDP-1"`).
    pub output_name: String,
    /// Logical surface width in pixels.
    pub width: u32,
    /// Logical surface height in pixels.
    pub height: u32,
    /// `true` if this output displays the interactive password auth card and power pills.
    pub is_primary: bool,
    /// Formatted local wall-clock time string (e.g. `"09:42"`).
    pub time_text: String,
    /// Formatted local date subtitle (e.g. `"Saturday, December 12"`).
    pub date_text: String,
    /// Login username (`user` in `user@host`).
    pub username: String,
    /// Full display name (GECOS full name, falling back to `username`).
    pub display_name: String,
    /// Local system hostname (`host` in `user@host`).
    pub hostname: String,
    /// Optional decoded square user avatar RGBA8 pixels.
    pub avatar: Option<Arc<RgbaImageBuffer>>,
    /// Cached Rune [`Pixels`] handle for [`Self::avatar`].
    pub avatar_pixels: Option<Pixels>,
    /// Optional pre-blurred wallpaper RGBA8 pixels sized to `(width, height)`.
    pub wallpaper: Option<Arc<RgbaImageBuffer>>,
    /// Cached Rune [`Pixels`] handle for [`Self::wallpaper`].
    pub wallpaper_pixels: Option<Pixels>,
    /// Raw entered password character count (displayed dots clamp to
    /// [`MAX_DISPLAYED_PASSWORD_DOTS`]).
    pub password_dot_count: usize,
    /// `true` when Caps Lock is active.
    pub caps_lock: bool,
    /// `true` while PAM verification is in flight.
    pub verifying: bool,
    /// Current authentication error or `pam_faillock` lockout message, if any.
    pub error_message: Option<String>,
    /// Number of consecutive failed auth attempts.
    pub failed_attempts: u32,
    /// Current damped horizontal shake offset in logical pixels (`0.0` when idle).
    pub shake_offset_x: f32,
    /// Short active XKB keyboard layout badge (e.g. `"US"`, `"DE"`).
    pub xkb_layout: String,
    /// Live or cached battery snapshot (`!battery.is_present` hides battery pill on desktops).
    pub battery: BatterySnapshot,
    /// Optional compact media indicator (`None` when hidden or nothing playing).
    pub media: Option<LockMediaInfo>,
    /// Whether bottom Quick Power Action Pills (Suspend/Reboot/Shutdown) are shown.
    pub show_power_pills: bool,
    /// Currently armed destructive power pill awaiting a second tap within 4 seconds.
    pub pending_power_confirm: Option<LockPowerAction>,
    /// Active semantic theme tokens (used by `kylver-shell-ui` to derive `KylverLook`).
    pub tokens: SemanticTokens,
    /// Optional resolved active window decoration pack snapshot (used by `kylver-shell-ui` when
    /// `tokens.effects.shell_inherit_decorations` is enabled).
    pub decoration: Option<kylver_services::ShellDecorationSnapshot>,
    /// Pending UI actions queued by `on_press` handlers for [`NativeSessionLocker`].
    pending_actions: Vec<LockUiAction>,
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
        let avatar_pixels = avatar.as_ref().map(|buf| buf.to_rune_pixels());
        let now = Local::now();
        Self {
            output_id,
            output_name,
            width: width.max(1),
            height: height.max(1),
            is_primary,
            time_text: now.format("%H:%M").to_string(),
            date_text: now.format("%A, %B %-d").to_string(),
            username: cfg.username.clone(),
            display_name: cfg.display_name.clone(),
            hostname: cfg.hostname.clone(),
            avatar,
            avatar_pixels,
            wallpaper: None,
            wallpaper_pixels: None,
            password_dot_count: 0,
            caps_lock: false,
            verifying: false,
            error_message: None,
            failed_attempts: 0,
            shake_offset_x: 0.0,
            xkb_layout: cfg.initial_xkb_layout.clone(),
            battery: cfg.battery.clone(),
            media: if cfg.lock_config.show_media_widget {
                cfg.media.clone()
            } else {
                None
            },
            show_power_pills: cfg.lock_config.show_power_pills,
            pending_power_confirm: None,
            tokens: cfg.tokens.clone(),
            decoration: cfg.decoration.clone(),
            pending_actions: Vec::new(),
        }
    }

    /// Returns the number of masked password dots to render, clamped to
    /// [`MAX_DISPLAYED_PASSWORD_DOTS`].
    #[must_use]
    pub fn displayed_dot_count(&self) -> usize {
        self.password_dot_count.min(MAX_DISPLAYED_PASSWORD_DOTS)
    }

    /// Derives 1–2 uppercase avatar initials from [`Self::display_name`] or [`Self::username`].
    #[must_use]
    pub fn user_initials(&self) -> String {
        let source = if self.display_name.trim().is_empty() {
            self.username.trim()
        } else {
            self.display_name.trim()
        };
        let parts: Vec<&str> = source.split_whitespace().collect();
        match parts.as_slice() {
            [] => "U".to_owned(),
            [single] => single.chars().take(2).collect::<String>().to_uppercase(),
            [first, .., last] => {
                let mut out = String::with_capacity(4);
                if let Some(ch) = first.chars().next() {
                    out.extend(ch.to_uppercase());
                }
                if let Some(ch) = last.chars().next() {
                    out.extend(ch.to_uppercase());
                }
                if out.is_empty() { "U".to_owned() } else { out }
            }
        }
    }

    /// Updates the cached blurred wallpaper buffer and Rune [`Pixels`] handle if the underlying
    /// buffer pointer changed.
    pub fn set_wallpaper(&mut self, buf: Option<Arc<RgbaImageBuffer>>) {
        let same = match (&self.wallpaper, &buf) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        self.wallpaper_pixels = buf.as_ref().map(|img| img.to_rune_pixels());
        self.wallpaper = buf;
    }

    /// Queues a [`LockUiAction`] from a Rune interaction callback.
    pub fn push_action(&mut self, action: LockUiAction) {
        self.pending_actions.push(action);
    }

    /// Drains all pending [`LockUiAction`]s queued during the latest Rune frame.
    pub fn drain_actions(&mut self) -> Vec<LockUiAction> {
        std::mem::take(&mut self.pending_actions)
    }
}

/// Function pointer signature for rendering a lock screen surface into a Rune [`El`] tree.
pub type LockViewFn = fn(&LockSurfaceState, &mut Cx<LockSurfaceState>) -> El;

/// Optional callback invoked when a per-output [`CpuPanelRuntime<LockSurfaceState>`] is created
/// so `kylver-shell-ui` / `kylver-kit` can register discovered Nerd/UI fonts on the runtime.
pub type LockFontSetupFn =
    Arc<dyn Fn(&mut rune::Runtime<LockSurfaceState>, &SemanticTokens) + Send + Sync>;

/// Power action execution callback (defaults to [`dispatch_logind_power_action`]).
pub type LockPowerExecutor = Arc<dyn Fn(LockPowerAction) + Send + Sync>;

/// Minimal fallback Rune view used when [`NativeSessionLocker`] runs without an injected
/// `kylver-shell-ui::lock_screen::lock_screen_view`.
#[must_use]
pub fn default_lock_view(state: &LockSurfaceState, _cx: &mut Cx<LockSurfaceState>) -> El {
    let bg = rgba_to_linear_color(state.tokens.surface.base);
    let card_bg = rgba_to_linear_color(state.tokens.surface.overlay);
    let fg = rgba_to_linear_color(state.tokens.text.strong);
    let muted = rgba_to_linear_color(state.tokens.text.muted);
    let danger = rgba_to_linear_color(state.tokens.text.danger);

    let mut content = col()
        .center()
        .gap(12.0)
        .child(
            text(&state.time_text)
                .font(TextStyle::new(64.0, 600.0))
                .color(fg),
        )
        .child(
            text(&state.date_text)
                .font(TextStyle::new(16.0, 400.0))
                .color(muted),
        );

    if state.is_primary {
        let dots = "•".repeat(state.displayed_dot_count());
        let field_label = if state.verifying {
            "Verifying...".to_owned()
        } else if dots.is_empty() {
            "Enter password".to_owned()
        } else {
            dots
        };
        let mut card = col()
            .w(380.0)
            .padding(20.0)
            .gap(10.0)
            .radius(12.0)
            .fill(card_bg)
            .offset(state.shake_offset_x, 0.0)
            .child(
                text(format!(
                    "{} ({}@{})",
                    state.display_name, state.username, state.hostname
                ))
                .font(TextStyle::new(14.0, 600.0))
                .color(fg),
            )
            .child(
                text(field_label)
                    .font(TextStyle::new(14.0, 400.0))
                    .color(if state.verifying { muted } else { fg }),
            );
        if let Some(err) = state.error_message.as_deref() {
            card = card.child(text(err).font(TextStyle::new(12.0, 500.0)).color(danger));
        }
        content = content.child(card);
    }

    el().w(state.width as f32)
        .h(state.height as f32)
        .fill(bg)
        .center()
        .child(content)
}

fn rgba_to_linear_color(c: kylver_tokens::Rgba) -> Color {
    let to_lin = |v: f32| {
        let s = if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    Color {
        r: to_lin(c.r),
        g: to_lin(c.g),
        b: to_lin(c.b),
        a: if c.a.is_finite() {
            c.a.clamp(0.0, 1.0)
        } else {
            1.0
        },
    }
}

// ================================================================================================
// Runtime Configuration & Errors
// ================================================================================================

/// Live configuration bundle passed to [`NativeSessionLocker`].
#[derive(Clone, Debug)]
pub struct LockRuntimeConfig {
    /// Active Kylver semantic design tokens (drives dark/light look, typography, roundness).
    pub tokens: SemanticTokens,
    /// `[lock]` policy and widget visibility flags from `shell.toml`.
    pub lock_config: LockConfig,
    /// Optional wallpaper image path to blur and composite behind the lock screen.
    pub wallpaper_path: Option<PathBuf>,
    /// Target login username passed to Linux-PAM.
    pub username: String,
    /// Human-readable display name shown on the auth card.
    pub display_name: String,
    /// System hostname displayed in `username@hostname`.
    pub hostname: String,
    /// Optional path to the user's avatar image (`~/.face` or AccountsService icon).
    pub avatar_path: Option<PathBuf>,
    /// Initial battery telemetry (`!is_present` hides battery pill on desktops).
    pub battery: BatterySnapshot,
    /// Optional currently playing media track summary.
    pub media: Option<LockMediaInfo>,
    /// Initial keyboard layout short code before XKB keymap group reporting arrives.
    pub initial_xkb_layout: String,
    /// Optional resolved active window decoration pack snapshot for auth-card chrome inheritance.
    pub decoration: Option<kylver_services::ShellDecorationSnapshot>,
}

impl Default for LockRuntimeConfig {
    fn default() -> Self {
        let tokens = SemanticTokens::dark_default();
        let wallpaper_path = tokens.wallpaper.as_deref().map(PathBuf::from);
        let username = current_username().unwrap_or_else(|| "user".to_owned());
        let display_name = current_display_name().unwrap_or_else(|| username.clone());
        let avatar_path = discover_user_avatar(&username);
        Self {
            tokens,
            lock_config: LockConfig::default(),
            wallpaper_path,
            username,
            display_name,
            hostname: current_hostname(),
            avatar_path,
            battery: BatterySnapshot::default(),
            media: None,
            initial_xkb_layout: "US".to_owned(),
            decoration: None,
        }
    }
}

impl LockRuntimeConfig {
    /// Builds a [`LockRuntimeConfig`] populated from resolved theme tokens, `[lock]` config,
    /// battery telemetry, media summary, and current POSIX user/host metadata.
    #[must_use]
    pub fn from_system(
        tokens: SemanticTokens,
        lock_config: LockConfig,
        battery: BatterySnapshot,
        media: Option<LockMediaInfo>,
    ) -> Self {
        let wallpaper_path = tokens
            .wallpaper
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let username = current_username().unwrap_or_else(|| "user".to_owned());
        let display_name = current_display_name().unwrap_or_else(|| username.clone());
        let avatar_path = discover_user_avatar(&username);
        Self {
            tokens,
            lock_config,
            wallpaper_path,
            username,
            display_name,
            hostname: current_hostname(),
            avatar_path,
            battery,
            media,
            initial_xkb_layout: "US".to_owned(),
            decoration: None,
        }
    }

    /// Attaches a resolved active window decoration pack snapshot to this lock screen runtime.
    #[must_use]
    pub fn with_decoration(
        mut self,
        decoration: Option<kylver_services::ShellDecorationSnapshot>,
    ) -> Self {
        self.decoration = decoration;
        self
    }
}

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
        Self {
            state: Arc::new(Mutex::new(LockStateMachine::new(pam_configured))),
            authenticator,
            config,
            view_fn: default_lock_view,
            font_setup: None,
            power_executor: Arc::new(dispatch_logind_power_action),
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
        let pam_ok = self.authenticator.is_configured();
        {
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
        }

        let (wake_tx, wake_rx) = channel::channel::<LockerEvent>();
        let pam_wake_tx = wake_tx.clone();
        let pam_worker =
            PamAuthWorker::spawn_with_waker(Arc::clone(&self.authenticator), move || {
                let _ = pam_wake_tx.send(LockerEvent::PamReady);
            })
            .map_err(SessionLockError::PamWorker)?;

        let mut event_queue = conn.new_event_queue::<WaylandLockState>();
        let qh = event_queue.handle();
        let display = conn.display();
        let _registry = display.get_registry(&qh, ());

        let mut event_loop: EventLoop<'static, WaylandLockState> = EventLoop::try_new()?;
        let loop_handle = event_loop.handle();

        let avatar = self
            .config
            .avatar_path
            .as_deref()
            .and_then(|p| load_bounded_avatar(p, 112));
        let backdrop = WallpaperBackdrop::from_path(self.config.wallpaper_path.clone());

        let mut state = WaylandLockState {
            conn: conn.clone(),
            display: display.clone(),
            loop_handle: loop_handle.clone(),
            shared: Arc::clone(&self.state),
            config: self.config.clone(),
            view_fn: self.view_fn,
            font_setup: self.font_setup.clone(),
            power_executor: Arc::clone(&self.power_executor),
            pam_worker,
            next_pam_req_id: AtomicU64::new(1),
            active_pam_req_id: None,
            backdrop,
            avatar,

            compositor: None,
            shm: None,
            rune_manager: None,
            seat: None,
            keyboard: None,
            pointer: None,
            lock_manager: None,
            session_lock: None,
            received_locked_event: false,
            rejected_before_lock: false,
            unlock_sync_started: None,
            unlock_sync_cb: None,
            should_exit: false,

            outputs: BTreeMap::new(),
            surfaces: HashMap::new(),
            surface_id_to_output: HashMap::new(),
            pointer_output_id: None,
            pointer_pos: (0.0, 0.0),

            xkb_context: xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            xkb_keymap: None,
            xkb_state: None,
            xkb_layout_name: self.config.initial_xkb_layout.clone(),
            repeat_rate: DEFAULT_KEY_REPEAT_RATE,
            repeat_delay_ms: DEFAULT_KEY_REPEAT_DELAY_MS,
            repeat_key: None,
            repeat_timer_token: None,
            compositor_sends_repeat: false,

            shake: LockShakeAnimation::new(),
            power_confirm: PowerConfirmState::new(),
            anim_timer_token: None,
            frame_ack_timeout: self.frame_ack_timeout,
            frame_ack_timer_token: None,
            last_frame_at: Instant::now(),
        };
        state.ensure_default_keymap();

        // Roundtrip 1 discovers globals; Roundtrip 2 receives output metadata & seat capabilities.
        event_queue.roundtrip(&mut state)?;
        event_queue.roundtrip(&mut state)?;

        let Some(lock_manager) = state.lock_manager.clone() else {
            state.cleanup_globals();
            state.record_error("Wayland compositor does not advertise ext_session_lock_manager_v1");
            return Err(SessionLockError::MissingGlobal {
                global: "ext_session_lock_manager_v1",
            });
        };
        if state.compositor.is_none() {
            state.cleanup_globals();
            state.record_error("Wayland compositor does not advertise wl_compositor");
            return Err(SessionLockError::MissingGlobal {
                global: "wl_compositor",
            });
        }
        if state.rune_manager.is_none() && state.shm.is_none() {
            state.cleanup_globals();
            state.record_error(
                "Wayland compositor advertises neither kylver_rune_surface_manager_v1 nor wl_shm",
            );
            return Err(SessionLockError::MissingGlobal { global: "wl_shm" });
        }

        // Request the session lock and create lock surfaces for all connected outputs.
        let session_lock = lock_manager.lock(&qh, ());
        state.session_lock = Some(session_lock);
        let initial_outputs: Vec<u32> = state.outputs.keys().copied().collect();
        for out_id in initial_outputs {
            state.create_surface_for_output(out_id, &qh);
        }
        let _ = conn.flush();

        // Channel source waking the event loop when PAM worker finishes.
        let qh_chan = qh.clone();
        loop_handle
            .insert_source(wake_rx, move |event, _, st| {
                if let channel::Event::Msg(LockerEvent::PamReady) = event {
                    st.drain_pam_responses(&qh_chan);
                }
            })
            .map_err(|e| calloop::Error::OtherError(Box::new(e.error)))?;

        // Minute-aligned wall-clock timer (1 wakeup/min while idle).
        let qh_clock = qh.clone();
        loop_handle
            .insert_source(
                Timer::from_duration(duration_until_next_minute()),
                move |_, _, st| {
                    if st.should_exit {
                        return TimeoutAction::Drop;
                    }
                    st.repaint_all_surfaces(&qh_clock);
                    TimeoutAction::ToDuration(duration_until_next_minute())
                },
            )
            .map_err(|e| calloop::Error::OtherError(Box::new(e.error)))?;

        // Wayland socket source.
        WaylandSource::new(conn.clone(), event_queue)
            .insert(loop_handle)
            .map_err(|e| calloop::Error::OtherError(Box::new(e.error)))?;

        while !state.should_exit {
            let wait = if state.unlock_sync_started.is_some() {
                Some(Duration::from_millis(25))
            } else {
                Some(Duration::from_secs(5))
            };
            event_loop.dispatch(wait, &mut state)?;
            state.reap_retired_buffers();
            state.drain_pam_responses(&qh);
            if let Some(started) = state.unlock_sync_started
                && started.elapsed() >= UNLOCK_SYNC_TIMEOUT
            {
                state.should_exit = true;
            }
            let _ = conn.flush();
        }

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
}

enum LockerEvent {
    PamReady,
}

/// Safe `wl_shm` backing buffer backed by `memfd_create` (with `tempfile` fallback), tracking
/// compositor ownership via `busy: Arc<AtomicBool>` cleared on `wl_buffer::Event::Release`.
struct ShmFrameBuffer {
    file: File,
    pool: WlShmPool,
    buffer: WlBuffer,
    width: u32,
    height: u32,
    byte_len: usize,
    busy: Arc<AtomicBool>,
}

impl ShmFrameBuffer {
    fn create(
        shm: &WlShm,
        qh: &QueueHandle<WaylandLockState>,
        width: u32,
        height: u32,
    ) -> Option<Self> {
        if !is_valid_lock_configure_dimensions(width, height) {
            return None;
        }
        let w = width;
        let h = height;
        let stride = w.checked_mul(4)?;
        let byte_len = stride.checked_mul(h)? as usize;
        let size_i32 = i32::try_from(byte_len).ok()?;
        let w_i32 = i32::try_from(w).ok()?;
        let h_i32 = i32::try_from(h).ok()?;
        let stride_i32 = i32::try_from(stride).ok()?;

        let file = create_shm_backing_file(byte_len)?;
        let busy = Arc::new(AtomicBool::new(false));
        let pool = shm.create_pool(file.as_fd(), size_i32, qh, ());
        let buffer = pool.create_buffer(
            0,
            w_i32,
            h_i32,
            stride_i32,
            wl_shm::Format::Xrgb8888,
            qh,
            Arc::clone(&busy),
        );
        Some(Self {
            file,
            pool,
            buffer,
            width: w,
            height: h,
            byte_len,
            busy,
        })
    }

    fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    fn mark_busy(&self) {
        self.busy.store(true, Ordering::Release);
    }

    fn write_pixels(&mut self, pixels: &[u8]) -> bool {
        if pixels.len() != self.byte_len || self.is_busy() {
            return false;
        }
        self.file.seek(SeekFrom::Start(0)).is_ok()
            && self.file.write_all(pixels).is_ok()
            && self.file.flush().is_ok()
    }

    fn destroy(self) {
        self.buffer.destroy();
        self.pool.destroy();
    }
}

fn create_shm_backing_file(byte_len: usize) -> Option<File> {
    let file = memfd_create(c"kylver-lock-shm", MemfdFlags::CLOEXEC)
        .map(File::from)
        .ok()?;
    file.set_len(byte_len as u64).ok()?;
    Some(file)
}

struct OutputSlot {
    global_name: u32,
    wl_output: WlOutput,
    name: String,
    width: u32,
    height: u32,
    scale: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuneRecoveryTrigger {
    /// `kylver_rune_surface_v1.frame_done` did not arrive within `frame_ack_timeout`.
    FrameAckTimeout,
    /// `CpuPanelRuntime::step_frame` failed synchronously inside `render_and_commit_surface`.
    StepError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuneRecoveryAction {
    /// Disable wallpaper and rebuild a compact v1 gradient-only Rune ring.
    RetryGradientOnlyRune,
    /// Destroy `kylver_rune_surface_v1` and switch the lock surface to `wl_shm` CPU fallback.
    FallbackToWlShm,
    /// No `wl_shm` is available after an async `FrameAckTimeout`; clear in-flight gate and retry once.
    ResyncRuneOnce,
    /// Already in gradient-only Rune mode with no `wl_shm` during a synchronous `StepError`;
    /// clear in-flight state and stop without recursing into `render_and_commit_surface`.
    AbortWithoutRecursing,
}

const fn plan_rune_recovery_action(
    can_drop_wallpaper: bool,
    has_shm: bool,
    trigger: RuneRecoveryTrigger,
) -> RuneRecoveryAction {
    if can_drop_wallpaper {
        RuneRecoveryAction::RetryGradientOnlyRune
    } else if has_shm {
        RuneRecoveryAction::FallbackToWlShm
    } else {
        match trigger {
            RuneRecoveryTrigger::FrameAckTimeout => RuneRecoveryAction::ResyncRuneOnce,
            RuneRecoveryTrigger::StepError => RuneRecoveryAction::AbortWithoutRecursing,
        }
    }
}

fn next_rune_ack_remaining(
    in_flight_timestamps: impl IntoIterator<Item = Option<Instant>>,
    now: Instant,
    timeout: Duration,
) -> Option<Duration> {
    let mut min_remaining: Option<Duration> = None;
    for since in in_flight_timestamps.into_iter().flatten() {
        let elapsed = now.saturating_duration_since(since);
        let rem = timeout.saturating_sub(elapsed);
        min_remaining = Some(min_remaining.map_or(rem, |cur| cur.min(rem)));
    }
    min_remaining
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
    configured_size: Option<(u32, u32)>,
    backend: LockSurfaceBackend,
}

impl LockSurfaceSlot {
    fn reap_retired(&mut self) {
        if let LockSurfaceBackend::Shm {
            retired_buffers, ..
        } = &mut self.backend
        {
            let mut still_busy = Vec::new();
            for buf in retired_buffers.drain(..) {
                if buf.is_busy() {
                    still_busy.push(buf);
                } else {
                    buf.destroy();
                }
            }
            *retired_buffers = still_busy;
        }
    }

    fn acquire_free_shm_buffer(
        &mut self,
        shm: &WlShm,
        qh: &QueueHandle<WaylandLockState>,
        width: u32,
        height: u32,
    ) -> Option<usize> {
        let LockSurfaceBackend::Shm {
            buffers,
            retired_buffers,
        } = &mut self.backend
        else {
            return None;
        };

        let mut matching = Vec::new();
        for buf in buffers.drain(..) {
            if buf.width == width && buf.height == height {
                matching.push(buf);
            } else if buf.is_busy() {
                retired_buffers.push(buf);
            } else {
                buf.destroy();
            }
        }
        *buffers = matching;

        let mut still_busy = Vec::new();
        for buf in retired_buffers.drain(..) {
            if buf.is_busy() {
                still_busy.push(buf);
            } else {
                buf.destroy();
            }
        }
        *retired_buffers = still_busy;

        if let Some(idx) = buffers.iter().position(|b| !b.is_busy()) {
            return Some(idx);
        }
        if buffers.len() >= 3 {
            return None;
        }
        let fresh = ShmFrameBuffer::create(shm, qh, width, height)?;
        buffers.push(fresh);
        Some(buffers.len() - 1)
    }

    fn destroy(self) {
        self.lock_surface.destroy();
        match self.backend {
            LockSurfaceBackend::Rune { rune_surface, .. } => {
                rune_surface.destroy();
            }
            LockSurfaceBackend::Shm {
                mut buffers,
                mut retired_buffers,
            } => {
                for buf in buffers.drain(..) {
                    buf.destroy();
                }
                for buf in retired_buffers.drain(..) {
                    buf.destroy();
                }
            }
        }
        self.surface.destroy();
    }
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
    pam_worker: PamAuthWorker,
    next_pam_req_id: AtomicU64,
    active_pam_req_id: Option<u64>,
    backdrop: WallpaperBackdrop,
    avatar: Option<Arc<RgbaImageBuffer>>,

    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    rune_manager: Option<KylverRuneSurfaceManagerV1>,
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

impl WaylandLockState {
    fn record_error(&self, message: &str) {
        self.shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .on_runtime_error(message);
    }

    fn ensure_default_keymap(&mut self) {
        if self.xkb_state.is_some() {
            return;
        }
        if let Some(keymap) = xkb::Keymap::new_from_names(
            &self.xkb_context,
            "",
            "",
            "",
            "",
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        ) {
            let xkb_state = xkb::State::new(&keymap);
            self.xkb_layout_name = extract_xkb_layout_badge(&keymap, 0);
            self.xkb_keymap = Some(keymap);
            self.xkb_state = Some(xkb_state);
        }
    }

    fn cancel_key_repeat(&mut self) {
        self.repeat_key = None;
        if let Some(token) = self.repeat_timer_token.take() {
            self.loop_handle.remove(token);
        }
    }

    fn ensure_animation_timer(&mut self, qh: &QueueHandle<Self>) {
        if self.anim_timer_token.is_some() || self.should_exit {
            return;
        }
        let qh_anim = qh.clone();
        if let Ok(token) =
            self.loop_handle
                .insert_source(Timer::from_duration(ANIMATION_TICK), move |_, _, st| {
                    if st.should_exit {
                        st.anim_timer_token = None;
                        return TimeoutAction::Drop;
                    }
                    let now = Instant::now();
                    let shake_active = st.shake.is_active(now);
                    let shake_finished = st.shake.finish_if_elapsed(now);
                    let confirm_expired = st.power_confirm.expire_if_needed(now);
                    let confirm_active = st.power_confirm.armed_action(now).is_some();

                    if shake_active || shake_finished || confirm_expired {
                        st.repaint_primary_surface(&qh_anim);
                    }

                    if shake_active || confirm_active {
                        TimeoutAction::ToDuration(ANIMATION_TICK)
                    } else {
                        st.anim_timer_token = None;
                        TimeoutAction::Drop
                    }
                })
        {
            self.anim_timer_token = Some(token);
        }
    }

    fn cancel_frame_ack_timer_if_idle(&mut self) {
        let any_in_flight = self.surfaces.values().any(|slot| {
            matches!(
                slot.backend,
                LockSurfaceBackend::Rune {
                    in_flight_since: Some(_),
                    ..
                }
            )
        });
        if !any_in_flight && let Some(token) = self.frame_ack_timer_token.take() {
            self.loop_handle.remove(token);
        }
    }

    fn ensure_frame_ack_timer(&mut self, qh: &QueueHandle<Self>) {
        if self.frame_ack_timer_token.is_some() || self.should_exit {
            return;
        }
        let timeout = self.frame_ack_timeout.max(Duration::from_millis(10));
        let qh_ack = qh.clone();
        if let Ok(token) =
            self.loop_handle
                .insert_source(Timer::from_duration(timeout), move |_, _, st| {
                    if st.should_exit {
                        st.frame_ack_timer_token = None;
                        return TimeoutAction::Drop;
                    }
                    let now = Instant::now();
                    let stalled: Vec<u32> = st
                        .surfaces
                        .iter()
                        .filter_map(|(&out_id, slot)| match &slot.backend {
                            LockSurfaceBackend::Rune {
                                in_flight_since: Some(since),
                                ..
                            } if now.saturating_duration_since(*since) >= st.frame_ack_timeout => {
                                Some(out_id)
                            }
                            _ => None,
                        })
                        .collect();

                    for out_id in stalled {
                        st.recover_stalled_rune_surface(
                            out_id,
                            &qh_ack,
                            RuneRecoveryTrigger::FrameAckTimeout,
                        );
                    }

                    let min_remaining = next_rune_ack_remaining(
                        st.surfaces.values().map(|slot| match &slot.backend {
                            LockSurfaceBackend::Rune {
                                in_flight_since, ..
                            } => *in_flight_since,
                            LockSurfaceBackend::Shm { .. } => None,
                        }),
                        Instant::now(),
                        st.frame_ack_timeout,
                    );

                    if let Some(rem) = min_remaining {
                        TimeoutAction::ToDuration(rem.max(Duration::from_millis(10)))
                    } else {
                        st.frame_ack_timer_token = None;
                        TimeoutAction::Drop
                    }
                })
        {
            self.frame_ack_timer_token = Some(token);
        }
    }

    fn build_rune_runtime(
        &self,
        output_id: u32,
        output_name: String,
        width: u32,
        height: u32,
        scale: f32,
        is_primary: bool,
    ) -> Result<CpuPanelRuntime<LockSurfaceState>, PanelRuntimeError> {
        let init_state = LockSurfaceState::new(
            output_id,
            output_name,
            width.max(1),
            height.max(1),
            is_primary,
            &self.config,
            self.avatar.clone(),
        );
        let mut runtime = CpuPanelRuntime::new(
            format!("lock-{output_id}"),
            init_state,
            self.view_fn,
            (width.max(1) as f32, height.max(1) as f32),
            scale,
        )?;
        if let Some(setup) = &self.font_setup {
            setup(runtime.runtime_mut(), &self.config.tokens);
        }
        Ok(runtime)
    }

    /// Recovers a lock surface whose `kylver_rune_surface_v1` ring/commit failed or timed out
    /// waiting for `frame_done`, preventing a permanent black-screen deadlock while strictly
    /// bounding synchronous re-entry:
    /// 1. First, if a wallpaper was active on the Rune surface, disable wallpaper and rebuild a
    ///    minimal v1 `CpuPanelRuntime` (no image region) so a compact gradient-only ring attaches.
    /// 2. Otherwise, if `wl_shm` is available, seamlessly switch the surface to `wl_shm` fallback
    ///    (destroying `rune_surface`) and commit a CPU-rasterized lock frame immediately.
    /// 3. If `wl_shm` is unavailable: on asynchronous [`RuneRecoveryTrigger::FrameAckTimeout`],
    ///    unblock the in-flight gate and retry once; on synchronous
    ///    [`RuneRecoveryTrigger::StepError`], log and return without recursing into
    ///    `render_and_commit_surface` so persistent step errors cannot overflow the stack.
    fn recover_stalled_rune_surface(
        &mut self,
        output_id: u32,
        qh: &QueueHandle<Self>,
        trigger: RuneRecoveryTrigger,
    ) {
        let Some((width, height)) = self
            .surfaces
            .get(&output_id)
            .and_then(|s| s.configured_size)
        else {
            return;
        };
        let (out_name, scale) = self.outputs.get(&output_id).map_or_else(
            || (format!("output-{output_id}"), 1.0_f32),
            |o| (o.name.clone(), (o.scale.max(1)) as f32),
        );
        let is_primary = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .primary_output_id()
            == Some(output_id);

        let has_wallpaper = self.backdrop.is_loaded();
        let can_drop_wallpaper = self.surfaces.get(&output_id).is_some_and(|slot| {
            matches!(
                &slot.backend,
                LockSurfaceBackend::Rune {
                    wallpaper_disabled: false,
                    runtime,
                    ..
                } if runtime.ring_layout().image_region_bytes() > 0 || has_wallpaper
            )
        });

        let mut action = plan_rune_recovery_action(can_drop_wallpaper, self.shm.is_some(), trigger);

        if action == RuneRecoveryAction::RetryGradientOnlyRune {
            match self.build_rune_runtime(output_id, out_name, width, height, scale, is_primary) {
                Ok(fresh_runtime) => {
                    tracing::warn!(
                        output_id,
                        width,
                        height,
                        "kylver_rune_surface_v1 lock frame stalled or failed with wallpaper; retrying gradient-only Rune ring"
                    );
                    if let Some(slot) = self.surfaces.get_mut(&output_id)
                        && let LockSurfaceBackend::Rune {
                            runtime,
                            in_flight_since,
                            wallpaper_disabled,
                            ..
                        } = &mut slot.backend
                    {
                        **runtime = fresh_runtime;
                        *in_flight_since = None;
                        *wallpaper_disabled = true;
                    }
                    self.render_and_commit_surface(output_id, qh);
                    return;
                }
                Err(err) => {
                    tracing::warn!(
                        output_id,
                        error = %err,
                        "failed to allocate gradient-only Rune runtime during recovery; advancing fallback stage"
                    );
                    action = plan_rune_recovery_action(false, self.shm.is_some(), trigger);
                }
            }
        }

        match action {
            RuneRecoveryAction::FallbackToWlShm => {
                tracing::warn!(
                    output_id,
                    width,
                    height,
                    "kylver_rune_surface_v1 lock surface did not acknowledge frame; falling back to wl_shm"
                );
                if let Some(slot) = self.surfaces.get_mut(&output_id) {
                    let prev = std::mem::replace(
                        &mut slot.backend,
                        LockSurfaceBackend::Shm {
                            buffers: Vec::new(),
                            retired_buffers: Vec::new(),
                        },
                    );
                    if let LockSurfaceBackend::Rune { rune_surface, .. } = prev {
                        rune_surface.destroy();
                    }
                }
                self.cancel_frame_ack_timer_if_idle();
                self.render_and_commit_surface(output_id, qh);
            }
            RuneRecoveryAction::ResyncRuneOnce => {
                tracing::warn!(
                    output_id,
                    "kylver_rune_surface_v1 lock surface frame_done timed out and wl_shm is unavailable; retrying full resync"
                );
                if let Some(slot) = self.surfaces.get_mut(&output_id)
                    && let LockSurfaceBackend::Rune {
                        runtime,
                        in_flight_since,
                        ..
                    } = &mut slot.backend
                {
                    runtime.on_frame_done(0, runtime.frame_seq());
                    runtime.force_full_atlas_resync();
                    *in_flight_since = None;
                }
                self.render_and_commit_surface(output_id, qh);
            }
            RuneRecoveryAction::AbortWithoutRecursing
            | RuneRecoveryAction::RetryGradientOnlyRune => {
                tracing::error!(
                    output_id,
                    "kylver_rune_surface_v1 step_frame failed in gradient-only mode and wl_shm is unavailable; halting synchronous retry"
                );
                if let Some(slot) = self.surfaces.get_mut(&output_id)
                    && let LockSurfaceBackend::Rune {
                        runtime,
                        in_flight_since,
                        ..
                    } = &mut slot.backend
                {
                    runtime.on_frame_done(0, runtime.frame_seq());
                    *in_flight_since = None;
                }
                self.cancel_frame_ack_timer_if_idle();
            }
        }
    }

    fn arm_key_repeat(&mut self, key: u32, qh: &QueueHandle<Self>) {
        self.cancel_key_repeat();
        if self.compositor_sends_repeat || self.repeat_rate <= 0 {
            return;
        }
        let keycode = xkb::Keycode::new(key.saturating_add(8));
        let Some(keymap) = &self.xkb_keymap else {
            return;
        };
        if !keymap.key_repeats(keycode) {
            return;
        }
        if let Some(xkb_state) = &self.xkb_state {
            let sym = xkb_state.key_get_one_sym(keycode);
            if matches!(
                sym,
                xkb::Keysym::Return | xkb::Keysym::KP_Enter | xkb::Keysym::Escape
            ) {
                return;
            }
        }

        let delay = Duration::from_millis(self.repeat_delay_ms.max(0) as u64);
        let period_ns = (1_000_000_000u64 / (self.repeat_rate as u64)).max(1_000_000);
        let period = Duration::from_nanos(period_ns);
        let qh_rep = qh.clone();

        if let Ok(token) =
            self.loop_handle
                .insert_source(Timer::from_duration(delay), move |_, _, st| {
                    if st.repeat_key != Some(key) || st.should_exit {
                        st.repeat_timer_token = None;
                        return TimeoutAction::Drop;
                    }
                    st.handle_key_press(key, true, &qh_rep);
                    if st.repeat_key == Some(key) && !st.should_exit {
                        TimeoutAction::ToDuration(period)
                    } else {
                        st.repeat_timer_token = None;
                        TimeoutAction::Drop
                    }
                })
        {
            self.repeat_key = Some(key);
            self.repeat_timer_token = Some(token);
        }
    }

    fn submit_password(&mut self, qh: &QueueHandle<Self>) {
        self.cancel_key_repeat();
        let submitted = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .on_submit();
        let Some(secret) = submitted else {
            return;
        };
        let req_id = self.next_pam_req_id.fetch_add(1, Ordering::AcqRel);
        self.active_pam_req_id = Some(req_id);
        self.repaint_primary_surface(qh);
        if let Err(err) = self
            .pam_worker
            .submit(req_id, self.config.username.clone(), secret)
        {
            self.active_pam_req_id = None;
            self.apply_pam_result(PamAuthResult::Error(err.to_string()), qh);
        }
    }

    fn drain_pam_responses(&mut self, qh: &QueueHandle<Self>) {
        while let Ok(resp) = self.pam_worker.try_recv() {
            if self.active_pam_req_id == Some(resp.request_id) {
                self.active_pam_req_id = None;
                self.apply_pam_result(resp.result, qh);
            }
        }
    }

    fn apply_pam_result(&mut self, result: PamAuthResult, qh: &QueueHandle<Self>) {
        let outcome = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .on_pam_result(result);

        match outcome {
            LockAuthOutcome::Unlock => {
                self.shake.clear();
                self.power_confirm.cancel();
                self.destroy_surfaces_and_unlock();
                self.unlock_sync_started = Some(Instant::now());
                self.unlock_sync_cb = Some(self.display.sync(qh, ()));
                let _ = self.conn.flush();
            }
            LockAuthOutcome::Failed | LockAuthOutcome::LockedOut | LockAuthOutcome::Error => {
                self.shake.trigger(Instant::now());
                self.ensure_animation_timer(qh);
                self.repaint_primary_surface(qh);
            }
            LockAuthOutcome::Ignored => {}
        }
    }

    fn handle_key_press(&mut self, key: u32, is_repeat: bool, qh: &QueueHandle<Self>) {
        self.ensure_default_keymap();
        let Some(xkb_state) = &self.xkb_state else {
            return;
        };
        // Wayland delivers Linux evdev keycodes; XKB keycodes are `evdev + 8`.
        let keycode = xkb::Keycode::new(key.saturating_add(8));
        let keysym = xkb_state.key_get_one_sym(keycode);
        let ctrl = xkb_state.mod_name_is_active(xkb::MOD_NAME_CTRL, xkb::STATE_MODS_EFFECTIVE);
        let alt = xkb_state.mod_name_is_active(xkb::MOD_NAME_ALT, xkb::STATE_MODS_EFFECTIVE);
        let logo = xkb_state.mod_name_is_active(xkb::MOD_NAME_LOGO, xkb::STATE_MODS_EFFECTIVE);

        match keysym {
            xkb::Keysym::Return | xkb::Keysym::KP_Enter if !is_repeat => {
                self.submit_password(qh);
            }
            xkb::Keysym::BackSpace => {
                let changed = if ctrl {
                    self.shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .on_clear()
                } else {
                    self.shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .on_backspace()
                };
                if changed {
                    self.repaint_primary_surface(qh);
                }
            }
            xkb::Keysym::Escape if !is_repeat => {
                self.cancel_key_repeat();
                let confirm_cancelled = self.power_confirm.cancel();
                let changed = self
                    .shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .on_clear();
                if changed || confirm_cancelled {
                    self.repaint_primary_surface(qh);
                }
            }
            xkb::Keysym::u | xkb::Keysym::U | xkb::Keysym::w | xkb::Keysym::W if ctrl => {
                let changed = self
                    .shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .on_clear();
                if changed {
                    self.repaint_primary_surface(qh);
                }
            }
            _ if !ctrl && !alt && !logo => {
                let text = xkb_state.key_get_utf8(keycode);
                let mut changed = false;
                {
                    let mut sm = self
                        .shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    for ch in text.chars() {
                        if sm.on_char(ch) {
                            changed = true;
                        }
                    }
                }
                let mut text_bytes = text.into_bytes();
                zeroize_bytes(&mut text_bytes);
                if changed {
                    self.repaint_primary_surface(qh);
                }
            }
            _ => {}
        }
    }

    fn create_surface_for_output(&mut self, output_id: u32, qh: &QueueHandle<Self>) {
        if self.surfaces.contains_key(&output_id) {
            return;
        }
        let (Some(compositor), Some(lock), Some(out)) = (
            &self.compositor,
            &self.session_lock,
            self.outputs.get(&output_id),
        ) else {
            return;
        };

        let surface = compositor.create_surface(qh, ());
        let surface_id = surface.id();
        let lock_surface = lock.get_lock_surface(&surface, &out.wl_output, qh, output_id);

        let backend = if let Some(rune_manager) = &self.rune_manager {
            let init_w = out.width.max(1);
            let init_h = out.height.max(1);
            let scale = (out.scale.max(1)) as f32;
            let out_name = out.name.clone();
            let is_primary = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .primary_output_id()
                == Some(output_id);
            match self.build_rune_runtime(output_id, out_name, init_w, init_h, scale, is_primary) {
                Ok(runtime) => {
                    let rune_surface = rune_manager.attach_surface(&surface, qh, output_id);
                    LockSurfaceBackend::Rune {
                        rune_surface,
                        runtime: Box::new(runtime),
                        in_flight_since: None,
                        wallpaper_disabled: false,
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        output_id,
                        error = %err,
                        "failed to allocate CpuPanelRuntime for lock surface; falling back to wl_shm"
                    );
                    LockSurfaceBackend::Shm {
                        buffers: Vec::new(),
                        retired_buffers: Vec::new(),
                    }
                }
            }
        } else {
            LockSurfaceBackend::Shm {
                buffers: Vec::new(),
                retired_buffers: Vec::new(),
            }
        };

        self.surface_id_to_output.insert(surface_id, output_id);
        // Per `ext-session-lock-v1`: NEVER commit before receiving & acking the first `configure`.
        self.surfaces.insert(
            output_id,
            LockSurfaceSlot {
                surface,
                lock_surface,
                configured_size: None,
                backend,
            },
        );
    }

    fn reap_retired_buffers(&mut self) {
        for slot in self.surfaces.values_mut() {
            slot.reap_retired();
        }
    }

    fn handle_ui_actions(&mut self, actions: Vec<LockUiAction>, qh: &QueueHandle<Self>) {
        if actions.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut needs_repaint = false;
        for action in actions {
            match action {
                LockUiAction::SubmitPassword => {
                    self.submit_password(qh);
                }
                LockUiAction::PowerTap(power_action) => {
                    match self.power_confirm.tap(power_action, now) {
                        PowerTapOutcome::Armed(_) => {
                            self.ensure_animation_timer(qh);
                            needs_repaint = true;
                        }
                        PowerTapOutcome::Execute(confirmed) => {
                            needs_repaint = true;
                            (self.power_executor)(confirmed);
                        }
                    }
                }
                LockUiAction::DismissPowerConfirm => {
                    if self.power_confirm.cancel() {
                        needs_repaint = true;
                    }
                }
            }
        }
        if needs_repaint {
            self.repaint_primary_surface(qh);
        }
    }

    fn render_and_commit_surface(&mut self, output_id: u32, qh: &QueueHandle<Self>) {
        let Some((width, height)) = self
            .surfaces
            .get(&output_id)
            .and_then(|s| s.configured_size)
        else {
            return;
        };

        let now_inst = Instant::now();
        let shake_x = self.shake.offset_at(now_inst);
        let shake_active = self.shake.is_active(now_inst);
        let pending_confirm = self.power_confirm.armed_action(now_inst);

        let (is_primary, dot_count, caps_lock, verifying, error_message, failed_attempts) = {
            let sm = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                sm.primary_output_id() == Some(output_id),
                sm.password_char_count(),
                sm.caps_lock(),
                sm.is_authenticating(),
                sm.error_message().map(str::to_owned),
                sm.failed_attempts(),
            )
        };

        let now = Local::now();
        let time_text = now.format("%H:%M").to_string();
        let date_text = now.format("%A, %B %-d").to_string();
        let wallpaper = self.backdrop.get_or_prepare_for_mode(
            width,
            height,
            self.config.lock_config.blur_wallpaper,
        );
        let scale = self
            .outputs
            .get(&output_id)
            .map_or(1.0, |o| (o.scale.max(1)) as f32);
        let xkb_layout = self.xkb_layout_name.clone();

        let mut drained_actions = Vec::new();
        let mut committed = false;
        let mut arm_ack_timer = false;
        let mut step_failed = false;

        if let Some(slot) = self.surfaces.get_mut(&output_id) {
            match &mut slot.backend {
                LockSurfaceBackend::Rune {
                    rune_surface,
                    runtime,
                    in_flight_since,
                    wallpaper_disabled,
                } => {
                    let rune_wallpaper = if *wallpaper_disabled { None } else { wallpaper };
                    runtime.set_viewport((width as f32, height as f32), scale);
                    runtime.update_state(|st, _tx| {
                        st.width = width;
                        st.height = height;
                        st.is_primary = is_primary;
                        st.time_text = time_text;
                        st.date_text = date_text;
                        st.password_dot_count = dot_count;
                        st.caps_lock = caps_lock;
                        st.verifying = verifying;
                        st.error_message = error_message;
                        st.failed_attempts = failed_attempts;
                        st.shake_offset_x = if is_primary { shake_x } else { 0.0 };
                        st.xkb_layout = xkb_layout;
                        st.pending_power_confirm = pending_confirm;
                        st.set_wallpaper(rune_wallpaper);
                        true
                    });

                    // Respect `kylver_rune_surface_v1.frame_done` backpressure (matching
                    // `ShellHost` and `kylver-settings`): stepping a second frame before the
                    // compositor ingests the first consumes Rune's incremental `atlas.dirty` band
                    // and risks overwriting the in-flight ring slot or dropping newly rasterized
                    // glyph rows. Leaving `runtime.dirty == true` causes `Event::FrameDone` to
                    // step and commit the updated state immediately on acknowledgement.
                    if !runtime.has_frame_in_flight() {
                        let dt = now_inst.duration_since(self.last_frame_at).as_secs_f64();
                        self.last_frame_at = now_inst;
                        let glass = PanelGlassSpec::default();
                        match runtime.step_frame(dt, glass) {
                            Ok(Some(meta)) => {
                                drained_actions =
                                    runtime.inspect_state(LockSurfaceState::drain_actions);
                                if runtime.take_ring_reattach() {
                                    rune_surface
                                        .attach_ring(runtime.ring_fd(), runtime.ring_byte_size());
                                }
                                let wants_next =
                                    meta.wants_next_frame || (is_primary && shake_active);
                                rune_surface.commit_frame(
                                    meta.slot_idx,
                                    meta.frame_seq,
                                    meta.instance_count,
                                    meta.atlas_dirty_y_start,
                                    meta.atlas_dirty_y_end,
                                    meta.atlas_width,
                                    meta.atlas_height,
                                    width.max(1),
                                    height.max(1),
                                    meta.glass.blur_px,
                                    u32::from(meta.glass.opacity_u8),
                                    u32::from(wants_next),
                                );
                                slot.surface.commit();
                                *in_flight_since = Some(now_inst);
                                arm_ack_timer = true;
                                committed = true;
                            }
                            Ok(None) => {}
                            Err(err) => {
                                tracing::error!(
                                    output_id,
                                    error = %err,
                                    "failed to step Rune lock frame; initiating recovery"
                                );
                                step_failed = true;
                            }
                        }
                    }
                }
                LockSurfaceBackend::Shm { .. } => {
                    if let Some(shm) = self.shm.clone()
                        && let Some(buf_idx) = slot.acquire_free_shm_buffer(&shm, qh, width, height)
                        && let LockSurfaceBackend::Shm { buffers, .. } = &mut slot.backend
                    {
                        let pixels = render_shm_fallback_xrgb8888(
                            width,
                            height,
                            wallpaper.as_deref(),
                            &self.config.tokens,
                            is_primary,
                            dot_count.min(MAX_DISPLAYED_PASSWORD_DOTS),
                            verifying,
                            error_message.is_some(),
                            if is_primary { shake_x } else { 0.0 },
                        );
                        let buf = &mut buffers[buf_idx];
                        if buf.write_pixels(&pixels) {
                            buf.mark_busy();
                            slot.surface.attach(Some(&buf.buffer), 0, 0);
                            slot.surface
                                .damage_buffer(0, 0, width as i32, height as i32);
                            slot.surface.commit();
                            committed = true;
                        }
                    }
                }
            }
        }

        if arm_ack_timer {
            self.ensure_frame_ack_timer(qh);
        }

        if step_failed {
            self.recover_stalled_rune_surface(output_id, qh, RuneRecoveryTrigger::StepError);
            return;
        }

        if committed {
            // Flush BEFORE marking output committed so readiness checks never observe
            // `is_secure() == true` while the commit is still buffered in userspace.
            let _ = self.conn.flush();
            self.shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .on_surface_committed(output_id);
        }

        if !drained_actions.is_empty() {
            self.handle_ui_actions(drained_actions, qh);
        }
    }

    fn repaint_all_surfaces(&mut self, qh: &QueueHandle<Self>) {
        let ids: Vec<u32> = self.surfaces.keys().copied().collect();
        for id in ids {
            self.render_and_commit_surface(id, qh);
        }
    }

    fn repaint_primary_surface(&mut self, qh: &QueueHandle<Self>) {
        let primary = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .primary_output_id();
        if let Some(id) = primary {
            self.render_and_commit_surface(id, qh);
        }
    }

    /// Explicit unlock path invoked ONLY after PAM authentication succeeds.
    fn destroy_surfaces_and_unlock(&mut self) {
        self.cancel_key_repeat();
        if let Some(token) = self.anim_timer_token.take() {
            self.loop_handle.remove(token);
        }
        if let Some(token) = self.frame_ack_timer_token.take() {
            self.loop_handle.remove(token);
        }
        if let Some(lock) = self.session_lock.take()
            && self.received_locked_event
        {
            lock.unlock_and_destroy();
        }
        self.surface_id_to_output.clear();
        let drained: Vec<LockSurfaceSlot> = self.surfaces.drain().map(|(_, s)| s).collect();
        for slot in drained {
            slot.destroy();
        }
    }

    /// Cleanup path invoked after `ext_session_lock_v1::Event::Finished`.
    fn destroy_surfaces_after_finished(&mut self) {
        self.cancel_key_repeat();
        if let Some(token) = self.anim_timer_token.take() {
            self.loop_handle.remove(token);
        }
        if let Some(token) = self.frame_ack_timer_token.take() {
            self.loop_handle.remove(token);
        }
        if let Some(lock) = self.session_lock.take()
            && !self.received_locked_event
        {
            lock.destroy();
        }
        self.surface_id_to_output.clear();
        let drained: Vec<LockSurfaceSlot> = self.surfaces.drain().map(|(_, s)| s).collect();
        for slot in drained {
            slot.destroy();
        }
    }

    fn cleanup_globals(&mut self) {
        self.cancel_key_repeat();
        if let Some(token) = self.anim_timer_token.take() {
            self.loop_handle.remove(token);
        }
        if let Some(token) = self.frame_ack_timer_token.take() {
            self.loop_handle.remove(token);
        }
        if let Some(kb) = self.keyboard.take()
            && kb.version() >= 3
        {
            kb.release();
        }
        if let Some(ptr) = self.pointer.take()
            && ptr.version() >= 3
        {
            ptr.release();
        }
        if let Some(seat) = self.seat.take()
            && seat.version() >= 5
        {
            seat.release();
        }
        for (_, out) in std::mem::take(&mut self.outputs) {
            if out.wl_output.version() >= 3 {
                out.wl_output.release();
            }
        }
        if let Some(mgr) = self.rune_manager.take() {
            mgr.destroy();
        }
        if let Some(mgr) = self.lock_manager.take() {
            mgr.destroy();
        }
    }
}

/// CPU-only fallback `Xrgb8888` renderer used only on non-Kylver compositors that do not advertise
/// `kylver_rune_surface_manager_v1`.
#[expect(
    clippy::too_many_arguments,
    reason = "fallback wl_shm rasterizer takes explicit dimensions, backdrop, tokens, and auth status"
)]
fn render_shm_fallback_xrgb8888(
    width: u32,
    height: u32,
    wallpaper: Option<&RgbaImageBuffer>,
    tokens: &SemanticTokens,
    is_primary: bool,
    dot_count: usize,
    verifying: bool,
    has_error: bool,
    shake_x: f32,
) -> Vec<u8> {
    let w = width.max(1) as usize;
    let h = height.max(1) as usize;
    let mut buf = vec![0u8; w * h * 4];

    let srgb_u8 = |v: f32| -> u8 {
        if v.is_finite() {
            (v.clamp(0.0, 1.0) * 255.0).round() as u8
        } else {
            0
        }
    };
    let bg_r = srgb_u8(tokens.surface.base.r);
    let bg_g = srgb_u8(tokens.surface.base.g);
    let bg_b = srgb_u8(tokens.surface.base.b);
    let acc_r = srgb_u8(tokens.surface.accent.r);
    let acc_g = srgb_u8(tokens.surface.accent.g);
    let acc_b = srgb_u8(tokens.surface.accent.b);

    let valid_wp = wallpaper.filter(|wp| {
        wp.width > 0
            && wp.height > 0
            && wp.rgba.len()
                == (wp.width as usize)
                    .saturating_mul(wp.height as usize)
                    .saturating_mul(4)
    });

    if let Some(wp) = valid_wp {
        // Composite blurred/bounded wallpaper (upscaling smoothly when compact blur resolution
        // differs from target output dimensions) with dark/light scrim into Xrgb8888.
        let scrim_a: u32 = if tokens.is_light { 72 } else { 112 };
        let inv = 255 - scrim_a;
        let scrim_rgb: [u32; 3] = if tokens.is_light {
            [248, 250, 252]
        } else {
            [8, 12, 16]
        };
        if wp.width == width && wp.height == height {
            for (dst, src) in buf
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(wp.rgba.as_chunks::<4>().0.iter())
            {
                let r = (u32::from(src[0]) * inv + scrim_rgb[0] * scrim_a) / 255;
                let g = (u32::from(src[1]) * inv + scrim_rgb[1] * scrim_a) / 255;
                let b = (u32::from(src[2]) * inv + scrim_rgb[2] * scrim_a) / 255;
                dst[0] = b as u8;
                dst[1] = g as u8;
                dst[2] = r as u8;
                dst[3] = 0xFF;
            }
        } else {
            let sw = wp.width as usize;
            let sh = wp.height as usize;
            let x_max = (sw - 1) as f32;
            let y_max = (sh - 1) as f32;
            let dst_w_denom = (w.saturating_sub(1)).max(1) as f32;
            let dst_h_denom = (h.saturating_sub(1)).max(1) as f32;
            for y in 0..h {
                let fy = (y as f32 / dst_h_denom) * y_max;
                let y0 = (fy.floor() as usize).min(sh - 1);
                let y1 = (y0 + 1).min(sh - 1);
                let wy = fy - y0 as f32;
                let row_dst = y * w * 4;
                for x in 0..w {
                    let fx = (x as f32 / dst_w_denom) * x_max;
                    let x0 = (fx.floor() as usize).min(sw - 1);
                    let x1 = (x0 + 1).min(sw - 1);
                    let wx = fx - x0 as f32;

                    let i00 = (y0 * sw + x0) * 4;
                    let i10 = (y0 * sw + x1) * 4;
                    let i01 = (y1 * sw + x0) * 4;
                    let i11 = (y1 * sw + x1) * 4;
                    let w00 = (1.0 - wx) * (1.0 - wy);
                    let w10 = wx * (1.0 - wy);
                    let w01 = (1.0 - wx) * wy;
                    let w11 = wx * wy;

                    let sr = (f32::from(wp.rgba[i00]) * w00
                        + f32::from(wp.rgba[i10]) * w10
                        + f32::from(wp.rgba[i01]) * w01
                        + f32::from(wp.rgba[i11]) * w11)
                        .round() as u32;
                    let sg = (f32::from(wp.rgba[i00 + 1]) * w00
                        + f32::from(wp.rgba[i10 + 1]) * w10
                        + f32::from(wp.rgba[i01 + 1]) * w01
                        + f32::from(wp.rgba[i11 + 1]) * w11)
                        .round() as u32;
                    let sb = (f32::from(wp.rgba[i00 + 2]) * w00
                        + f32::from(wp.rgba[i10 + 2]) * w10
                        + f32::from(wp.rgba[i01 + 2]) * w01
                        + f32::from(wp.rgba[i11 + 2]) * w11)
                        .round() as u32;

                    let r = (sr * inv + scrim_rgb[0] * scrim_a) / 255;
                    let g = (sg * inv + scrim_rgb[1] * scrim_a) / 255;
                    let b = (sb * inv + scrim_rgb[2] * scrim_a) / 255;
                    let out = row_dst + x * 4;
                    buf[out] = b as u8;
                    buf[out + 1] = g as u8;
                    buf[out + 2] = r as u8;
                    buf[out + 3] = 0xFF;
                }
            }
        }
    } else {
        // Subtle vertical gradient from `surface.base` to accent-tinted `surface.base`.
        let denom = h.saturating_sub(1).max(1) as f32;
        for y in 0..h {
            let t = (y as f32 / denom) * 0.14;
            let r = (f32::from(bg_r) * (1.0 - t) + f32::from(acc_r) * t).round() as u8;
            let g = (f32::from(bg_g) * (1.0 - t) + f32::from(acc_g) * t).round() as u8;
            let b = (f32::from(bg_b) * (1.0 - t) + f32::from(acc_b) * t).round() as u8;
            let row_start = y * w * 4;
            for dst in buf[row_start..row_start + w * 4].as_chunks_mut::<4>().0 {
                dst[0] = b;
                dst[1] = g;
                dst[2] = r;
                dst[3] = 0xFF;
            }
        }
    }

    if is_primary {
        let card_w = 420usize.min(w.saturating_sub(32)).max(1);
        let card_h = 180usize.min(h.saturating_sub(32)).max(1);
        let cx = ((w as isize - card_w as isize) / 2 + shake_x.round() as isize)
            .clamp(0, w.saturating_sub(card_w) as isize) as usize;
        let cy = (h.saturating_sub(card_h)) / 2;

        let card_r = srgb_u8(tokens.surface.overlay.r);
        let card_g = srgb_u8(tokens.surface.overlay.g);
        let card_b = srgb_u8(tokens.surface.overlay.b);
        let border_col = if has_error {
            [
                srgb_u8(tokens.border.danger.b),
                srgb_u8(tokens.border.danger.g),
                srgb_u8(tokens.border.danger.r),
            ]
        } else {
            [
                srgb_u8(tokens.border.accent.b),
                srgb_u8(tokens.border.accent.g),
                srgb_u8(tokens.border.accent.r),
            ]
        };

        for y in cy..(cy + card_h).min(h) {
            let is_border_y = y == cy || y + 1 == cy + card_h;
            for x in cx..(cx + card_w).min(w) {
                let is_border_x = x == cx || x + 1 == cx + card_w;
                let idx = (y * w + x) * 4;
                if is_border_x || is_border_y {
                    buf[idx] = border_col[0];
                    buf[idx + 1] = border_col[1];
                    buf[idx + 2] = border_col[2];
                } else {
                    buf[idx] = card_b;
                    buf[idx + 1] = card_g;
                    buf[idx + 2] = card_r;
                }
                buf[idx + 3] = 0xFF;
            }
        }

        // Draw simple password dots or verifying bar inside the fallback card.
        let dot_r = srgb_u8(tokens.text.strong.r);
        let dot_g = srgb_u8(tokens.text.strong.g);
        let dot_b = srgb_u8(tokens.text.strong.b);
        let field_y = cy + card_h / 2;
        if verifying {
            let bar_w = (card_w / 3).max(20);
            let bx = cx + (card_w.saturating_sub(bar_w)) / 2;
            for y in field_y.saturating_sub(2)..(field_y + 2).min(h) {
                for x in bx..(bx + bar_w).min(w) {
                    let idx = (y * w + x) * 4;
                    buf[idx] = acc_b;
                    buf[idx + 1] = acc_g;
                    buf[idx + 2] = acc_r;
                }
            }
        } else {
            let step = 10usize;
            let total_w = dot_count.saturating_mul(step);
            let start_x = cx + (card_w.saturating_sub(total_w)) / 2;
            for i in 0..dot_count {
                let dx = start_x + i * step + 3;
                for y in field_y.saturating_sub(3)..(field_y + 3).min(h) {
                    for x in dx.saturating_sub(3)..(dx + 3).min(w) {
                        let idx = (y * w + x) * 4;
                        buf[idx] = dot_b;
                        buf[idx + 1] = dot_g;
                        buf[idx + 2] = dot_r;
                    }
                }
            }
        }
    }

    buf
}

fn extract_xkb_layout_badge(keymap: &xkb::Keymap, group: u32) -> String {
    let raw = keymap.layout_get_name(group);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "US".to_owned();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("english") {
        if lower.contains("uk") || lower.contains("british") {
            return "GB".to_owned();
        }
        return "US".to_owned();
    }
    if lower.starts_with("german") {
        return "DE".to_owned();
    }
    if lower.starts_with("french") {
        return "FR".to_owned();
    }
    if lower.starts_with("spanish") {
        return "ES".to_owned();
    }
    if lower.starts_with("japanese") {
        return "JP".to_owned();
    }
    if lower.starts_with("korean") {
        return "KR".to_owned();
    }
    if lower.starts_with("chinese") {
        return "ZH".to_owned();
    }
    if lower.starts_with("russian") {
        return "RU".to_owned();
    }
    trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(2)
        .collect::<String>()
        .to_ascii_uppercase()
}

// ================================================================================================
// Wayland Client Dispatch Implementations
// ================================================================================================

delegate_noop!(WaylandLockState: ignore WlCompositor);
delegate_noop!(WaylandLockState: ignore WlShm);
delegate_noop!(WaylandLockState: ignore WlShmPool);
delegate_noop!(WaylandLockState: ignore WlSurface);
delegate_noop!(WaylandLockState: ignore ExtSessionLockManagerV1);

impl Dispatch<WlRegistry, ()> for WaylandLockState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_compositor" if state.compositor.is_none() => {
                    state.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(6), qh, ()));
                }
                "wl_shm" if state.shm.is_none() => {
                    state.shm = Some(registry.bind::<WlShm, _, _>(name, version.min(2), qh, ()));
                }
                "kylver_rune_surface_manager_v1" if state.rune_manager.is_none() => {
                    state.rune_manager = Some(registry.bind::<KylverRuneSurfaceManagerV1, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind::<WlSeat, _, _>(name, version.min(9), qh, ()));
                }
                "ext_session_lock_manager_v1" if state.lock_manager.is_none() => {
                    state.lock_manager = Some(registry.bind::<ExtSessionLockManagerV1, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
                "wl_output" => {
                    let wl_output = registry.bind::<WlOutput, _, _>(name, version.min(4), qh, name);
                    let fallback_name = format!("output-{name}");
                    state.outputs.insert(
                        name,
                        OutputSlot {
                            global_name: name,
                            wl_output,
                            name: fallback_name.clone(),
                            width: 0,
                            height: 0,
                            scale: 1,
                        },
                    );
                    state
                        .shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .on_output_added(name, fallback_name, 0, 0);
                    if state.session_lock.is_some() {
                        state.create_surface_for_output(name, qh);
                    }
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(out) = state.outputs.remove(&name) {
                    if out.wl_output.version() >= 3 {
                        out.wl_output.release();
                    }
                    if let Some(slot) = state.surfaces.remove(&name) {
                        state.surface_id_to_output.remove(&slot.surface.id());
                        slot.destroy();
                    }
                    if state.pointer_output_id == Some(name) {
                        state.pointer_output_id = None;
                    }
                    let prev_primary = state
                        .shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .primary_output_id();
                    let next_primary = {
                        let mut sm = state
                            .shared
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        sm.on_output_removed(name);
                        sm.primary_output_id()
                    };
                    if prev_primary != next_primary {
                        state.repaint_all_surfaces(qh);
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlOutput, u32> for WaylandLockState {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        output_id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(slot) = state.outputs.get_mut(output_id) else {
            return;
        };
        let mut updated = false;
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
                slot.scale = factor.max(1);
            }
            _ => {}
        }
        if updated {
            let id = slot.global_name;
            let name = slot.name.clone();
            let w = slot.width;
            let h = slot.height;
            state
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .on_output_added(id, name, w, h);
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
            if caps.contains(Capability::Keyboard) {
                if state.keyboard.is_none() {
                    state.keyboard = Some(seat.get_keyboard(qh, ()));
                }
            } else if let Some(kb) = state.keyboard.take() {
                state.cancel_key_repeat();
                if kb.version() >= 3 {
                    kb.release();
                }
            }

            if caps.contains(Capability::Pointer) {
                if state.pointer.is_none() {
                    state.pointer = Some(seat.get_pointer(qh, ()));
                }
            } else if let Some(ptr) = state.pointer.take() {
                state.pointer_output_id = None;
                if ptr.version() >= 3 {
                    ptr.release();
                }
            }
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
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                let size_usize = size as usize;
                if size_usize > 0 && size_usize <= MAX_KEYMAP_BYTES {
                    let file = File::from(fd);
                    let mut buf = vec![0u8; size_usize];
                    if file.read_exact_at(&mut buf, 0).is_ok() {
                        if let Some(nul) = buf.iter().position(|&b| b == 0) {
                            buf.truncate(nul);
                        }
                        if let Ok(keymap_str) = String::from_utf8(buf)
                            && let Some(keymap) = xkb::Keymap::new_from_string(
                                &state.xkb_context,
                                keymap_str,
                                xkb::KEYMAP_FORMAT_TEXT_V1,
                                xkb::KEYMAP_COMPILE_NO_FLAGS,
                            )
                        {
                            let xkb_state = xkb::State::new(&keymap);
                            state.xkb_layout_name = extract_xkb_layout_badge(&keymap, 0);
                            state.xkb_keymap = Some(keymap);
                            state.xkb_state = Some(xkb_state);
                        }
                    }
                }
            }
            wl_keyboard::Event::Enter { surface, .. } => {
                if let Some(&output_id) = state.surface_id_to_output.get(&surface.id()) {
                    let changed = state
                        .shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .on_output_focused(output_id);
                    if changed {
                        state.repaint_all_surfaces(qh);
                    }
                }
            }
            wl_keyboard::Event::Leave { .. } => {
                state.cancel_key_repeat();
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                state.ensure_default_keymap();
                let mut layout_changed = false;
                if let Some(keymap) = &state.xkb_keymap {
                    let next_badge = extract_xkb_layout_badge(keymap, group);
                    if next_badge != state.xkb_layout_name {
                        state.xkb_layout_name = next_badge;
                        layout_changed = true;
                    }
                }
                let caps_changed = if let Some(xkb_state) = &mut state.xkb_state {
                    xkb_state.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                    let caps =
                        xkb_state.mod_name_is_active(xkb::MOD_NAME_CAPS, xkb::STATE_MODS_EFFECTIVE);
                    state
                        .shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .on_caps_lock_changed(caps)
                } else {
                    false
                };
                if caps_changed || layout_changed {
                    state.repaint_all_surfaces(qh);
                }
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                state.repeat_rate = rate;
                state.repeat_delay_ms = delay;
                if rate <= 0 {
                    state.cancel_key_repeat();
                }
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(key_state),
                ..
            } => match key_state {
                KeyState::Pressed => {
                    state.handle_key_press(key, false, qh);
                    state.arm_key_repeat(key, qh);
                }
                KeyState::Released => {
                    if state.repeat_key == Some(key) {
                        state.cancel_key_repeat();
                    }
                }
                KeyState::Repeated => {
                    state.compositor_sends_repeat = true;
                    state.cancel_key_repeat();
                    state.handle_key_press(key, true, qh);
                }
                _ => {}
            },
            _ => {}
        }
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
                let x = surface_x as f32;
                let y = surface_y as f32;
                state.pointer_pos = (x, y);
                if let Some(&output_id) = state.surface_id_to_output.get(&surface.id()) {
                    state.pointer_output_id = Some(output_id);
                    let primary_changed = state
                        .shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .on_output_focused(output_id);
                    let mut hover_dirty = false;
                    if let Some(slot) = state.surfaces.get_mut(&output_id)
                        && let LockSurfaceBackend::Rune { runtime, .. } = &mut slot.backend
                    {
                        runtime.pointer_move(x, y);
                        hover_dirty = runtime.needs_frame();
                    }
                    if primary_changed {
                        state.repaint_all_surfaces(qh);
                    } else if hover_dirty {
                        state.render_and_commit_surface(output_id, qh);
                    }
                }
            }
            wl_pointer::Event::Leave { surface, .. } => {
                if let Some(&output_id) = state.surface_id_to_output.get(&surface.id()) {
                    if state.pointer_output_id == Some(output_id) {
                        state.pointer_output_id = None;
                    }
                    let mut hover_dirty = false;
                    if let Some(slot) = state.surfaces.get_mut(&output_id)
                        && let LockSurfaceBackend::Rune { runtime, .. } = &mut slot.backend
                    {
                        runtime.pointer_leave();
                        hover_dirty = runtime.needs_frame();
                    }
                    if hover_dirty {
                        state.render_and_commit_surface(output_id, qh);
                    }
                }
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                let x = surface_x as f32;
                let y = surface_y as f32;
                state.pointer_pos = (x, y);
                if let Some(output_id) = state.pointer_output_id {
                    let mut hover_dirty = false;
                    if let Some(slot) = state.surfaces.get_mut(&output_id)
                        && let LockSurfaceBackend::Rune { runtime, .. } = &mut slot.backend
                    {
                        runtime.pointer_move(x, y);
                        hover_dirty = runtime.needs_frame();
                    }
                    if hover_dirty {
                        state.render_and_commit_surface(output_id, qh);
                    }
                }
            }
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(btn_state),
                ..
            } => {
                let pressed = btn_state == wl_pointer::ButtonState::Pressed;
                let rune_btn = translate_linux_button(button);
                let (x, y) = state.pointer_pos;
                if let Some(output_id) = state.pointer_output_id {
                    if let Some(slot) = state.surfaces.get_mut(&output_id)
                        && let LockSurfaceBackend::Rune { runtime, .. } = &mut slot.backend
                    {
                        runtime.pointer_button(x, y, rune_btn, pressed);
                    }
                    state.render_and_commit_surface(output_id, qh);
                }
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
                state
                    .shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .on_compositor_locked();
                state.repaint_all_surfaces(qh);
            }
            ext_session_lock_v1::Event::Finished => {
                if !state.received_locked_event {
                    state.rejected_before_lock = true;
                }
                state
                    .shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .on_compositor_finished();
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
                    .shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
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
                if let LockSurfaceBackend::Rune {
                    runtime,
                    in_flight_since,
                    ..
                } = &mut slot.backend
                {
                    runtime.on_frame_done(0, runtime.frame_seq());
                    runtime.force_full_atlas_resync();
                    *in_flight_since = None;
                }
            }
            state.cancel_frame_ack_timer_if_idle();
            state.repaint_all_surfaces(qh);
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

// ================================================================================================
// Unit Tests
// ================================================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};
    use tempfile::TempDir;

    #[test]
    fn lock_state_machine_enforces_strict_is_secure_invariant() {
        let mut sm = LockStateMachine::new(true);
        assert!(!sm.is_locked());
        assert!(!sm.is_secure());
        assert_eq!(sm.is_locked_reply(), "false");

        sm.on_output_added(1, "eDP-1".to_owned(), 1920, 1080);
        sm.on_output_added(2, "DP-1".to_owned(), 2560, 1440);

        assert_eq!(sm.request_lock(), LockRequestReply::Started);
        assert_eq!(sm.phase(), &LockPhase::Requesting);
        assert!(sm.is_locked());
        assert!(!sm.is_secure());
        assert_eq!(sm.request_lock(), LockRequestReply::AlreadyLocked);

        // Compositor confirms lock, but neither output has committed yet.
        sm.on_compositor_locked();
        assert_eq!(sm.phase(), &LockPhase::LockedPendingSurfaces);
        assert!(!sm.is_secure());

        // Only output 1 committed -> still NOT secure!
        sm.on_surface_committed(1);
        assert_eq!(sm.phase(), &LockPhase::LockedPendingSurfaces);
        assert!(!sm.is_secure());

        // Output 2 commits -> NOW secure!
        sm.on_surface_committed(2);
        assert_eq!(sm.phase(), &LockPhase::LockedSecure);
        assert!(sm.is_secure());

        // Hotplugging a 3rd output while locked drops secure until it commits.
        sm.on_output_added(3, "HDMI-A-1".to_owned(), 1920, 1080);
        assert_eq!(sm.phase(), &LockPhase::LockedPendingSurfaces);
        assert!(!sm.is_secure());

        // Removing the uncommitted 3rd output restores secure immediately.
        sm.on_output_removed(3);
        assert_eq!(sm.phase(), &LockPhase::LockedSecure);
        assert!(sm.is_secure());

        // Status snapshot JSON round-trip.
        let snap = sm.status_snapshot();
        assert!(snap.locked);
        assert!(snap.secure);
        assert!(snap.session_locked);
        assert!(snap.password_pam);
        assert_eq!(snap.surfaces.len(), 2);
        let parsed: LockStatusSnapshot =
            serde_json::from_str(&sm.status_json()).expect("valid lock status json");
        assert_eq!(parsed, snap);
    }

    #[test]
    fn lock_state_machine_rejects_missing_pam_and_finished_before_locked() {
        let mut no_pam = LockStateMachine::new(false);
        assert_eq!(no_pam.request_lock(), LockRequestReply::MissingPam);
        assert_eq!(LockRequestReply::MissingPam.as_ipc_str(), "missing-pam");
        assert!(!no_pam.is_locked());

        let mut sm = LockStateMachine::new(true);
        sm.on_output_added(1, "eDP-1".to_owned(), 1920, 1080);
        assert_eq!(sm.request_lock(), LockRequestReply::Started);
        sm.on_compositor_finished();
        assert!(matches!(sm.phase(), LockPhase::Error(_)));
        assert!(!sm.is_locked());
        assert!(!sm.is_secure());
        assert!(sm.error_message().is_some());
    }

    #[test]
    fn lock_state_machine_handles_password_input_caps_and_pam_flow() {
        let mut sm = LockStateMachine::new(true);
        sm.on_output_added(1, "eDP-1".to_owned(), 1920, 1080);
        assert_eq!(sm.request_lock(), LockRequestReply::Started);
        // Input ignored before compositor Locked.
        assert!(!sm.on_char('a'));
        assert!(sm.on_submit().is_none());

        sm.on_compositor_locked();
        sm.on_surface_committed(1);
        assert!(sm.is_secure());

        // Rejects NUL and control characters.
        assert!(!sm.on_char('\0'));
        assert!(!sm.on_char('\n'));
        assert!(!sm.on_char('\x1b'));
        assert_eq!(sm.password_char_count(), 0);

        // Empty submit rejected.
        assert!(sm.on_submit().is_none());

        // Type UTF-8 characters and test backspace + clear.
        assert!(sm.on_char('p'));
        assert!(sm.on_char('ä'));
        assert!(sm.on_char('s'));
        assert_eq!(sm.password_char_count(), 3);
        assert!(sm.on_backspace());
        assert_eq!(sm.password_char_count(), 2);
        assert!(sm.on_clear());
        assert_eq!(sm.password_char_count(), 0);
        assert!(!sm.on_clear());

        // Caps Lock tracking.
        assert!(sm.on_caps_lock_changed(true));
        assert!(!sm.on_caps_lock_changed(true));
        assert!(sm.caps_lock());

        // Cap at MAX_PASSWORD_CHARS.
        for _ in 0..MAX_PASSWORD_CHARS {
            assert!(sm.on_char('x'));
        }
        assert!(!sm.on_char('y'));
        assert_eq!(sm.password_char_count(), MAX_PASSWORD_CHARS);
        assert!(sm.on_clear());

        // Wrong password flow.
        assert!(sm.on_char('w'));
        assert!(sm.on_char('r'));
        let secret = sm.on_submit().expect("submit secret");
        assert_eq!(secret.as_bytes(), b"wr");
        assert_eq!(sm.password_char_count(), 0);
        assert!(sm.is_authenticating());
        // Concurrent input & submit rejected while Verifying.
        assert!(!sm.on_char('z'));
        assert!(sm.on_submit().is_none());

        assert_eq!(
            sm.on_pam_result(PamAuthResult::Denied {
                message: "Wrong password".to_owned(),
            }),
            LockAuthOutcome::Failed
        );
        assert_eq!(sm.failed_attempts(), 1);
        assert_eq!(sm.error_message(), Some("Wrong password"));
        assert!(sm.is_secure());

        // Next character clears Failed state.
        assert!(sm.on_char('o'));
        assert_eq!(sm.phase(), &LockPhase::LockedSecure);
        assert!(sm.error_message().is_none());
        assert!(sm.on_char('k'));

        // Right password unlocks cleanly.
        let secret2 = sm.on_submit().expect("second submit");
        assert_eq!(secret2.as_bytes(), b"ok");
        assert_eq!(
            sm.on_pam_result(PamAuthResult::Authenticated),
            LockAuthOutcome::Unlock
        );
        assert_eq!(sm.phase(), &LockPhase::Unlocked);
        assert!(!sm.is_locked());
        assert!(!sm.is_secure());
        assert_eq!(sm.failed_attempts(), 0);
    }

    #[test]
    fn lock_state_machine_focus_switching_and_wake() {
        let mut sm = LockStateMachine::new(true);
        assert!(!sm.on_wake());
        assert_eq!(sm.wake_reply(), "unlocked");

        sm.on_output_added(10, "eDP-1".to_owned(), 1920, 1080);
        sm.on_output_added(20, "DP-1".to_owned(), 2560, 1440);
        assert_eq!(sm.primary_output_id(), Some(10));
        assert!(sm.on_output_focused(20));
        assert!(!sm.on_output_focused(20));
        assert_eq!(sm.primary_output_id(), Some(20));
        assert!(!sm.on_output_focused(999));

        assert_eq!(sm.request_lock(), LockRequestReply::Started);
        assert_eq!(sm.wake_reply(), "ok");
        assert_eq!(sm.wake_count(), 1);
    }

    #[test]
    fn shake_animation_decays_and_completes_at_320ms() {
        let start = Instant::now();
        let mut shake = LockShakeAnimation::new();
        assert!(!shake.is_active(start));
        assert_eq!(shake.offset_at(start), 0.0);

        shake.trigger(start);
        assert!(shake.is_active(start));
        let mid = shake.offset_at(start + Duration::from_millis(35));
        assert!(mid.abs() > 1.0, "expected non-zero shake offset, got {mid}");

        let end = start + SHAKE_ANIMATION_DURATION;
        assert!(!shake.is_active(end));
        assert_eq!(shake.offset_at(end), 0.0);
        assert!(shake.finish_if_elapsed(end));
        assert!(!shake.finish_if_elapsed(end));
    }

    #[test]
    fn power_confirm_state_enforces_4s_double_tap_for_reboot_and_shutdown() {
        let t0 = Instant::now();
        let mut confirm = PowerConfirmState::new();

        // Suspend executes immediately without confirmation.
        assert_eq!(
            confirm.tap(LockPowerAction::Suspend, t0),
            PowerTapOutcome::Execute(LockPowerAction::Suspend)
        );
        assert_eq!(confirm.armed_action(t0), None);

        // Reboot requires 2nd tap within 4 s.
        assert_eq!(
            confirm.tap(LockPowerAction::Reboot, t0),
            PowerTapOutcome::Armed(LockPowerAction::Reboot)
        );
        assert_eq!(
            confirm.armed_action(t0 + Duration::from_secs(2)),
            Some(LockPowerAction::Reboot)
        );

        // Tapping Shutdown while Reboot is armed switches confirmation to Shutdown.
        let t1 = t0 + Duration::from_secs(1);
        assert_eq!(
            confirm.tap(LockPowerAction::Shutdown, t1),
            PowerTapOutcome::Armed(LockPowerAction::Shutdown)
        );

        // Second tap on Shutdown within 4 s executes!
        let t2 = t1 + Duration::from_secs(3);
        assert_eq!(
            confirm.tap(LockPowerAction::Shutdown, t2),
            PowerTapOutcome::Execute(LockPowerAction::Shutdown)
        );
        assert_eq!(confirm.armed_action(t2), None);

        // Expired confirmation (> 4 s) re-arms instead of executing.
        assert_eq!(
            confirm.tap(LockPowerAction::Reboot, t2),
            PowerTapOutcome::Armed(LockPowerAction::Reboot)
        );
        let t_expired = t2 + POWER_CONFIRM_WINDOW + Duration::from_millis(50);
        assert_eq!(confirm.armed_action(t_expired), None);
        assert_eq!(
            confirm.tap(LockPowerAction::Reboot, t_expired),
            PowerTapOutcome::Armed(LockPowerAction::Reboot)
        );
    }

    #[test]
    fn wallpaper_backdrop_guards_video_missing_oversized_and_caches_lru() {
        assert!(!WallpaperBackdrop::empty().is_loaded());
        assert!(is_video_extension(Path::new("/wallpapers/loop.mp4")));
        assert!(is_video_extension(Path::new("/wallpapers/loop.WEBM")));
        assert!(!is_video_extension(Path::new("/wallpapers/still.png")));

        let tmp = TempDir::new().expect("tempdir");

        // Video files are rejected before decoding.
        let video_path = tmp.path().join("bg.mp4");
        std::fs::write(&video_path, b"not a still image").expect("write fake video");
        assert!(!WallpaperBackdrop::from_path(Some(video_path)).is_loaded());

        // Missing files degrade gracefully.
        assert!(!WallpaperBackdrop::from_path(Some(tmp.path().join("nope.png"))).is_loaded());

        // Valid PNG loads, blurs, and caches with bounded LRU size.
        let png_path = tmp.path().join("bg.png");
        let img = ImageBuffer::from_fn(64, 48, |x, y| {
            Rgba([(x * 4) as u8, (y * 5) as u8, 128, 255])
        });
        img.save(&png_path).expect("save test png");

        let mut backdrop = WallpaperBackdrop::from_path(Some(png_path));
        assert!(backdrop.is_loaded());

        // Reject invalid target dimensions.
        assert!(backdrop.get_or_prepare(0, 100).is_none());
        assert!(
            backdrop
                .get_or_prepare(MAX_TARGET_RENDER_DIM + 1, 100)
                .is_none()
        );

        // Prepare > MAX_WALLPAPER_CACHE_ENTRIES unique resolutions and verify LRU cap.
        for i in 0..(MAX_WALLPAPER_CACHE_ENTRIES + 3) {
            let w = 120 + (i as u32) * 8;
            let h = 90 + (i as u32) * 6;
            let buf = backdrop.get_or_prepare(w, h).expect("prepared wallpaper");
            assert!(buf.width > 0 && buf.width <= MAX_BLURRED_WALLPAPER_WIDTH);
            assert!(buf.height > 0 && buf.height <= MAX_BLURRED_WALLPAPER_HEIGHT);
            assert_eq!(buf.rgba.len(), (buf.width * buf.height * 4) as usize);
        }
        assert_eq!(
            backdrop.cached_resolution_count(),
            MAX_WALLPAPER_CACHE_ENTRIES
        );
    }

    #[test]
    fn wallpaper_backdrop_keeps_4k_and_ultrawide_blurred_images_compact_for_rune() {
        let tmp = TempDir::new().expect("tempdir");
        let png_path = tmp.path().join("4k-wall.png");
        let img = ImageBuffer::from_fn(640, 360, |x, y| {
            Rgba([((x * 255) / 640) as u8, ((y * 255) / 360) as u8, 160, 255])
        });
        img.save(&png_path).expect("save test wallpaper png");

        let mut backdrop = WallpaperBackdrop::from_path(Some(png_path));
        assert!(backdrop.is_loaded());

        // 4K (3840x2160) blurred wallpaper stays <= 480x270 (< 1 MiB) instead of 31.64 MiB.
        let wall_4k = backdrop
            .get_or_prepare(3840, 2160)
            .expect("4K blurred wallpaper");
        assert_eq!((wall_4k.width, wall_4k.height), (480, 270));
        assert!(
            wall_4k.rgba.len() < 1024 * 1024,
            "4K blurred wallpaper must stay < 1 MiB, got {} bytes",
            wall_4k.rgba.len()
        );
        assert_eq!(
            wall_4k.rgba.len(),
            (wall_4k.width * wall_4k.height * 4) as usize
        );

        // Ultrawide (5120x1440) blurred wallpaper preserves 32:9 aspect ratio inside 480x270.
        let wall_uw = backdrop
            .get_or_prepare(5120, 1440)
            .expect("ultrawide blurred wallpaper");
        assert!(wall_uw.width <= MAX_BLURRED_WALLPAPER_WIDTH);
        assert!(wall_uw.height <= MAX_BLURRED_WALLPAPER_HEIGHT);
        assert_eq!((wall_uw.width, wall_uw.height), (480, 135));
        assert!(wall_uw.rgba.len() < 1024 * 1024);

        // Unblurred mode (blur_wallpaper = false) on 4K/ultrawide stays bounded <= 1920x1080.
        let unblurred_4k = backdrop
            .get_or_prepare_for_mode(3840, 2160, false)
            .expect("4K unblurred wallpaper");
        assert_eq!(
            (unblurred_4k.width, unblurred_4k.height),
            (
                MAX_UNBLURRED_WALLPAPER_WIDTH,
                MAX_UNBLURRED_WALLPAPER_HEIGHT
            )
        );
        assert_eq!(
            unblurred_4k.rgba.len(),
            (unblurred_4k.width * unblurred_4k.height * 4) as usize
        );

        // wl_shm CPU fallback scales compact blurred wallpaper cleanly to full target output size.
        let shm_pixels = render_shm_fallback_xrgb8888(
            640,
            360,
            Some(wall_4k.as_ref()),
            &SemanticTokens::dark_default(),
            false,
            0,
            false,
            false,
            0.0,
        );
        assert_eq!(shm_pixels.len(), 640 * 360 * 4);
        assert!(
            shm_pixels.as_chunks::<4>().0.iter().all(|px| px[3] == 0xFF),
            "wl_shm Xrgb8888 alpha channel must be opaque"
        );
        // Verify wallpaper was actually composited (bright blue channel > dark gradient fallback).
        let center = &shm_pixels[((180 * 640 + 320) * 4)..((180 * 640 + 320) * 4 + 4)];
        assert!(
            center[0] > 40,
            "expected upscaled blurred wallpaper blue tint in wl_shm fallback, got {center:?}"
        );
    }

    #[test]
    fn user_initials_and_dot_cap_work_as_expected() {
        let cfg = LockRuntimeConfig {
            username: "alice".to_owned(),
            display_name: "Alice Lovelace".to_owned(),
            ..LockRuntimeConfig::default()
        };
        let mut st = LockSurfaceState::new(1, "eDP-1".to_owned(), 1920, 1080, true, &cfg, None);
        assert_eq!(st.user_initials(), "AL");

        st.display_name = "bob".to_owned();
        assert_eq!(st.user_initials(), "BO");

        st.password_dot_count = 100;
        assert_eq!(st.displayed_dot_count(), MAX_DISPLAYED_PASSWORD_DOTS);
    }

    #[test]
    fn configure_dimension_guard_rejects_zero_and_oversized_dimensions() {
        assert!(!is_valid_lock_configure_dimensions(0, 0));
        assert!(!is_valid_lock_configure_dimensions(0, 1080));
        assert!(!is_valid_lock_configure_dimensions(1920, 0));
        assert!(!is_valid_lock_configure_dimensions(
            MAX_TARGET_RENDER_DIM + 1,
            1080
        ));
        assert!(!is_valid_lock_configure_dimensions(
            1920,
            MAX_TARGET_RENDER_DIM + 1
        ));

        assert!(is_valid_lock_configure_dimensions(1, 1));
        assert!(is_valid_lock_configure_dimensions(1920, 1080));
        assert!(is_valid_lock_configure_dimensions(
            MAX_TARGET_RENDER_DIM,
            MAX_TARGET_RENDER_DIM
        ));
    }

    #[test]
    fn load_bounded_avatar_validates_image_video_and_size_caps() {
        let tmp = TempDir::new().expect("tempdir");

        // Missing file -> None.
        assert!(load_bounded_avatar(&tmp.path().join("missing.png"), 64).is_none());

        // Empty file -> None.
        let empty = tmp.path().join("empty.png");
        std::fs::write(&empty, b"").expect("write empty");
        assert!(load_bounded_avatar(&empty, 64).is_none());

        // Video extension -> skipped before decode.
        let vid = tmp.path().join("face.mp4");
        std::fs::write(&vid, b"fake video bytes").expect("write fake video");
        assert!(load_bounded_avatar(&vid, 64).is_none());

        // Oversized file (> MAX_AVATAR_FILE_BYTES) -> rejected via metadata check before decode.
        let big = tmp.path().join("huge.png");
        let f = File::create(&big).expect("create huge file");
        f.set_len(MAX_AVATAR_FILE_BYTES + 1)
            .expect("extend huge file");
        drop(f);
        assert!(load_bounded_avatar(&big, 64).is_none());

        // Valid rectangular PNG -> center-cropped & resized to square target_px × target_px.
        let png = tmp.path().join("face.png");
        let img = ImageBuffer::from_fn(80, 40, |x, y| {
            Rgba([(x * 3) as u8, (y * 6) as u8, 200, 255])
        });
        img.save(&png).expect("save avatar png");

        // Invalid target sizes rejected.
        assert!(load_bounded_avatar(&png, 0).is_none());
        assert!(load_bounded_avatar(&png, 513).is_none());

        let loaded = load_bounded_avatar(&png, 56).expect("valid avatar loads");
        assert_eq!(loaded.width, 56);
        assert_eq!(loaded.height, 56);
        assert_eq!(loaded.rgba.len(), 56 * 56 * 4);
    }

    #[test]
    fn rune_recovery_planner_progresses_cleanly_and_never_recurses_on_step_error_without_shm() {
        // Builder configures custom frame ack timeout deterministically.
        let custom_timeout = Duration::from_millis(150);
        let locker = NativeSessionLocker::default().with_frame_ack_timeout(custom_timeout);
        assert_eq!(locker.frame_ack_timeout, custom_timeout);

        // Stage 1: wallpaper active -> drop wallpaper and retry compact gradient-only v1 Rune ring.
        assert_eq!(
            plan_rune_recovery_action(true, true, RuneRecoveryTrigger::FrameAckTimeout),
            RuneRecoveryAction::RetryGradientOnlyRune
        );
        assert_eq!(
            plan_rune_recovery_action(true, false, RuneRecoveryTrigger::StepError),
            RuneRecoveryAction::RetryGradientOnlyRune
        );

        // Stage 2: already gradient-only (or no wallpaper) with wl_shm -> switch to wl_shm fallback.
        assert_eq!(
            plan_rune_recovery_action(false, true, RuneRecoveryTrigger::FrameAckTimeout),
            RuneRecoveryAction::FallbackToWlShm
        );
        assert_eq!(
            plan_rune_recovery_action(false, true, RuneRecoveryTrigger::StepError),
            RuneRecoveryAction::FallbackToWlShm
        );

        // Stage 3 without wl_shm:
        // - Async FrameAckTimeout retries once via resync.
        // - Synchronous StepError MUST abort without recursing into render_and_commit_surface.
        assert_eq!(
            plan_rune_recovery_action(false, false, RuneRecoveryTrigger::FrameAckTimeout),
            RuneRecoveryAction::ResyncRuneOnce
        );
        assert_eq!(
            plan_rune_recovery_action(false, false, RuneRecoveryTrigger::StepError),
            RuneRecoveryAction::AbortWithoutRecursing
        );
    }

    #[test]
    fn rune_ack_watchdog_ignores_idle_surfaces_and_tracks_earliest_in_flight_deadline() {
        let t0 = Instant::now();
        let timeout = Duration::from_millis(200);

        // Idle surfaces (`in_flight_since == None`) must never arm or fire the ack timeout.
        assert_eq!(next_rune_ack_remaining([None, None], t0, timeout), None);
        assert_eq!(
            next_rune_ack_remaining([None], t0 + Duration::from_secs(60), timeout),
            None
        );

        // Single in-flight surface tracks remaining time accurately down to Duration::ZERO.
        assert_eq!(
            next_rune_ack_remaining([Some(t0), None], t0 + Duration::from_millis(50), timeout),
            Some(Duration::from_millis(150))
        );
        assert_eq!(
            next_rune_ack_remaining([Some(t0)], t0 + Duration::from_millis(250), timeout),
            Some(Duration::ZERO)
        );

        // Multiple outputs return the shortest remaining deadline.
        let t1 = t0 + Duration::from_millis(80);
        assert_eq!(
            next_rune_ack_remaining(
                [Some(t1), Some(t0)],
                t0 + Duration::from_millis(100),
                timeout
            ),
            Some(Duration::from_millis(100))
        );
    }
}
