// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::geometry::{Rect, Size, WindowId, WindowSizeHints};
use crate::layout_contract::{Direction, GesturePhase, LayoutValue};
use crate::output::{OutputCoreState, OutputId, OutputInsets};
use crate::overview::{AppCatalogEntry, OverviewDirection, OverviewItemId, OverviewTargetAction};
use crate::power::{DpmsOffSource, InputWakeKind, LidStateSource};
use crate::session_lock::{DpmsMode, LidCloseAction};
use crate::{CloseOverviewMode, ResizeEdges, StashSuspendState};
use kylver_tokens::{MonitorIdentity, WorkspaceSwitchingMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct KeyModifiers {
    pub mod_key: bool,
    pub shift: bool,
    pub ctrl: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyChord {
    pub modifiers: KeyModifiers,
    pub key: String,
}

impl KeyChord {
    #[must_use]
    pub fn new(modifiers: KeyModifiers, key: impl Into<String>) -> Self {
        Self {
            modifiers,
            key: canonicalize_key_name(&key.into()),
        }
    }

    pub fn parse(spec: &str) -> Result<Self, String> {
        let mut modifiers = KeyModifiers::default();
        let mut key: Option<String> = None;

        for raw_part in spec.split('+') {
            parse_chord_token(raw_part, spec, &mut modifiers, &mut key)?;
        }

        let Some(key) = key else {
            return Err(format!("missing key name in chord `{spec}`"));
        };
        Ok(Self { modifiers, key })
    }
}

fn parse_chord_token(
    raw_part: &str,
    spec: &str,
    modifiers: &mut KeyModifiers,
    key: &mut Option<String>,
) -> Result<(), String> {
    let part = raw_part.trim();
    if part.is_empty() {
        return Err(format!("empty token in key chord `{spec}`"));
    }
    let lowered = part.to_ascii_lowercase();
    if apply_modifier_token(&lowered, modifiers) {
        return Ok(());
    }
    if key.is_some() {
        return Err(format!("multiple keys specified in chord `{spec}`"));
    }
    *key = Some(canonicalize_key_name(&lowered));
    Ok(())
}

fn apply_modifier_token(token: &str, modifiers: &mut KeyModifiers) -> bool {
    match token {
        "mod" | "super" | "meta" => {
            modifiers.mod_key = true;
            true
        }
        "shift" => {
            modifiers.shift = true;
            true
        }
        "ctrl" | "control" => {
            modifiers.ctrl = true;
            true
        }
        _ => false,
    }
}

const KEY_NAME_ALIASES: &[(&str, &str)] = &[
    ("enter", "return"),
    ("return", "return"),
    ("esc", "escape"),
    ("escape", "escape"),
    ("space", "space"),
    ("spacebar", "space"),
    ("iso_left_tab", "tab"),
    ("tab", "tab"),
    ("print", "print"),
    ("printscreen", "print"),
    ("prtsc", "print"),
    ("sys_req", "print"),
    ("volumeup", "xf86audioraisevolume"),
    ("volumedown", "xf86audiolowervolume"),
    ("mute", "xf86audiomute"),
    ("micmute", "xf86audiomicmute"),
];

fn canonicalize_key_name(raw: &str) -> String {
    let lowered = raw.trim().to_ascii_lowercase();
    for &(alias, canonical) in KEY_NAME_ALIASES {
        if lowered == alias {
            return canonical.to_owned();
        }
    }
    lowered
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum AudioAction {
    VolumeStep { delta_pct: i8 },
    ToggleMute,
    ToggleMicMute,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MediaAction {
    PlayPause,
    Play,
    Pause,
    Next,
    Previous,
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BrightnessTarget {
    Display,
    Keyboard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum BrightnessAction {
    Step {
        target: BrightnessTarget,
        delta_pct: i8,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotificationAction {
    ToggleDnd,
    DismissLatest,
    DismissAll,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InitialWindowPlacement {
    pub output: OutputId,
    pub workspace: u32,
    pub floating_rect: Option<Rect>,
    pub app_id: String,
    pub title: String,
    pub size_hints: WindowSizeHints,
    pub modal_parent: Option<WindowId>,
    pub preserve_obstructing: bool,
    pub focus: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    OutputResized(Size),
    SetTopInset(i32),
    SetWindowGaps {
        inner_gap: i32,
        outer_gap: i32,
    },
    SwitchWorkspace(u32),
    MoveFocusedToWorkspace(u32),
    WindowAdded {
        id: WindowId,
    },
    WindowAddedWithPlacement {
        id: WindowId,
        placement: InitialWindowPlacement,
    },
    WindowRemoved {
        id: WindowId,
    },
    WindowCommittedSize {
        id: WindowId,
        size: Size,
    },
    SetWindowSizeHints {
        id: WindowId,
        hints: WindowSizeHints,
    },
    RestoreLastMinimized,
    SetMinimized {
        id: WindowId,
        minimized: bool,
    },
    FocusWindow {
        id: WindowId,
    },
    FocusNext,
    FocusPrev,
    SwapMaster,
    CloseFocused,
    ToggleFloating {
        id: WindowId,
    },
    ToggleFocusedFloating,
    ResizeFocused {
        dx: f32,
        dy: f32,
    },
    ResizeMaster {
        delta: f32,
    },
    Spawn {
        program: String,
        args: Vec<String>,
    },
    Quit,
    BeginMove {
        window: WindowId,
        pointer: (f32, f32),
    },
    BeginResize {
        window: WindowId,
        pointer: (f32, f32),
        edges: Option<ResizeEdges>,
    },
    UpdateGrab {
        pointer: (f32, f32),
    },
    EndGrab,
    CancelGrab,
    Relayout,
    ToggleLauncher,
    OpenSettings {
        page: Option<String>,
    },
    OpenWallpaperPicker,
    NextWallpaper,
    OpenCaptureOverlay {
        mode: Option<String>,
    },
    ToggleScreenRecording,
    SetFullscreen {
        id: WindowId,
        fullscreen: bool,
    },
    SetAvailableLayouts {
        layouts: Vec<String>,
        default_layout: String,
    },
    SetDisabledLayouts(BTreeSet<String>),
    CycleWorkspaceLayout,
    SetWorkspaceLayout(String),
    SetWorkspaceLayouts(BTreeMap<u32, String>),
    SetFloatingRect {
        id: WindowId,
        rect: Rect,
    },
    UpdateFloatingRect {
        id: WindowId,
        rect: Rect,
    },
    UpdateDraggedFloatingWindow {
        id: WindowId,
        rect: Rect,
        target_output: Option<OutputId>,
    },
    WindowMetadataChanged {
        id: WindowId,
        app_id: String,
        title: String,
    },
    LayoutCommand {
        command: String,
        args: BTreeMap<String, LayoutValue>,
    },
    LayoutCommandOnOutput {
        output: OutputId,
        command: String,
        args: BTreeMap<String, LayoutValue>,
    },
    FocusDirection(Direction),
    MoveDirection(Direction),
    LayoutGesture {
        phase: GesturePhase,
        fingers: u32,
        dx: f32,
        dy: f32,
        vx: f32,
        vy: f32,
    },
    LayoutScrollAxis {
        dx: f32,
        dy: f32,
        modifiers: KeyModifiers,
    },
    ToggleFullscreen,
    SwitchFocusBetweenFloatingAndTiling,
    FocusWorkspaceDelta(i32),
    FocusWorkspacePrevious,
    SetWorkspaceCount(u32),
    MoveWindowsToWorkspace {
        windows: Vec<WindowId>,
        workspace: u32,
    },
    WindowAddedOnWorkspace {
        id: WindowId,
        workspace: u32,
    },
    RelocateWindowToWorkspace {
        windows: Vec<WindowId>,
        output: Option<OutputId>,
        workspace: u32,
        restore_focus: Option<WindowId>,
        restore_fullscreen: Box<[WindowId]>,
        restore_last_fullscreen_focus: Option<WindowId>,
        restore_maximized: Box<[WindowId]>,
        restore_last_maximized_focus: Option<WindowId>,
    },
    ToggleOverview,
    OpenOverview,
    CloseOverview {
        mode: CloseOverviewMode,
    },
    StashFocused,
    StashWindow(WindowId),
    UnstashWindow {
        id: WindowId,
        target_workspace: u32,
    },
    ToggleStashSelectedInOverview,
    OverviewRevealSelected(OverviewTargetAction),
    WindowSuspendStateChanged {
        id: WindowId,
        state: StashSuspendState,
    },
    SyncAppCatalog(Vec<AppCatalogEntry>),
    OverviewLaunchFinished {
        request_id: u64,
        ok: bool,
        error: Option<String>,
    },
    OverviewRetryFailedLaunch,
    OverviewDismissLaunchFailure,
    OverviewSelectDelta(i32),
    OverviewMoveSelection(OverviewDirection),
    OverviewJumpSection(i32),
    OverviewSelectIndex(usize),
    OverviewSelectItem(OverviewItemId),
    OverviewSelectWindow(WindowId),
    OverviewHoverItem(Option<OverviewItemId>),
    OverviewHoverWindow(Option<WindowId>),
    OverviewPanCamera(f32),
    OverviewScrollY(f32),
    OverviewSwitchWorkspaceDelta(i32),
    OverviewFilterAppend(String),
    OverviewFilterPop,
    OverviewFilterPopWord,
    OverviewFilterClear,
    OverviewSetFilter(String),
    OverviewToggleStashFilter,
    OverviewSetStashFilter(bool),
    OutputAdded(OutputCoreState),
    OutputAddedWithIdentity {
        spec: OutputCoreState,
        identity: Box<MonitorIdentity>,
    },
    OutputUpdated(OutputCoreState),
    OutputRemoved {
        id: OutputId,
    },
    FocusOutput {
        id: OutputId,
    },
    FocusOutputDirection(Direction),
    MoveWindowToOutput {
        window: WindowId,
        output: OutputId,
    },
    SetOutputInsets {
        output: OutputId,
        insets: OutputInsets,
    },
    SwitchWorkspaceOnOutput {
        output: OutputId,
        workspace: u32,
    },
    SetWorkspaceSwitching(WorkspaceSwitchingMode),
    CycleWorkspaceLayoutOnOutput {
        output: OutputId,
    },
    SetWorkspaceLayoutOnOutput {
        output: OutputId,
        layout_id: String,
    },
    SetOutputWorkspaceLayouts {
        output: OutputId,
        layouts: BTreeMap<u32, String>,
    },
    SetOutputMonitorIdentity {
        output: OutputId,
        identity: Box<MonitorIdentity>,
    },
    LockSession,
    SessionLockConfirmed,
    SessionLockCrashed,
    SessionUnlocked,
    SetDpms(DpmsMode),
    SetDpmsWithSource {
        mode: DpmsMode,
        source: DpmsOffSource,
    },
    SetOutputDpms {
        output: OutputId,
        mode: DpmsMode,
    },
    SetPowerSessionActive(bool),
    SetLidPolicy(LidCloseAction),
    UpdateLidState {
        source: LidStateSource,
        closed: bool,
    },
    ClearLogindLidAuthority,
    PowerSleepResume,
    PowerUserInput(InputWakeKind),
    AdvanceSuspendBarrier {
        locked_frame_submitted: bool,
        timed_out: bool,
    },
    SetMaximized {
        id: WindowId,
        maximized: bool,
    },
    ToggleMaximize,
    SetUrgent {
        id: WindowId,
        urgent: bool,
    },
    CycleKeyboardLayout {
        delta: i32,
    },
    SetKeyboardLayoutIndex(u32),
    Audio(AudioAction),
    Media(MediaAction),
    Brightness(BrightnessAction),
    Notifications(NotificationAction),
    ToggleBar,
    OpenPowerMenu,
    OpenShellModal {
        modal_id: String,
        args_json: Option<String>,
    },
    ToggleHdrPopover,
    ToggleFocusedOutputHdr,
}
