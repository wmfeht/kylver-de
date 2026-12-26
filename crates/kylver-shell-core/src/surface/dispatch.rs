// SPDX-License-Identifier: MIT

use std::sync::{Arc, mpsc};

use kylver_services::{AppOverride, RemovedPin, SessionPowerAction};

use super::{DpmsMode, KeyboardMode, LogicalRect};

/// Typed actions emitted by shell components to drive the compositor, services, or [`crate::ShellHost`].
#[derive(Clone, Debug, PartialEq)]
pub enum ShellAction {
    /// Activate a 1-based compositor workspace on the focused output (or all outputs in linked mode).
    SwitchWorkspace(u32),
    /// Activate a 1-based compositor workspace on `output_name` (or all outputs in linked mode).
    SwitchWorkspaceOnOutput {
        /// Target output connector name.
        output_name: String,
        /// 1-based workspace identifier.
        workspace_id: u32,
    },
    /// Cycle the active workspace to the next registered layout plugin.
    CycleLayout,
    /// Cycle the active workspace layout on `output_name`.
    CycleLayoutOnOutput(String),
    /// Select a named layout plugin on the active workspace.
    SetLayout(String),
    /// Select a named layout plugin on `output_name`'s active workspace.
    SetLayoutOnOutput {
        /// Target output connector name.
        output_name: String,
        /// Registered layout plugin ID.
        layout_id: String,
    },
    /// Focus a compositor top-level window by 64-bit identifier.
    FocusWindow(u64),
    /// Retry thawing a window whose stash resume failed.
    RetryResumeWindow(u64),
    /// Request closure of a compositor top-level window by 64-bit identifier.
    CloseWindow(u64),
    /// Toggle floating mode on a compositor top-level window by 64-bit identifier.
    ToggleFloat(u64),
    /// Reload theme TOML files locally and notify the compositor.
    ReloadTheme,
    /// Reveal a mounted shell panel by `panel_id`.
    ShowPanel(String),
    /// Hide a mounted shell panel by `panel_id`.
    HidePanel(String),
    /// Toggle visibility of a mounted shell panel by `panel_id`.
    TogglePanel(String),
    /// Toggle the launcher panel, optionally navigating to `route`.
    ToggleLauncher(Option<String>),
    /// Reveal the launcher panel, optionally navigating to `route`.
    ShowLauncher(Option<String>),
    /// Hide the launcher panel and release its keyboard grab.
    HideLauncher,
    /// Explicitly set visibility on panel `id`.
    SetPanelVisibility {
        /// Stable panel identifier.
        id: String,
        /// Target visibility state.
        visible: bool,
    },
    /// Dynamically update keyboard interactivity on panel `id`.
    SetKeyboardMode {
        /// Stable panel identifier.
        id: String,
        /// New keyboard focus policy.
        mode: KeyboardMode,
    },
    /// Spawn a detached desktop application inheriting `WAYLAND_DISPLAY` / `DISPLAY`.
    LaunchApp {
        /// Executable name or path.
        program: String,
        /// Command-line arguments passed directly to `program`.
        args: Vec<String>,
        /// When `true`, wrap `program` inside the user's terminal emulator.
        terminal: bool,
        desktop_id: Option<String>,
    },
    /// Open a local file or directory path via `xdg-open`.
    OpenFile(String),
    RemoveRecentFile(String),
    /// Pin a launcher item identifier in `pins.toml`.
    PinItem(String),
    /// Unpin a launcher item identifier in `pins.toml`.
    UnpinItem(String),
    RestorePin(RemovedPin),
    MovePin {
        item_id: String,
        delta: isize,
    },
    ReorderPin {
        item_id: String,
        target_id: String,
        after: bool,
    },
    SetAppOverride {
        desktop_id: String,
        override_value: AppOverride,
        generation: u64,
    },
    ClearAppOverride {
        desktop_id: String,
        generation: u64,
    },
    /// Apply a named bundled theme preset locally in `ServiceHub`.
    ApplyThemePreset(String),
    /// Open a standalone Luau modal extension by ID or command alias (e.g.
    /// `"kylver.wallpaper-picker"` or `"menu.confirm"`) with structured JSON arguments.
    OpenModal {
        /// Target modal extension ID or command alias.
        modal_id: String,
        /// Structured JSON arguments forwarded to the modal's `on_open` handler.
        args: serde_json::Value,
    },
    /// Open or focus the standalone Kylver Desktop Settings window, optionally navigating to a
    /// specific page slug (e.g. `"appearance"`, `"notifications"`).
    OpenSettings(Option<String>),
    /// Dismiss the currently active anchored popup/panel and clear its bar owner highlight.
    DismissPopout,
    /// Display a floating shell tooltip for `owner` anchored to its real output-local widget rect.
    ShowTooltip {
        /// Owning widget or extension identifier.
        owner: String,
        /// Tooltip text to display.
        text: String,
        /// Output-local logical anchor rect of the hovered widget, if captured directly.
        anchor_rect: Option<LogicalRect>,
        /// Optional connector name of the monitor hosting the hovered widget.
        monitor_name: Option<String>,
        /// Optional Wayland `wl_output` registry global ID of the monitor hosting the widget.
        monitor_global_id: Option<u32>,
        /// Whether this tooltip originated from an anchored popup/panel rather than the status bar.
        is_panel: bool,
    },
    /// Refresh a pending or visible bar tooltip without entering hover or restarting its delay.
    SyncBarTooltip {
        /// Stable widget key from the hover request.
        owner: String,
        /// Updated label for the same widget.
        text: String,
        /// Output that rendered the widget.
        monitor_global_id: Option<u32>,
    },
    /// Hide an active or pending shell tooltip (scoped to `owner` when `Some`, or unconditionally
    /// when `None`).
    HideTooltip {
        /// Optional owning widget identifier whose tooltip should be dismissed.
        owner: Option<String>,
    },
    /// Open the interactive Rune capture overlay (`mode`: `"screenshot"` or `"video"`).
    OpenCaptureOverlay(Option<String>),
    /// Close/hide the interactive Rune capture overlay.
    CloseCaptureOverlay,
    /// Send a `kylver_shell_manager_v1.capture_request` to the compositor.
    CaptureRequest {
        /// Capture action tag (e.g. `"screenshot"`, `"record-start"`, `"record-stop"`).
        action: String,
        /// JSON-encoded [`kylver_protocol::ipc::CaptureAction`] payload.
        args_json: String,
    },
    AnnotateScreenshot(String),
    /// Request the compositor to update native Night Light settings via
    /// `kylver_shell_manager_v1.set_night_light` (protocol v3).
    SetNightLight {
        /// Whether Night Light should be enabled.
        enabled: bool,
        /// Target color temperature in Kelvin (`0` keeps the compositor's current target).
        temperature_k: u32,
        /// Mode string (`""` keeps current mode, or `"off"`, `"manual"`, `"schedule"`,
        /// `"auto-solar"`).
        mode: String,
    },
    /// Request the compositor to update display output DPMS power state via
    /// `kylver_shell_manager_v1.set_dpms` (protocol v4).
    SetDpms {
        /// Target DPMS power mode (`Off`, `On`, or `Toggle`).
        mode: DpmsMode,
        /// Optional connector name (`None` targets all connected outputs).
        output_name: Option<String>,
    },
    /// Request compositor-supervised session lock via `kylver_shell_manager_v1.request_lock`
    /// (protocol v4).
    RequestLock,
    /// Cycle the active XKB keyboard layout by a signed `delta` (`+1` next, `-1` previous) via
    /// `kylver_shell_manager_v1.switch_keyboard_layout` (protocol v5).
    SwitchKeyboardLayout(i32),
    /// Activate a specific zero-based XKB keyboard layout group via
    /// `kylver_shell_manager_v1.set_keyboard_layout_index` (protocol v5).
    SetKeyboardLayoutIndex(u32),
    /// Request a session or machine power transition, routing destructive actions through the
    /// unified confirmation modal unless `skip_confirm` is `true` or confirmation is disabled.
    RequestSessionAction {
        /// Target session or power transition action.
        action: SessionPowerAction,
        /// When `true`, bypass the confirmation modal and execute immediately.
        skip_confirm: bool,
    },
    /// Immediately execute a confirmed session or machine power transition via compositor Wayland
    /// transport (`Lock` / `Logout`) or native `systemd-logind` (`Suspend` / `Reboot` / `Shutdown`).
    ExecuteSessionAction(SessionPowerAction),
    /// Wake dimmed backlight and DPMS-off displays in response to
    /// `org.freedesktop.ScreenSaver.SimulateUserActivity()`.
    SimulateUserActivity,
    /// Request an immediate redraw of mounted visible surfaces (e.g. after Luau state or timer updates).
    RequestRedraw,
    /// Gracefully shut down only the `kylver-shell` daemon process.
    Quit,
    /// Copy text (e.g. an inline calculator result) to the Wayland clipboard.
    CopyToClipboard {
        /// Exact text payload placed on the clipboard.
        text: String,
        /// Short toast/footer confirmation label (e.g. `"Copied 42"`).
        feedback: String,
    },
    /// Execute an arbitrary desktop command from the `>` command runner and record history.
    RunCommand {
        /// Full command line string to tokenize & execute.
        command: String,
        /// When `true`, wrap inside the user's detected terminal emulator.
        terminal: bool,
    },
    /// Request the compositor to end the user desktop session cleanly (`kylver_shell_manager_v1`
    /// v2 `quit_session`), falling back to exiting `kylver-shell` when connected to a v1
    /// compositor.
    QuitSession,
    /// Apply a live Tier 3 HDR session override patch on `window_id` (`kylver_shell_manager_v1` v7).
    SetWindowHdr {
        /// Target 64-bit compositor window ID.
        window_id: u64,
        /// Sparse JSON patch (`{"sdr": ..., "hdr": ...}`, `<= 3072` bytes).
        patch_json: String,
    },
    /// Persist a window's effective HDR overrides as an `app` or `window` rule (`v7`).
    SaveWindowHdr {
        /// Target 64-bit compositor window ID.
        window_id: u64,
        /// Rule scope (`"app"` or `"window"`).
        scope: String,
        /// Human-readable rule label (UTF-8-truncated to `<= 256` bytes on the wire).
        label: String,
        /// Scope rule strictly to the target window's current output when `true`.
        output_scoped: bool,
    },
    /// Reset a window's live session override and optionally delete its saved rule (`v7`).
    ResetWindowHdr {
        /// Target 64-bit compositor window ID.
        window_id: u64,
        /// Delete the window's own non-inherited saved rule when `true`.
        delete_saved: bool,
    },
    /// Apply a sparse `OutputHdrPatch` JSON payload to `output_name` (`v7`, `_fd` fallback).
    SetOutputHdr {
        /// Target output connector name.
        output_name: String,
        /// JSON-encoded `OutputHdrPatch`.
        patch_json: String,
    },
    /// Toggle binary HDR mode on `output_name` (`v7`, guarded by 15s revert confirmation).
    SetOutputHdrEnabled {
        /// Target output connector name.
        output_name: String,
        /// Desired binary HDR state.
        enabled: bool,
    },
    /// Confirm (`keep = true`) or revert (`keep = false`) a pending 15s HDR confirmation (`v7`).
    ConfirmOutputHdr {
        /// Target output connector name.
        output_name: String,
        /// `true` to keep HDR and persist `monitors.toml`, `false` to revert immediately.
        keep: bool,
    },
    /// Engage or clear live before/after A/B HDR comparison bypass for `window_id` (`v7`).
    SetHdrAbCompare {
        /// Target 64-bit compositor window ID.
        window_id: u64,
        /// `true` to bypass window overrides and preview the output default.
        bypass: bool,
    },
    NotifyLauncherConflict {
        sync_tag: String,
        summary: String,
    },
    ReportLauncherDiagnostics(kylver_services::LauncherProviderDiagnostics),
}

impl ShellAction {
    /// Constructs [`ShellAction::OpenModal`] with an empty JSON object (`{}`) as arguments.
    #[must_use]
    pub fn open_modal(modal_id: impl Into<String>) -> Self {
        Self::OpenModal {
            modal_id: modal_id.into(),
            args: serde_json::json!({}),
        }
    }

    /// Constructs [`ShellAction::OpenModal`] with explicit structured JSON `args`.
    #[must_use]
    pub fn open_modal_with_args(modal_id: impl Into<String>, args: serde_json::Value) -> Self {
        Self::OpenModal {
            modal_id: modal_id.into(),
            args,
        }
    }
}

/// Thread-safe handle allowing any component event handler to queue [`ShellAction`]s back to
/// [`crate::ShellHost`].
#[derive(Clone)]
pub struct ShellDispatcher {
    handler: Arc<dyn Fn(ShellAction) + Send + Sync>,
}

impl std::fmt::Debug for ShellDispatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellDispatcher").finish_non_exhaustive()
    }
}

impl ShellDispatcher {
    /// Creates a new dispatcher backed by `handler`.
    #[must_use]
    pub fn new(handler: impl Fn(ShellAction) + Send + Sync + 'static) -> Self {
        Self {
            handler: Arc::new(handler),
        }
    }

    /// Creates a dispatcher that forwards [`ShellAction`]s into a `calloop` channel.
    #[must_use]
    pub fn from_calloop(sender: calloop::channel::Sender<ShellAction>) -> Self {
        Self::new(move |action| {
            if let Err(err) = sender.send(action) {
                tracing::debug!(error = %err, "shell action channel closed");
            }
        })
    }

    /// Creates a dispatcher that forwards [`ShellAction`]s into a standard `mpsc` channel.
    #[must_use]
    pub fn from_mpsc(sender: mpsc::Sender<ShellAction>) -> Self {
        Self::new(move |action| {
            let _ = sender.send(action);
        })
    }

    /// Creates a no-op dispatcher (useful for isolated unit tests and previews).
    #[must_use]
    pub fn noop() -> Self {
        Self::new(|_| {})
    }

    /// Dispatches a [`ShellAction`] to the shell host.
    pub fn dispatch(&self, action: ShellAction) {
        (self.handler)(action);
    }
}
