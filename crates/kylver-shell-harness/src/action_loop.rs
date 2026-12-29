// SPDX-License-Identifier: MIT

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

#[derive(Clone, Copy, Debug)]
pub struct PanelOpenGeometry {
    pub output_size: (f32, f32),
    pub bar_edge: BarEdge,
    pub bar_thickness: f32,
    pub floating: bool,
}

#[derive(Debug)]
pub struct HarnessActionLoop {
    rx: mpsc::Receiver<ShellAction>,
    pub dispatched_actions: VecDeque<Value>,
    pub launcher_visible: bool,
    pub panel_visible: bool,
    pub modal_visible: bool,
    pub toasts_visible: bool,
    pub capture_hud_visible: bool,
    pub active_tooltip: Option<(String, String)>,
    compositor_state: Option<CompositorSnapshot>,
}

fn resolve_native_modal_request(
    modal_id_or_alias: &str,
) -> Option<(String, kylver_luau::ModalSpec, Option<String>)> {
    let id = if kylver_shell_ui::is_theme_picker_id(modal_id_or_alias) {
        kylver_shell_ui::THEME_PICKER_MODAL_ID
    } else if kylver_shell_ui::is_wallpaper_picker_id(modal_id_or_alias) {
        kylver_shell_ui::WALLPAPER_PICKER_MODAL_ID
    } else {
        return None;
    };
    let spec = kylver_luau::ModalSpec {
        placement: kylver_luau::ModalPlacement::Center,
        max_width_fraction: 0.94,
        max_height_fraction: 0.85,
        keys: kylver_luau::ModalKeyPolicy::Exclusive,
        backdrop_dim: true,
        dismiss_on_outside_click: true,
        dismiss_on_escape: false,
        chrome: kylver_luau::ModalChrome::Frameless,
        preload_on_start: true,
        ..kylver_luau::ModalSpec::default()
    };
    let alias = (!modal_id_or_alias.trim().eq_ignore_ascii_case(id))
        .then(|| modal_id_or_alias.trim().to_owned());
    Some((id.to_owned(), spec, alias))
}

fn resolve_modal_request(
    mgr: &ExtensionManager,
    modal_id_or_alias: &str,
) -> Option<(String, kylver_luau::ModalSpec, Option<String>)> {
    if let Some(native) = resolve_native_modal_request(modal_id_or_alias) {
        return Some(native);
    }
    let norm = modal_id_or_alias.trim().to_ascii_lowercase();
    mgr.list_extensions().into_iter().find_map(|ext| {
        let spec = ext.manifest.effective_modal_spec()?;
        if ext.id.eq_ignore_ascii_case(&norm) {
            return Some((ext.id, spec, None));
        }
        let alias = spec
            .commands
            .iter()
            .find(|alias| alias.trim().eq_ignore_ascii_case(&norm))
            .map(|alias| alias.trim().to_owned())?;
        Some((ext.id, spec, Some(alias)))
    })
}

fn normalize_modal_args(mut args: Value, matched_alias: Option<String>) -> Value {
    let Some(alias) = matched_alias else {
        return if args.is_object() { args } else { json!({}) };
    };
    match args.as_object_mut() {
        Some(obj) => {
            obj.entry("_command".to_owned())
                .or_insert_with(|| Value::String(alias));
            args
        }
        None => json!({ "_command": alias }),
    }
}

pub(crate) struct ModalOpenArgs<'a> {
    pub modal_id_or_alias: &'a str,
    pub args: Value,
    pub extensions: Option<&'a Arc<Mutex<ExtensionManager>>>,
    pub active_modal: &'a ActiveModalState,
    pub popups: &'a Arc<Mutex<PopupCoordinator>>,
}

impl HarnessActionLoop {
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

    pub fn set_compositor_state(&mut self, snapshot: CompositorSnapshot) {
        self.compositor_state = Some(snapshot);
    }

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

    pub fn open_extension_modal(
        &mut self,
        modal_id_or_alias: &str,
        extensions: Option<&Arc<Mutex<ExtensionManager>>>,
        active_modal: &ActiveModalState,
        popups: &Arc<Mutex<PopupCoordinator>>,
    ) -> bool {
        self.open_extension_modal_with_args(ModalOpenArgs {
            modal_id_or_alias,
            args: json!({}),
            extensions,
            active_modal,
            popups,
        })
    }

    fn open_native_modal(&mut self, request: &ModalOpenArgs<'_>) -> bool {
        let Some((ext_id, spec, matched_alias)) =
            resolve_native_modal_request(request.modal_id_or_alias)
        else {
            return false;
        };
        let args = normalize_modal_args(request.args.clone(), matched_alias);
        self.dismiss_popout(request.popups);
        let target_window_id = self
            .compositor_state
            .as_ref()
            .and_then(|comp| comp.focused_window_id);
        request.active_modal.set_with_target(
            ActiveModal {
                ext_id,
                args,
                monitor: Some("DP-1".to_owned()),
                spec,
            },
            target_window_id,
        );
        self.modal_visible = true;
        true
    }

    fn build_modal_ctx(&self, args: Value) -> ModalCtx {
        ModalCtx {
            monitor_name: "DP-1".to_owned(),
            monitor_width: 1440,
            monitor_height: 900,
            scale: 1.0,
            font_scale: 1.0,
            corner_radius: 12.0,
            card_border_width: 1.0,
            reduce_motion: false,
            is_light: false,
            emoji_font: kylver_kit::fonts::has_emoji_font(),
            caps_lock: self
                .compositor_state
                .as_ref()
                .is_some_and(|c| c.keyboard_locks.caps_lock),
            xkb_layout: self
                .compositor_state
                .as_ref()
                .map(|c| kylver_shell_core::resolve_modal_xkb_layout(&c.input.keyboard))
                .unwrap_or_else(|| "US".to_owned()),
            open_generation: 1,
            args,
        }
    }

    pub(crate) fn open_extension_modal_with_args(&mut self, request: ModalOpenArgs<'_>) -> bool {
        if self.open_native_modal(&request) {
            return true;
        }
        let Some(ext_mgr) = request.extensions else {
            return false;
        };
        let mut mgr = ext_mgr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some((ext_id, spec, matched_alias)) =
            resolve_modal_request(&mgr, request.modal_id_or_alias)
        else {
            return false;
        };
        let args = normalize_modal_args(request.args, matched_alias);
        self.dismiss_popout(request.popups);
        let modal_ctx = self.build_modal_ctx(args.clone());
        let target_window_id = self
            .compositor_state
            .as_ref()
            .and_then(|comp| comp.focused_window_id);
        let _ = mgr.on_modal_open(&ext_id, args.clone(), &modal_ctx);
        request.active_modal.set_with_target(
            ActiveModal {
                ext_id,
                args,
                monitor: Some("DP-1".to_owned()),
                spec,
            },
            target_window_id,
        );
        self.modal_visible = true;
        true
    }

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
            | ClearAppOverride { .. }
            | SetAppHidden { .. }) => apply_pin_action(hub, pin),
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
            PasteToWindow { window_id, .. } => {
                if let Some(comp) = &mut self.compositor_state
                    && comp.windows.iter().any(|w| w.id == window_id)
                {
                    compositor::apply(comp, FocusWindow(window_id), hub);
                }
            }
            SetKeyboardMode { .. }
            | LaunchApp { .. }
            | LaunchAppOnDiscreteGpu { .. }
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
        PasteToWindow {
            window_id,
            entry_id,
        } => {
            json!({ "kind": "PasteToWindow", "window_id": window_id, "entry_id": entry_id })
        }
        launch @ (LaunchApp { .. }
        | LaunchAppOnDiscreteGpu { .. }
        | OpenFile(_)
        | RemoveRecentFile(_)
        | AnnotateScreenshot(_)) => file_action_json(launch),
        pin @ (PinItem(_)
        | UnpinItem(_)
        | RestorePin(_)
        | MovePin { .. }
        | ReorderPin { .. }
        | SetAppOverride { .. }
        | ClearAppOverride { .. }
        | SetAppHidden { .. }) => pin_action_json(pin),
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
        ShellAction::SetAppHidden { desktop_id, hidden } => {
            let _ = hub.set_app_hidden(&desktop_id, hidden);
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
        ShellAction::SetAppHidden { desktop_id, hidden } => json!({
            "kind": "SetAppHidden",
            "desktop_id": desktop_id,
            "hidden": hidden,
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
        ShellAction::LaunchAppOnDiscreteGpu {
            program,
            args,
            terminal,
            desktop_id,
        } => {
            json!({ "kind": "LaunchAppOnDiscreteGpu", "program": program, "args": args, "terminal": terminal, "desktop_id": desktop_id })
        }
        ShellAction::OpenFile(path) => json!({ "kind": "OpenFile", "path": path }),
        ShellAction::RemoveRecentFile(path) => json!({ "kind": "RemoveRecentFile", "path": path }),
        ShellAction::AnnotateScreenshot(path) => {
            json!({ "kind": "AnnotateScreenshot", "path": path })
        }
        _ => unreachable!("only file actions are routed here"),
    }
}
