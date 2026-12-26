// SPDX-License-Identifier: MIT

//! In-process [`ShellAction`] reducer and overlay state coordinator for the headless harness.
//!
//! Replaces the Wayland compositor + `ShellHost` event loop when running bar and widget surfaces
//! headlessly inside a single Rune `App<ComponentHost>`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;

use kylver_luau::{ExtensionManager, ModalCtx};
use kylver_protocol::ipc::CompositorSnapshot;
use kylver_services::{BarConfig, ServiceHub};
use kylver_shell_core::{
    ActiveModal, ActiveModalState, BarAnchorRegistry, BarEdge, CAPTURE_HUD_SURFACE_ID,
    DEFAULT_LAUNCHER_PANEL_ID, LUAU_MODAL_SURFACE_ID, LUAU_PANEL_SURFACE_ID,
    NOTIFICATION_TOAST_SURFACE_ID, PopoutKind, PopupCardSpec, PopupCoordinator, ShellAction,
    ShellDispatcher,
};
use serde_json::{Value, json};

mod compositor;

struct ModalServices<'a> {
    extensions: Option<&'a Arc<Mutex<ExtensionManager>>>,
    popups: &'a Arc<Mutex<PopupCoordinator>>,
    active_modal: &'a ActiveModalState,
}

const MAX_RECORDED_ACTIONS: usize = 256;

/// Layout geometry passed to [`HarnessActionLoop::open_extension_panel`].
#[derive(Clone, Copy, Debug)]
pub struct PanelOpenGeometry {
    /// Logical monitor size `(width, height)` in points.
    pub output_size: (f32, f32),
    /// Active status bar edge.
    pub bar_edge: BarEdge,
    /// Status bar chrome thickness before any floating margin.
    pub bar_thickness: f32,
    /// Whether the bar is in floating mode.
    pub floating: bool,
}

/// Mutable overlay visibility and recorded-action log owned by the harness reducer.
#[derive(Debug)]
pub struct HarnessActionLoop {
    rx: mpsc::Receiver<ShellAction>,
    /// Bounded FIFO of serialized [`ShellAction`]s dispatched during this session.
    pub dispatched_actions: VecDeque<Value>,
    /// Whether the built-in Start Menu overlay is currently visible.
    pub launcher_visible: bool,
    /// Whether the anchored Luau popup panel surface is visible.
    pub panel_visible: bool,
    /// Whether the standalone Luau modal surface is visible.
    pub modal_visible: bool,
    /// Whether the notification toast overlay is enabled for rendering.
    pub toasts_visible: bool,
    /// Whether the active-recording border HUD overlay is enabled for rendering.
    pub capture_hud_visible: bool,
    /// Currently active tooltip `(owner, text)`, if any.
    pub active_tooltip: Option<(String, String)>,
    /// Mutable local copy of the compositor snapshot updated by workspace/layout/window actions.
    compositor_state: Option<CompositorSnapshot>,
}

impl HarnessActionLoop {
    /// Creates a new [`HarnessActionLoop`] draining from `rx`.
    #[must_use]
    pub const fn new(
        rx: mpsc::Receiver<ShellAction>,
        initial_compositor: Option<CompositorSnapshot>,
    ) -> Self {
        Self {
            rx,
            dispatched_actions: VecDeque::new(),
            launcher_visible: false,
            panel_visible: false,
            modal_visible: false,
            toasts_visible: false,
            capture_hud_visible: false,
            active_tooltip: None,
            compositor_state: initial_compositor,
        }
    }

    /// Replaces the local mock compositor snapshot (used when switching fixtures/scenes).
    pub fn set_compositor_state(&mut self, snapshot: CompositorSnapshot) {
        self.compositor_state = Some(snapshot);
    }

    /// Drains all queued [`ShellAction`]s, applying local state transitions and returning `true`
    /// when any action mutated state or requested a redraw.
    pub fn drain(
        &mut self,
        hub: &ServiceHub,
        extensions: Option<&Arc<Mutex<ExtensionManager>>>,
        popups: &Arc<Mutex<PopupCoordinator>>,
        active_modal: &ActiveModalState,
        _dispatcher: &ShellDispatcher,
    ) -> bool {
        let modal = ModalServices {
            extensions,
            popups,
            active_modal,
        };
        let mut changed = false;
        while let Ok(action) = self.rx.try_recv() {
            self.record_action(&action);
            changed = true;
            self.apply_action(action, hub, &modal);
        }
        changed
    }

    /// Opens a popup with explicit geometry and the default floating margins.
    pub fn open_extension_panel(
        &mut self,
        ext_id: &str,
        geometry: PanelOpenGeometry,
        anchors: &BarAnchorRegistry,
        popups: &Arc<Mutex<PopupCoordinator>>,
    ) {
        let config = BarConfig {
            position: geometry.bar_edge,
            floating: geometry.floating,
            ..BarConfig::default()
        };
        let spec = anchors.luau_panel_spec_for_bar(
            ext_id,
            (&config, geometry.bar_thickness),
            (None, geometry.output_size),
        );
        self.open_panel_spec(spec, popups);
    }

    /// Opens an anchored popup using the same resolved spec as the shell.
    pub(super) fn open_panel_spec(
        &mut self,
        spec: PopupCardSpec,
        popups: &Arc<Mutex<PopupCoordinator>>,
    ) {
        let mut guard = popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = guard.request_popout(PopoutKind::Card(spec), false, Instant::now());
        drop(guard);
        self.panel_visible = true;
    }

    /// Opens a standalone Luau modal extension by ID or command alias.
    pub fn open_extension_modal(
        &mut self,
        modal_id_or_alias: &str,
        extensions: Option<&Arc<Mutex<ExtensionManager>>>,
        active_modal: &ActiveModalState,
        popups: &Arc<Mutex<PopupCoordinator>>,
    ) -> bool {
        let Some(ext_mgr) = extensions else {
            return false;
        };
        let mut mgr = ext_mgr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let norm = modal_id_or_alias.trim().to_ascii_lowercase();
        let resolved = mgr.list_extensions().into_iter().find_map(|ext| {
            let spec = ext.manifest.effective_modal_spec()?;
            if ext.id.eq_ignore_ascii_case(&norm)
                || spec
                    .commands
                    .iter()
                    .any(|alias| alias.trim().eq_ignore_ascii_case(&norm))
            {
                Some((ext.id, spec))
            } else {
                None
            }
        });
        let Some((ext_id, spec)) = resolved else {
            return false;
        };

        // Dismiss any active popup card before raising a modal.
        self.dismiss_popout(popups);

        let modal_ctx = ModalCtx {
            monitor_name: "DP-1".to_owned(),
            monitor_width: 1440,
            monitor_height: 900,
            scale: 1.0,
            font_scale: 1.0,
            corner_radius: 12.0,
            reduce_motion: false,
            is_light: false,
            emoji_font: kylver_kit::fonts::has_emoji_font(),
            open_generation: 1,
            args: json!({}),
        };
        let _ = mgr.on_modal_open(&ext_id, json!({}), &modal_ctx);
        active_modal.set(ActiveModal {
            ext_id,
            args: json!({}),
            monitor: Some("DP-1".to_owned()),
            spec,
        });
        self.modal_visible = true;
        true
    }

    /// Returns a JSON array copy of all recorded [`ShellAction`]s.
    #[must_use]
    pub fn recorded_actions_json(&self) -> Vec<Value> {
        self.dispatched_actions.iter().cloned().collect()
    }

    fn record_action(&mut self, action: &ShellAction) {
        if self.dispatched_actions.len() >= MAX_RECORDED_ACTIONS {
            self.dispatched_actions.pop_front();
        }
        self.dispatched_actions.push_back(action_to_json(action));
    }

    fn apply_action(&mut self, action: ShellAction, hub: &ServiceHub, modal: &ModalServices<'_>) {
        use ShellAction::*;
        match action {
            ReloadTheme => {
                let _ = hub.reload_theme();
            }
            ApplyThemePreset(preset) => {
                let _ = hub.apply_theme_preset(&preset);
            }
            ShowPanel(id) => self.update_panel(&id, Some(true)),
            HidePanel(id) => self.update_panel(&id, Some(false)),
            TogglePanel(id) => self.update_panel(&id, None),
            SetPanelVisibility { id, visible } => self.update_panel(&id, Some(visible)),
            ToggleLauncher(_) => self.launcher_visible = !self.launcher_visible,
            ShowLauncher(_) => self.launcher_visible = true,
            HideLauncher => self.launcher_visible = false,
            OpenModal { modal_id, .. } => {
                self.open_extension_modal(
                    &modal_id,
                    modal.extensions,
                    modal.active_modal,
                    modal.popups,
                );
            }
            DismissPopout => self.dismiss_popout(modal.popups),
            ShowTooltip { owner, text, .. } => self.active_tooltip = Some((owner, text)),
            SyncBarTooltip { owner, text, .. } => self.sync_bar_tooltip(&owner, text),
            HideTooltip { owner } => self.hide_tooltip(owner.as_deref()),
            pin @ (PinItem(_)
            | UnpinItem(_)
            | RestorePin(_)
            | MovePin { .. }
            | ReorderPin { .. }
            | SetAppOverride { .. }
            | ClearAppOverride { .. }) => apply_pin_action(hub, pin),
            other => self.apply_compositor_or_noop(other, hub),
        }
    }

    fn apply_compositor_or_noop(&mut self, action: ShellAction, hub: &ServiceHub) {
        use ShellAction::*;
        match action {
            SwitchWorkspace(_)
            | SwitchWorkspaceOnOutput { .. }
            | CycleLayout
            | CycleLayoutOnOutput(_)
            | SetLayout(_)
            | SetLayoutOnOutput { .. }
            | FocusWindow(_)
            | RetryResumeWindow(_)
            | CloseWindow(_)
            | ToggleFloat(_)
            | SwitchKeyboardLayout(_)
            | SetKeyboardLayoutIndex(_) => {
                if let Some(comp) = &mut self.compositor_state {
                    compositor::apply(comp, action, hub);
                }
            }
            SetKeyboardMode { .. }
            | LaunchApp { .. }
            | OpenFile(_)
            | RemoveRecentFile(_)
            | AnnotateScreenshot(_)
            | OpenCaptureOverlay(_)
            | CloseCaptureOverlay
            | CaptureRequest { .. }
            | OpenSettings(_)
            | SetNightLight { .. }
            | SetDpms { .. }
            | RequestLock
            | RequestSessionAction { .. }
            | ExecuteSessionAction(_)
            | SimulateUserActivity
            | RequestRedraw
            | CopyToClipboard { .. }
            | RunCommand { .. }
            | Quit
            | QuitSession
            | SetWindowHdr { .. }
            | SaveWindowHdr { .. }
            | ResetWindowHdr { .. }
            | SetOutputHdr { .. }
            | SetOutputHdrEnabled { .. }
            | ConfirmOutputHdr { .. }
            | SetHdrAbCompare { .. } => {}
            _ => unreachable!("handled actions are routed in apply_action"),
        }
    }

    fn dismiss_popout(&mut self, popups: &Mutex<PopupCoordinator>) {
        let _ = popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .dismiss();
        self.panel_visible = false;
    }

    fn sync_bar_tooltip(&mut self, owner: &str, text: String) {
        if let Some((current, label)) = &mut self.active_tooltip
            && current == owner
        {
            *label = text;
        }
    }

    fn hide_tooltip(&mut self, owner: Option<&str>) {
        if owner.is_none()
            || self
                .active_tooltip
                .as_ref()
                .is_some_and(|(cur, _)| owner == Some(cur.as_str()))
        {
            self.active_tooltip = None;
        }
    }

    fn update_panel(&mut self, id: &str, visible: Option<bool>) {
        let current = match id {
            LUAU_PANEL_SURFACE_ID => &mut self.panel_visible,
            LUAU_MODAL_SURFACE_ID => &mut self.modal_visible,
            NOTIFICATION_TOAST_SURFACE_ID => &mut self.toasts_visible,
            CAPTURE_HUD_SURFACE_ID => &mut self.capture_hud_visible,
            DEFAULT_LAUNCHER_PANEL_ID => &mut self.launcher_visible,
            _ => return,
        };
        *current = match visible {
            Some(value) => value,
            None => !*current,
        };
    }
}

fn action_to_json(action: &ShellAction) -> Value {
    use ShellAction::*;
    match action {
        SwitchWorkspace(_)
        | SwitchWorkspaceOnOutput { .. }
        | CycleLayout
        | CycleLayoutOnOutput(_)
        | SetLayout(_)
        | SetLayoutOnOutput { .. }
        | FocusWindow(_)
        | RetryResumeWindow(_)
        | CloseWindow(_)
        | ToggleFloat(_) => workspace_action_json(action),
        launch @ (LaunchApp { .. } | OpenFile(_) | RemoveRecentFile(_) | AnnotateScreenshot(_)) => {
            file_action_json(launch)
        }
        pin @ (PinItem(_)
        | UnpinItem(_)
        | RestorePin(_)
        | MovePin { .. }
        | ReorderPin { .. }
        | SetAppOverride { .. }
        | ClearAppOverride { .. }) => pin_action_json(pin),
        SetNightLight { .. }
        | SetDpms { .. }
        | RequestLock
        | SwitchKeyboardLayout(_)
        | SetKeyboardLayoutIndex(_)
        | RequestSessionAction { .. }
        | ExecuteSessionAction(_) => system_action_json(action),
        ShowPanel(_)
        | HidePanel(_)
        | TogglePanel(_)
        | ToggleLauncher(_)
        | ShowLauncher(_)
        | HideLauncher
        | SetPanelVisibility { .. }
        | SetKeyboardMode { .. }
        | OpenModal { .. }
        | DismissPopout
        | ShowTooltip { .. }
        | SyncBarTooltip { .. }
        | HideTooltip { .. }
        | OpenCaptureOverlay(_)
        | CloseCaptureOverlay
        | CaptureRequest { .. } => overlay_action_json(action),
        SetWindowHdr { .. }
        | SaveWindowHdr { .. }
        | ResetWindowHdr { .. }
        | SetOutputHdr { .. }
        | SetOutputHdrEnabled { .. }
        | ConfirmOutputHdr { .. }
        | SetHdrAbCompare { .. } => hdr_action_json(action),
        other => simple_action_json(other),
    }
}

fn simple_action_json(action: &ShellAction) -> Value {
    use ShellAction::*;
    match action {
        ReloadTheme => json!({ "kind": "ReloadTheme" }),
        ApplyThemePreset(name) => json!({ "kind": "ApplyThemePreset", "name": name }),
        OpenSettings(page) => json!({ "kind": "OpenSettings", "page": page }),
        SimulateUserActivity => json!({ "kind": "SimulateUserActivity" }),
        RequestRedraw => json!({ "kind": "RequestRedraw" }),
        CopyToClipboard { text, feedback } => {
            json!({ "kind": "CopyToClipboard", "text": text, "feedback": feedback })
        }
        RunCommand { command, terminal } => {
            json!({ "kind": "RunCommand", "command": command, "terminal": terminal })
        }
        Quit => json!({ "kind": "Quit" }),
        QuitSession => json!({ "kind": "QuitSession" }),
        _ => json!({ "kind": "Unknown" }),
    }
}

fn workspace_action_json(action: &ShellAction) -> Value {
    use ShellAction::*;
    match action {
        SwitchWorkspace(id) => json!({ "kind": "SwitchWorkspace", "id": id }),
        SwitchWorkspaceOnOutput {
            output_name,
            workspace_id,
        } => {
            json!({ "kind": "SwitchWorkspaceOnOutput", "output": output_name, "id": workspace_id })
        }
        CycleLayout => json!({ "kind": "CycleLayout" }),
        CycleLayoutOnOutput(output_name) => {
            json!({ "kind": "CycleLayoutOnOutput", "output": output_name })
        }
        SetLayout(id) => json!({ "kind": "SetLayout", "id": id }),
        SetLayoutOnOutput {
            output_name,
            layout_id,
        } => json!({ "kind": "SetLayoutOnOutput", "output": output_name, "id": layout_id }),
        FocusWindow(id) => json!({ "kind": "FocusWindow", "id": id }),
        RetryResumeWindow(id) => json!({ "kind": "RetryResumeWindow", "id": id }),
        CloseWindow(id) => json!({ "kind": "CloseWindow", "id": id }),
        ToggleFloat(id) => json!({ "kind": "ToggleFloat", "id": id }),
        _ => unreachable!("only workspace actions are routed here"),
    }
}

fn hdr_action_json(action: &ShellAction) -> Value {
    use ShellAction::*;
    match action {
        SetWindowHdr {
            window_id,
            patch_json,
        } => {
            json!({ "kind": "SetWindowHdr", "window_id": window_id, "patch_json": patch_json })
        }
        SaveWindowHdr {
            window_id,
            scope,
            label,
            output_scoped,
        } => json!({
            "kind": "SaveWindowHdr",
            "window_id": window_id,
            "scope": scope,
            "label": label,
            "output_scoped": output_scoped,
        }),
        ResetWindowHdr {
            window_id,
            delete_saved,
        } => {
            json!({ "kind": "ResetWindowHdr", "window_id": window_id, "delete_saved": delete_saved })
        }
        SetOutputHdr {
            output_name,
            patch_json,
        } => {
            json!({ "kind": "SetOutputHdr", "output_name": output_name, "patch_json": patch_json })
        }
        SetOutputHdrEnabled {
            output_name,
            enabled,
        } => {
            json!({ "kind": "SetOutputHdrEnabled", "output_name": output_name, "enabled": enabled })
        }
        ConfirmOutputHdr { output_name, keep } => {
            json!({ "kind": "ConfirmOutputHdr", "output_name": output_name, "keep": keep })
        }
        SetHdrAbCompare { window_id, bypass } => {
            json!({ "kind": "SetHdrAbCompare", "window_id": window_id, "bypass": bypass })
        }
        _ => unreachable!("only HDR actions are routed here"),
    }
}

fn overlay_action_json(action: &ShellAction) -> Value {
    use ShellAction::*;
    match action {
        ShowPanel(id) => json!({ "kind": "ShowPanel", "id": id }),
        HidePanel(id) => json!({ "kind": "HidePanel", "id": id }),
        TogglePanel(id) => json!({ "kind": "TogglePanel", "id": id }),
        ToggleLauncher(route) => {
            json!({ "kind": "ToggleLauncher", "route": route })
        }
        ShowLauncher(route) => json!({ "kind": "ShowLauncher", "route": route }),
        HideLauncher => json!({ "kind": "HideLauncher" }),
        SetPanelVisibility { id, visible } => {
            json!({ "kind": "SetPanelVisibility", "id": id, "visible": visible })
        }
        SetKeyboardMode { id, mode } => {
            json!({ "kind": "SetKeyboardMode", "id": id, "mode": mode })
        }
        OpenModal { modal_id, args } => {
            json!({ "kind": "OpenModal", "id": modal_id, "args": args })
        }
        DismissPopout => json!({ "kind": "DismissPopout" }),
        SyncBarTooltip { owner, text, .. } => {
            json!({ "kind": "SyncBarTooltip", "owner": owner, "text": text })
        }
        HideTooltip { owner } => {
            json!({ "kind": "HideTooltip", "owner": owner })
        }
        ShowTooltip {
            owner,
            text,
            anchor_rect,
            monitor_name,
            monitor_global_id,
            is_panel,
        } => {
            json!({
                "kind": "ShowTooltip",
                "owner": owner,
                "text": text,
                "anchor_rect": anchor_rect,
                "monitor_name": monitor_name,
                "monitor_global_id": monitor_global_id,
                "is_panel": is_panel,
            })
        }
        OpenCaptureOverlay(mode) => {
            json!({ "kind": "OpenCaptureOverlay", "mode": mode })
        }
        CloseCaptureOverlay => json!({ "kind": "CloseCaptureOverlay" }),
        CaptureRequest { action, args_json } => {
            json!({ "kind": "CaptureRequest", "action": action, "args_json": args_json })
        }
        _ => unreachable!("only overlay actions are routed here"),
    }
}

fn system_action_json(action: &ShellAction) -> Value {
    use ShellAction::*;
    match action {
        SetNightLight {
            enabled,
            temperature_k,
            mode,
        } => {
            json!({
                "kind": "SetNightLight",
                "enabled": enabled,
                "temperature_k": temperature_k,
                "mode": mode,
            })
        }
        SetDpms { mode, output_name } => {
            json!({
                "kind": "SetDpms",
                "mode": mode,
                "output_name": output_name,
            })
        }
        RequestLock => json!({ "kind": "RequestLock" }),
        SwitchKeyboardLayout(delta) => {
            json!({ "kind": "SwitchKeyboardLayout", "delta": delta })
        }
        SetKeyboardLayoutIndex(index) => {
            json!({ "kind": "SetKeyboardLayoutIndex", "index": index })
        }
        RequestSessionAction {
            action,
            skip_confirm,
        } => {
            json!({
                "kind": "RequestSessionAction",
                "action": action,
                "skip_confirm": skip_confirm,
            })
        }
        ExecuteSessionAction(action) => {
            json!({ "kind": "ExecuteSessionAction", "action": action })
        }
        _ => unreachable!("only system actions are routed here"),
    }
}

fn apply_pin_action(hub: &ServiceHub, action: ShellAction) {
    match action {
        ShellAction::PinItem(item_id) => {
            let _ = hub.pin_item(&item_id);
        }
        ShellAction::UnpinItem(item_id) => {
            let _ = hub.unpin_item(&item_id);
        }
        ShellAction::RestorePin(removed) => {
            let _ = hub.restore_pin(&removed);
        }
        ShellAction::MovePin { item_id, delta } => {
            let _ = hub.move_pin(&item_id, delta);
        }
        ShellAction::ReorderPin {
            item_id,
            target_id,
            after,
        } => {
            let _ = hub.reorder_pin(&item_id, &target_id, after);
        }
        ShellAction::SetAppOverride {
            desktop_id,
            override_value,
            ..
        } => {
            let _ = hub.set_app_override(&desktop_id, override_value);
        }
        ShellAction::ClearAppOverride { desktop_id, .. } => {
            let _ = hub.clear_app_override(&desktop_id);
        }
        _ => unreachable!("only pin actions are routed here"),
    }
}

fn pin_action_json(action: &ShellAction) -> Value {
    match action {
        ShellAction::PinItem(id) => json!({ "kind": "PinItem", "id": id }),
        ShellAction::UnpinItem(id) => json!({ "kind": "UnpinItem", "id": id }),
        ShellAction::RestorePin(removed) => json!({
            "kind": "RestorePin",
            "id": removed.id,
            "label": removed.label,
            "folder_id": removed.folder_id,
            "index": removed.index,
        }),
        ShellAction::MovePin { item_id, delta } => json!({
            "kind": "MovePin",
            "id": item_id,
            "delta": delta,
        }),
        ShellAction::ReorderPin {
            item_id,
            target_id,
            after,
        } => json!({
            "kind": "ReorderPin",
            "id": item_id,
            "target_id": target_id,
            "after": after,
        }),
        ShellAction::SetAppOverride {
            desktop_id,
            override_value,
            generation,
        } => json!({
            "kind": "SetAppOverride",
            "desktop_id": desktop_id,
            "override_value": override_value,
            "generation": generation,
        }),
        ShellAction::ClearAppOverride {
            desktop_id,
            generation,
        } => json!({
            "kind": "ClearAppOverride",
            "desktop_id": desktop_id,
            "generation": generation,
        }),
        _ => unreachable!("only pin actions are routed here"),
    }
}

fn file_action_json(action: &ShellAction) -> Value {
    match action {
        ShellAction::LaunchApp {
            program,
            args,
            terminal,
            desktop_id,
        } => {
            json!({ "kind": "LaunchApp", "program": program, "args": args, "terminal": terminal, "desktop_id": desktop_id })
        }
        ShellAction::OpenFile(path) => json!({ "kind": "OpenFile", "path": path }),
        ShellAction::RemoveRecentFile(path) => json!({ "kind": "RemoveRecentFile", "path": path }),
        ShellAction::AnnotateScreenshot(path) => {
            json!({ "kind": "AnnotateScreenshot", "path": path })
        }
        _ => unreachable!("only file actions are routed here"),
    }
}
