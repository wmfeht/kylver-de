//! In-process [`ShellAction`] reducer and overlay state coordinator for the headless harness.
//!
//! Replaces the Wayland compositor + `ShellHost` event loop when running bar and widget surfaces
//! headlessly inside a single Rune `App<ComponentHost>`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;

use kylver_luau::{ExtensionManager, ModalCtx};
use kylver_protocol::ipc::CompositorSnapshot;
use kylver_services::ServiceHub;
use kylver_shell_core::{
    ActiveModal, ActiveModalState, BarAnchorRegistry, BarEdge, BarSection, CAPTURE_HUD_SURFACE_ID,
    DEFAULT_LAUNCHER_PANEL_ID, LUAU_MODAL_SURFACE_ID, LUAU_PANEL_SURFACE_ID,
    NOTIFICATION_TOAST_SURFACE_ID, PopoutKind, PopupCardSpec, PopupCoordinator, ShellAction,
    ShellDispatcher, fallback_anchor_for_section,
};
use serde_json::{Value, json};

const MAX_RECORDED_ACTIONS: usize = 256;

/// Layout geometry passed to [`HarnessActionLoop::open_extension_panel`].
#[derive(Clone, Copy, Debug)]
pub struct PanelOpenGeometry {
    /// Logical monitor size `(width, height)` in points.
    pub output_size: (f32, f32),
    /// Active status bar edge.
    pub bar_edge: BarEdge,
    /// Status bar thickness in logical points.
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
        dispatcher: &ShellDispatcher,
    ) -> bool {
        let mut changed = false;
        while let Ok(action) = self.rx.try_recv() {
            self.record_action(&action);
            changed = true;
            self.apply_action(action, hub, extensions, popups, active_modal, dispatcher);
        }
        changed
    }

    /// Opens an anchored popup panel for `ext_id` using its recorded [`BarAnchorRegistry`] bounds
    /// (falling back to the right bar section when layout anchors haven't been recorded yet).
    pub fn open_extension_panel(
        &mut self,
        ext_id: &str,
        geometry: PanelOpenGeometry,
        anchors: &BarAnchorRegistry,
        popups: &Arc<Mutex<PopupCoordinator>>,
    ) {
        let anchor_entry = anchors.any_for_owner(ext_id);
        let section = anchor_entry
            .as_ref()
            .map_or(BarSection::Right, |a| a.section);
        let anchor_rect = anchor_entry.map_or_else(
            || {
                fallback_anchor_for_section(
                    section,
                    geometry.bar_edge,
                    geometry.bar_thickness,
                    geometry.floating.then_some((8.0, 6.0)),
                    8.0,
                    geometry.output_size,
                )
            },
            |a| a.rect,
        );

        let spec = PopupCardSpec {
            panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
            owner_id: ext_id.to_owned(),
            section,
            anchor_rect,
            size: (360.0, 420.0),
            max_height: None,
            bar_edge: geometry.bar_edge,
            bar_thickness: geometry.bar_thickness,
            gaps_out: 8.0,
            monitor_size: geometry.output_size,
            monitor_global_id: Some(1),
            outside_click_dismiss: true,
        };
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
        let _ = popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .dismiss();
        self.panel_visible = false;

        let modal_ctx = ModalCtx {
            monitor_name: "DP-1".to_owned(),
            monitor_width: 1440,
            monitor_height: 900,
            scale: 1.0,
            font_scale: 1.0,
            corner_radius: 12.0,
            reduce_motion: false,
            is_light: false,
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

    fn apply_action(
        &mut self,
        action: ShellAction,
        hub: &ServiceHub,
        extensions: Option<&Arc<Mutex<ExtensionManager>>>,
        popups: &Arc<Mutex<PopupCoordinator>>,
        active_modal: &ActiveModalState,
        _dispatcher: &ShellDispatcher,
    ) {
        match action {
            ShellAction::SwitchWorkspace(ws_id) => {
                if let Some(comp) = self.compositor_state.as_mut() {
                    comp.active_workspace = ws_id;
                    let mut found = false;
                    for ws in &mut comp.workspaces {
                        ws.active = ws.id == ws_id;
                        if ws.active {
                            found = true;
                            ws.urgent = false;
                            if !ws.layout_id.is_empty() {
                                comp.active_layout = ws.layout_id.clone();
                            }
                        }
                    }
                    if !found {
                        comp.workspaces
                            .push(kylver_protocol::ipc::WorkspaceSnapshot {
                                id: ws_id,
                                name: ws_id.to_string(),
                                layout_id: comp.active_layout.clone(),
                                window_count: 0,
                                active: true,
                                urgent: false,
                            });
                    }
                    let focused = comp
                        .windows
                        .iter()
                        .find(|w| w.workspace_id == ws_id)
                        .map(|w| w.id);
                    comp.focused_window_id = focused;
                    for win in &mut comp.windows {
                        win.focused = Some(win.id) == focused;
                    }
                    hub.update_compositor_snapshot(comp.clone());
                }
            }
            ShellAction::CycleLayout => {
                if let Some(comp) = self.compositor_state.as_mut()
                    && !comp.available_layouts.is_empty()
                {
                    let cur_idx = comp
                        .available_layouts
                        .iter()
                        .position(|l| l == &comp.active_layout)
                        .unwrap_or(0);
                    let next = comp.available_layouts[(cur_idx + 1) % comp.available_layouts.len()]
                        .clone();
                    comp.active_layout = next.clone();
                    for ws in &mut comp.workspaces {
                        if ws.id == comp.active_workspace || ws.active {
                            ws.layout_id = next.clone();
                        }
                    }
                    hub.update_compositor_snapshot(comp.clone());
                }
            }
            ShellAction::SetLayout(layout_id) => {
                if let Some(comp) = self.compositor_state.as_mut() {
                    comp.active_layout = layout_id.clone();
                    for ws in &mut comp.workspaces {
                        if ws.id == comp.active_workspace || ws.active {
                            ws.layout_id = layout_id.clone();
                        }
                    }
                    hub.update_compositor_snapshot(comp.clone());
                }
            }
            ShellAction::FocusWindow(win_id) => {
                if let Some(comp) = self.compositor_state.as_mut()
                    && let Some(target_ws) = comp
                        .windows
                        .iter()
                        .find(|w| w.id == win_id)
                        .map(|w| w.workspace_id)
                {
                    comp.focused_window_id = Some(win_id);
                    comp.active_workspace = target_ws;
                    for ws in &mut comp.workspaces {
                        ws.active = ws.id == target_ws;
                    }
                    for win in &mut comp.windows {
                        win.focused = win.id == win_id;
                    }
                    hub.update_compositor_snapshot(comp.clone());
                }
            }
            ShellAction::CloseWindow(win_id) => {
                if let Some(comp) = self.compositor_state.as_mut() {
                    comp.windows.retain(|w| w.id != win_id);
                    if comp.focused_window_id == Some(win_id) {
                        comp.focused_window_id = comp
                            .windows
                            .iter()
                            .find(|w| w.workspace_id == comp.active_workspace)
                            .map(|w| w.id);
                    }
                    for ws in &mut comp.workspaces {
                        ws.window_count = comp
                            .windows
                            .iter()
                            .filter(|w| w.workspace_id == ws.id)
                            .count();
                    }
                    hub.update_compositor_snapshot(comp.clone());
                }
            }
            ShellAction::ToggleFloat(win_id) => {
                if let Some(comp) = self.compositor_state.as_mut() {
                    for win in &mut comp.windows {
                        if win.id == win_id {
                            win.floating = !win.floating;
                        }
                    }
                    hub.update_compositor_snapshot(comp.clone());
                }
            }
            ShellAction::ReloadTheme => {
                let _ = hub.reload_theme();
            }
            ShellAction::ApplyThemePreset(preset) => {
                let _ = hub.apply_theme_preset(&preset);
            }
            ShellAction::ShowPanel(id) => self.set_panel_visibility(&id, true),
            ShellAction::HidePanel(id) => self.set_panel_visibility(&id, false),
            ShellAction::TogglePanel(id) => {
                let cur = self.is_panel_visible(&id);
                self.set_panel_visibility(&id, !cur);
            }
            ShellAction::SetPanelVisibility { id, visible } => {
                self.set_panel_visibility(&id, visible);
            }
            ShellAction::ToggleLauncher(_) => {
                self.launcher_visible = !self.launcher_visible;
            }
            ShellAction::ShowLauncher(_) => {
                self.launcher_visible = true;
            }
            ShellAction::HideLauncher => {
                self.launcher_visible = false;
            }
            ShellAction::OpenModal { modal_id, .. } => {
                let _ = self.open_extension_modal(&modal_id, extensions, active_modal, popups);
            }
            ShellAction::DismissPopout => {
                let _ = popups
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .dismiss();
                self.panel_visible = false;
            }
            ShellAction::ShowTooltip { owner, text, .. } => {
                self.active_tooltip = Some((owner, text));
            }
            ShellAction::HideTooltip { owner } => {
                if owner.is_none()
                    || self
                        .active_tooltip
                        .as_ref()
                        .is_some_and(|(cur, _)| owner.as_deref() == Some(cur.as_str()))
                {
                    self.active_tooltip = None;
                }
            }
            ShellAction::PinItem(item_id) => {
                let _ = hub.pin_item(&item_id);
            }
            ShellAction::UnpinItem(item_id) => {
                let _ = hub.unpin_item(&item_id);
            }
            ShellAction::SwitchKeyboardLayout(delta) => {
                if let Some(comp) = self.compositor_state.as_mut()
                    && !comp.input.keyboard.layouts.is_empty()
                {
                    let len = comp.input.keyboard.layouts.len() as i64;
                    let cur = i64::from(comp.input.keyboard.active_index);
                    let next_idx = (cur + i64::from(delta)).rem_euclid(len) as usize;
                    if let Some(entry) = comp.input.keyboard.layouts.get(next_idx).cloned() {
                        comp.input.keyboard.active_index = entry.index;
                        comp.input.keyboard.active_name = entry.name;
                        comp.input.keyboard.active_short_code = entry.short_code;
                        hub.update_compositor_snapshot(comp.clone());
                    }
                }
            }
            ShellAction::SetKeyboardLayoutIndex(index) => {
                if let Some(comp) = self.compositor_state.as_mut()
                    && let Some(entry) = comp
                        .input
                        .keyboard
                        .layouts
                        .iter()
                        .find(|entry| entry.index == index)
                        .or_else(|| comp.input.keyboard.layouts.get(index as usize))
                        .cloned()
                {
                    comp.input.keyboard.active_index = entry.index;
                    comp.input.keyboard.active_name = entry.name;
                    comp.input.keyboard.active_short_code = entry.short_code;
                    hub.update_compositor_snapshot(comp.clone());
                }
            }
            ShellAction::SetKeyboardMode { .. }
            | ShellAction::LaunchApp { .. }
            | ShellAction::OpenFile(_)
            | ShellAction::OpenCaptureOverlay(_)
            | ShellAction::CloseCaptureOverlay
            | ShellAction::CaptureRequest { .. }
            | ShellAction::OpenSettings(_)
            | ShellAction::SetNightLight { .. }
            | ShellAction::SetDpms { .. }
            | ShellAction::RequestLock
            | ShellAction::RequestSessionAction { .. }
            | ShellAction::ExecuteSessionAction(_)
            | ShellAction::SimulateUserActivity
            | ShellAction::RequestRedraw
            | ShellAction::CopyToClipboard { .. }
            | ShellAction::RunCommand { .. }
            | ShellAction::Quit
            | ShellAction::QuitSession => {}
        }
    }

    fn is_panel_visible(&self, id: &str) -> bool {
        match id {
            LUAU_PANEL_SURFACE_ID => self.panel_visible,
            LUAU_MODAL_SURFACE_ID => self.modal_visible,
            NOTIFICATION_TOAST_SURFACE_ID => self.toasts_visible,
            CAPTURE_HUD_SURFACE_ID => self.capture_hud_visible,
            DEFAULT_LAUNCHER_PANEL_ID => self.launcher_visible,
            _ => false,
        }
    }

    fn set_panel_visibility(&mut self, id: &str, visible: bool) {
        match id {
            LUAU_PANEL_SURFACE_ID => self.panel_visible = visible,
            LUAU_MODAL_SURFACE_ID => self.modal_visible = visible,
            NOTIFICATION_TOAST_SURFACE_ID => self.toasts_visible = visible,
            CAPTURE_HUD_SURFACE_ID => self.capture_hud_visible = visible,
            DEFAULT_LAUNCHER_PANEL_ID => self.launcher_visible = visible,
            _ => {}
        }
    }
}

fn action_to_json(action: &ShellAction) -> Value {
    match action {
        ShellAction::SwitchWorkspace(id) => json!({ "kind": "SwitchWorkspace", "id": id }),
        ShellAction::CycleLayout => json!({ "kind": "CycleLayout" }),
        ShellAction::SetLayout(id) => json!({ "kind": "SetLayout", "id": id }),
        ShellAction::FocusWindow(id) => json!({ "kind": "FocusWindow", "id": id }),
        ShellAction::CloseWindow(id) => json!({ "kind": "CloseWindow", "id": id }),
        ShellAction::ToggleFloat(id) => json!({ "kind": "ToggleFloat", "id": id }),
        ShellAction::ReloadTheme => json!({ "kind": "ReloadTheme" }),
        ShellAction::ShowPanel(id) => json!({ "kind": "ShowPanel", "id": id }),
        ShellAction::HidePanel(id) => json!({ "kind": "HidePanel", "id": id }),
        ShellAction::TogglePanel(id) => json!({ "kind": "TogglePanel", "id": id }),
        ShellAction::ToggleLauncher(route) => {
            json!({ "kind": "ToggleLauncher", "route": route })
        }
        ShellAction::ShowLauncher(route) => json!({ "kind": "ShowLauncher", "route": route }),
        ShellAction::HideLauncher => json!({ "kind": "HideLauncher" }),
        ShellAction::SetPanelVisibility { id, visible } => {
            json!({ "kind": "SetPanelVisibility", "id": id, "visible": visible })
        }
        ShellAction::SetKeyboardMode { id, mode } => {
            json!({ "kind": "SetKeyboardMode", "id": id, "mode": mode })
        }
        ShellAction::LaunchApp {
            program,
            args,
            terminal,
        } => {
            json!({ "kind": "LaunchApp", "program": program, "args": args, "terminal": terminal })
        }
        ShellAction::OpenFile(path) => json!({ "kind": "OpenFile", "path": path }),
        ShellAction::PinItem(id) => json!({ "kind": "PinItem", "id": id }),
        ShellAction::UnpinItem(id) => json!({ "kind": "UnpinItem", "id": id }),
        ShellAction::ApplyThemePreset(name) => {
            json!({ "kind": "ApplyThemePreset", "name": name })
        }
        ShellAction::OpenModal { modal_id, args } => {
            json!({ "kind": "OpenModal", "id": modal_id, "args": args })
        }
        ShellAction::DismissPopout => json!({ "kind": "DismissPopout" }),
        ShellAction::ShowTooltip {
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
        ShellAction::HideTooltip { owner } => {
            json!({ "kind": "HideTooltip", "owner": owner })
        }
        ShellAction::OpenCaptureOverlay(mode) => {
            json!({ "kind": "OpenCaptureOverlay", "mode": mode })
        }
        ShellAction::CloseCaptureOverlay => json!({ "kind": "CloseCaptureOverlay" }),
        ShellAction::CaptureRequest { action, args_json } => {
            json!({ "kind": "CaptureRequest", "action": action, "args_json": args_json })
        }
        ShellAction::OpenSettings(page) => {
            json!({ "kind": "OpenSettings", "page": page })
        }
        ShellAction::SetNightLight {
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
        ShellAction::SetDpms { mode, output_name } => {
            json!({
                "kind": "SetDpms",
                "mode": mode,
                "output_name": output_name,
            })
        }
        ShellAction::RequestLock => json!({ "kind": "RequestLock" }),
        ShellAction::SwitchKeyboardLayout(delta) => {
            json!({ "kind": "SwitchKeyboardLayout", "delta": delta })
        }
        ShellAction::SetKeyboardLayoutIndex(index) => {
            json!({ "kind": "SetKeyboardLayoutIndex", "index": index })
        }
        ShellAction::RequestSessionAction {
            action,
            skip_confirm,
        } => {
            json!({
                "kind": "RequestSessionAction",
                "action": action,
                "skip_confirm": skip_confirm,
            })
        }
        ShellAction::ExecuteSessionAction(action) => {
            json!({ "kind": "ExecuteSessionAction", "action": action })
        }
        ShellAction::SimulateUserActivity => json!({ "kind": "SimulateUserActivity" }),
        ShellAction::RequestRedraw => json!({ "kind": "RequestRedraw" }),
        ShellAction::CopyToClipboard { text, feedback } => {
            json!({ "kind": "CopyToClipboard", "text": text, "feedback": feedback })
        }
        ShellAction::RunCommand { command, terminal } => {
            json!({ "kind": "RunCommand", "command": command, "terminal": terminal })
        }
        ShellAction::Quit => json!({ "kind": "Quit" }),
        ShellAction::QuitSession => json!({ "kind": "QuitSession" }),
    }
}
