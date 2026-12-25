// SPDX-License-Identifier: MIT

//! Events consumed by the shell, including conversions from the input state machines.

use kylver_protocol::ipc::{
    CaptureEventPayload, CompositorSnapshot, HdrPopoverStateSnapshot, KeybindSummary,
};
use kylver_services::IdleNotificationKind;
use rune::{KeyEvent, KeyModifierState, Mods, PointerButton, TouchPhase, WheelEvent};
use wayland_client::backend::ObjectId;

use super::{KeyRepeatInfo, TextInputEvent};
use crate::surface::OutputChangeEvent;

#[derive(Clone, Copy, Debug)]
pub enum InspectionTarget {
    StatusBar,
    #[cfg(debug_assertions)]
    FocusedWindow,
    #[cfg(debug_assertions)]
    FocusedWindowUpdates,
    #[cfg(debug_assertions)]
    XWaylandWindow,
    #[cfg(debug_assertions)]
    XWaylandWindowUpdates,
    #[cfg(debug_assertions)]
    Launcher,
}

/// Structured event emitted by the Wayland client dispatch callbacks for [`crate::ShellHost`].
#[derive(Clone, Debug)]
pub enum WaylandEvent {
    PanelConsent {
        target: InspectionTarget,
        surface_id: ObjectId,
        client: std::sync::Arc<std::os::fd::OwnedFd>,
        decision: std::sync::Arc<std::os::fd::OwnedFd>,
        deadline: std::time::Instant,
    },
    ObservePanel {
        surface_id: ObjectId,
        reply: std::sync::Arc<std::os::fd::OwnedFd>,
        deadline: std::time::Instant,
    },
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
    /// Compositor requested launching a desktop app from an overview ghost card (`v6` / `v19`).
    LaunchDesktopApp {
        request_id: Option<u64>,
        /// `.desktop` entry identifier from the synced application catalog.
        desktop_id: String,
        /// 1-based target workspace where the launched application should open.
        target_workspace: u32,
    },
    /// Compositor requested opening, toggling, or closing `HdrPopoverSurface` (`v7`).
    HdrPopoverCommand {
        /// Popover action (`"toggle"`, `"open"`, or `"close"`).
        action: String,
        /// Target window ID (`None` when the wire `(0, 0)` sentinel was sent).
        target_window_id: Option<u64>,
        /// Target output connector name.
        output_name: String,
    },
    /// Compositor pushed an updated [`HdrPopoverStateSnapshot`] (`v7`).
    HdrStateSnapshot(Box<HdrPopoverStateSnapshot>),
    KeybindsSnapshot(Vec<KeybindSummary>),
    /// Compositor ticked or cleared a 15-second HDR revert confirmation countdown (`v7`).
    HdrRevertPending {
        /// Connector name awaiting confirmation.
        output_name: String,
        /// Remaining seconds before automatic revert (`0` = cleared or reverted).
        remaining_secs: u8,
        /// Optional atomic validation or modeset error message (`<= 1024` bytes).
        error_message: Option<String>,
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
        /// Translated Rune [`WheelEvent`] carrying pointer coordinates, deltas, and wheel metadata.
        event: WheelEvent,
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

/// Routed touch contact event emitted by [`super::TouchTracker`].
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
