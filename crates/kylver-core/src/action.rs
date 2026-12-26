// SPDX-License-Identifier: MIT

//! Compositor input actions, hardware/shell action enums, and normalized keybind chords.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::geometry::{Rect, Size, WindowId, WindowSizeHints};
use crate::layout_contract::{Direction, GesturePhase, LayoutValue};
use crate::output::{OutputCoreState, OutputId, OutputInsets};
use crate::overview::{AppCatalogEntry, OverviewDirection, OverviewItemId, OverviewTargetAction};
use crate::session_lock::DpmsMode;
use crate::{CloseOverviewMode, ResizeEdges, StashSuspendState};
use kylver_tokens::{MonitorIdentity, WorkspaceSwitchingMode};

/// Logical modifier set for compositor keybind chords.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct KeyModifiers {
    /// Primary compositor modifier (`Alt` in nested dev mode, or `Super`/`Logo`).
    pub mod_key: bool,
    /// Shift modifier.
    pub shift: bool,
    /// Control modifier.
    pub ctrl: bool,
}

/// Normalized keyboard shortcut chord (e.g. `Mod+W`, `Mod+Return`, `Mod+Shift+H`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyChord {
    /// Required modifiers.
    pub modifiers: KeyModifiers,
    /// Canonical lowercase key name (e.g. `"w"`, `"return"`, `"left"`, `"tab"`).
    pub key: String,
}

impl KeyChord {
    /// Creates a new normalized key chord.
    #[must_use]
    pub fn new(modifiers: KeyModifiers, key: impl Into<String>) -> Self {
        Self {
            modifiers,
            key: canonicalize_key_name(&key.into()),
        }
    }

    /// Parses a human-readable chord string such as `"Mod+W"`, `"Mod+Enter"`, or `"Mod+Shift+Left"`.
    ///
    /// # Errors
    /// Returns a human-readable error if the chord string is empty, has an unknown modifier, or
    /// omits a key name.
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

/// Pure declarative audio control action dispatched from compositor keybinds to `kylver-shell`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum AudioAction {
    /// Adjust default output volume by a signed percentage step (e.g. `+5` or `-5`).
    VolumeStep {
        /// Signed percentage delta applied to the default sink volume.
        delta_pct: i8,
    },
    /// Toggle mute state on the default audio output sink.
    ToggleMute,
    /// Toggle mute state on the default microphone input source.
    ToggleMicMute,
}

/// Pure declarative MPRIS2 media transport action dispatched from compositor keybinds to
/// `kylver-shell`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MediaAction {
    /// Toggle play/pause on the active MPRIS2 player.
    PlayPause,
    /// Start or resume playback on the active MPRIS2 player.
    Play,
    /// Pause playback on the active MPRIS2 player.
    Pause,
    /// Skip to the next track on the active MPRIS2 player.
    Next,
    /// Return to the previous track on the active MPRIS2 player.
    Previous,
    /// Stop playback on the active MPRIS2 player.
    Stop,
}

/// Hardware backlight target for [`BrightnessAction`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BrightnessTarget {
    /// Primary display panel or external DDC/CI monitor backlight.
    Display,
    /// Integrated keyboard LED backlight.
    Keyboard,
}

/// Pure declarative backlight brightness adjustment action dispatched from compositor keybinds to
/// `kylver-shell`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum BrightnessAction {
    /// Adjust backlight brightness on `target` by a signed percentage step (e.g. `+5` or `-5`).
    Step {
        /// Backlight hardware target (display or keyboard).
        target: BrightnessTarget,
        /// Signed percentage delta applied to the target backlight.
        delta_pct: i8,
    },
}

/// Pure declarative desktop notification action dispatched from compositor keybinds to
/// `kylver-shell`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotificationAction {
    /// Toggle Do Not Disturb mode in the notification daemon.
    ToggleDnd,
    /// Dismiss the most recent active notification toast.
    DismissLatest,
    /// Dismiss all active notification toasts.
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

/// Input actions processed by the pure compositor reducer.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Output dimensions changed (e.g. nested window resize or DRM mode change).
    OutputResized(Size),
    /// Reserved top bar height changed (logical pixels).
    SetTopInset(i32),
    /// Tiled window inner and outer spacing changed (clamped to `0..=MAX_WINDOW_GAP` px).
    SetWindowGaps {
        /// Spacing between adjacent tiled windows in logical pixels (`0..=64`).
        inner_gap: i32,
        /// Spacing between tiled windows and screen edges in logical pixels (`0..=64`).
        outer_gap: i32,
    },
    /// Switch to the given 1-based workspace ID.
    SwitchWorkspace(u32),
    /// Move the currently focused window to the given 1-based workspace ID.
    MoveFocusedToWorkspace(u32),
    /// A new toplevel window was created and needs initial placement & configure.
    WindowAdded {
        /// Newly allocated window ID.
        id: WindowId,
    },
    WindowAddedWithPlacement {
        id: WindowId,
        placement: InitialWindowPlacement,
    },
    /// A toplevel window was destroyed or unmapped.
    WindowRemoved {
        /// Removed window ID.
        id: WindowId,
    },
    /// A client committed a buffer of the given logical size.
    WindowCommittedSize {
        /// Committing window ID.
        id: WindowId,
        /// Committed logical size.
        size: Size,
    },
    /// Updates a managed window's outer-frame [`WindowSizeHints`] (client `min_size`/`max_size`
    /// expanded by active SSD chrome insets).
    SetWindowSizeHints {
        /// Target window ID.
        id: WindowId,
        /// Updated outer-frame size constraints (`0` = unconstrained per axis).
        hints: WindowSizeHints,
    },
    /// Focus a specific window.
    FocusWindow {
        /// Target window ID.
        id: WindowId,
    },
    /// Cycle focus to the next managed window.
    FocusNext,
    /// Cycle focus to the previous managed window.
    FocusPrev,
    /// Promote the focused tiled window into the master slot (or swap with the first stack window).
    SwapMaster,
    /// Request graceful close of the currently focused window.
    CloseFocused,
    /// Toggle a window between tiled and floating placement.
    ToggleFloating {
        /// Target window ID.
        id: WindowId,
    },
    /// Toggle floating/tiled placement on whichever window is currently focused.
    ToggleFocusedFloating,
    /// Incrementally resize the focused window (or its tiled master/stack dividers) by logical pixels.
    ResizeFocused {
        /// Horizontal delta in logical pixels (positive widens master/floating width).
        dx: f32,
        /// Vertical delta in logical pixels (positive moves stack divider down / grows floating height).
        dy: f32,
    },
    /// Adjust the active workspace's master column ratio directly by `delta` (e.g. `0.05` or
    /// `-0.05`).
    ResizeMaster {
        /// Signed ratio delta added to the active workspace's `master_ratio`.
        delta: f32,
    },
    /// Spawn a process inside the compositor's Wayland session.
    Spawn {
        /// Program executable name or path.
        program: String,
        /// Command-line arguments.
        args: Vec<String>,
    },
    /// Request clean compositor shutdown.
    Quit,
    /// Begin an interactive reposition grab (`Mod+LeftClick-drag`).
    BeginMove {
        /// Grabbed window ID.
        window: WindowId,
        /// Pointer coordinates at grab start.
        pointer: (f32, f32),
    },
    /// Begin an interactive resize grab (`Mod+RightClick-drag`, `xdg_toplevel::resize`, or X11
    /// `_NET_WM_MOVERESIZE`). When `edges` is `None`, edges are inferred from `pointer` within
    /// the window's 3×3 edge/corner grid.
    BeginResize {
        /// Grabbed window ID.
        window: WindowId,
        /// Pointer coordinates at grab start.
        pointer: (f32, f32),
        /// Optional explicit edges requested by the client; inferred from `pointer` when `None`.
        edges: Option<ResizeEdges>,
    },
    /// Update an active move or resize grab with new pointer coordinates.
    UpdateGrab {
        /// Current pointer coordinates in logical output space.
        pointer: (f32, f32),
    },
    /// Complete and release the active move or resize grab.
    EndGrab,
    /// Cancel the active move or resize grab, reverting any live preview or in-progress resize.
    CancelGrab,
    /// Force layout recomputation (e.g. after switching or hot-reloading a `.luau` layout plugin).
    Relayout,
    /// Toggle the Rune Start Menu application launcher overlay (`Mod+Space`).
    ToggleLauncher,
    /// Open or focus the standalone Kylver Desktop Settings application (`Mod+Comma`).
    OpenSettings {
        /// Optional initial settings page slug (e.g. `"appearance"`, `"keybinds"`).
        page: Option<String>,
    },
    /// Toggle the interactive desktop wallpaper switcher modal (`Mod+Shift+W`).
    OpenWallpaperPicker,
    /// Cycle to the next discovered desktop wallpaper for the active theme (`Mod+Ctrl+Space`).
    NextWallpaper,
    /// Open the interactive Rune screen/video capture overlay (`Print` / `Mod+Shift+S`).
    OpenCaptureOverlay {
        /// Optional initial mode (`"screenshot"` or `"video"`).
        mode: Option<String>,
    },
    /// Start or stop native compositor screen recording (`Mod+Shift+R`).
    ToggleScreenRecording,
    /// Enter or leave fullscreen mode for a managed window (`xdg_toplevel::set_fullscreen`).
    SetFullscreen {
        /// Target window ID.
        id: WindowId,
        /// Whether fullscreen should be active.
        fullscreen: bool,
    },
    /// Register discovered layout plugins (in canonical cycle order) and the default layout ID.
    SetAvailableLayouts {
        /// Ordered layout plugin IDs (e.g. `["kylver.master", "kylver.dwindle", "kylver.scroll"]`).
        layouts: Vec<String>,
        /// Default layout ID assigned to workspaces that haven't selected one yet.
        default_layout: String,
    },
    /// Explicitly cycle the active workspace's layout to the next registered layout plugin.
    CycleWorkspaceLayout,
    /// Directly set the active workspace's layout to a registered layout plugin ID.
    SetWorkspaceLayout(String),
    /// Replace per-workspace layout assignments (e.g. restoring or reloading persisted user
    /// settings from `layouts.toml`). Entries for workspace `0` or unregistered layouts are ignored.
    SetWorkspaceLayouts(BTreeMap<u32, String>),
    /// Float a window at an explicit logical rectangle (e.g. X11 dialogs/splashes or Steam popups).
    SetFloatingRect {
        /// Target window ID.
        id: WindowId,
        /// Target floating bounds.
        rect: Rect,
    },
    /// Update the floating rectangle of a window that is already floating or resides on a
    /// floating-layout workspace (e.g. client-initiated self-resize or fixed-size framing)
    /// without forcing `win.floating = true` on floating-layout workspaces or overriding
    /// fullscreen/maximized state.
    UpdateFloatingRect {
        /// Target window ID.
        id: WindowId,
        /// Target floating bounds.
        rect: Rect,
    },
    /// Update tracked Wayland `app_id` / X11 class and window title metadata.
    WindowMetadataChanged {
        /// Target window ID.
        id: WindowId,
        /// Updated Wayland `app_id` or X11 `WM_CLASS`.
        app_id: String,
        /// Updated window title.
        title: String,
    },
    /// Dispatch a named layout plugin command with optional dynamic arguments.
    LayoutCommand {
        /// Command name understood by the active layout plugin's `on_command`.
        command: String,
        /// Optional key-value argument map.
        args: BTreeMap<String, LayoutValue>,
    },
    LayoutCommandOnOutput {
        output: OutputId,
        command: String,
        args: BTreeMap<String, LayoutValue>,
    },
    /// Move keyboard focus in a cardinal spatial direction (forwarded to the active layout plugin,
    /// falling back to spatial neighbor lookup by window geometry within the focused layer when
    /// unhandled).
    FocusDirection(Direction),
    /// Move the focused window or container in a cardinal spatial direction (forwarded to the
    /// active layout plugin, falling back to swapping the focused tiled window with its spatial
    /// tiled neighbor in `dir` when unhandled).
    MoveDirection(Direction),
    /// Forward a multi-finger touchpad swipe gesture to the active layout plugin.
    LayoutGesture {
        /// Current gesture phase.
        phase: GesturePhase,
        /// Number of fingers involved.
        fingers: u32,
        /// Horizontal delta in logical pixels.
        dx: f32,
        /// Vertical delta in logical pixels.
        dy: f32,
        /// Estimated horizontal velocity in logical pixels/sec.
        vx: f32,
        /// Estimated vertical velocity in logical pixels/sec.
        vy: f32,
    },
    /// Forward a modifier-qualified pointer scroll axis event to the active layout plugin.
    LayoutScrollAxis {
        /// Horizontal scroll delta.
        dx: f32,
        /// Vertical scroll delta.
        dy: f32,
        /// Active keyboard modifiers.
        modifiers: KeyModifiers,
    },
    /// Toggle fullscreen state on the currently focused window.
    ToggleFullscreen,
    /// Toggle keyboard focus between the floating and tiled window layers on the active workspace.
    SwitchFocusBetweenFloatingAndTiling,
    /// Switch to a workspace offset from the active workspace by `delta` (clamped to
    /// `1..=max_workspace_id()`).
    FocusWorkspaceDelta(i32),
    /// Switch back to the previously active workspace.
    FocusWorkspacePrevious,
    /// Update the configured minimum number of persistent workspace slots (clamped to `1..=10`).
    SetWorkspaceCount(u32),
    /// Move a group of windows (e.g. an entire scrolling column) to `workspace`.
    MoveWindowsToWorkspace {
        /// Window IDs to move.
        windows: Vec<WindowId>,
        /// Target 1-based workspace ID.
        workspace: u32,
    },
    /// Add a newly created window directly onto a specific workspace (e.g. an XWayland transient
    /// dialog targeting its parent window's workspace).
    ///
    /// Unlike [`Action::WindowAdded`], focus is only assigned to `id` when `workspace` is the
    /// currently active workspace and the session is unlocked, so background child windows never
    /// steal keyboard focus on another workspace or output.
    WindowAddedOnWorkspace {
        /// Newly allocated window ID.
        id: WindowId,
        /// Target 1-based workspace ID.
        workspace: u32,
    },
    /// Relocate newly created unmapped child window(s) onto their parent's workspace while
    /// optionally restoring the previously focused window on the active workspace.
    ///
    /// Permitted while session-locked (without granting focus) so background dialogs created
    /// during lock still land on their parent's workspace.
    RelocateWindowToWorkspace {
        /// Window IDs to relocate.
        windows: Vec<WindowId>,
        /// Target output override; defaults to `focused_output` when `None`.
        output: Option<OutputId>,
        /// Target 1-based workspace ID.
        workspace: u32,
        /// Previously focused window to restore on the active workspace when relocation removes
        /// the currently focused unmapped child from the active workspace.
        restore_focus: Option<WindowId>,
        /// Fullscreen windows on the active workspace that were exited when the unmapped child was
        /// temporarily added to the active workspace before `set_parent` arrived.
        restore_fullscreen: Box<[WindowId]>,
        /// Previously recorded `last_fullscreen_focus` entry on the active workspace, if any.
        restore_last_fullscreen_focus: Option<WindowId>,
        /// Maximized windows on the active workspace that were exited when the unmapped child was
        /// temporarily added to the active workspace before `set_parent` arrived.
        restore_maximized: Box<[WindowId]>,
        /// Previously recorded `last_maximized_focus` entry on the active workspace, if any.
        restore_last_maximized_focus: Option<WindowId>,
    },
    /// Toggle the global `Mod+O` window overview (cancels back to origin if active, opens if
    /// inactive).
    ToggleOverview,
    /// Enter the global `Mod+O` window overview.
    OpenOverview,
    /// Exit overview mode using the requested [`CloseOverviewMode`].
    CloseOverview {
        /// Exit resolution mode (`Cancel`, `Confirm`, or `PullToCurrent`).
        mode: CloseOverviewMode,
    },
    /// Stash the currently focused window into the hidden Window Stash (`Mod+S`).
    StashFocused,
    /// Stash a specific managed window into the hidden Window Stash.
    StashWindow(WindowId),
    /// Unstash window `id` into `target_workspace`, promoting and focusing it.
    UnstashWindow {
        /// Target stashed window ID.
        id: WindowId,
        /// Destination 1-based workspace ID.
        target_workspace: u32,
    },
    /// Toggle stash membership on the currently selected window card inside `Mod+O` overview.
    ToggleStashSelectedInOverview,
    /// Reveal an off-screen selected overview window card before executing `action`.
    OverviewRevealSelected(OverviewTargetAction),
    /// Host feedback mirroring a stashed window's effective [`StashSuspendState`].
    WindowSuspendStateChanged {
        /// Target window ID.
        id: WindowId,
        /// Updated effective suspension state reported by the host compositor.
        state: StashSuspendState,
    },
    /// Replace the synced Start Menu application catalog used for ghost launcher cards in `Mod+O`.
    SyncAppCatalog(Vec<AppCatalogEntry>),
    OverviewLaunchFinished {
        request_id: u64,
        ok: bool,
        error: Option<String>,
    },
    OverviewRetryFailedLaunch,
    OverviewDismissLaunchFailure,
    /// Move overview selection horizontally by `delta` (wrapping around visible items).
    OverviewSelectDelta(i32),
    /// Move overview selection spatially in 2D grid mode (or horizontally in filtered row mode).
    OverviewMoveSelection(OverviewDirection),
    /// Jump overview selection to an adjacent workspace/Stash section (`delta` `-1` or `+1`),
    /// preserving `preferred_col` and clearing `manual_scroll`.
    OverviewJumpSection(i32),
    /// Directly select the overview card at zero-based index `usize`.
    OverviewSelectIndex(usize),
    /// Select a specific overview item (open window or ghost launcher app).
    OverviewSelectItem(OverviewItemId),
    /// Select a specific window card in overview mode.
    OverviewSelectWindow(WindowId),
    /// Update the pointer-hovered overview item (open window or ghost launcher app).
    OverviewHoverItem(Option<OverviewItemId>),
    /// Update the pointer-hovered window card in overview mode.
    OverviewHoverWindow(Option<WindowId>),
    /// Manually pan the horizontal overview camera by `dx` logical pixels (filtered row mode).
    OverviewPanCamera(f32),
    /// Manually scroll the vertical overview camera by `dy` logical pixels (unfiltered grid mode).
    OverviewScrollY(f32),
    /// Preview an adjacent workspace inside overview mode by `delta` (clamped to `>= 1`).
    OverviewSwitchWorkspaceDelta(i32),
    /// Append UTF-8 text snippet to the active overview filter query.
    OverviewFilterAppend(String),
    /// Remove the last Unicode scalar value from the active overview filter query.
    OverviewFilterPop,
    /// Remove the trailing word (and adjacent whitespace) from the active overview filter query.
    OverviewFilterPopWord,
    /// Clear the active overview filter query while remaining in overview mode.
    OverviewFilterClear,
    /// Replace the active overview filter query directly (used by IPC / `kylverctl`).
    OverviewSetFilter(String),
    OverviewToggleStashFilter,
    OverviewSetStashFilter(bool),
    /// Register a newly connected or virtual display output.
    OutputAdded(OutputCoreState),
    OutputAddedWithIdentity {
        spec: OutputCoreState,
        identity: Box<MonitorIdentity>,
    },
    /// Update geometry, scaling, transform, insets, mirroring, or enabled state for an output.
    OutputUpdated(OutputCoreState),
    /// Remove a disconnected display output and migrate its workspaces/windows to the remaining
    /// primary output.
    OutputRemoved {
        /// Identifier of the removed output.
        id: OutputId,
    },
    /// Focus a specific independent enabled display output.
    FocusOutput {
        /// Target output identifier.
        id: OutputId,
    },
    /// Move focus to the nearest independent enabled display output in a spatial direction.
    FocusOutputDirection(Direction),
    /// Move a managed window onto the active workspace of `output`.
    MoveWindowToOutput {
        /// Target window identifier.
        window: WindowId,
        /// Destination output identifier.
        output: OutputId,
    },
    /// Update all four exclusive edge insets on a specific output.
    SetOutputInsets {
        /// Target output identifier.
        output: OutputId,
        /// Updated per-edge exclusive insets in logical pixels.
        insets: OutputInsets,
    },
    /// Switch `output` to `workspace` (or focus whichever other output already displays it).
    SwitchWorkspaceOnOutput {
        /// Target output identifier.
        output: OutputId,
        /// Target 1-based workspace identifier.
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
    /// Request a compositor-supervised session lock (`Unlocked -> Locking`).
    LockSession,
    /// Confirm that an `ext-session-lock-v1` locker now owns lock surfaces
    /// (`Locking | LockedCrashed -> Locked`).
    SessionLockConfirmed,
    /// Record that the active locker disconnected without `unlock_and_destroy`
    /// (`Locking | Locked -> LockedCrashed`, emitting [`crate::Effect::RespawnBuiltInLocker`]).
    SessionLockCrashed,
    /// Complete an authorized session unlock (`Locking | Locked | LockedCrashed -> Unlocked`),
    /// restoring keyboard focus to the previously focused window on the active workspace.
    SessionUnlocked,
    /// Update Display Power Management Signaling (DPMS) power state (`On`, `Off`, or `Toggle`).
    SetDpms(DpmsMode),
    /// Enter or leave maximized mode for a managed window (`xdg_toplevel::set_maximized`).
    SetMaximized {
        /// Target window ID.
        id: WindowId,
        /// Whether maximized state should be active.
        maximized: bool,
    },
    /// Toggle maximized state on the currently focused window.
    ToggleMaximize,
    /// Mark or clear urgency (demands-attention) state on a managed window.
    SetUrgent {
        /// Target window ID.
        id: WindowId,
        /// Whether urgency should be active.
        urgent: bool,
    },
    /// Cycle the active XKB keyboard layout group by `delta` (`+1` next, `-1` previous).
    CycleKeyboardLayout {
        /// Signed XKB layout step delta (`+1` for next layout, `-1` for previous layout).
        delta: i32,
    },
    /// Activate a specific zero-based XKB keyboard layout group index.
    SetKeyboardLayoutIndex(u32),
    /// Dispatch a native audio volume or mute control action to `kylver-shell`.
    Audio(AudioAction),
    /// Dispatch a native MPRIS2 media transport control action to `kylver-shell`.
    Media(MediaAction),
    /// Dispatch a native display or keyboard backlight brightness step to `kylver-shell`.
    Brightness(BrightnessAction),
    /// Dispatch a desktop notification control action (DND toggle or toast dismissal) to
    /// `kylver-shell`.
    Notifications(NotificationAction),
    /// Toggle status bar visibility in `kylver-shell` (`Mod+Shift+B`).
    ToggleBar,
    /// Open the unified session power menu modal in `kylver-shell` (`Mod+Shift+P`).
    OpenPowerMenu,
    /// Toggle or open a named Luau modal surface in `kylver-shell` with optional JSON arguments.
    OpenShellModal {
        /// Target modal extension ID or command alias (e.g. `"kylver.clipboard"`, `"menu.keybindings"`).
        modal_id: String,
        /// Optional JSON-encoded structured argument object forwarded to the modal.
        args_json: Option<String>,
    },
    /// Toggle the live HDR controls overlay popover (`Mod+H`).
    ToggleHdrPopover,
    /// Toggle binary HDR mode on the currently focused output (`Mod+Ctrl+Shift+H`).
    ToggleFocusedOutputHdr,
}
