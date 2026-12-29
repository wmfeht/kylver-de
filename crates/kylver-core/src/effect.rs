// SPDX-License-Identifier: MIT

use crate::action::{AudioAction, BrightnessAction, MediaAction, NotificationAction};
use crate::geometry::{Size, WindowId};
use crate::output::OutputId;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    ConfigureWindow {
        id: WindowId,
        size: Size,
        activated: bool,
        tiled: bool,
        fullscreen: bool,
        maximized: bool,
        suspended: bool,
    },
    EvaluateWindowStashSuspend {
        id: WindowId,
    },
    ResumeStashedWindow {
        id: WindowId,
    },
    LaunchDesktopApp {
        request_id: u64,
        desktop_id: String,
        target_workspace: u32,
        target_output: OutputId,
    },
    SetKeyboardFocus {
        id: Option<WindowId>,
    },
    CloseWindow {
        id: WindowId,
    },
    SpawnProcess {
        program: String,
        args: Vec<String>,
    },
    QuitCompositor,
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
    OutputFocusChanged {
        output: OutputId,
    },
    WorkspacesMigrated {
        from: OutputId,
        to: OutputId,
        workspaces: Vec<u32>,
    },
    LockSession,
    RespawnBuiltInLocker,
    ApplyDpms {
        powered: bool,
        target: Option<OutputId>,
    },
    ArmWakeKeySwallow,
    RequestSuspend,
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
    ToggleHdrPopover {
        target_window: Option<WindowId>,
        output: OutputId,
    },
    ToggleOutputHdr {
        output: OutputId,
    },
}
