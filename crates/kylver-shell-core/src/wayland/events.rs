// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::{
    CaptureEventPayload, CompositorSnapshot, HdrPopoverStateSnapshot, KeybindSummary,
};
use kylver_services::IdleNotificationKind;
use rune::{KeyEvent, KeyModifierState, Mods, PointerButton, TouchPhase, WheelEvent};
use wayland_client::backend::ObjectId;

use super::{KeyRepeatInfo, TextInputEvent};
use crate::surface::OutputChangeEvent;

#[derive(Clone, Debug)]
pub enum WaylandEvent {
    ObservePanel {
        surface_id: ObjectId,
        reply: std::sync::Arc<std::os::fd::OwnedFd>,
        deadline: std::time::Instant,
    },
    OutputChanged(OutputChangeEvent),
    StateSnapshot(Box<CompositorSnapshot>),
    ThemeChanged(String),
    LauncherCommand {
        action: String,
        route: Option<String>,
    },
    BarCommand {
        action: String,
    },
    ShellCommand {
        seq: u32,
        target: String,
        action: String,
        args_json: String,
    },
    GpuReset,
    CaptureCommand {
        action: String,
        args_json: String,
    },
    CaptureEvent(CaptureEventPayload),
    DpmsChanged {
        output_name: String,
        powered: bool,
    },
    LockStateChanged {
        locked: bool,
        secure: bool,
    },
    LaunchDesktopApp {
        request_id: Option<u64>,
        desktop_id: String,
        target_workspace: u32,
    },
    HdrPopoverCommand {
        action: String,
        target_window_id: Option<u64>,
        output_name: String,
    },
    HdrStateSnapshot(Box<HdrPopoverStateSnapshot>),
    KeybindsSnapshot(Vec<KeybindSummary>),
    HdrRevertPending {
        output_name: String,
        remaining_secs: u8,
        error_message: Option<String>,
    },
    IdleChanged {
        kind: IdleNotificationKind,
        idled: bool,
    },
    PanelConfigure {
        panel_id: String,
        surface_id: Option<ObjectId>,
        width: u32,
        height: u32,
        scale_120: u32,
        output_name: String,
    },
    PanelFrameDone {
        panel_id: String,
        surface_id: Option<ObjectId>,
        slot_idx: u32,
        frame_seq: u32,
    },
    PanelClosed {
        panel_id: String,
        surface_id: Option<ObjectId>,
    },
    DesktopCapabilities(kylver_protocol::desktop_widgets::DesktopCapabilities),
    DesktopVisibility {
        panel_id: String,
        surface_id: Option<ObjectId>,
        output_name: String,
        generation: u32,
        visible_mask: u64,
        fully_occluded: bool,
    },
    DesktopFrameSample {
        panel_id: String,
        surface_id: Option<ObjectId>,
        output_name: String,
        generation: u32,
        now_ms: u32,
        dt_ms: u32,
    },
    DesktopPresented {
        panel_id: String,
        surface_id: Option<ObjectId>,
        scene_seq: u32,
        generation: u32,
        completed_tracks_mask: u64,
    },
    DesktopRejected {
        panel_id: String,
        surface_id: Option<ObjectId>,
        scene_seq: u32,
        generation: u32,
        record_index: u32,
        reason: String,
    },
    PointerMove {
        surface_id: ObjectId,
        x: f32,
        y: f32,
    },
    PointerLeave {
        surface_id: ObjectId,
    },
    PointerButton {
        surface_id: ObjectId,
        x: f32,
        y: f32,
        button: PointerButton,
        pressed: bool,
    },
    PointerScroll {
        surface_id: ObjectId,
        event: WheelEvent,
    },
    KeyboardEnter {
        surface_id: ObjectId,
    },
    KeyboardLeave {
        surface_id: ObjectId,
    },
    KeyboardKey {
        surface_id: ObjectId,
        raw_keycode: u32,
        event: KeyEvent,
        pressed: bool,
        repeats: bool,
    },
    KeyboardModifiers {
        surface_id: Option<ObjectId>,
        mods: Mods,
        mod_state: KeyModifierState,
    },
    KeyboardRepeatInfo(KeyRepeatInfo),
    ImeFocus {
        surface_id: ObjectId,
        entered: bool,
    },
    ImePreedit {
        surface_id: ObjectId,
        text: Option<String>,
        cursor_begin: i32,
        cursor_end: i32,
    },
    ImeCommit {
        surface_id: ObjectId,
        text: String,
    },
    ImeDeleteSurrounding {
        surface_id: ObjectId,
        before_length: u32,
        after_length: u32,
    },
    Touch {
        surface_id: ObjectId,
        id: i32,
        phase: TouchPhase,
        x: f32,
        y: f32,
        time_ms: u32,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct TrackedTouchEvent {
    pub surface_id: ObjectId,
    pub id: i32,
    pub phase: TouchPhase,
    pub x: f32,
    pub y: f32,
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
