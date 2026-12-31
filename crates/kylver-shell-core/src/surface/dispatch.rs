// SPDX-License-Identifier: MIT

use std::sync::{Arc, mpsc};

use kylver_services::{AppOverride, RemovedPin, SessionPowerAction};

use super::{DpmsMode, KeyboardMode, LogicalRect};

#[derive(Clone, Debug, PartialEq)]
pub enum ShellAction {
    SwitchWorkspace(u32),
    SwitchWorkspaceOnOutput {
        output_name: String,
        workspace_id: u32,
    },
    CycleLayout,
    CycleLayoutOnOutput(String),
    SetLayout(String),
    SetLayoutOnOutput {
        output_name: String,
        layout_id: String,
    },
    FocusWindow(u64),
    RetryResumeWindow(u64),
    CloseWindow(u64),
    ToggleFloat(u64),
    ReloadTheme,
    ShowPanel(String),
    HidePanel(String),
    TogglePanel(String),
    ToggleLauncher(Option<String>),
    ShowLauncher(Option<String>),
    HideLauncher,
    SetPanelVisibility {
        id: String,
        visible: bool,
    },
    SetKeyboardMode {
        id: String,
        mode: KeyboardMode,
    },
    LaunchApp {
        program: String,
        args: Vec<String>,
        terminal: bool,
        desktop_id: Option<String>,
    },
    LaunchAppOnDiscreteGpu {
        program: String,
        args: Vec<String>,
        terminal: bool,
        desktop_id: Option<String>,
    },
    OpenFile(String),
    RemoveRecentFile(String),
    PinItem(String),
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
    SetAppHidden {
        desktop_id: String,
        hidden: bool,
    },
    ApplyThemePreset(String),
    SyncCompositorTheme,
    OpenModal {
        modal_id: String,
        args: serde_json::Value,
    },
    OpenSettings(Option<String>),
    DismissPopout,
    ShowTooltip {
        owner: String,
        text: String,
        anchor_rect: Option<LogicalRect>,
        monitor_name: Option<String>,
        monitor_global_id: Option<u32>,
        is_panel: bool,
    },
    SyncBarTooltip {
        owner: String,
        text: String,
        monitor_global_id: Option<u32>,
    },
    HideTooltip {
        owner: Option<String>,
    },
    OpenCaptureOverlay(Option<String>),
    CloseCaptureOverlay,
    CaptureRequest {
        action: String,
        args_json: String,
    },
    AnnotateScreenshot(String),
    SetNightLight {
        enabled: bool,
        temperature_k: u32,
        mode: String,
    },
    SetDpms {
        mode: DpmsMode,
        output_name: Option<String>,
    },
    RequestLock,
    SwitchKeyboardLayout(i32),
    SetKeyboardLayoutIndex(u32),
    RequestSessionAction {
        action: SessionPowerAction,
        skip_confirm: bool,
    },
    ExecuteSessionAction(SessionPowerAction),
    SimulateUserActivity,
    RequestRedraw,
    Quit,
    CopyToClipboard {
        text: String,
        feedback: String,
    },
    PasteToWindow {
        window_id: u64,
        entry_id: String,
    },
    RunCommand {
        command: String,
        terminal: bool,
    },
    QuitSession,
    SetWindowHdr {
        window_id: u64,
        patch_json: String,
    },
    SaveWindowHdr {
        window_id: u64,
        scope: String,
        label: String,
        output_scoped: bool,
    },
    ResetWindowHdr {
        window_id: u64,
        delete_saved: bool,
    },
    SetOutputHdr {
        output_name: String,
        patch_json: String,
    },
    SetOutputHdrEnabled {
        output_name: String,
        enabled: bool,
    },
    ConfirmOutputHdr {
        output_name: String,
        keep: bool,
    },
    SetHdrAbCompare {
        window_id: u64,
        bypass: bool,
    },
    ReportLauncherDiagnostics(kylver_services::LauncherProviderDiagnostics),
}

impl ShellAction {
    #[must_use]
    pub fn open_modal(modal_id: impl Into<String>) -> Self {
        Self::OpenModal {
            modal_id: modal_id.into(),
            args: serde_json::json!({}),
        }
    }

    #[must_use]
    pub fn open_modal_with_args(modal_id: impl Into<String>, args: serde_json::Value) -> Self {
        Self::OpenModal {
            modal_id: modal_id.into(),
            args,
        }
    }
}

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
    #[must_use]
    pub fn new(handler: impl Fn(ShellAction) + Send + Sync + 'static) -> Self {
        Self {
            handler: Arc::new(handler),
        }
    }

    #[must_use]
    pub fn from_calloop(sender: calloop::channel::Sender<ShellAction>) -> Self {
        Self::new(move |action| {
            if let Err(err) = sender.send(action) {
                tracing::debug!(error = %err, "shell action channel closed");
            }
        })
    }

    #[must_use]
    pub fn from_mpsc(sender: mpsc::Sender<ShellAction>) -> Self {
        Self::new(move |action| {
            let _ = sender.send(action);
        })
    }

    #[must_use]
    pub fn noop() -> Self {
        Self::new(|_| {})
    }

    pub fn dispatch(&self, action: ShellAction) {
        (self.handler)(action);
    }
}
