//! `wayland-client` + `xkbcommon` client plumbing for `kylver_shell_v1`.
//!
//! Connects automatically via `WAYLAND_SOCKET` (trusted pre-connected FD from `kylver`) or
//! `WAYLAND_DISPLAY`, binds `wl_compositor`, `wl_seat` (`wl_pointer` + `wl_keyboard` with safe
//! `xkbcommon` keymap loading), `wl_output` (multi-monitor hotplug), and `kylver_shell_manager_v1`,
//! and emits structured [`WaylandEvent`]s consumed by [`crate::ShellHost`].

use rustix::fs::{MemfdFlags, memfd_create};
use rustix::io::{FdFlags, fcntl_setfd};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::File;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::FileExt;

use kylver_protocol::ipc::{CaptureEventPayload, CompositorSnapshot};
use kylver_protocol::shm_ring::FrameCommitMeta;
use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
    self, Edge as ProtocolEdge, KylverShellManagerV1,
};
use kylver_protocol::wayland::client::kylver_shell_panel_v1::{self, KylverShellPanelV1};
use kylver_protocol::wayland::pack_u64;
use kylver_services::IdleNotificationKind;
use rune::{Key, KeyEvent, KeyModifierState, Mods, PointerButton, TouchPhase};
use thiserror::Error;
use wayland_client::backend::ObjectId;
use wayland_client::protocol::{
    wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_region, wl_registry, wl_seat, wl_surface,
    wl_touch,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1::{self, ExtIdleNotificationV1},
    ext_idle_notifier_v1::{self, ExtIdleNotifierV1},
};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::{self, ZwpTextInputManagerV3},
    zwp_text_input_v3::{self, ContentHint, ContentPurpose, ZwpTextInputV3},
};
use xkbcommon::xkb;

use crate::surface::{
    BarEdge, DpmsMode, KeyboardMode, OutputChangeEvent, OutputInfo, PanelImeState, PanelRole,
    SurfaceLayer, bar_edge_to_protocol,
};

/// Maximum XKB keymap payload size read safely from a compositor-provided keymap FD (16 MiB).
const MAX_KEYMAP_BYTES: usize = 16 * 1024 * 1024;
/// Maximum byte length accepted for a `memfd`-backed shell event (`state_snapshot_fd` /
/// `theme_changed_fd`) sent by the compositor (4 MiB).
const MAX_SHELL_EVENT_BYTES: usize = 4 * 1024 * 1024;
/// Conservative byte ceiling for inline Wayland string `shell_reply` messages.
/// Wayland's wire ring buffer caps single messages at 4096 bytes; larger replies automatically
/// stream over a `memfd` via `shell_reply_fd` so `kylver-shell` never triggers `ECONNRESET`.
const MAX_INLINE_SHELL_REPLY_BYTES: usize = 3072;

fn read_shell_event_memfd(memfd: OwnedFd, byte_size: u32, label: &str) -> std::io::Result<String> {
    let size = usize::try_from(byte_size).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{label} byte_size overflows usize"),
        )
    })?;
    if size > MAX_SHELL_EVENT_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{label} payload size {size} exceeds cap {MAX_SHELL_EVENT_BYTES} bytes"),
        ));
    }
    let file = File::from(memfd);
    let mut buf = vec![0_u8; size];
    if size > 0 {
        file.read_exact_at(&mut buf, 0)?;
    }
    String::from_utf8(buf).map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))
}

fn write_shell_reply_memfd(bytes: &[u8]) -> std::io::Result<(File, u32)> {
    let byte_size = u32::try_from(bytes.len()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "shell_reply payload exceeds u32 byte length",
        )
    })?;
    let fd =
        memfd_create(c"kylver-shell-reply", MemfdFlags::CLOEXEC).map_err(std::io::Error::from)?;
    let file = File::from(fd);
    file.set_len(u64::from(byte_size))?;
    file.write_all_at(bytes, 0)?;
    Ok((file, byte_size))
}

/// Linux `input-event-codes.h` mouse button codes.
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;
const BTN_SIDE: u32 = 0x113;
const BTN_EXTRA: u32 = 0x114;

/// Errors returned by [`WaylandShellClient`] connection, binding, or protocol operations.
#[derive(Debug, Error)]
pub enum WaylandClientError {
    /// Connecting to the Wayland compositor via `WAYLAND_SOCKET` or `WAYLAND_DISPLAY` failed.
    #[error("failed to connect to Wayland display: {0}")]
    Connect(#[from] wayland_client::ConnectError),
    /// Dispatching or roundtripping the Wayland event queue failed.
    #[error("Wayland dispatch error: {0}")]
    Dispatch(#[from] wayland_client::DispatchError),
    /// Flushing requests to the Wayland socket failed.
    #[error("Wayland backend I/O error: {0}")]
    Backend(#[from] wayland_client::backend::WaylandError),
    /// Required Wayland global was not advertised by the compositor.
    #[error("required Wayland global `{global}` is not available on this compositor")]
    MissingGlobal {
        /// Missing interface name.
        global: &'static str,
    },
}

/// Active key-repeat scheduling parameters received from `wl_keyboard.repeat_info`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyRepeatInfo {
    /// Repeat rate in characters per second (`0` disables key repeat).
    pub rate_hz: i32,
    /// Initial delay before repeating begins, in milliseconds.
    pub delay_ms: i32,
}

impl Default for KeyRepeatInfo {
    fn default() -> Self {
        Self {
            rate_hz: 25,
            delay_ms: 400,
        }
    }
}

/// Structured event emitted by the Wayland client dispatch callbacks for [`crate::ShellHost`].
#[derive(Clone, Debug)]
pub enum WaylandEvent {
    /// Connected `wl_output` topology changed.
    OutputChanged(OutputChangeEvent),
    /// Compositor pushed an updated [`CompositorSnapshot`].
    StateSnapshot(Box<CompositorSnapshot>),
    /// Compositor pushed an updated TOML theme payload.
    ThemeChanged(String),
    /// Compositor relayed a launcher control command.
    LauncherCommand {
        /// Launcher action (`"toggle"`, `"show"`, `"close"`, `"refresh"`, `"pin"`, `"unpin"`).
        action: String,
        /// Optional route or item argument.
        route: Option<String>,
    },
    /// Compositor relayed a status bar control command (`"show"`, `"hide"`, `"toggle"`).
    BarCommand {
        /// Bar visibility action.
        action: String,
    },
    /// Compositor relayed a generic `kylverctl shell` command expecting a `shell_reply`.
    ShellCommand {
        /// Correlation sequence number passed back to `shell_reply`.
        seq: u32,
        /// Target component or panel identifier.
        target: String,
        /// Action name.
        action: String,
        /// JSON-encoded argument payload.
        args_json: String,
    },
    /// Compositor GPU device was reset; every panel must re-upload full `R8` glyph atlas rows.
    GpuReset,
    /// Compositor relayed a capture UI command (such as opening/closing the capture overlay).
    CaptureCommand {
        /// Capture UI command name (`"overlay"`, `"close-overlay"`).
        action: String,
        /// JSON-encoded command options.
        args_json: String,
    },
    /// Compositor emitted a capture lifecycle event (screenshot saved, recording started/stopped, error).
    CaptureEvent(CaptureEventPayload),
    /// Compositor notified that an output DPMS power state transitioned on or off (`v4`).
    DpmsChanged {
        /// Wayland output connector name.
        output_name: String,
        /// `true` when powered on, `false` when powered off.
        powered: bool,
    },
    /// Compositor notified of session lock and frame-commit security readiness changes (`v4`).
    LockStateChanged {
        /// `true` when the session is locked.
        locked: bool,
        /// `true` when lock surfaces are committed on all outputs.
        secure: bool,
    },
    /// Compositor requested launching a desktop app from an overview ghost card (`v6`).
    LaunchDesktopApp {
        /// `.desktop` entry identifier from the synced application catalog.
        desktop_id: String,
        /// 1-based target workspace where the launched application should open.
        target_workspace: u32,
    },
    /// `ext-idle-notify-v1` reported an idle or resumed transition for a registered stage.
    IdleChanged {
        /// Idle stage that fired.
        kind: IdleNotificationKind,
        /// `true` on `idled`, `false` on `resumed`.
        idled: bool,
    },
    /// Compositor configured a panel's output dimensions, scale, and connector name.
    PanelConfigure {
        /// Stable panel identifier.
        panel_id: String,
        /// Logical output width in pixels.
        width: u32,
        /// Logical output height in pixels.
        height: u32,
        /// Fractional scale numerator in `1/120` units.
        scale_120: u32,
        /// Output connector name.
        output_name: String,
    },
    /// Compositor finished consuming a committed panel ring slot.
    PanelFrameDone {
        /// Stable panel identifier.
        panel_id: String,
        /// Consumed ring slot index.
        slot_idx: u32,
        /// Consumed frame sequence number.
        frame_seq: u32,
    },
    /// Compositor closed a panel (e.g. output unplugged or session teardown).
    PanelClosed {
        /// Stable panel identifier.
        panel_id: String,
    },
    /// Pointer entered or moved on a panel surface.
    PointerMove {
        /// `wl_surface` object ID.
        surface_id: ObjectId,
        /// Surface-local logical X coordinate.
        x: f32,
        /// Surface-local logical Y coordinate.
        y: f32,
    },
    /// Pointer left a panel surface.
    PointerLeave {
        /// `wl_surface` object ID.
        surface_id: ObjectId,
    },
    /// Pointer button pressed or released on a panel surface.
    PointerButton {
        /// `wl_surface` object ID.
        surface_id: ObjectId,
        /// Surface-local logical X coordinate.
        x: f32,
        /// Surface-local logical Y coordinate.
        y: f32,
        /// Translated Rune [`PointerButton`].
        button: PointerButton,
        /// `true` on press, `false` on release.
        pressed: bool,
    },
    /// Accumulated pointer axis scroll event flushed on `wl_pointer.frame`.
    PointerScroll {
        /// `wl_surface` object ID.
        surface_id: ObjectId,
        /// Surface-local logical X coordinate.
        x: f32,
        /// Surface-local logical Y coordinate.
        y: f32,
        /// Horizontal scroll delta in Rune points.
        dx: f32,
        /// Vertical scroll delta in Rune points.
        dy: f32,
    },
    /// Keyboard focus entered a panel surface.
    KeyboardEnter {
        /// `wl_surface` object ID.
        surface_id: ObjectId,
    },
    /// Keyboard focus left a panel surface.
    KeyboardLeave {
        /// `wl_surface` object ID.
        surface_id: ObjectId,
    },
    /// Translated keyboard press or release event on the focused panel surface.
    KeyboardKey {
        /// `wl_surface` object ID.
        surface_id: ObjectId,
        /// Raw evdev keycode (without +8 offset).
        raw_keycode: u32,
        /// Translated Rune [`KeyEvent`].
        event: KeyEvent,
        /// `true` on press, `false` on release.
        pressed: bool,
        /// Whether this key should auto-repeat while held.
        repeats: bool,
    },
    /// Updated keyboard modifiers and lock state.
    KeyboardModifiers {
        /// Currently focused `wl_surface` object ID, if any.
        surface_id: Option<ObjectId>,
        /// Active Rune modifier flags.
        mods: Mods,
        /// Active Rune extended modifier/lock flags.
        mod_state: KeyModifierState,
    },
    /// Updated compositor key-repeat cadence.
    KeyboardRepeatInfo(KeyRepeatInfo),
    /// `zwp_text_input_v3` IME focus entered (`true`) or left (`false`) a panel surface.
    ImeFocus {
        /// `wl_surface` object ID.
        surface_id: ObjectId,
        /// `true` on `enter`, `false` on `leave`.
        entered: bool,
    },
    /// Committed `zwp_text_input_v3` preedit composition update applied on `done`.
    ImePreedit {
        /// `wl_surface` object ID.
        surface_id: ObjectId,
        /// Active preedit UTF-8 string (`None` or empty clears composition).
        text: Option<String>,
        /// Byte offset of preedit cursor start (negative hides the cursor).
        cursor_begin: i32,
        /// Byte offset of preedit cursor end (negative hides the cursor).
        cursor_end: i32,
    },
    /// Committed `zwp_text_input_v3` text applied on `done`.
    ImeCommit {
        /// `wl_surface` object ID.
        surface_id: ObjectId,
        /// Committed UTF-8 text.
        text: String,
    },
    /// Committed `zwp_text_input_v3` surrounding-text deletion applied on `done`.
    ImeDeleteSurrounding {
        /// `wl_surface` object ID.
        surface_id: ObjectId,
        /// Number of bytes to delete before the caret.
        before_length: u32,
        /// Number of bytes to delete after the caret.
        after_length: u32,
    },
    /// `wl_touch` down, motion, up, or cancel event routed to the touched panel surface.
    Touch {
        /// `wl_surface` object ID that originally received `wl_touch.down`.
        surface_id: ObjectId,
        /// Compositor touch slot identifier (`wl_touch` `id`).
        id: i32,
        /// Lifecycle phase of this touch contact.
        phase: TouchPhase,
        /// Surface-local logical X coordinate.
        x: f32,
        /// Surface-local logical Y coordinate.
        y: f32,
        /// Compositor event timestamp in milliseconds.
        time_ms: u32,
    },
}

/// Committed event produced by [`TextInputV3State`] after `enter`, `leave`, or double-buffered
/// `done` application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextInputEvent {
    /// `zwp_text_input_v3.enter` (`entered = true`) or `leave` (`entered = false`).
    Focus {
        /// Target `wl_surface` object ID.
        surface_id: ObjectId,
        /// `true` on `enter`, `false` on `leave`.
        entered: bool,
    },
    /// Committed `delete_surrounding_text` applied first on `done`.
    DeleteSurrounding {
        /// Target `wl_surface` object ID.
        surface_id: ObjectId,
        /// Number of bytes to delete before the caret.
        before_length: u32,
        /// Number of bytes to delete after the caret.
        after_length: u32,
    },
    /// Committed `commit_string` applied second on `done`.
    Commit {
        /// Target `wl_surface` object ID.
        surface_id: ObjectId,
        /// Committed UTF-8 text.
        text: String,
    },
    /// Committed `preedit_string` applied third on `done`.
    Preedit {
        /// Target `wl_surface` object ID.
        surface_id: ObjectId,
        /// Active preedit UTF-8 string (`None` or empty clears composition).
        text: Option<String>,
        /// Byte offset of preedit cursor start (negative hides the cursor).
        cursor_begin: i32,
        /// Byte offset of preedit cursor end (negative hides the cursor).
        cursor_end: i32,
    },
}

impl From<TextInputEvent> for WaylandEvent {
    fn from(event: TextInputEvent) -> Self {
        match event {
            TextInputEvent::Focus {
                surface_id,
                entered,
            } => Self::ImeFocus {
                surface_id,
                entered,
            },
            TextInputEvent::DeleteSurrounding {
                surface_id,
                before_length,
                after_length,
            } => Self::ImeDeleteSurrounding {
                surface_id,
                before_length,
                after_length,
            },
            TextInputEvent::Commit { surface_id, text } => Self::ImeCommit { surface_id, text },
            TextInputEvent::Preedit {
                surface_id,
                text,
                cursor_begin,
                cursor_end,
            } => Self::ImePreedit {
                surface_id,
                text,
                cursor_begin,
                cursor_end,
            },
        }
    }
}

/// Outgoing `zwp_text_input_v3` protocol request planned by [`TextInputV3State::plan_sync`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextInputRequest {
    /// `zwp_text_input_v3.enable`.
    Enable,
    /// `zwp_text_input_v3.disable`.
    Disable,
    /// `zwp_text_input_v3.set_content_type(hint, purpose)`.
    SetContentType {
        /// When `true`, sends `(ContentHint::SensitiveData, ContentPurpose::Password)`; otherwise
        /// sends `(ContentHint::None, ContentPurpose::Normal)`.
        secure: bool,
    },
    /// `zwp_text_input_v3.set_cursor_rectangle(x, y, width, height)` with non-negative dimensions.
    SetCursorRectangle {
        /// Surface-local logical X coordinate.
        x: i32,
        /// Surface-local logical Y coordinate.
        y: i32,
        /// Non-negative logical width.
        width: i32,
        /// Non-negative logical height.
        height: i32,
    },
    /// `zwp_text_input_v3.commit` carrying the incremented client commit serial.
    Commit {
        /// Client commit counter corresponding to future `done(serial)` events.
        serial: u32,
    },
}

/// Executes a planned batch of [`TextInputRequest`]s against a live `zwp_text_input_v3` proxy.
pub fn apply_text_input_requests(proxy: &ZwpTextInputV3, requests: &[TextInputRequest]) {
    for &req in requests {
        match req {
            TextInputRequest::Enable => proxy.enable(),
            TextInputRequest::Disable => proxy.disable(),
            TextInputRequest::SetContentType { secure } => {
                let (hint, purpose) = if secure {
                    (ContentHint::SensitiveData, ContentPurpose::Password)
                } else {
                    (ContentHint::None, ContentPurpose::Normal)
                };
                proxy.set_content_type(hint, purpose);
            }
            TextInputRequest::SetCursorRectangle {
                x,
                y,
                width,
                height,
            } => {
                proxy.set_cursor_rectangle(x, y, width.max(0), height.max(0));
            }
            TextInputRequest::Commit { .. } => proxy.commit(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingPreedit {
    text: Option<String>,
    cursor_begin: i32,
    cursor_end: i32,
}

/// Pure `zwp_text_input_v3` client double-buffered state machine shared by `kylver-shell-core`
/// and `kylver-settings`.
///
/// Incoming `preedit_string`, `commit_string`, and `delete_surrounding_text` events are buffered
/// without side effects until `done(serial)` arrives, then applied in exact protocol order
/// (`delete_surrounding_text` -> `commit_string` -> `preedit_string`) and cleared.
#[derive(Clone, Debug, Default)]
pub struct TextInputV3State {
    focused_surface: Option<ObjectId>,
    pending_preedit: Option<PendingPreedit>,
    pending_commit: Option<Option<String>>,
    pending_delete: Option<(u32, u32)>,
    active_preedit: bool,
    last_sent: Option<PanelImeState>,
    commit_serial: u32,
    last_done_serial: Option<u32>,
}

impl TextInputV3State {
    /// Creates an empty, unfocused [`TextInputV3State`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the `wl_surface` [`ObjectId`] that currently holds `zwp_text_input_v3` focus.
    #[must_use]
    pub const fn focused_surface(&self) -> Option<&ObjectId> {
        self.focused_surface.as_ref()
    }

    /// Returns the number of `zwp_text_input_v3.commit` requests issued by this client so far.
    #[must_use]
    pub const fn commit_serial(&self) -> u32 {
        self.commit_serial
    }

    /// Returns the most recent `serial` observed in a `zwp_text_input_v3.done` event, if any.
    #[must_use]
    pub const fn last_done_serial(&self) -> Option<u32> {
        self.last_done_serial
    }

    /// Handles `zwp_text_input_v3.enter(surface)`, clearing stale buffers and last-sent state so
    /// the next [`Self::plan_sync`] cleanly establishes the focused surface's input state.
    pub fn on_enter(&mut self, surface_id: ObjectId) -> TextInputEvent {
        self.focused_surface = Some(surface_id.clone());
        self.clear_pending();
        self.active_preedit = false;
        self.last_sent = None;
        TextInputEvent::Focus {
            surface_id,
            entered: true,
        }
    }

    /// Handles `zwp_text_input_v3.leave(surface)`, clearing pending state and resetting last-sent
    /// sync tracking when `surface_id` matches the currently focused surface so subsequent
    /// re-entry re-enables cleanly while stale leaves cannot clobber a newly entered surface.
    pub fn on_leave(&mut self, surface_id: ObjectId) -> TextInputEvent {
        if self.focused_surface.as_ref() == Some(&surface_id) {
            self.focused_surface = None;
            self.clear_pending();
            self.active_preedit = false;
            self.last_sent = None;
        }
        TextInputEvent::Focus {
            surface_id,
            entered: false,
        }
    }

    /// Clears state when `zwp_text_input_manager_v3` is removed from the registry, returning a
    /// synthetic leave [`TextInputEvent::Focus`] if a surface was entered.
    pub fn on_global_removed(&mut self) -> Option<TextInputEvent> {
        self.clear_pending();
        self.active_preedit = false;
        self.last_sent = None;
        self.focused_surface
            .take()
            .map(|surface_id| TextInputEvent::Focus {
                surface_id,
                entered: false,
            })
    }

    /// Buffers a double-buffered `zwp_text_input_v3.preedit_string` event without emitting yet.
    pub fn on_preedit_string(&mut self, text: Option<String>, cursor_begin: i32, cursor_end: i32) {
        self.pending_preedit = Some(PendingPreedit {
            text,
            cursor_begin,
            cursor_end,
        });
    }

    /// Buffers a double-buffered `zwp_text_input_v3.commit_string` event without emitting yet.
    pub fn on_commit_string(&mut self, text: Option<String>) {
        self.pending_commit = Some(text);
    }

    /// Buffers a double-buffered `zwp_text_input_v3.delete_surrounding_text` event without
    /// emitting yet.
    pub fn on_delete_surrounding_text(&mut self, before_length: u32, after_length: u32) {
        self.pending_delete = Some((before_length, after_length));
    }

    /// Applies buffered `delete_surrounding_text` -> `commit_string` -> `preedit_string` events in
    /// exact `text-input-unstable-v3` order on `done(serial)` and clears all pending buffers.
    ///
    /// Per the `text-input-unstable-v3` specification, a `done` event whose `serial` differs from
    /// [`Self::commit_serial`] still evaluates and applies its pending edits normally so committed
    /// text is never lost.
    pub fn on_done(&mut self, serial: u32) -> Vec<TextInputEvent> {
        let delete = self.pending_delete.take();
        let commit = self.pending_commit.take();
        let preedit = self.pending_preedit.take();
        self.last_done_serial = Some(serial);

        if serial != self.commit_serial {
            tracing::debug!(
                serial,
                commit_serial = self.commit_serial,
                "zwp_text_input_v3.done serial differs from client commit count; applying edits per spec"
            );
        }

        let Some(surface_id) = self.focused_surface.clone() else {
            return Vec::new();
        };

        let mut emitted = Vec::new();

        // 1. Delete requested surrounding text.
        if let Some((before_length, after_length)) = delete
            && (before_length > 0 || after_length > 0)
        {
            emitted.push(TextInputEvent::DeleteSurrounding {
                surface_id: surface_id.clone(),
                before_length,
                after_length,
            });
        }

        // 2. Insert commit string at the caret.
        let mut committed_nonempty = false;
        if let Some(Some(text)) = commit
            && !text.is_empty()
        {
            committed_nonempty = true;
            emitted.push(TextInputEvent::Commit {
                surface_id: surface_id.clone(),
                text,
            });
        }

        // 3. Apply new preedit string (or clear an active preedit if omitted without a commit).
        if let Some(p) = preedit {
            self.active_preedit = p.text.as_deref().is_some_and(|s| !s.is_empty());
            emitted.push(TextInputEvent::Preedit {
                surface_id,
                text: p.text,
                cursor_begin: p.cursor_begin,
                cursor_end: p.cursor_end,
            });
        } else if self.active_preedit {
            self.active_preedit = false;
            if !committed_nonempty {
                emitted.push(TextInputEvent::Preedit {
                    surface_id,
                    text: None,
                    cursor_begin: 0,
                    cursor_end: 0,
                });
            }
        }

        emitted
    }

    /// Computes the minimal change-detected batch of [`TextInputRequest`]s required to bring the
    /// compositor's `zwp_text_input_v3` state in sync with `state`.
    ///
    /// Returns an empty `Vec` when no surface is focused or when state is unchanged. Moving the
    /// cursor rectangle within an already-enabled field with unchanged `secure` flag emits only
    /// `SetCursorRectangle` + `Commit` (without re-sending `Enable`, which would reset active CJK
    /// preedit composition).
    pub fn plan_sync(&mut self, state: PanelImeState) -> Vec<TextInputRequest> {
        if self.focused_surface.is_none() {
            return Vec::new();
        }

        let normalized = if state.enabled {
            PanelImeState {
                enabled: true,
                secure: state.secure,
                cursor_rect: state
                    .cursor_rect
                    .map(|[x, y, w, h]| [x, y, w.max(0), h.max(0)]),
            }
        } else {
            PanelImeState::default()
        };

        if self.last_sent == Some(normalized) {
            return Vec::new();
        }

        // After `enter`, text-input starts disabled on the compositor; avoid sending a redundant
        // `disable()` + `commit()` before any field has been enabled.
        if self.last_sent.is_none() && !normalized.enabled {
            self.last_sent = Some(normalized);
            return Vec::new();
        }

        let prev = self.last_sent.unwrap_or_default();
        let mut requests = Vec::new();

        if normalized.enabled {
            if !prev.enabled || prev.secure != normalized.secure {
                self.active_preedit = false;
                requests.push(TextInputRequest::Enable);
                requests.push(TextInputRequest::SetContentType {
                    secure: normalized.secure,
                });
                if let Some([x, y, width, height]) = normalized.cursor_rect {
                    requests.push(TextInputRequest::SetCursorRectangle {
                        x,
                        y,
                        width,
                        height,
                    });
                }
                self.commit_serial = self.commit_serial.wrapping_add(1);
                requests.push(TextInputRequest::Commit {
                    serial: self.commit_serial,
                });
            } else if let Some([x, y, width, height]) = normalized.cursor_rect {
                requests.push(TextInputRequest::SetCursorRectangle {
                    x,
                    y,
                    width,
                    height,
                });
                self.commit_serial = self.commit_serial.wrapping_add(1);
                requests.push(TextInputRequest::Commit {
                    serial: self.commit_serial,
                });
            }
        } else if prev.enabled {
            self.active_preedit = false;
            requests.push(TextInputRequest::Disable);
            self.commit_serial = self.commit_serial.wrapping_add(1);
            requests.push(TextInputRequest::Commit {
                serial: self.commit_serial,
            });
        }

        self.last_sent = Some(normalized);
        requests
    }

    fn clear_pending(&mut self) {
        self.pending_preedit = None;
        self.pending_commit = None;
        self.pending_delete = None;
    }
}

/// Routed touch contact event emitted by [`TouchTracker`].
#[derive(Clone, Debug, PartialEq)]
pub struct TrackedTouchEvent {
    /// `wl_surface` object ID that originally received `wl_touch.down` for this slot.
    pub surface_id: ObjectId,
    /// Compositor touch slot identifier (`wl_touch` `id`).
    pub id: i32,
    /// Lifecycle phase of this touch contact.
    pub phase: TouchPhase,
    /// Surface-local logical X coordinate.
    pub x: f32,
    /// Surface-local logical Y coordinate.
    pub y: f32,
    /// Compositor event timestamp in milliseconds.
    pub time_ms: u32,
}

impl From<TrackedTouchEvent> for WaylandEvent {
    fn from(event: TrackedTouchEvent) -> Self {
        Self::Touch {
            surface_id: event.surface_id,
            id: event.id,
            phase: event.phase,
            x: event.x,
            y: event.y,
            time_ms: event.time_ms,
        }
    }
}

#[derive(Clone, Debug)]
struct ActiveTouchSlot {
    surface_id: ObjectId,
    x: f32,
    y: f32,
    last_time_ms: u32,
}

/// Tracks active `wl_touch` slot ownership `(surface_id, x, y)` so `motion`, `up`, and `cancel`
/// route accurately to each finger's original target surface.
#[derive(Clone, Debug, Default)]
pub struct TouchTracker {
    slots: BTreeMap<i32, ActiveTouchSlot>,
}

impl TouchTracker {
    /// Creates an empty [`TouchTracker`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of currently pressed touch slots.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.slots.len()
    }

    /// Records a `wl_touch.down` contact and returns its [`TrackedTouchEvent`].
    pub fn on_down(
        &mut self,
        surface_id: ObjectId,
        id: i32,
        x: f32,
        y: f32,
        time_ms: u32,
    ) -> TrackedTouchEvent {
        self.slots.insert(
            id,
            ActiveTouchSlot {
                surface_id: surface_id.clone(),
                x,
                y,
                last_time_ms: time_ms,
            },
        );
        TrackedTouchEvent {
            surface_id,
            id,
            phase: TouchPhase::Started,
            x,
            y,
            time_ms,
        }
    }

    /// Updates a tracked touch slot on `wl_touch.motion`, returning `None` if `id` is unknown.
    pub fn on_motion(
        &mut self,
        id: i32,
        x: f32,
        y: f32,
        time_ms: u32,
    ) -> Option<TrackedTouchEvent> {
        let slot = self.slots.get_mut(&id)?;
        slot.x = x;
        slot.y = y;
        slot.last_time_ms = time_ms;
        Some(TrackedTouchEvent {
            surface_id: slot.surface_id.clone(),
            id,
            phase: TouchPhase::Moved,
            x,
            y,
            time_ms,
        })
    }

    /// Removes a tracked touch slot on `wl_touch.up`, returning `None` if `id` is unknown.
    pub fn on_up(&mut self, id: i32, time_ms: u32) -> Option<TrackedTouchEvent> {
        let slot = self.slots.remove(&id)?;
        Some(TrackedTouchEvent {
            surface_id: slot.surface_id,
            id,
            phase: TouchPhase::Ended,
            x: slot.x,
            y: slot.y,
            time_ms,
        })
    }

    /// Cancels and drains all currently active touch slots in deterministic slot-ID order.
    pub fn on_cancel(&mut self) -> Vec<TrackedTouchEvent> {
        std::mem::take(&mut self.slots)
            .into_iter()
            .map(|(id, slot)| TrackedTouchEvent {
                surface_id: slot.surface_id,
                id,
                phase: TouchPhase::Cancelled,
                x: slot.x,
                y: slot.y,
                time_ms: slot.last_time_ms,
            })
            .collect()
    }
}

/// Handle to a bound `wl_surface` + `kylver_shell_panel_v1` pair created through
/// [`WaylandShellState::create_panel`].
pub struct WaylandPanelHandle {
    panel_id: String,
    surface: wl_surface::WlSurface,
    panel: KylverShellPanelV1,
    compositor: wl_compositor::WlCompositor,
    qh: QueueHandle<WaylandShellState>,
    destroyed: bool,
}

impl WaylandPanelHandle {
    /// Returns the panel's stable identifier.
    #[must_use]
    pub fn panel_id(&self) -> &str {
        &self.panel_id
    }

    /// Returns the Wayland [`ObjectId`] of the panel's `wl_surface` for seat input routing.
    #[must_use]
    pub fn surface_id(&self) -> ObjectId {
        self.surface.id()
    }

    /// Attaches or replaces the double-buffered `memfd` ring for this panel.
    pub fn attach_ring(&self, memfd: BorrowedFd<'_>, byte_size: u32) {
        self.panel.attach_ring(memfd, byte_size);
    }

    /// Sets the panel's output-local logical bounding rectangle.
    pub fn set_geometry(&self, x: i32, y: i32, width: u32, height: u32) {
        self.panel.set_geometry(x, y, width.max(1), height.max(1));
    }

    /// Sets or clears the panel's exclusive edge reservation.
    pub fn set_exclusive_zone(&self, zone: Option<(BarEdge, u32)>) {
        match zone {
            Some((edge, size)) => {
                let size_i32 = i32::try_from(size).unwrap_or(i32::MAX);
                self.panel
                    .set_exclusive_zone(bar_edge_to_protocol(edge), size_i32);
            }
            None => {
                self.panel.set_exclusive_zone(ProtocolEdge::None, 0);
            }
        }
    }

    /// Updates keyboard focus interactivity mode on the compositor.
    pub fn set_keyboard_interactivity(&self, mode: KeyboardMode) {
        self.panel.set_keyboard_interactivity(mode.to_protocol());
    }

    /// Shows or hides this panel on the compositor.
    pub fn set_visible(&self, visible: bool) {
        self.panel.set_visible(u32::from(visible));
    }

    /// Sets or clears the `wl_surface` input region (in surface-local logical coordinates) and
    /// commits the surface so the compositor updates hit-testing immediately.
    ///
    /// - `None` restores the Wayland default (entire panel geometry accepts input).
    /// - `Some(&[])` installs an empty `wl_region` (full pointer/touch pass-through).
    /// - `Some(rects)` installs the union of `(x, y, width, height)` rectangles.
    pub fn set_input_region(&self, rects: Option<&[(i32, i32, i32, i32)]>) {
        if self.destroyed {
            return;
        }
        match rects {
            None => {
                self.surface.set_input_region(None);
                self.surface.commit();
            }
            Some(rects) => {
                let region = self.compositor.create_region(&self.qh, ());
                for &(x, y, width, height) in rects {
                    if width > 0 && height > 0 {
                        region.add(x, y, width, height);
                    }
                }
                self.surface.set_input_region(Some(&region));
                self.surface.commit();
                region.destroy();
            }
        }
    }

    /// Commits a populated ring slot carrying Rune draw instances and dirty `R8` atlas rows.
    pub fn commit_frame(&self, meta: &FrameCommitMeta) {
        self.panel.commit_frame(
            meta.slot_idx,
            meta.frame_seq,
            meta.instance_count,
            meta.atlas_dirty_y_start,
            meta.atlas_dirty_y_end,
            meta.atlas_width,
            meta.atlas_height,
            meta.glass.blur_px,
            u32::from(meta.glass.opacity_u8),
            u32::from(meta.wants_next_frame),
        );
    }

    /// Destroys the `kylver_shell_panel_v1` and `wl_surface` objects cleanly.
    pub fn destroy(mut self) {
        self.destroy_inner();
    }

    fn destroy_inner(&mut self) {
        if !self.destroyed {
            self.destroyed = true;
            self.panel.destroy();
            self.surface.destroy();
        }
    }
}

impl Drop for WaylandPanelHandle {
    fn drop(&mut self) {
        self.destroy_inner();
    }
}

struct OutputRecord {
    proxy: wl_output::WlOutput,
    global_name: u32,
    connector_name: Option<String>,
    physical_width: i32,
    physical_height: i32,
    refresh_mhz: u32,
    scale: i32,
    transform_swaps_axes: bool,
    announced: bool,
}

impl OutputRecord {
    fn new(proxy: wl_output::WlOutput, global_name: u32) -> Self {
        Self {
            proxy,
            global_name,
            connector_name: None,
            physical_width: 0,
            physical_height: 0,
            refresh_mhz: 0,
            scale: 1,
            transform_swaps_axes: false,
            announced: false,
        }
    }

    fn to_output_info(&self) -> OutputInfo {
        let scale = (self.scale.max(1)) as f32;
        let (pw, ph) = if self.transform_swaps_axes {
            (self.physical_height, self.physical_width)
        } else {
            (self.physical_width, self.physical_height)
        };
        let logical_w = if pw > 0 { (pw as f32) / scale } else { 0.0 };
        let logical_h = if ph > 0 { (ph as f32) / scale } else { 0.0 };
        let name = self
            .connector_name
            .clone()
            .unwrap_or_else(|| format!("wl-output-{}", self.global_name));
        OutputInfo::new(
            self.global_name,
            name,
            logical_w,
            logical_h,
            scale,
            self.refresh_mhz,
        )
    }
}

struct XkbState {
    context: xkb::Context,
    keymap: Option<xkb::Keymap>,
    state: Option<xkb::State>,
    mods: Mods,
    mod_state: KeyModifierState,
}

impl XkbState {
    fn new() -> Self {
        Self {
            context: xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            keymap: None,
            state: None,
            mods: Mods::default(),
            mod_state: KeyModifierState::default(),
        }
    }

    fn load_keymap_fd(&mut self, fd: OwnedFd, size: u32) {
        let size_usize = size as usize;
        if size_usize == 0 || size_usize > MAX_KEYMAP_BYTES {
            tracing::warn!(size, "ignoring out-of-range XKB keymap payload");
            return;
        }
        let file = File::from(fd);
        let mut buf = vec![0_u8; size_usize];
        if let Err(err) = file.read_exact_at(&mut buf, 0) {
            tracing::warn!(error = %err, "failed to read XKB keymap from compositor fd");
            return;
        }
        if let Some(nul) = buf.iter().position(|&b| b == 0) {
            buf.truncate(nul);
        }
        let Ok(keymap_str) = String::from_utf8(buf) else {
            tracing::warn!("compositor XKB keymap is not valid UTF-8");
            return;
        };
        if let Some(keymap) = xkb::Keymap::new_from_string(
            &self.context,
            keymap_str,
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        ) {
            let state = xkb::State::new(&keymap);
            self.keymap = Some(keymap);
            self.state = Some(state);
        } else {
            tracing::warn!("failed to compile compositor XKB keymap");
        }
    }

    fn update_modifiers(&mut self, depressed: u32, latched: u32, locked: u32, group: u32) {
        let Some(state) = &mut self.state else {
            return;
        };
        state.update_mask(depressed, latched, locked, 0, 0, group);
        let eff = xkb::STATE_MODS_EFFECTIVE;
        let shift = state.mod_name_is_active(xkb::MOD_NAME_SHIFT, eff);
        let ctrl = state.mod_name_is_active(xkb::MOD_NAME_CTRL, eff);
        let alt = state.mod_name_is_active(xkb::MOD_NAME_ALT, eff);
        let logo = state.mod_name_is_active(xkb::MOD_NAME_LOGO, eff);
        let caps_lock = state.mod_name_is_active(xkb::MOD_NAME_CAPS, eff);
        let num_lock = state.mod_name_is_active(xkb::MOD_NAME_NUM, eff);
        let alt_graph = state.mod_name_is_active(xkb::MOD_NAME_ISO_LEVEL3_SHIFT, eff);
        let scroll_lock = state.led_name_is_active(xkb::LED_NAME_SCROLL);

        self.mods = Mods {
            shift,
            // On Linux, Ctrl is the platform primary shortcut modifier (`cmd`).
            cmd: ctrl,
            alt,
            ctrl,
            logo,
        };
        self.mod_state = KeyModifierState::default()
            .with_caps_lock(caps_lock)
            .with_num_lock(num_lock)
            .with_scroll_lock(scroll_lock)
            .with_alt_graph(alt_graph);
    }

    fn translate_key(&self, raw_keycode: u32) -> Option<(KeyEvent, bool)> {
        let state = self.state.as_ref()?;
        let xkb_code = xkb::Keycode::new(raw_keycode.saturating_add(8));
        let keysym = state.key_get_one_sym(xkb_code);
        let utf8 = state.key_get_utf8(xkb_code);
        let repeats = self
            .keymap
            .as_ref()
            .is_some_and(|km| km.key_repeats(xkb_code));
        let event = translate_xkb_key(keysym.raw(), &utf8, self.mods)?;
        Some((event, repeats))
    }
}

/// Shared Wayland client state dispatched by `wayland-client` inside `calloop`.
pub struct WaylandShellState {
    qh: QueueHandle<Self>,
    compositor: Option<wl_compositor::WlCompositor>,
    manager: Option<KylverShellManagerV1>,
    manager_version: u32,
    seat: Option<wl_seat::WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    touch: Option<wl_touch::WlTouch>,
    touch_tracker: TouchTracker,
    text_input_manager: Option<ZwpTextInputManagerV3>,
    text_input_manager_global: Option<u32>,
    text_input: Option<ZwpTextInputV3>,
    text_input_state: TextInputV3State,
    idle_notifier: Option<ExtIdleNotifierV1>,
    idle_notifier_global: Option<u32>,
    idle_notifications: HashMap<IdleNotificationKind, (u64, ExtIdleNotificationV1)>,
    next_idle_generation: u64,
    outputs: BTreeMap<u32, OutputRecord>,
    xkb: XkbState,
    repeat_info: KeyRepeatInfo,
    pointer_focus: Option<ObjectId>,
    pointer_pos: (f32, f32),
    pending_axis_dx: f32,
    pending_axis_dy: f32,
    has_pending_axis: bool,
    keyboard_focus: Option<ObjectId>,
    events: VecDeque<WaylandEvent>,
    surface_to_panel: HashMap<ObjectId, String>,
}

impl Drop for WaylandShellState {
    fn drop(&mut self) {
        self.clear_all_idle_timeouts();
        if let Some(notifier) = self.idle_notifier.take() {
            notifier.destroy();
        }
        if let Some(text_input) = self.text_input.take() {
            text_input.destroy();
        }
        if let Some(text_input_manager) = self.text_input_manager.take() {
            text_input_manager.destroy();
        }
        if let Some(touch) = self.touch.take()
            && touch.version() >= 3
        {
            touch.release();
        }
    }
}

impl WaylandShellState {
    /// Creates an empty [`WaylandShellState`] bound to `qh`.
    #[must_use]
    pub fn new(qh: QueueHandle<Self>) -> Self {
        Self {
            qh,
            compositor: None,
            manager: None,
            manager_version: 0,
            seat: None,
            pointer: None,
            keyboard: None,
            touch: None,
            touch_tracker: TouchTracker::new(),
            text_input_manager: None,
            text_input_manager_global: None,
            text_input: None,
            text_input_state: TextInputV3State::new(),
            idle_notifier: None,
            idle_notifier_global: None,
            idle_notifications: HashMap::new(),
            next_idle_generation: 1,
            outputs: BTreeMap::new(),
            xkb: XkbState::new(),
            repeat_info: KeyRepeatInfo::default(),
            pointer_focus: None,
            pointer_pos: (0.0, 0.0),
            pending_axis_dx: 0.0,
            pending_axis_dy: 0.0,
            has_pending_axis: false,
            keyboard_focus: None,
            events: VecDeque::new(),
            surface_to_panel: HashMap::new(),
        }
    }

    /// Returns `true` once both `wl_compositor` and `kylver_shell_manager_v1` have been bound.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.compositor.is_some() && self.manager.is_some()
    }

    /// Returns the negotiated `kylver_shell_manager_v1` protocol version, or `0` if unbound.
    #[must_use]
    pub const fn manager_version(&self) -> u32 {
        self.manager_version
    }

    /// Verifies that required globals (`wl_compositor`, `kylver_shell_manager_v1`) are bound.
    ///
    /// # Errors
    /// Returns [`WaylandClientError::MissingGlobal`] if a required global is absent.
    pub fn require_globals(&self) -> Result<(), WaylandClientError> {
        if self.compositor.is_none() {
            return Err(WaylandClientError::MissingGlobal {
                global: "wl_compositor",
            });
        }
        if self.manager.is_none() {
            return Err(WaylandClientError::MissingGlobal {
                global: "kylver_shell_manager_v1",
            });
        }
        Ok(())
    }

    /// Drains all queued [`WaylandEvent`]s collected during Wayland queue dispatch.
    pub fn drain_events(&mut self) -> Vec<WaylandEvent> {
        self.events.drain(..).collect()
    }

    /// Returns snapshots of all announced [`OutputInfo`]s keyed by Wayland global name.
    #[must_use]
    pub fn outputs(&self) -> BTreeMap<u32, OutputInfo> {
        self.outputs
            .iter()
            .filter(|(_, rec)| rec.announced)
            .map(|(&gid, rec)| (gid, rec.to_output_info()))
            .collect()
    }

    /// Resolves a Wayland `wl_surface` [`ObjectId`] to its registered `panel_id`, if any.
    #[must_use]
    pub fn panel_id_for_surface(&self, surface_id: &ObjectId) -> Option<&str> {
        self.surface_to_panel.get(surface_id).map(String::as_str)
    }

    /// Removes a surface-to-panel lookup mapping when a panel is destroyed.
    pub fn unregister_surface(&mut self, surface_id: &ObjectId) {
        self.surface_to_panel.remove(surface_id);
    }

    /// Returns the compositor's latest [`KeyRepeatInfo`].
    #[must_use]
    pub const fn repeat_info(&self) -> KeyRepeatInfo {
        self.repeat_info
    }

    /// Creates a new `wl_surface` + `kylver_shell_panel_v1` bound to an optional `wl_output`.
    ///
    /// # Errors
    /// Returns [`WaylandClientError::MissingGlobal`] if `wl_compositor` or
    /// `kylver_shell_manager_v1` has not been bound.
    pub fn create_panel(
        &mut self,
        panel_id: impl Into<String>,
        output_global_name: Option<u32>,
        role: PanelRole,
        layer: SurfaceLayer,
    ) -> Result<WaylandPanelHandle, WaylandClientError> {
        let compositor = self
            .compositor
            .as_ref()
            .ok_or(WaylandClientError::MissingGlobal {
                global: "wl_compositor",
            })?;
        let manager = self
            .manager
            .as_ref()
            .ok_or(WaylandClientError::MissingGlobal {
                global: "kylver_shell_manager_v1",
            })?;

        let panel_id = panel_id.into();
        let surface = compositor.create_surface(&self.qh, ());
        let output_proxy = output_global_name
            .and_then(|gid| self.outputs.get(&gid))
            .map(|rec| &rec.proxy);
        let panel = manager.create_panel(
            &surface,
            output_proxy,
            role.to_protocol(),
            layer.to_protocol(),
            panel_id.clone(),
            &self.qh,
            panel_id.clone(),
        );
        self.surface_to_panel.insert(surface.id(), panel_id.clone());

        Ok(WaylandPanelHandle {
            panel_id,
            surface,
            panel,
            compositor: compositor.clone(),
            qh: self.qh.clone(),
            destroyed: false,
        })
    }

    /// Requests the compositor to activate workspace `workspace_id`.
    pub fn switch_workspace(&self, workspace_id: u32) {
        if let Some(manager) = &self.manager {
            manager.switch_workspace(workspace_id);
        }
    }

    /// Requests the compositor to cycle the active workspace's layout plugin.
    pub fn cycle_layout(&self) {
        if let Some(manager) = &self.manager {
            manager.cycle_layout();
        }
    }

    /// Requests the compositor to activate `layout_id` on the current workspace.
    pub fn set_layout(&self, layout_id: &str) {
        if let Some(manager) = &self.manager {
            manager.set_layout(layout_id.to_owned());
        }
    }

    /// Requests the compositor to focus window `window_id`.
    pub fn focus_window(&self, window_id: u64) {
        if let Some(manager) = &self.manager {
            let (lo, hi) = pack_u64(window_id);
            manager.focus_window(lo, hi);
        }
    }

    /// Requests the compositor to close window `window_id`.
    pub fn close_window(&self, window_id: u64) {
        if let Some(manager) = &self.manager {
            let (lo, hi) = pack_u64(window_id);
            manager.close_window(lo, hi);
        }
    }

    /// Requests the compositor to toggle floating mode on window `window_id`.
    pub fn toggle_float(&self, window_id: u64) {
        if let Some(manager) = &self.manager {
            let (lo, hi) = pack_u64(window_id);
            manager.toggle_float(lo, hi);
        }
    }

    /// Requests the compositor to reload theme files and broadcast updated tokens.
    pub fn reload_theme(&self) {
        if let Some(manager) = &self.manager {
            manager.reload_theme();
        }
    }

    /// Sends a `shell_reply` (or `shell_reply_fd` via `memfd` when the payload exceeds Wayland's
    /// inline wire message limit) completing a relayed `shell_command` event.
    pub fn shell_reply(&self, seq: u32, ok: bool, json_payload: &str) {
        let Some(manager) = &self.manager else {
            return;
        };
        let bytes = json_payload.as_bytes();
        if bytes.len() <= MAX_INLINE_SHELL_REPLY_BYTES {
            manager.shell_reply(seq, u32::from(ok), json_payload.to_owned());
            return;
        }
        match write_shell_reply_memfd(bytes) {
            Ok((file, byte_size)) => {
                manager.shell_reply_fd(seq, u32::from(ok), file.as_fd(), byte_size);
            }
            Err(err) => {
                tracing::warn!(
                    seq,
                    bytes = bytes.len(),
                    error = %err,
                    "failed to allocate memfd for large shell_reply; sending error reply"
                );
                let fallback = serde_json::json!({
                    "error": format!("failed to send large shell_reply ({} bytes): {err}", bytes.len())
                })
                .to_string();
                manager.shell_reply(seq, 0, fallback);
            }
        }
    }

    /// Sends a `capture_request(action, args_json)` to the compositor.
    pub fn capture_request(&self, action: &str, args_json: &str) {
        if let Some(manager) = &self.manager {
            manager.capture_request(action.to_owned(), args_json.to_owned());
        }
    }

    /// Requests the compositor to terminate the user desktop session cleanly via
    /// `kylver_shell_manager_v1.quit_session` (protocol v2).
    ///
    /// Returns `true` when the request was queued on a bound v2+ manager, or `false` (after
    /// logging a warning) when the manager is unbound or negotiated at protocol v1.
    #[must_use]
    pub fn quit_session(&self) -> bool {
        match &self.manager {
            Some(manager) if manager.version() >= 2 && self.manager_version >= 2 => {
                manager.quit_session();
                true
            }
            Some(manager) => {
                tracing::warn!(
                    version = manager.version(),
                    "kylver_shell_manager_v1 bound below v2; cannot send quit_session"
                );
                false
            }
            None => {
                tracing::warn!("kylver_shell_manager_v1 is not bound; cannot send quit_session");
                false
            }
        }
    }

    /// Requests the compositor to update native Night Light settings via
    /// `kylver_shell_manager_v1.set_night_light` (protocol v3).
    ///
    /// Returns `true` when the request was queued on a bound v3+ manager, or `false` (after
    /// logging a warning) when the manager is unbound or negotiated below v3.
    #[must_use]
    pub fn set_night_light(&self, enabled: bool, temperature_k: u32, mode: &str) -> bool {
        match &self.manager {
            Some(manager) if manager.version() >= 3 && self.manager_version >= 3 => {
                manager.set_night_light(u32::from(enabled), temperature_k, mode.to_owned());
                true
            }
            Some(manager) => {
                tracing::warn!(
                    version = manager.version(),
                    "kylver_shell_manager_v1 bound below v3; cannot send set_night_light"
                );
                false
            }
            None => {
                tracing::warn!("kylver_shell_manager_v1 is not bound; cannot send set_night_light");
                false
            }
        }
    }

    /// Requests the compositor to update display output DPMS power state via
    /// `kylver_shell_manager_v1.set_dpms` (protocol v4).
    ///
    /// Returns `true` when the request was queued on a bound v4+ manager, or `false` (after
    /// logging a warning) when the manager is unbound or negotiated below v4.
    #[must_use]
    pub fn set_dpms(&self, mode: DpmsMode, output_name: Option<&str>) -> bool {
        match &self.manager {
            Some(manager) if manager.version() >= 4 && self.manager_version >= 4 => {
                manager.set_dpms(mode.to_protocol(), output_name.unwrap_or("").to_owned());
                true
            }
            Some(manager) => {
                tracing::warn!(
                    version = manager.version(),
                    "kylver_shell_manager_v1 bound below v4; cannot send set_dpms"
                );
                false
            }
            None => {
                tracing::warn!("kylver_shell_manager_v1 is not bound; cannot send set_dpms");
                false
            }
        }
    }

    /// Requests compositor-supervised session lock via `kylver_shell_manager_v1.request_lock`
    /// (protocol v4).
    ///
    /// Returns `true` when the request was queued on a bound v4+ manager, or `false` (after
    /// logging a warning) when the manager is unbound or negotiated below v4.
    #[must_use]
    pub fn request_lock(&self) -> bool {
        match &self.manager {
            Some(manager) if manager.version() >= 4 && self.manager_version >= 4 => {
                manager.request_lock();
                true
            }
            Some(manager) => {
                tracing::warn!(
                    version = manager.version(),
                    "kylver_shell_manager_v1 bound below v4; cannot send request_lock"
                );
                false
            }
            None => {
                tracing::warn!("kylver_shell_manager_v1 is not bound; cannot send request_lock");
                false
            }
        }
    }

    /// Requests the compositor to cycle the active XKB keyboard layout group by signed `delta`
    /// (`+1` next, `-1` previous) via `kylver_shell_manager_v1.switch_keyboard_layout`
    /// (protocol v5).
    ///
    /// Returns `true` when the request was queued on a bound v5+ manager, or `false` (after
    /// logging a warning) when the manager is unbound or negotiated below v5.
    #[must_use]
    pub fn switch_keyboard_layout(&self, delta: i32) -> bool {
        match &self.manager {
            Some(manager) if manager.version() >= 5 && self.manager_version >= 5 => {
                manager.switch_keyboard_layout(delta);
                true
            }
            Some(manager) => {
                tracing::warn!(
                    version = manager.version(),
                    "kylver_shell_manager_v1 bound below v5; cannot send switch_keyboard_layout"
                );
                false
            }
            None => {
                tracing::warn!(
                    "kylver_shell_manager_v1 is not bound; cannot send switch_keyboard_layout"
                );
                false
            }
        }
    }

    /// Requests the compositor to activate zero-based XKB keyboard layout group `index` via
    /// `kylver_shell_manager_v1.set_keyboard_layout_index` (protocol v5).
    ///
    /// Returns `true` when the request was queued on a bound v5+ manager, or `false` (after
    /// logging a warning) when the manager is unbound or negotiated below v5.
    #[must_use]
    pub fn set_keyboard_layout_index(&self, index: u32) -> bool {
        match &self.manager {
            Some(manager) if manager.version() >= 5 && self.manager_version >= 5 => {
                manager.set_keyboard_layout_index(index);
                true
            }
            Some(manager) => {
                tracing::warn!(
                    version = manager.version(),
                    "kylver_shell_manager_v1 bound below v5; cannot send set_keyboard_layout_index"
                );
                false
            }
            None => {
                tracing::warn!(
                    "kylver_shell_manager_v1 is not bound; cannot send set_keyboard_layout_index"
                );
                false
            }
        }
    }

    /// Pushes a JSON-encoded `ActivitySnapshot` to the compositor via
    /// `kylver_shell_manager_v1.sync_activity_snapshot` (protocol v6).
    ///
    /// Returns `true` when the request was queued on a bound v6+ manager, or `false` when the
    /// manager is unbound, negotiated below v6, or the payload exceeds the inline Wayland wire
    /// ceiling.
    #[must_use]
    pub fn sync_activity_snapshot(&self, json_payload: &str) -> bool {
        if json_payload.len() > MAX_INLINE_SHELL_REPLY_BYTES {
            tracing::warn!(
                bytes = json_payload.len(),
                cap = MAX_INLINE_SHELL_REPLY_BYTES,
                "activity_snapshot payload exceeds inline wire cap; dropping update"
            );
            return false;
        }
        match &self.manager {
            Some(manager) if manager.version() >= 6 && self.manager_version >= 6 => {
                manager.sync_activity_snapshot(json_payload.to_owned());
                true
            }
            Some(manager) => {
                tracing::debug!(
                    version = manager.version(),
                    "kylver_shell_manager_v1 bound below v6; cannot send sync_activity_snapshot"
                );
                false
            }
            None => {
                tracing::debug!(
                    "kylver_shell_manager_v1 is not bound; cannot send sync_activity_snapshot"
                );
                false
            }
        }
    }

    /// Pushes the Start Menu application catalog via `kylver_shell_manager_v1.sync_app_catalog_fd`
    /// (protocol v6).
    ///
    /// Returns `true` when the request was queued on a bound v6+ manager, or `false` when the
    /// manager is unbound or negotiated below v6.
    #[must_use]
    pub fn sync_app_catalog_fd(&self, memfd: BorrowedFd<'_>, byte_size: u32) -> bool {
        match &self.manager {
            Some(manager) if manager.version() >= 6 && self.manager_version >= 6 => {
                manager.sync_app_catalog_fd(memfd, byte_size);
                true
            }
            Some(manager) => {
                tracing::debug!(
                    version = manager.version(),
                    "kylver_shell_manager_v1 bound below v6; cannot send sync_app_catalog_fd"
                );
                false
            }
            None => {
                tracing::debug!(
                    "kylver_shell_manager_v1 is not bound; cannot send sync_app_catalog_fd"
                );
                false
            }
        }
    }

    /// Returns `true` when both `ext_idle_notifier_v1` and `wl_seat` are bound and ready to arm
    /// idle timeout notifications.
    #[must_use]
    pub fn has_idle_notifier(&self) -> bool {
        self.idle_notifier.is_some() && self.seat.is_some()
    }

    /// Registers (or re-arms) an `ext-idle-notify-v1` idle timeout for `kind` at `timeout_ms`,
    /// destroying any previous notification object for `kind` cleanly first.
    ///
    /// Passing `timeout_ms == 0` clears any existing notification for `kind` and returns `false`.
    /// Returns `true` when a new `ext_idle_notification_v1` object was created.
    pub fn register_idle_timeout(&mut self, kind: IdleNotificationKind, timeout_ms: u32) -> bool {
        self.clear_idle_timeout(kind);
        if timeout_ms == 0 {
            return false;
        }
        let (Some(notifier), Some(seat)) = (self.idle_notifier.as_ref(), self.seat.as_ref()) else {
            return false;
        };
        let generation = self.next_idle_generation;
        self.next_idle_generation = self.next_idle_generation.wrapping_add(1).max(1);
        let notification =
            notifier.get_idle_notification(timeout_ms, seat, &self.qh, (kind, generation));
        self.idle_notifications
            .insert(kind, (generation, notification));
        true
    }

    /// Destroys and removes any active `ext_idle_notification_v1` object for `kind`.
    pub fn clear_idle_timeout(&mut self, kind: IdleNotificationKind) {
        if let Some((_, old)) = self.idle_notifications.remove(&kind) {
            old.destroy();
        }
    }

    /// Destroys and clears all active `ext_idle_notification_v1` notification objects.
    pub fn clear_all_idle_timeouts(&mut self) {
        for (_, (_, old)) in self.idle_notifications.drain() {
            old.destroy();
        }
    }

    /// Returns `true` when `zwp_text_input_v3` has been created for the active `wl_seat`.
    #[must_use]
    pub const fn has_text_input(&self) -> bool {
        self.text_input.is_some()
    }

    /// Returns `true` when `wl_touch` is currently bound on the active `wl_seat`.
    #[must_use]
    pub const fn has_touch(&self) -> bool {
        self.touch.is_some()
    }

    /// Synchronizes `zwp_text_input_v3` enabled status, password/sensitive content hints, and
    /// surface-local caret rectangle for the currently entered surface.
    ///
    /// Returns `true` when protocol requests (ending in `commit`) were sent, or `false` when
    /// `zwp_text_input_v3` is unbound, no surface holds IME focus, or state is unchanged since
    /// the last commit.
    pub fn sync_text_input(
        &mut self,
        enabled: bool,
        secure: bool,
        cursor_rect: Option<[i32; 4]>,
    ) -> bool {
        let Some(proxy) = self.text_input.as_ref() else {
            return false;
        };
        let requests = self.text_input_state.plan_sync(PanelImeState {
            enabled,
            secure,
            cursor_rect,
        });
        if requests.is_empty() {
            return false;
        }
        apply_text_input_requests(proxy, &requests);
        true
    }

    fn ensure_text_input(&mut self, qh: &QueueHandle<Self>) {
        if self.text_input.is_none()
            && let (Some(manager), Some(seat)) = (&self.text_input_manager, &self.seat)
        {
            self.text_input = Some(manager.get_text_input(seat, qh, ()));
        }
    }
}

/// Connected `kylver_shell_v1` Wayland client ready to be inserted into a `calloop` event loop.
pub struct WaylandShellClient {
    connection: Connection,
    event_queue: EventQueue<WaylandShellState>,
    state: WaylandShellState,
}

impl WaylandShellClient {
    /// Connects to the compositor automatically via `WAYLAND_SOCKET` (trusted FD passed by
    /// `kylver`) or `WAYLAND_DISPLAY`, discovers initial globals, and roundtrips once to populate
    /// outputs and seat capabilities.
    ///
    /// # Errors
    /// Returns [`WaylandClientError`] if connecting, roundtripping, or binding required globals
    /// fails.
    pub fn connect_to_env() -> Result<Self, WaylandClientError> {
        let connection = Connection::connect_to_env()?;
        // `kylver` clears `FD_CLOEXEC` on the pre-authenticated `WAYLAND_SOCKET` descriptor so
        // `kylver-shell` can inherit it across `exec`. Restore `FD_CLOEXEC` immediately after
        // connecting so children spawned by `kylver-shell` (apps, `kylver-settings`, etc.) can
        // never inherit and clobber `kylver-shell`'s own Wayland socket FD.
        let _ = fcntl_setfd(connection.as_fd(), FdFlags::CLOEXEC);
        Self::from_connection(connection)
    }

    /// Wraps an already-connected Wayland [`Connection`] (useful for socketpair integration tests),
    /// binds globals, and performs the initial roundtrip handshake.
    ///
    /// # Errors
    /// Returns [`WaylandClientError`] if roundtripping or binding required globals fails.
    pub fn from_connection(connection: Connection) -> Result<Self, WaylandClientError> {
        let mut event_queue: EventQueue<WaylandShellState> = connection.new_event_queue();
        let qh = event_queue.handle();
        let mut state = WaylandShellState::new(qh.clone());

        let display = connection.display();
        let _registry = display.get_registry(&qh, ());

        // Roundtrip 1 discovers registry globals (`wl_compositor`, `wl_seat`, `wl_output`,
        // `kylver_shell_manager_v1`, `ext_idle_notifier_v1`); roundtrip 2 receives initial output
        // modes/names and seat capabilities.
        event_queue.roundtrip(&mut state)?;
        event_queue.roundtrip(&mut state)?;
        state.require_globals()?;

        Ok(Self {
            connection,
            event_queue,
            state,
        })
    }

    /// Registers (or re-arms) an `ext-idle-notify-v1` idle timeout for `kind` at `timeout_ms`.
    pub fn register_idle_timeout(&mut self, kind: IdleNotificationKind, timeout_ms: u32) -> bool {
        self.state.register_idle_timeout(kind, timeout_ms)
    }

    /// Destroys and clears any active `ext-idle-notify-v1` notification for `kind`.
    pub fn clear_idle_timeout(&mut self, kind: IdleNotificationKind) {
        self.state.clear_idle_timeout(kind);
    }

    /// Requests display output DPMS power state via `kylver_shell_manager_v1.set_dpms` (v4).
    #[must_use]
    pub fn set_dpms(&self, mode: DpmsMode, output_name: Option<&str>) -> bool {
        self.state.set_dpms(mode, output_name)
    }

    /// Requests compositor-supervised session lock via `kylver_shell_manager_v1.request_lock` (v4).
    #[must_use]
    pub fn request_lock(&self) -> bool {
        self.state.request_lock()
    }

    /// Cycles the active XKB keyboard layout by signed `delta` via
    /// `kylver_shell_manager_v1.switch_keyboard_layout` (v5).
    #[must_use]
    pub fn switch_keyboard_layout(&self, delta: i32) -> bool {
        self.state.switch_keyboard_layout(delta)
    }

    /// Activates a zero-based XKB keyboard layout group via
    /// `kylver_shell_manager_v1.set_keyboard_layout_index` (v5).
    #[must_use]
    pub fn set_keyboard_layout_index(&self, index: u32) -> bool {
        self.state.set_keyboard_layout_index(index)
    }

    /// Pushes a JSON-encoded `ActivitySnapshot` via
    /// `kylver_shell_manager_v1.sync_activity_snapshot` (v6).
    #[must_use]
    pub fn sync_activity_snapshot(&self, json_payload: &str) -> bool {
        self.state.sync_activity_snapshot(json_payload)
    }

    /// Pushes the Start Menu application catalog via
    /// `kylver_shell_manager_v1.sync_app_catalog_fd` (v6).
    #[must_use]
    pub fn sync_app_catalog_fd(&self, memfd: BorrowedFd<'_>, byte_size: u32) -> bool {
        self.state.sync_app_catalog_fd(memfd, byte_size)
    }

    /// Splits this client into its `(Connection, EventQueue, WaylandShellState)` components so
    /// [`calloop_wayland_source::WaylandSource`] can be inserted into a `calloop::EventLoop`.
    #[must_use]
    pub fn into_parts(self) -> (Connection, EventQueue<WaylandShellState>, WaylandShellState) {
        (self.connection, self.event_queue, self.state)
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for WaylandShellState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_compositor" if state.compositor.is_none() => {
                    let comp = registry.bind::<wl_compositor::WlCompositor, _, _>(
                        name,
                        version.min(6),
                        qh,
                        (),
                    );
                    state.compositor = Some(comp);
                }
                "wl_seat" if state.seat.is_none() => {
                    let seat = registry.bind::<wl_seat::WlSeat, _, _>(name, version.min(9), qh, ());
                    state.seat = Some(seat);
                    state.ensure_text_input(qh);
                }
                "wl_output" => {
                    let output =
                        registry.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, name);
                    state.outputs.insert(name, OutputRecord::new(output, name));
                }
                "kylver_shell_manager_v1" if state.manager.is_none() => {
                    let bound_version = version.min(6);
                    let manager =
                        registry.bind::<KylverShellManagerV1, _, _>(name, bound_version, qh, ());
                    state.manager_version = manager.version();
                    state.manager = Some(manager);
                }
                "ext_idle_notifier_v1" if state.idle_notifier.is_none() => {
                    let notifier =
                        registry.bind::<ExtIdleNotifierV1, _, _>(name, version.min(2), qh, ());
                    state.idle_notifier = Some(notifier);
                    state.idle_notifier_global = Some(name);
                }
                "zwp_text_input_manager_v3" if state.text_input_manager.is_none() => {
                    // Bind v1 so `zwp_text_input_v3.commit` applies cursor rectangles immediately
                    // without requiring a separate `wl_surface.commit` (shell panels commit via
                    // `kylver_shell_panel_v1.commit_frame`).
                    let manager =
                        registry.bind::<ZwpTextInputManagerV3, _, _>(name, version.min(1), qh, ());
                    state.text_input_manager = Some(manager);
                    state.text_input_manager_global = Some(name);
                    state.ensure_text_input(qh);
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                if state.idle_notifier_global == Some(name) {
                    state.idle_notifier_global = None;
                    state.clear_all_idle_timeouts();
                    if let Some(notifier) = state.idle_notifier.take() {
                        notifier.destroy();
                    }
                }
                if state.text_input_manager_global == Some(name) {
                    state.text_input_manager_global = None;
                    if let Some(text_input) = state.text_input.take() {
                        text_input.destroy();
                    }
                    if let Some(manager) = state.text_input_manager.take() {
                        manager.destroy();
                    }
                    if let Some(leave_event) = state.text_input_state.on_global_removed() {
                        state.events.push_back(leave_event.into());
                    }
                }
                if let Some(removed) = state.outputs.remove(&name) {
                    let connector_name = removed
                        .connector_name
                        .unwrap_or_else(|| format!("wl-output-{name}"));
                    if removed.proxy.version() >= 3 {
                        removed.proxy.release();
                    }
                    state.events.push_back(WaylandEvent::OutputChanged(
                        OutputChangeEvent::Removed {
                            global_name: name,
                            connector_name,
                        },
                    ));
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_compositor::WlCompositor, ()> for WaylandShellState {
    fn event(
        _state: &mut Self,
        _proxy: &wl_compositor::WlCompositor,
        _event: wl_compositor::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for WaylandShellState {
    fn event(
        _state: &mut Self,
        _proxy: &wl_surface::WlSurface,
        _event: wl_surface::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_region::WlRegion, ()> for WaylandShellState {
    fn event(
        _state: &mut Self,
        _proxy: &wl_region::WlRegion,
        _event: wl_region::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for WaylandShellState {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Pointer) {
                if state.pointer.is_none() {
                    state.pointer = Some(seat.get_pointer(qh, ()));
                }
            } else if let Some(pointer) = state.pointer.take() {
                if pointer.version() >= 3 {
                    pointer.release();
                }
                if let Some(surface_id) = state.pointer_focus.take() {
                    state
                        .events
                        .push_back(WaylandEvent::PointerLeave { surface_id });
                }
            }

            if caps.contains(wl_seat::Capability::Keyboard) {
                if state.keyboard.is_none() {
                    state.keyboard = Some(seat.get_keyboard(qh, ()));
                }
            } else if let Some(keyboard) = state.keyboard.take() {
                if keyboard.version() >= 3 {
                    keyboard.release();
                }
                if let Some(surface_id) = state.keyboard_focus.take() {
                    state
                        .events
                        .push_back(WaylandEvent::KeyboardLeave { surface_id });
                }
            }

            if caps.contains(wl_seat::Capability::Touch) {
                if state.touch.is_none() {
                    state.touch = Some(seat.get_touch(qh, ()));
                }
            } else if let Some(touch) = state.touch.take() {
                if touch.version() >= 3 {
                    touch.release();
                }
                for cancelled in state.touch_tracker.on_cancel() {
                    state.events.push_back(cancelled.into());
                }
            }
        }
    }
}

impl Dispatch<wl_touch::WlTouch, ()> for WaylandShellState {
    fn event(
        state: &mut Self,
        _touch: &wl_touch::WlTouch,
        event: wl_touch::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_touch::Event::Down {
                time,
                surface,
                id,
                x,
                y,
                ..
            } => {
                let ev = state
                    .touch_tracker
                    .on_down(surface.id(), id, x as f32, y as f32, time);
                state.events.push_back(ev.into());
            }
            wl_touch::Event::Motion { time, id, x, y } => {
                if let Some(ev) = state.touch_tracker.on_motion(id, x as f32, y as f32, time) {
                    state.events.push_back(ev.into());
                }
            }
            wl_touch::Event::Up { time, id, .. } => {
                if let Some(ev) = state.touch_tracker.on_up(id, time) {
                    state.events.push_back(ev.into());
                }
            }
            wl_touch::Event::Cancel => {
                for ev in state.touch_tracker.on_cancel() {
                    state.events.push_back(ev.into());
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpTextInputManagerV3, ()> for WaylandShellState {
    fn event(
        _state: &mut Self,
        _proxy: &ZwpTextInputManagerV3,
        _event: zwp_text_input_manager_v3::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpTextInputV3, ()> for WaylandShellState {
    fn event(
        state: &mut Self,
        _proxy: &ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwp_text_input_v3::Event::Enter { surface } => {
                let ev = state.text_input_state.on_enter(surface.id());
                state.events.push_back(ev.into());
            }
            zwp_text_input_v3::Event::Leave { surface } => {
                let ev = state.text_input_state.on_leave(surface.id());
                state.events.push_back(ev.into());
            }
            zwp_text_input_v3::Event::PreeditString {
                text,
                cursor_begin,
                cursor_end,
            } => {
                state
                    .text_input_state
                    .on_preedit_string(text, cursor_begin, cursor_end);
            }
            zwp_text_input_v3::Event::CommitString { text } => {
                state.text_input_state.on_commit_string(text);
            }
            zwp_text_input_v3::Event::DeleteSurroundingText {
                before_length,
                after_length,
            } => {
                state
                    .text_input_state
                    .on_delete_surrounding_text(before_length, after_length);
            }
            zwp_text_input_v3::Event::Done { serial } => {
                for ev in state.text_input_state.on_done(serial) {
                    state.events.push_back(ev.into());
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for WaylandShellState {
    fn event(
        state: &mut Self,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                surface,
                surface_x,
                surface_y,
                ..
            } => {
                let surface_id = surface.id();
                let x = surface_x as f32;
                let y = surface_y as f32;
                state.pointer_focus = Some(surface_id.clone());
                state.pointer_pos = (x, y);
                state
                    .events
                    .push_back(WaylandEvent::PointerMove { surface_id, x, y });
            }
            wl_pointer::Event::Leave { surface, .. } => {
                let surface_id = surface.id();
                if state.pointer_focus.as_ref() == Some(&surface_id) {
                    state.pointer_focus = None;
                }
                state.has_pending_axis = false;
                state.pending_axis_dx = 0.0;
                state.pending_axis_dy = 0.0;
                state
                    .events
                    .push_back(WaylandEvent::PointerLeave { surface_id });
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                let x = surface_x as f32;
                let y = surface_y as f32;
                state.pointer_pos = (x, y);
                if let Some(surface_id) = state.pointer_focus.clone() {
                    state
                        .events
                        .push_back(WaylandEvent::PointerMove { surface_id, x, y });
                }
            }
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(btn_state),
                ..
            } => {
                if let Some(surface_id) = state.pointer_focus.clone() {
                    let (x, y) = state.pointer_pos;
                    let pressed = btn_state == wl_pointer::ButtonState::Pressed;
                    let rune_button = translate_linux_button(button);
                    state.events.push_back(WaylandEvent::PointerButton {
                        surface_id,
                        x,
                        y,
                        button: rune_button,
                        pressed,
                    });
                }
            }
            wl_pointer::Event::Axis {
                axis: WEnum::Value(axis),
                value,
                ..
            } => {
                // Wayland positive VerticalScroll scrolls down (content moves up); Rune positive
                // `dy` moves content down.
                match axis {
                    wl_pointer::Axis::VerticalScroll => {
                        state.pending_axis_dy -= value as f32;
                        state.has_pending_axis = true;
                    }
                    wl_pointer::Axis::HorizontalScroll => {
                        state.pending_axis_dx -= value as f32;
                        state.has_pending_axis = true;
                    }
                    _ => {}
                }
                if pointer.version() < 5 && state.has_pending_axis {
                    let dx = state.pending_axis_dx;
                    let dy = state.pending_axis_dy;
                    state.pending_axis_dx = 0.0;
                    state.pending_axis_dy = 0.0;
                    state.has_pending_axis = false;
                    if let Some(surface_id) = state.pointer_focus.clone() {
                        let (x, y) = state.pointer_pos;
                        state.events.push_back(WaylandEvent::PointerScroll {
                            surface_id,
                            x,
                            y,
                            dx,
                            dy,
                        });
                    }
                }
            }
            wl_pointer::Event::Frame if state.has_pending_axis => {
                let dx = state.pending_axis_dx;
                let dy = state.pending_axis_dy;
                state.pending_axis_dx = 0.0;
                state.pending_axis_dy = 0.0;
                state.has_pending_axis = false;
                if let Some(surface_id) = state.pointer_focus.clone() {
                    let (x, y) = state.pointer_pos;
                    state.events.push_back(WaylandEvent::PointerScroll {
                        surface_id,
                        x,
                        y,
                        dx,
                        dy,
                    });
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for WaylandShellState {
    fn event(
        state: &mut Self,
        _keyboard: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                state.xkb.load_keymap_fd(fd, size);
            }
            wl_keyboard::Event::Enter { surface, .. } => {
                let surface_id = surface.id();
                state.keyboard_focus = Some(surface_id.clone());
                state
                    .events
                    .push_back(WaylandEvent::KeyboardEnter { surface_id });
            }
            wl_keyboard::Event::Leave { surface, .. } => {
                let surface_id = surface.id();
                if state.keyboard_focus.as_ref() == Some(&surface_id) {
                    state.keyboard_focus = None;
                }
                state
                    .events
                    .push_back(WaylandEvent::KeyboardLeave { surface_id });
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(key_state),
                ..
            } => {
                let Some(surface_id) = state.keyboard_focus.clone() else {
                    return;
                };
                let pressed = key_state == wl_keyboard::KeyState::Pressed;
                if let Some((ev, repeats)) = state.xkb.translate_key(key) {
                    state.events.push_back(WaylandEvent::KeyboardKey {
                        surface_id,
                        raw_keycode: key,
                        event: ev,
                        pressed,
                        repeats,
                    });
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                state
                    .xkb
                    .update_modifiers(mods_depressed, mods_latched, mods_locked, group);
                state.events.push_back(WaylandEvent::KeyboardModifiers {
                    surface_id: state.keyboard_focus.clone(),
                    mods: state.xkb.mods,
                    mod_state: state.xkb.mod_state,
                });
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                state.repeat_info = KeyRepeatInfo {
                    rate_hz: rate,
                    delay_ms: delay,
                };
                state
                    .events
                    .push_back(WaylandEvent::KeyboardRepeatInfo(state.repeat_info));
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_output::WlOutput, u32> for WaylandShellState {
    fn event(
        state: &mut Self,
        _output: &wl_output::WlOutput,
        event: wl_output::Event,
        global_name: &u32,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let Some(rec) = state.outputs.get_mut(global_name) else {
            return;
        };
        match event {
            wl_output::Event::Geometry {
                transform: WEnum::Value(transform),
                ..
            } => {
                rec.transform_swaps_axes = matches!(
                    transform,
                    wl_output::Transform::_90
                        | wl_output::Transform::_270
                        | wl_output::Transform::Flipped90
                        | wl_output::Transform::Flipped270
                );
            }
            wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                width,
                height,
                refresh,
            } => {
                if flags.contains(wl_output::Mode::Current) {
                    rec.physical_width = width;
                    rec.physical_height = height;
                    rec.refresh_mhz = refresh.max(0) as u32;
                }
            }
            wl_output::Event::Scale { factor } => {
                rec.scale = factor.max(1);
            }
            wl_output::Event::Name { name } => {
                if !name.is_empty() {
                    rec.connector_name = Some(name);
                }
            }
            wl_output::Event::Done => {
                let info = rec.to_output_info();
                let change = if rec.announced {
                    OutputChangeEvent::Updated(info)
                } else {
                    rec.announced = true;
                    OutputChangeEvent::Added(info)
                };
                state.events.push_back(WaylandEvent::OutputChanged(change));
            }
            _ => {}
        }
    }
}

impl Dispatch<KylverShellManagerV1, ()> for WaylandShellState {
    fn event(
        state: &mut Self,
        _manager: &KylverShellManagerV1,
        event: kylver_shell_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            kylver_shell_manager_v1::Event::StateSnapshot { json_payload } => {
                match serde_json::from_str::<CompositorSnapshot>(&json_payload) {
                    Ok(snapshot) => state
                        .events
                        .push_back(WaylandEvent::StateSnapshot(Box::new(snapshot))),
                    Err(err) => {
                        tracing::warn!(error = %err, "ignoring malformed state_snapshot payload");
                    }
                }
            }
            kylver_shell_manager_v1::Event::StateSnapshotFd { memfd, byte_size } => {
                match read_shell_event_memfd(memfd, byte_size, "state_snapshot_fd") {
                    Ok(json_payload) => {
                        match serde_json::from_str::<CompositorSnapshot>(&json_payload) {
                            Ok(snapshot) => state
                                .events
                                .push_back(WaylandEvent::StateSnapshot(Box::new(snapshot))),
                            Err(err) => {
                                tracing::warn!(
                                    error = %err,
                                    "ignoring malformed state_snapshot_fd payload"
                                );
                            }
                        }
                    }
                    Err(err) => {
                        tracing::warn!(
                            byte_size,
                            error = %err,
                            "ignoring unreadable state_snapshot_fd memfd"
                        );
                    }
                }
            }
            kylver_shell_manager_v1::Event::ThemeChanged { toml_payload } => {
                state
                    .events
                    .push_back(WaylandEvent::ThemeChanged(toml_payload));
            }
            kylver_shell_manager_v1::Event::ThemeChangedFd { memfd, byte_size } => {
                match read_shell_event_memfd(memfd, byte_size, "theme_changed_fd") {
                    Ok(toml_payload) => {
                        state
                            .events
                            .push_back(WaylandEvent::ThemeChanged(toml_payload));
                    }
                    Err(err) => {
                        tracing::warn!(
                            byte_size,
                            error = %err,
                            "ignoring unreadable theme_changed_fd memfd"
                        );
                    }
                }
            }
            kylver_shell_manager_v1::Event::LauncherCommand { action, route } => {
                state.events.push_back(WaylandEvent::LauncherCommand {
                    action,
                    route: (!route.trim().is_empty()).then_some(route),
                });
            }
            kylver_shell_manager_v1::Event::BarCommand { action } => {
                state.events.push_back(WaylandEvent::BarCommand { action });
            }
            kylver_shell_manager_v1::Event::ShellCommand {
                seq,
                target,
                action,
                args_json,
            } => {
                state.events.push_back(WaylandEvent::ShellCommand {
                    seq,
                    target,
                    action,
                    args_json,
                });
            }
            kylver_shell_manager_v1::Event::GpuReset => {
                state.events.push_back(WaylandEvent::GpuReset);
            }
            kylver_shell_manager_v1::Event::CaptureCommand { action, args_json } => {
                state
                    .events
                    .push_back(WaylandEvent::CaptureCommand { action, args_json });
            }
            kylver_shell_manager_v1::Event::CaptureEvent { event_json } => {
                match serde_json::from_str::<CaptureEventPayload>(&event_json) {
                    Ok(ev) => state.events.push_back(WaylandEvent::CaptureEvent(ev)),
                    Err(err) => {
                        tracing::warn!(error = %err, "ignoring malformed capture_event payload");
                    }
                }
            }
            kylver_shell_manager_v1::Event::DpmsChanged {
                output_name,
                powered,
            } => {
                state.events.push_back(WaylandEvent::DpmsChanged {
                    output_name,
                    powered: powered != 0,
                });
            }
            kylver_shell_manager_v1::Event::LockStateChanged { locked, secure } => {
                state.events.push_back(WaylandEvent::LockStateChanged {
                    locked: locked != 0,
                    secure: secure != 0,
                });
            }
            kylver_shell_manager_v1::Event::LaunchDesktopApp {
                desktop_id,
                target_workspace,
            } => {
                state.events.push_back(WaylandEvent::LaunchDesktopApp {
                    desktop_id,
                    target_workspace,
                });
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtIdleNotifierV1, ()> for WaylandShellState {
    fn event(
        _state: &mut Self,
        _proxy: &ExtIdleNotifierV1,
        _event: ext_idle_notifier_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtIdleNotificationV1, (IdleNotificationKind, u64)> for WaylandShellState {
    fn event(
        state: &mut Self,
        _proxy: &ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        data: &(IdleNotificationKind, u64),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let (kind, generation) = *data;
        let is_current = state
            .idle_notifications
            .get(&kind)
            .is_some_and(|(active_gen, _)| *active_gen == generation);
        if !is_current {
            return;
        }
        match event {
            ext_idle_notification_v1::Event::Idled => {
                state
                    .events
                    .push_back(WaylandEvent::IdleChanged { kind, idled: true });
            }
            ext_idle_notification_v1::Event::Resumed => {
                state
                    .events
                    .push_back(WaylandEvent::IdleChanged { kind, idled: false });
            }
            _ => {}
        }
    }
}

impl Dispatch<KylverShellPanelV1, String> for WaylandShellState {
    fn event(
        state: &mut Self,
        _panel: &KylverShellPanelV1,
        event: kylver_shell_panel_v1::Event,
        panel_id: &String,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            kylver_shell_panel_v1::Event::Configure {
                width,
                height,
                scale_120,
                output_name,
            } => {
                state.events.push_back(WaylandEvent::PanelConfigure {
                    panel_id: panel_id.clone(),
                    width,
                    height,
                    scale_120,
                    output_name,
                });
            }
            kylver_shell_panel_v1::Event::FrameDone {
                slot_idx,
                frame_seq,
            } => {
                state.events.push_back(WaylandEvent::PanelFrameDone {
                    panel_id: panel_id.clone(),
                    slot_idx,
                    frame_seq,
                });
            }
            kylver_shell_panel_v1::Event::Closed => {
                state.events.push_back(WaylandEvent::PanelClosed {
                    panel_id: panel_id.clone(),
                });
            }
            _ => {}
        }
    }
}

/// Translates a Linux `input-event-codes.h` button number into a Rune [`PointerButton`].
#[must_use]
pub const fn translate_linux_button(button: u32) -> PointerButton {
    match button {
        BTN_LEFT => PointerButton::Primary,
        BTN_RIGHT => PointerButton::Secondary,
        BTN_MIDDLE => PointerButton::Middle,
        BTN_SIDE => PointerButton::Back,
        BTN_EXTRA => PointerButton::Forward,
        other => PointerButton::Other(other as u16),
    }
}

/// Translates an XKB `(keysym, utf8, mods)` triple into a Rune [`KeyEvent`].
#[must_use]
pub fn translate_xkb_key(keysym: u32, utf8: &str, mods: Mods) -> Option<KeyEvent> {
    use xkb::keysyms;

    let special = match keysym {
        keysyms::KEY_Escape => Some(Key::Escape),
        keysyms::KEY_Return | keysyms::KEY_KP_Enter => Some(Key::Enter),
        keysyms::KEY_BackSpace => Some(Key::Backspace),
        keysyms::KEY_Delete | keysyms::KEY_KP_Delete => Some(Key::Delete),
        keysyms::KEY_Tab | keysyms::KEY_ISO_Left_Tab | keysyms::KEY_KP_Tab => Some(Key::Tab),
        keysyms::KEY_Left | keysyms::KEY_KP_Left => Some(Key::Left),
        keysyms::KEY_Right | keysyms::KEY_KP_Right => Some(Key::Right),
        keysyms::KEY_Up | keysyms::KEY_KP_Up => Some(Key::Up),
        keysyms::KEY_Down | keysyms::KEY_KP_Down => Some(Key::Down),
        keysyms::KEY_Home | keysyms::KEY_KP_Home => Some(Key::Home),
        keysyms::KEY_End | keysyms::KEY_KP_End => Some(Key::End),
        keysyms::KEY_Page_Up | keysyms::KEY_KP_Page_Up => Some(Key::PageUp),
        keysyms::KEY_Page_Down | keysyms::KEY_KP_Page_Down => Some(Key::PageDown),
        keysyms::KEY_Insert | keysyms::KEY_KP_Insert => Some(Key::Insert),
        keysyms::KEY_Print => Some(Key::PrintScreen),
        keysyms::KEY_Pause => Some(Key::Pause),
        keysyms::KEY_Caps_Lock => Some(Key::CapsLock),
        keysyms::KEY_Num_Lock => Some(Key::NumLock),
        keysyms::KEY_Scroll_Lock => Some(Key::ScrollLock),
        keysyms::KEY_Menu => Some(Key::ContextMenu),
        keysyms::KEY_XF86Back => Some(Key::BrowserBack),
        keysyms::KEY_XF86Forward => Some(Key::BrowserForward),
        keysyms::KEY_F1..=keysyms::KEY_F24 => {
            let n = (keysym - keysyms::KEY_F1 + 1) as u8;
            Some(Key::Function(n))
        }
        _ => None,
    };

    if let Some(key) = special {
        return Some(KeyEvent { key, mods });
    }

    // Handle Linux primary shortcut chords (Ctrl+<char>) cleanly as `Key::Command(ch)` when
    // Alt is not held (Ctrl+Alt may represent AltGr on international layouts).
    if mods.ctrl && !mods.alt {
        let codepoint = xkb::keysym_to_utf32(xkb::Keysym::new(keysym));
        if let Some(ch) = char::from_u32(codepoint)
            && !ch.is_control()
        {
            let lower = ch.to_ascii_lowercase();
            let key = if lower == ' ' {
                Key::Text(" ".to_owned())
            } else {
                Key::Command(lower)
            };
            return Some(KeyEvent { key, mods });
        }
    }

    // Printable UTF-8 text from XKB state (filtering out raw ASCII control characters).
    let filtered: String = utf8.chars().filter(|&c| !c.is_control()).collect();
    if !filtered.is_empty() {
        return Some(KeyEvent {
            key: Key::Text(filtered),
            mods,
        });
    }

    // Fall back to direct keysym-to-UTF32 conversion for modified chords like Alt+1..9 where
    // `key_get_utf8` may still produce a printable character or keysym holds ASCII.
    let codepoint = xkb::keysym_to_utf32(xkb::Keysym::new(keysym));
    if let Some(ch) = char::from_u32(codepoint)
        && !ch.is_control()
    {
        return Some(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods,
        });
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_linux_pointer_buttons() {
        assert_eq!(translate_linux_button(BTN_LEFT), PointerButton::Primary);
        assert_eq!(translate_linux_button(BTN_RIGHT), PointerButton::Secondary);
        assert_eq!(translate_linux_button(BTN_MIDDLE), PointerButton::Middle);
        assert_eq!(translate_linux_button(BTN_SIDE), PointerButton::Back);
        assert_eq!(translate_linux_button(BTN_EXTRA), PointerButton::Forward);
        assert_eq!(translate_linux_button(0x118), PointerButton::Other(0x118));
    }

    #[test]
    fn translates_xkb_navigation_text_and_command_chords() {
        let none = Mods::default();
        assert_eq!(
            translate_xkb_key(xkb::keysyms::KEY_Escape, "", none),
            Some(KeyEvent::from(Key::Escape))
        );
        assert_eq!(
            translate_xkb_key(xkb::keysyms::KEY_Return, "\r", none),
            Some(KeyEvent::from(Key::Enter))
        );
        assert_eq!(
            translate_xkb_key(xkb::keysyms::KEY_BackSpace, "\x08", none),
            Some(KeyEvent::from(Key::Backspace))
        );
        assert_eq!(
            translate_xkb_key(xkb::keysyms::KEY_F5, "", none),
            Some(KeyEvent::from(Key::Function(5)))
        );
        assert_eq!(
            translate_xkb_key(xkb::keysyms::KEY_a, "a", none),
            Some(KeyEvent::from(Key::Text("a".to_owned())))
        );

        let ctrl = Mods {
            ctrl: true,
            cmd: true,
            ..Mods::default()
        };
        assert_eq!(
            translate_xkb_key(xkb::keysyms::KEY_c, "\x03", ctrl),
            Some(KeyEvent {
                key: Key::Command('c'),
                mods: ctrl,
            })
        );

        let alt = Mods {
            alt: true,
            ..Mods::default()
        };
        assert_eq!(
            translate_xkb_key(xkb::keysyms::KEY_3, "", alt),
            Some(KeyEvent {
                key: Key::Text("3".to_owned()),
                mods: alt,
            })
        );
    }

    #[test]
    fn xkb_keymap_loader_uses_pread_without_mutating_shared_file_offset() {
        use std::io::{Seek, SeekFrom, Write};

        let mut tmp = tempfile::tempfile().expect("create tempfile");
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap =
            xkb::Keymap::new_from_names(&ctx, "", "", "us", "", None, xkb::KEYMAP_COMPILE_NO_FLAGS)
                .expect("compile default us keymap");
        let mut raw = keymap
            .get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
            .into_bytes();
        raw.push(0); // NUL terminator as sent by wl_keyboard.keymap

        tmp.write_all(&raw).expect("write keymap");
        // Advance the shared open file description offset to a non-zero sentinel position (as
        // Smithay's keymap memfd may be left at EOF after writing).
        let sentinel_offset = 17_u64.min(raw.len() as u64);
        tmp.seek(SeekFrom::Start(sentinel_offset))
            .expect("seek to sentinel");

        let dup_fd = OwnedFd::from(tmp.try_clone().expect("dup fd"));
        let mut xkb_state = XkbState::new();
        xkb_state.load_keymap_fd(dup_fd, raw.len() as u32);

        assert!(
            xkb_state.keymap.is_some() && xkb_state.state.is_some(),
            "keymap must compile even when shared file offset is non-zero"
        );
        assert_eq!(
            tmp.stream_position().expect("read offset"),
            sentinel_offset,
            "pread must not mutate the compositor's shared open file description offset"
        );
    }

    #[test]
    fn quit_session_returns_false_when_manager_is_unbound() {
        use std::os::unix::net::UnixStream;

        let (client_sock, _server_sock) = UnixStream::pair().expect("socketpair");
        let conn = Connection::from_socket(client_sock).expect("wayland connection");
        let queue: EventQueue<WaylandShellState> = conn.new_event_queue();
        let state = WaylandShellState::new(queue.handle());

        assert_eq!(state.manager_version(), 0);
        assert!(
            !state.quit_session(),
            "quit_session must return false when kylver_shell_manager_v1 is unbound"
        );
        assert!(
            !state.set_night_light(true, 4000, "manual"),
            "set_night_light must return false when kylver_shell_manager_v1 is unbound"
        );
        assert!(
            !state.set_dpms(DpmsMode::Off, None),
            "set_dpms must return false when kylver_shell_manager_v1 is unbound"
        );
        assert!(
            !state.request_lock(),
            "request_lock must return false when kylver_shell_manager_v1 is unbound"
        );
        assert!(
            !state.switch_keyboard_layout(1),
            "switch_keyboard_layout must return false when kylver_shell_manager_v1 is unbound"
        );
        assert!(
            !state.set_keyboard_layout_index(0),
            "set_keyboard_layout_index must return false when kylver_shell_manager_v1 is unbound"
        );
        assert!(
            !state.sync_activity_snapshot("{}"),
            "sync_activity_snapshot must return false when kylver_shell_manager_v1 is unbound"
        );
    }

    #[test]
    fn registry_dispatch_negotiates_shell_manager_version_and_gates_quit_session() {
        use std::os::unix::net::UnixStream;

        for (
            advertised_version,
            expected_bound,
            expected_quit_session,
            expected_night_light,
            expected_v4,
            expected_v5,
            expected_v6,
        ) in [
            (1_u32, 1_u32, false, false, false, false, false),
            (2, 2, true, false, false, false, false),
            (3, 3, true, true, false, false, false),
            (4, 4, true, true, true, false, false),
            (5, 5, true, true, true, true, false),
            (6, 6, true, true, true, true, true),
            (7, 6, true, true, true, true, true),
        ] {
            let (client_sock, _server_sock) = UnixStream::pair().expect("socketpair");
            let conn = Connection::from_socket(client_sock).expect("wayland connection");
            let queue: EventQueue<WaylandShellState> = conn.new_event_queue();
            let qh = queue.handle();
            let mut state = WaylandShellState::new(qh.clone());
            let registry = conn.display().get_registry(&qh, ());

            <WaylandShellState as Dispatch<wl_registry::WlRegistry, ()>>::event(
                &mut state,
                &registry,
                wl_registry::Event::Global {
                    name: 1,
                    interface: "kylver_shell_manager_v1".to_owned(),
                    version: advertised_version,
                },
                &(),
                &conn,
                &qh,
            );

            assert_eq!(
                state.manager_version(),
                expected_bound,
                "advertised version {advertised_version} should negotiate manager_version={expected_bound}"
            );
            assert_eq!(
                state.quit_session(),
                expected_quit_session,
                "advertised version {advertised_version} should return quit_session={expected_quit_session}"
            );
            assert_eq!(
                state.set_night_light(true, 3800, "manual"),
                expected_night_light,
                "advertised version {advertised_version} should return set_night_light={expected_night_light}"
            );
            assert_eq!(
                state.set_dpms(DpmsMode::Off, None),
                expected_v4,
                "advertised version {advertised_version} should return set_dpms={expected_v4}"
            );
            assert_eq!(
                state.request_lock(),
                expected_v4,
                "advertised version {advertised_version} should return request_lock={expected_v4}"
            );
            assert_eq!(
                state.switch_keyboard_layout(1),
                expected_v5,
                "advertised version {advertised_version} should return switch_keyboard_layout={expected_v5}"
            );
            assert_eq!(
                state.set_keyboard_layout_index(1),
                expected_v5,
                "advertised version {advertised_version} should return set_keyboard_layout_index={expected_v5}"
            );
            assert_eq!(
                state.sync_activity_snapshot("{}"),
                expected_v6,
                "advertised version {advertised_version} should return sync_activity_snapshot={expected_v6}"
            );
        }
    }

    #[test]
    fn ext_idle_notifier_binds_rearms_and_filters_stale_generation_events() {
        use std::os::unix::net::UnixStream;

        let (client_sock, _server_sock) = UnixStream::pair().expect("socketpair");
        let conn = Connection::from_socket(client_sock).expect("wayland connection");
        let queue: EventQueue<WaylandShellState> = conn.new_event_queue();
        let qh = queue.handle();
        let mut state = WaylandShellState::new(qh.clone());
        let registry = conn.display().get_registry(&qh, ());

        // Before seat + ext_idle_notifier_v1 are bound, registration returns false.
        assert!(!state.has_idle_notifier());
        assert!(!state.register_idle_timeout(IdleNotificationKind::Dim, 10_000));

        // Bind wl_seat and ext_idle_notifier_v1 (v3 advertised clamps to v2).
        <WaylandShellState as Dispatch<wl_registry::WlRegistry, ()>>::event(
            &mut state,
            &registry,
            wl_registry::Event::Global {
                name: 10,
                interface: "wl_seat".to_owned(),
                version: 7,
            },
            &(),
            &conn,
            &qh,
        );
        <WaylandShellState as Dispatch<wl_registry::WlRegistry, ()>>::event(
            &mut state,
            &registry,
            wl_registry::Event::Global {
                name: 11,
                interface: "ext_idle_notifier_v1".to_owned(),
                version: 3,
            },
            &(),
            &conn,
            &qh,
        );
        assert!(state.has_idle_notifier());
        assert!(state.register_idle_timeout(IdleNotificationKind::Dim, 60_000));
        let first_gen = state.idle_notifications[&IdleNotificationKind::Dim].0;

        // Re-arming advances generation; stale events from `first_gen` must be ignored.
        assert!(state.register_idle_timeout(IdleNotificationKind::Dim, 120_000));
        let (second_gen, proxy) = state.idle_notifications[&IdleNotificationKind::Dim].clone();
        assert!(second_gen > first_gen);

        <WaylandShellState as Dispatch<ExtIdleNotificationV1, (IdleNotificationKind, u64)>>::event(
            &mut state,
            &proxy,
            ext_idle_notification_v1::Event::Idled,
            &(IdleNotificationKind::Dim, first_gen),
            &conn,
            &qh,
        );
        assert!(
            state.drain_events().is_empty(),
            "stale notification generation must be ignored"
        );

        <WaylandShellState as Dispatch<ExtIdleNotificationV1, (IdleNotificationKind, u64)>>::event(
            &mut state,
            &proxy,
            ext_idle_notification_v1::Event::Idled,
            &(IdleNotificationKind::Dim, second_gen),
            &conn,
            &qh,
        );
        let events = state.drain_events();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            WaylandEvent::IdleChanged {
                kind: IdleNotificationKind::Dim,
                idled: true
            }
        ));
    }

    #[test]
    fn text_input_v3_binds_regardless_of_registry_global_order_and_cleans_up_on_remove() {
        use std::os::unix::net::UnixStream;

        for manager_first in [true, false] {
            let (client_sock, _server_sock) = UnixStream::pair().expect("socketpair");
            let conn = Connection::from_socket(client_sock).expect("wayland connection");
            let queue: EventQueue<WaylandShellState> = conn.new_event_queue();
            let qh = queue.handle();
            let mut state = WaylandShellState::new(qh.clone());
            let registry = conn.display().get_registry(&qh, ());

            let globals = if manager_first {
                [
                    ("zwp_text_input_manager_v3", 20_u32, 1_u32),
                    ("wl_seat", 21, 7),
                ]
            } else {
                [("wl_seat", 21, 7), ("zwp_text_input_manager_v3", 20, 1)]
            };

            assert!(!state.has_text_input());
            for (iface, name, version) in globals {
                <WaylandShellState as Dispatch<wl_registry::WlRegistry, ()>>::event(
                    &mut state,
                    &registry,
                    wl_registry::Event::Global {
                        name,
                        interface: iface.to_owned(),
                        version,
                    },
                    &(),
                    &conn,
                    &qh,
                );
            }
            assert!(
                state.has_text_input(),
                "zwp_text_input_v3 must bind when manager_first={manager_first}"
            );

            // Enter a surface, then remove the manager global and verify synthetic leave.
            <WaylandShellState as Dispatch<wl_registry::WlRegistry, ()>>::event(
                &mut state,
                &registry,
                wl_registry::Event::Global {
                    name: 22,
                    interface: "wl_compositor".to_owned(),
                    version: 4,
                },
                &(),
                &conn,
                &qh,
            );
            let surface = state
                .compositor
                .as_ref()
                .expect("compositor")
                .create_surface(&qh, ());
            let surface_id = surface.id();
            let ti_proxy = state.text_input.clone().expect("text_input");
            <WaylandShellState as Dispatch<ZwpTextInputV3, ()>>::event(
                &mut state,
                &ti_proxy,
                zwp_text_input_v3::Event::Enter { surface },
                &(),
                &conn,
                &qh,
            );
            let _ = state.drain_events();

            <WaylandShellState as Dispatch<wl_registry::WlRegistry, ()>>::event(
                &mut state,
                &registry,
                wl_registry::Event::GlobalRemove { name: 20 },
                &(),
                &conn,
                &qh,
            );
            assert!(!state.has_text_input());
            let events = state.drain_events();
            assert_eq!(events.len(), 1);
            assert!(matches!(
                &events[0],
                WaylandEvent::ImeFocus {
                    surface_id: sid,
                    entered: false,
                } if *sid == surface_id
            ));
        }
    }

    #[test]
    fn text_input_v3_double_buffered_done_ordering_and_leave_reset() {
        use std::os::unix::net::UnixStream;

        let (client_sock, _server_sock) = UnixStream::pair().expect("socketpair");
        let conn = Connection::from_socket(client_sock).expect("wayland connection");
        let queue: EventQueue<WaylandShellState> = conn.new_event_queue();
        let qh = queue.handle();
        let mut state = WaylandShellState::new(qh.clone());
        let registry = conn.display().get_registry(&qh, ());

        for (name, interface, version) in [
            (1_u32, "wl_compositor", 5_u32),
            (2, "wl_seat", 7),
            (3, "zwp_text_input_manager_v3", 1),
        ] {
            <WaylandShellState as Dispatch<wl_registry::WlRegistry, ()>>::event(
                &mut state,
                &registry,
                wl_registry::Event::Global {
                    name,
                    interface: interface.to_owned(),
                    version,
                },
                &(),
                &conn,
                &qh,
            );
        }

        let surface = state
            .compositor
            .as_ref()
            .expect("compositor")
            .create_surface(&qh, ());
        let surface_id = surface.id();
        let ti = state.text_input.clone().expect("text_input");

        // Enter emits ImeFocus(entered: true).
        <WaylandShellState as Dispatch<ZwpTextInputV3, ()>>::event(
            &mut state,
            &ti,
            zwp_text_input_v3::Event::Enter {
                surface: surface.clone(),
            },
            &(),
            &conn,
            &qh,
        );
        let enter_events = state.drain_events();
        assert_eq!(enter_events.len(), 1);
        assert!(matches!(
            &enter_events[0],
            WaylandEvent::ImeFocus {
                surface_id: sid,
                entered: true
            } if *sid == surface_id
        ));

        // Buffer preedit, commit, and delete in arbitrary wire order — NOTHING may emit before done.
        <WaylandShellState as Dispatch<ZwpTextInputV3, ()>>::event(
            &mut state,
            &ti,
            zwp_text_input_v3::Event::PreeditString {
                text: Some("語".to_owned()),
                cursor_begin: 0,
                cursor_end: 3,
            },
            &(),
            &conn,
            &qh,
        );
        <WaylandShellState as Dispatch<ZwpTextInputV3, ()>>::event(
            &mut state,
            &ti,
            zwp_text_input_v3::Event::CommitString {
                text: Some("日本".to_owned()),
            },
            &(),
            &conn,
            &qh,
        );
        <WaylandShellState as Dispatch<ZwpTextInputV3, ()>>::event(
            &mut state,
            &ti,
            zwp_text_input_v3::Event::DeleteSurroundingText {
                before_length: 2,
                after_length: 1,
            },
            &(),
            &conn,
            &qh,
        );
        assert!(
            state.drain_events().is_empty(),
            "double-buffered IME events must not emit before done"
        );

        // Done flushes in strict protocol order: delete -> commit -> preedit.
        <WaylandShellState as Dispatch<ZwpTextInputV3, ()>>::event(
            &mut state,
            &ti,
            zwp_text_input_v3::Event::Done { serial: 0 },
            &(),
            &conn,
            &qh,
        );
        let done_events = state.drain_events();
        assert_eq!(done_events.len(), 3);
        assert!(matches!(
            &done_events[0],
            WaylandEvent::ImeDeleteSurrounding {
                surface_id: sid,
                before_length: 2,
                after_length: 1,
            } if *sid == surface_id
        ));
        assert!(matches!(
            &done_events[1],
            WaylandEvent::ImeCommit {
                surface_id: sid,
                text,
            } if *sid == surface_id && text == "日本"
        ));
        assert!(matches!(
            &done_events[2],
            WaylandEvent::ImePreedit {
                surface_id: sid,
                text: Some(t),
                cursor_begin: 0,
                cursor_end: 3,
            } if *sid == surface_id && t == "語"
        ));

        // A second empty done clears active preedit without re-emitting stale delete or commit.
        <WaylandShellState as Dispatch<ZwpTextInputV3, ()>>::event(
            &mut state,
            &ti,
            zwp_text_input_v3::Event::Done { serial: 0 },
            &(),
            &conn,
            &qh,
        );
        let clear_events = state.drain_events();
        assert_eq!(clear_events.len(), 1);
        assert!(matches!(
            &clear_events[0],
            WaylandEvent::ImePreedit {
                surface_id: sid,
                text: None,
                cursor_begin: 0,
                cursor_end: 0,
            } if *sid == surface_id
        ));

        // Buffer pending state, then Leave: pending buffers and last-sent sync must reset.
        assert!(state.sync_text_input(true, false, Some([10, 20, 2, 18])));
        <WaylandShellState as Dispatch<ZwpTextInputV3, ()>>::event(
            &mut state,
            &ti,
            zwp_text_input_v3::Event::CommitString {
                text: Some("stale".to_owned()),
            },
            &(),
            &conn,
            &qh,
        );
        <WaylandShellState as Dispatch<ZwpTextInputV3, ()>>::event(
            &mut state,
            &ti,
            zwp_text_input_v3::Event::Leave {
                surface: surface.clone(),
            },
            &(),
            &conn,
            &qh,
        );
        let leave_events = state.drain_events();
        assert_eq!(leave_events.len(), 1);
        assert!(matches!(
            &leave_events[0],
            WaylandEvent::ImeFocus {
                surface_id: sid,
                entered: false,
            } if *sid == surface_id
        ));

        // Stale done after leave emits nothing; sync while unfocused is a no-op.
        <WaylandShellState as Dispatch<ZwpTextInputV3, ()>>::event(
            &mut state,
            &ti,
            zwp_text_input_v3::Event::Done { serial: 99 },
            &(),
            &conn,
            &qh,
        );
        assert!(state.drain_events().is_empty());
        assert!(!state.sync_text_input(true, false, Some([10, 20, 2, 18])));

        // Re-entering resets last-sent so identical state re-enables cleanly.
        <WaylandShellState as Dispatch<ZwpTextInputV3, ()>>::event(
            &mut state,
            &ti,
            zwp_text_input_v3::Event::Enter { surface },
            &(),
            &conn,
            &qh,
        );
        let _ = state.drain_events();
        assert!(
            state.sync_text_input(true, false, Some([10, 20, 2, 18])),
            "re-entering surface after leave must re-enable text_input"
        );
    }

    #[test]
    fn text_input_v3_plan_sync_detects_changes_clamps_rects_and_sets_password_content_type() {
        use std::os::unix::net::UnixStream;

        let (client_sock, _server_sock) = UnixStream::pair().expect("socketpair");
        let conn = Connection::from_socket(client_sock).expect("wayland connection");
        let queue: EventQueue<WaylandShellState> = conn.new_event_queue();
        let qh = queue.handle();
        let mut shell_state = WaylandShellState::new(qh.clone());
        let registry = conn.display().get_registry(&qh, ());
        <WaylandShellState as Dispatch<wl_registry::WlRegistry, ()>>::event(
            &mut shell_state,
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
        let surface_id = shell_state
            .compositor
            .as_ref()
            .expect("compositor")
            .create_surface(&qh, ())
            .id();

        let mut ti = TextInputV3State::new();

        // Unfocused: never sends requests.
        assert!(
            ti.plan_sync(PanelImeState {
                enabled: true,
                secure: false,
                cursor_rect: Some([12, 24, 2, 18]),
            })
            .is_empty()
        );

        let _ = ti.on_enter(surface_id.clone());

        // Disabled right after enter: compositor already starts disabled, no redundant commit.
        assert!(ti.plan_sync(PanelImeState::default()).is_empty());
        assert_eq!(ti.commit_serial(), 0);

        // Enable normal field with negative cursor width/height -> clamped to 0.
        let enable_reqs = ti.plan_sync(PanelImeState {
            enabled: true,
            secure: false,
            cursor_rect: Some([100, 200, -4, -10]),
        });
        assert_eq!(
            enable_reqs,
            vec![
                TextInputRequest::Enable,
                TextInputRequest::SetContentType { secure: false },
                TextInputRequest::SetCursorRectangle {
                    x: 100,
                    y: 200,
                    width: 0,
                    height: 0,
                },
                TextInputRequest::Commit { serial: 1 },
            ]
        );
        assert_eq!(ti.commit_serial(), 1);

        // Identical state is deduplicated.
        assert!(
            ti.plan_sync(PanelImeState {
                enabled: true,
                secure: false,
                cursor_rect: Some([100, 200, 0, 0]),
            })
            .is_empty()
        );

        // Caret move in same normal field updates only cursor rectangle (NO re-enable).
        let move_reqs = ti.plan_sync(PanelImeState {
            enabled: true,
            secure: false,
            cursor_rect: Some([116, 200, 2, 18]),
        });
        assert_eq!(
            move_reqs,
            vec![
                TextInputRequest::SetCursorRectangle {
                    x: 116,
                    y: 200,
                    width: 2,
                    height: 18,
                },
                TextInputRequest::Commit { serial: 2 },
            ]
        );

        // Transitioning directly into a password field re-enables with `secure: true`
        // (`ContentHint::SensitiveData` + `ContentPurpose::Password`).
        let password_reqs = ti.plan_sync(PanelImeState {
            enabled: true,
            secure: true,
            cursor_rect: None,
        });
        assert_eq!(
            password_reqs,
            vec![
                TextInputRequest::Enable,
                TextInputRequest::SetContentType { secure: true },
                TextInputRequest::Commit { serial: 3 },
            ]
        );

        // Blurring disables cleanly once, then deduplicates.
        let disable_reqs = ti.plan_sync(PanelImeState::default());
        assert_eq!(
            disable_reqs,
            vec![
                TextInputRequest::Disable,
                TextInputRequest::Commit { serial: 4 },
            ]
        );
        assert!(ti.plan_sync(PanelImeState::default()).is_empty());

        // Mismatched done serial still applies buffered commit per spec.
        ti.on_commit_string(Some("ok".to_owned()));
        let done = ti.on_done(1);
        assert_eq!(ti.last_done_serial(), Some(1));
        assert_eq!(
            done,
            vec![TextInputEvent::Commit {
                surface_id,
                text: "ok".to_owned(),
            }]
        );
    }

    #[test]
    fn wl_touch_tracks_slots_routes_motion_up_cancel_and_capability_removal() {
        use std::os::unix::net::UnixStream;

        let (client_sock, _server_sock) = UnixStream::pair().expect("socketpair");
        let conn = Connection::from_socket(client_sock).expect("wayland connection");
        let queue: EventQueue<WaylandShellState> = conn.new_event_queue();
        let qh = queue.handle();
        let mut state = WaylandShellState::new(qh.clone());
        let registry = conn.display().get_registry(&qh, ());

        for (name, interface, version) in [(1_u32, "wl_compositor", 5_u32), (2, "wl_seat", 7)] {
            <WaylandShellState as Dispatch<wl_registry::WlRegistry, ()>>::event(
                &mut state,
                &registry,
                wl_registry::Event::Global {
                    name,
                    interface: interface.to_owned(),
                    version,
                },
                &(),
                &conn,
                &qh,
            );
        }

        let seat = state.seat.clone().expect("seat");
        assert!(!state.has_touch());
        <WaylandShellState as Dispatch<wl_seat::WlSeat, ()>>::event(
            &mut state,
            &seat,
            wl_seat::Event::Capabilities {
                capabilities: WEnum::Value(wl_seat::Capability::Touch),
            },
            &(),
            &conn,
            &qh,
        );
        assert!(state.has_touch());

        let compositor = state.compositor.as_ref().expect("compositor");
        let surf_a = compositor.create_surface(&qh, ());
        let surf_b = compositor.create_surface(&qh, ());
        let id_a = surf_a.id();
        let id_b = surf_b.id();
        let touch = state.touch.clone().expect("touch");

        <WaylandShellState as Dispatch<wl_touch::WlTouch, ()>>::event(
            &mut state,
            &touch,
            wl_touch::Event::Down {
                serial: 1,
                time: 100,
                surface: surf_a.clone(),
                id: 0,
                x: 20.0,
                y: 30.0,
            },
            &(),
            &conn,
            &qh,
        );
        <WaylandShellState as Dispatch<wl_touch::WlTouch, ()>>::event(
            &mut state,
            &touch,
            wl_touch::Event::Down {
                serial: 2,
                time: 110,
                surface: surf_b,
                id: 1,
                x: 80.0,
                y: 90.0,
            },
            &(),
            &conn,
            &qh,
        );
        <WaylandShellState as Dispatch<wl_touch::WlTouch, ()>>::event(
            &mut state,
            &touch,
            wl_touch::Event::Motion {
                time: 120,
                id: 0,
                x: 25.0,
                y: 45.0,
            },
            &(),
            &conn,
            &qh,
        );
        <WaylandShellState as Dispatch<wl_touch::WlTouch, ()>>::event(
            &mut state,
            &touch,
            wl_touch::Event::Up {
                serial: 3,
                time: 140,
                id: 0,
            },
            &(),
            &conn,
            &qh,
        );
        <WaylandShellState as Dispatch<wl_touch::WlTouch, ()>>::event(
            &mut state,
            &touch,
            wl_touch::Event::Cancel,
            &(),
            &conn,
            &qh,
        );

        let events = state.drain_events();
        assert_eq!(events.len(), 5);
        assert!(matches!(
            &events[0],
            WaylandEvent::Touch {
                surface_id,
                id: 0,
                phase: TouchPhase::Started,
                x,
                y,
                time_ms: 100,
            } if *surface_id == id_a && (*x - 20.0).abs() < 0.01 && (*y - 30.0).abs() < 0.01
        ));
        assert!(matches!(
            &events[1],
            WaylandEvent::Touch {
                surface_id,
                id: 1,
                phase: TouchPhase::Started,
                ..
            } if *surface_id == id_b
        ));
        assert!(matches!(
            &events[2],
            WaylandEvent::Touch {
                surface_id,
                id: 0,
                phase: TouchPhase::Moved,
                x,
                y,
                time_ms: 120,
            } if *surface_id == id_a && (*x - 25.0).abs() < 0.01 && (*y - 45.0).abs() < 0.01
        ));
        assert!(matches!(
            &events[3],
            WaylandEvent::Touch {
                surface_id,
                id: 0,
                phase: TouchPhase::Ended,
                x,
                y,
                time_ms: 140,
            } if *surface_id == id_a && (*x - 25.0).abs() < 0.01 && (*y - 45.0).abs() < 0.01
        ));
        assert!(matches!(
            &events[4],
            WaylandEvent::Touch {
                surface_id,
                id: 1,
                phase: TouchPhase::Cancelled,
                ..
            } if *surface_id == id_b
        ));

        // Removing Touch capability releases wl_touch and cancels any in-flight contact.
        <WaylandShellState as Dispatch<wl_touch::WlTouch, ()>>::event(
            &mut state,
            &touch,
            wl_touch::Event::Down {
                serial: 4,
                time: 200,
                surface: surf_a,
                id: 7,
                x: 12.0,
                y: 14.0,
            },
            &(),
            &conn,
            &qh,
        );
        let _ = state.drain_events();

        <WaylandShellState as Dispatch<wl_seat::WlSeat, ()>>::event(
            &mut state,
            &seat,
            wl_seat::Event::Capabilities {
                capabilities: WEnum::Value(wl_seat::Capability::empty()),
            },
            &(),
            &conn,
            &qh,
        );
        assert!(!state.has_touch());
        let cap_events = state.drain_events();
        assert_eq!(cap_events.len(), 1);
        assert!(matches!(
            &cap_events[0],
            WaylandEvent::Touch {
                surface_id,
                id: 7,
                phase: TouchPhase::Cancelled,
                ..
            } if *surface_id == id_a
        ));
    }

    #[test]
    fn text_input_v3_stale_leave_preserves_new_surface_and_enable_disable_resets_preedit() {
        use std::os::unix::net::UnixStream;

        let (client_sock, _server_sock) = UnixStream::pair().expect("socketpair");
        let conn = Connection::from_socket(client_sock).expect("wayland connection");
        let queue: EventQueue<WaylandShellState> = conn.new_event_queue();
        let qh = queue.handle();
        let mut shell_state = WaylandShellState::new(qh.clone());
        let registry = conn.display().get_registry(&qh, ());
        <WaylandShellState as Dispatch<wl_registry::WlRegistry, ()>>::event(
            &mut shell_state,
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
        let compositor = shell_state.compositor.as_ref().expect("compositor");
        let surf_a = compositor.create_surface(&qh, ()).id();
        let surf_b = compositor.create_surface(&qh, ()).id();

        let mut ti = TextInputV3State::new();
        let _ = ti.on_enter(surf_a.clone());
        let _ = ti.on_enter(surf_b.clone());
        let enabled_state = PanelImeState {
            enabled: true,
            secure: false,
            cursor_rect: Some([10, 20, 2, 18]),
        };
        assert!(!ti.plan_sync(enabled_state).is_empty());

        // Buffer pending commit on surf_b, then receive a stale leave(surf_a): surf_b's focus,
        // pending buffer, and last-sent sync state must all survive intact.
        ti.on_commit_string(Some("残る".to_owned()));
        let leave_ev = ti.on_leave(surf_a);
        assert!(matches!(
            leave_ev,
            TextInputEvent::Focus { entered: false, .. }
        ));
        assert_eq!(ti.focused_surface(), Some(&surf_b));
        assert!(
            ti.plan_sync(enabled_state).is_empty(),
            "stale leave for another surface must not reset surf_b's last-sent sync state"
        );
        assert_eq!(
            ti.on_done(1),
            vec![TextInputEvent::Commit {
                surface_id: surf_b.clone(),
                text: "残る".to_owned(),
            }]
        );

        // Start an active preedit, then switch to a password field (emits Enable) -> active_preedit
        // resets so a subsequent empty done emits no spurious empty Preedit.
        ti.on_preedit_string(Some("ん".to_owned()), 0, 3);
        assert_eq!(ti.on_done(1).len(), 1);
        let pw_reqs = ti.plan_sync(PanelImeState {
            enabled: true,
            secure: true,
            cursor_rect: None,
        });
        assert!(pw_reqs.contains(&TextInputRequest::Enable));
        assert!(
            ti.on_done(2).is_empty(),
            "Enable must clear active_preedit so an empty done does not emit a stale Preedit(None)"
        );

        // Similarly, Disable resets active_preedit.
        ti.on_preedit_string(Some("あ".to_owned()), 0, 3);
        assert_eq!(ti.on_done(2).len(), 1);
        let disable_reqs = ti.plan_sync(PanelImeState::default());
        assert!(disable_reqs.contains(&TextInputRequest::Disable));
        assert!(
            ti.on_done(3).is_empty(),
            "Disable must clear active_preedit so an empty done does not emit a stale Preedit(None)"
        );
    }
}
