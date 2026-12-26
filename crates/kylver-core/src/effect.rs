// SPDX-License-Identifier: MIT

//! Side effects emitted by the pure compositor reducer for the host compositor to execute.

use crate::action::{AudioAction, BrightnessAction, MediaAction, NotificationAction};
use crate::geometry::{Size, WindowId};
use crate::output::OutputId;

/// Side effects emitted by [`crate::reduce`] / [`crate::reduce_with_layout`] for the host compositor
/// to execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Send `xdg_toplevel::configure` with the requested logical size, activation, tiled,
    /// fullscreen, maximized, and suspended state.
    ConfigureWindow {
        /// Target window ID.
        id: WindowId,
        /// Target logical size.
        size: Size,
        /// Whether the window should be marked `Activated`.
        activated: bool,
        /// Whether the window should advertise tiled edges (`TiledLeft|Right|Top|Bottom`).
        tiled: bool,
        /// Whether the window should advertise `Fullscreen`.
        fullscreen: bool,
        /// Whether the window should advertise `Maximized`.
        maximized: bool,
        /// Whether the window should advertise `Suspended` (`xdg-shell` v6+).
        suspended: bool,
    },
    /// Request the host compositor to evaluate keep-active exemptions and apply Wayland
    /// `Suspended` / optional OS process freezing for a newly stashed window.
    EvaluateWindowStashSuspend {
        /// Stashed window ID to evaluate.
        id: WindowId,
    },
    /// Request the host compositor to immediately resume a stashed window (`systemd --user`
    /// `ThawUnit` if frozen and clear `xdg_toplevel::State::Suspended`).
    ResumeStashedWindow {
        /// Window ID to resume.
        id: WindowId,
    },
    /// Request launching a desktop application from an overview ghost launcher card into
    /// `target_workspace` on `target_output`.
    LaunchDesktopApp {
        request_id: u64,
        /// Desktop entry ID from [`crate::AppCatalogEntry::desktop_id`].
        desktop_id: String,
        /// 1-based workspace where the newly launched app should open.
        target_workspace: u32,
        /// Target display output for the launched app.
        target_output: OutputId,
    },
    /// Update Wayland seat keyboard focus.
    SetKeyboardFocus {
        /// Window receiving keyboard focus, or `None` to clear focus.
        id: Option<WindowId>,
    },
    /// Send `xdg_toplevel::close` to a client.
    CloseWindow {
        /// Target window ID.
        id: WindowId,
    },
    /// Spawn a child process inside the compositor's Wayland session.
    SpawnProcess {
        /// Program executable name or path.
        program: String,
        /// Command-line arguments.
        args: Vec<String>,
    },
    /// Terminate the compositor event loop cleanly.
    QuitCompositor,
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
    /// Notify the host compositor that active output focus changed.
    OutputFocusChanged {
        /// Newly focused output identifier.
        output: OutputId,
    },
    /// Notify the host compositor that workspaces migrated from a removed or disabled output onto
    /// a fallback primary output.
    WorkspacesMigrated {
        /// Source output identifier that was removed or disabled.
        from: OutputId,
        /// Destination output identifier receiving ownership of the workspaces.
        to: OutputId,
        /// Sorted list of migrated 1-based workspace IDs.
        workspaces: Vec<u32>,
    },
    /// Engage compositor session locking (censoring outputs and launching/binding the locker).
    LockSession,
    /// Respawn the built-in locker after the active locker crashed without unlocking.
    RespawnBuiltInLocker,
    /// Apply Display Power Management Signaling (DPMS) power state across outputs.
    ApplyDpms {
        /// `true` to power outputs on, `false` to power outputs off.
        powered: bool,
    },
    /// Cycle the active XKB keyboard layout group by `delta` (`+1` next, `-1` previous).
    CycleKeyboardLayout {
        /// Signed XKB layout step delta.
        delta: i32,
    },
    /// Activate a specific zero-based XKB keyboard layout group index.
    SetKeyboardLayoutIndex(u32),
    /// Relay a native audio control action to `kylver-shell` over `kylver_shell_v1`.
    Audio(AudioAction),
    /// Relay a native MPRIS2 media transport action to `kylver-shell` over `kylver_shell_v1`.
    Media(MediaAction),
    /// Relay a native display or keyboard brightness step to `kylver-shell` over
    /// `kylver_shell_v1`.
    Brightness(BrightnessAction),
    /// Relay a desktop notification control action (DND toggle or toast dismissal) to
    /// `kylver-shell` over `kylver_shell_v1`.
    Notifications(NotificationAction),
    /// Relay a status bar visibility toggle to `kylver-shell` over `kylver_shell_v1`.
    ToggleBar,
    /// Relay a request to open the unified session power menu modal to `kylver-shell`.
    OpenPowerMenu,
    /// Relay a request to toggle or open a named Luau modal surface in `kylver-shell`.
    OpenShellModal {
        /// Target modal extension ID or command alias.
        modal_id: String,
        /// Optional JSON-encoded structured argument object forwarded to the modal.
        args_json: Option<String>,
    },
    /// Toggle the live HDR controls popover targeting `target_window` on `output`.
    ToggleHdrPopover {
        /// Focused non-stashed window ID when present (`None` opens directly on Display Output).
        target_window: Option<WindowId>,
        /// Target display output identifier.
        output: OutputId,
    },
    /// Toggle binary HDR mode on `output` via the compositor's 15-second confirmation guard.
    ToggleOutputHdr {
        /// Target display output identifier.
        output: OutputId,
    },
}
