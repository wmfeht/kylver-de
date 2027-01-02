// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::{
    BarAction, CaptureAction, ControlRequest, DecorationCommand, DpmsAction, InputCommand,
    LauncherAction, LockAction, MonitorCommand, NightLightCommand, OverviewAction, ThemeCommand,
    WallpaperCommand,
};
use serde_json::Value;

use super::hdr::default_hdr_confirmation;
use super::sync::default_sync_confirmation;

pub(super) fn format_action_confirmation(
    request: &ControlRequest,
    message: Option<&str>,
    data: Option<&Value>,
) -> String {
    if let Some(msg) = message.filter(|m| !m.trim().is_empty()) {
        return msg.trim().to_owned();
    }
    if let Some(s) = data
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        return s.trim().to_owned();
    }

    default_action_confirmation(request)
}

fn default_action_confirmation(request: &ControlRequest) -> String {
    match request {
        ControlRequest::Ping => "pong".to_owned(),
        ControlRequest::Status => "status ok".to_owned(),
        ControlRequest::SwitchWorkspace { id, .. } => format!("Switched to workspace {id}"),
        ControlRequest::LayoutList => "No layouts registered.".to_owned(),
        ControlRequest::LayoutGet { .. } => "unknown".to_owned(),
        ControlRequest::LayoutSet { id, .. } => format!("Layout set to {id}"),
        ControlRequest::LayoutCycle { .. } => "Cycled active layout".to_owned(),
        ControlRequest::LayoutCommand { command, .. } => {
            format!("Dispatched layout command {command}")
        }
        ControlRequest::LayoutReload => "Layouts reloaded".to_owned(),
        ControlRequest::Overview { action } => overview_confirmation(action),
        ControlRequest::WindowList => "No open windows.".to_owned(),
        ControlRequest::WindowFocus { id } => format!("Focused window {id}"),
        ControlRequest::WindowClose { id } => window_confirmation("Closed", *id, "focused"),
        ControlRequest::WindowToggleFloat { id } => {
            window_confirmation("Toggled floating state for", *id, "focused")
        }
        ControlRequest::MinimizeWindow { id } => window_confirmation("Minimized", *id, "focused"),
        ControlRequest::RestoreWindow { id } => {
            window_confirmation("Restored", *id, "most recently minimized")
        }
        ControlRequest::StashWindow { id } => window_confirmation("Stashed", *id, "focused"),
        ControlRequest::UnstashWindow { id } => {
            window_confirmation("Unstashed", *id, "most recent")
        }
        ControlRequest::Launcher {
            action,
            route,
            item_id,
        } => launcher_confirmation(action, route.as_deref(), item_id.as_deref()),
        ControlRequest::Bar { action } => bar_confirmation(action),
        ControlRequest::Theme { command } => theme_confirmation(command),
        ControlRequest::Decoration { command } => decoration_confirmation(command),
        ControlRequest::Wallpaper { command } => wallpaper_confirmation(command),
        ControlRequest::Monitor { command } => monitor_confirmation(command),
        ControlRequest::NightLight { command } => night_light_confirmation(command),
        ControlRequest::ShellList => "No shell panels registered.".to_owned(),
        ControlRequest::ShellStatus => "Shell status unavailable.".to_owned(),
        ControlRequest::Layers => "No layer surfaces registered.".to_owned(),
        ControlRequest::ShellShow { id } => format!("Shown panel {id}"),
        ControlRequest::ShellHide { id } => format!("Hidden panel {id}"),
        ControlRequest::ShellToggle { id } => format!("Toggled panel {id}"),
        ControlRequest::ShellDispatch { target, action, .. } => {
            format!("Dispatched {target}.{action}")
        }
        ControlRequest::ShellReload => "Shell reloaded".to_owned(),
        ControlRequest::ShellRestart { wait: true } => "Shell restarted".to_owned(),
        ControlRequest::ShellRestart { wait: false } => "Shell restart requested".to_owned(),
        ControlRequest::Settings { page: Some(page) } => format!("Opened settings ({page})"),
        ControlRequest::Settings { page: None } => "Opened settings".to_owned(),
        ControlRequest::WorkflowReload => "Workflows reloaded".to_owned(),
        ControlRequest::Capture { action } => capture_confirmation(action),
        ControlRequest::Lock { action } => lock_confirmation(action),
        ControlRequest::Dpms { action, .. } => dpms_confirmation(action),
        ControlRequest::Input { command } => input_confirmation(command),
        ControlRequest::Sync { command } => default_sync_confirmation(command),
        ControlRequest::Diagnostics => "Diagnostics completed".to_owned(),
        ControlRequest::Hdr { command } => default_hdr_confirmation(command),
        ControlRequest::Rules { command } => super::rules::default_rules_confirmation(command),
        ControlRequest::SetGpuConfig(_) => "GPU configuration saved".to_owned(),
        ControlRequest::Quit => "Compositor shutdown requested".to_owned(),
    }
}

fn window_confirmation(action: &str, id: Option<u64>, default: &str) -> String {
    match id {
        Some(id) => format!("{action} window {id}"),
        None => format!("{action} {default} window"),
    }
}

fn overview_confirmation(action: &OverviewAction) -> String {
    match action {
        OverviewAction::Toggle => "Toggled overview".to_owned(),
        OverviewAction::Open => "Overview opened".to_owned(),
        OverviewAction::Close { confirm: true } => "Overview confirmed".to_owned(),
        OverviewAction::Close { confirm: false } => "Overview cancelled".to_owned(),
        OverviewAction::ConfirmPull => "Overview confirmed and pulled".to_owned(),
        OverviewAction::MoveSelection { direction } => {
            format!("Moved overview selection {}", direction.as_str())
        }
        OverviewAction::JumpSection { delta } => {
            format!("Jumped overview section by {delta}")
        }
        OverviewAction::Scroll { delta_y } => format!("Scrolled overview by {delta_y}"),
        OverviewAction::SetFilter { query } => {
            if query.is_empty() {
                "Cleared overview filter".to_owned()
            } else {
                format!("Overview filter set to {query:?}")
            }
        }
        OverviewAction::SetStashFilter { enabled: true } => {
            "Filtered overview to stashed windows".to_owned()
        }
        OverviewAction::SetStashFilter { enabled: false } => {
            "Cleared overview stash filter".to_owned()
        }
    }
}

fn launcher_confirmation(
    action: &LauncherAction,
    route: Option<&str>,
    item_id: Option<&str>,
) -> String {
    match action {
        LauncherAction::Toggle => match route {
            Some(r) => format!("Toggled launcher ({r})"),
            None => "Toggled launcher".to_owned(),
        },
        LauncherAction::Show => match route {
            Some(r) => format!("Shown launcher ({r})"),
            None => "Shown launcher".to_owned(),
        },
        LauncherAction::Close => "Closed launcher".to_owned(),
        LauncherAction::Refresh => "Reload requested".to_owned(),
        LauncherAction::Pin => format!("Pinned {}", item_id.unwrap_or("item")),
        LauncherAction::Unpin => format!("Unpinned {}", item_id.unwrap_or("item")),
    }
}

fn bar_confirmation(action: &BarAction) -> String {
    match action {
        BarAction::Show => "Status bar shown".to_owned(),
        BarAction::Hide => "Status bar hidden".to_owned(),
        BarAction::Toggle => "Toggled status bar".to_owned(),
    }
}

fn theme_confirmation(command: &ThemeCommand) -> String {
    match command {
        ThemeCommand::Get => "ok".to_owned(),
        ThemeCommand::List => "No themes available.".to_owned(),
        ThemeCommand::Reload => "Theme reloaded".to_owned(),
        ThemeCommand::Set { name } => format!("Theme set to {name}"),
        ThemeCommand::Roundness { percent } => format!("Theme roundness set to {percent}%"),
    }
}

fn decoration_confirmation(command: &DecorationCommand) -> String {
    match command {
        DecorationCommand::Get => "unknown".to_owned(),
        DecorationCommand::List => "No decorations registered.".to_owned(),
        DecorationCommand::Set { id } => format!("Decoration set to {id}"),
        DecorationCommand::Reload => "Decorations reloaded".to_owned(),
    }
}

fn wallpaper_confirmation(command: &WallpaperCommand) -> String {
    match command {
        WallpaperCommand::Get => "none".to_owned(),
        WallpaperCommand::List { .. } => "No wallpapers found.".to_owned(),
        WallpaperCommand::Set { path, output, .. } => match output.as_deref() {
            Some(out) => format!("Wallpaper for {out} set to {path}"),
            None => format!("Wallpaper set to {path}"),
        },
        WallpaperCommand::Mode { mode } => format!("Wallpaper mode set to {mode}"),
        WallpaperCommand::Next { .. } => "Switched to next wallpaper".to_owned(),
        WallpaperCommand::Prev { .. } => "Switched to previous wallpaper".to_owned(),
        WallpaperCommand::Clear { output } => match output.as_deref() {
            Some(out) => format!("Wallpaper cleared for {out}"),
            None => "Wallpaper cleared".to_owned(),
        },
        WallpaperCommand::Picker => "Toggled wallpaper picker".to_owned(),
    }
}

fn monitor_confirmation(command: &MonitorCommand) -> String {
    match command {
        MonitorCommand::List => "No monitors connected.".to_owned(),
        MonitorCommand::Get { .. } => "No monitor found.".to_owned(),
        MonitorCommand::Set {
            name,
            hdr: Some(true),
            confirm: false,
            ..
        } => {
            format!(
                "HDR enabled temporarily on {name} — confirm within 15s (kylverctl monitor confirm {name})"
            )
        }
        MonitorCommand::Set { name, .. } => format!("Updated monitor {name}"),
        MonitorCommand::Confirm { name } => format!("Confirmed HDR on monitor {name}"),
        MonitorCommand::Revert { name } => format!("Reverted monitor {name} to SDR"),
        MonitorCommand::ApplyLayout { outputs } => {
            format!("Updated {} monitor(s)", outputs.len())
        }
    }
}

fn night_light_confirmation(command: &NightLightCommand) -> String {
    match command {
        NightLightCommand::Get => "Night Light status ok".to_owned(),
        NightLightCommand::On => "Night Light enabled".to_owned(),
        NightLightCommand::Off => "Night Light disabled".to_owned(),
        NightLightCommand::Toggle => "Toggled Night Light".to_owned(),
        NightLightCommand::Set { .. } => "Night Light updated".to_owned(),
    }
}

fn capture_confirmation(action: &CaptureAction) -> String {
    match action {
        CaptureAction::Overlay { .. } => "Capture overlay opened".to_owned(),
        CaptureAction::Screenshot { .. } => "Screenshot queued".to_owned(),
        CaptureAction::RecordStart { .. } => "Recording started".to_owned(),
        CaptureAction::RecordStop => "Recording stopped".to_owned(),
        CaptureAction::RecordToggle { .. } => "Toggled screen recording".to_owned(),
        CaptureAction::Status => "Capture status ok".to_owned(),
    }
}

fn lock_confirmation(action: &LockAction) -> String {
    match action {
        LockAction::Lock => "Session lock requested".to_owned(),
        LockAction::Status => "Session lock status ok".to_owned(),
        LockAction::Wake => "Displays woken".to_owned(),
    }
}

fn dpms_confirmation(action: &DpmsAction) -> String {
    match action {
        DpmsAction::On => "Displays powered on".to_owned(),
        DpmsAction::Off => "Displays powered off".to_owned(),
        DpmsAction::Toggle => "Display power toggled".to_owned(),
        DpmsAction::Status => "DPMS status ok".to_owned(),
    }
}

fn input_confirmation(command: &InputCommand) -> String {
    match command {
        InputCommand::Status => "Input status ok".to_owned(),
        InputCommand::Devices => "Input devices listed".to_owned(),
        InputCommand::Reload => "Input configuration reloaded".to_owned(),
        InputCommand::LayoutGet => "Keyboard layout ok".to_owned(),
        InputCommand::LayoutNext => "Switched to next keyboard layout".to_owned(),
        InputCommand::LayoutPrev => "Switched to previous keyboard layout".to_owned(),
        InputCommand::LayoutSet { target } => format!("Keyboard layout set to {target}"),
        InputCommand::KeyboardSet { .. } => "Keyboard settings updated".to_owned(),
        InputCommand::TouchpadSet { .. } => "Touchpad settings updated".to_owned(),
        InputCommand::PointerSet { .. } => "Pointer settings updated".to_owned(),
        InputCommand::CursorSet { .. } => "Cursor settings updated".to_owned(),
        InputCommand::AppShortcutsList => "App shortcuts listed".to_owned(),
        InputCommand::AppShortcutRevoke { id } => format!("App shortcut {id} revoked"),
    }
}
