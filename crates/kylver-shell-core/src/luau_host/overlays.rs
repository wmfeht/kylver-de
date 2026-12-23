// SPDX-License-Identifier: MIT

//! Panel placement, modal ownership and deferred lifecycle callbacks.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use kylver_luau::{HostResult, ModalCtx, ModalSpec, UiCommand};
use kylver_services::{BarConfig, ConsentPrompt, ConsentPurpose, ShellSnapshot};
use serde_json::{Value, json};

use super::{
    DEFAULT_LUAU_PANEL_SIZE, LUAU_MODAL_SURFACE_ID, LUAU_PANEL_SURFACE_ID, RealHostBridge,
};
use crate::overlay_host::{
    BarAnchorRegistry, BarSection, PopoutKind, PopoutTransition, PopupCardSpec,
    fallback_anchor_for_section,
};
use crate::surface::{
    DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, ShellAction, bar_edge_span, base_bar_thickness,
};

fn popup_monitor_size(output: &kylver_protocol::ipc::OutputSummary) -> (f32, f32) {
    let scale = if output.scale_120 > 0 {
        output.scale_120 as f32 / 120.0
    } else {
        1.0
    };
    let (w, h) = match output.transform {
        1 | 3 => (output.height, output.width),
        _ => (output.width, output.height),
    };
    ((w as f32 / scale).max(320.0), (h as f32 / scale).max(240.0))
}

/// Active standalone modal descriptor shared between [`RealHostBridge`], [`crate::ShellHost`],
/// and the modal overlay surface.
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveModal {
    /// Extension ID owning the modal.
    pub ext_id: String,
    /// Structured JSON arguments passed to `on_open` / `render_modal`.
    pub args: Value,
    /// Optional target output connector name.
    pub monitor: Option<String>,
    /// Modal presentation specification from the extension manifest.
    pub spec: ModalSpec,
}

impl ActiveModal {
    pub fn is_protected(&self) -> bool {
        matches!(
            self.ext_id.as_str(),
            crate::host::POLKIT_MODAL_EXTENSION_ID
                | crate::host::PORTAL_PICKER_MODAL_EXTENSION_ID
                | "kylver.agent-consent"
        )
    }
}

/// Thread-safe handle storing the single currently active Luau modal (if any).
#[derive(Clone, Debug, Default)]
pub struct ActiveModalState {
    inner: Arc<Mutex<Option<ModalSlot>>>,
}

#[derive(Debug)]
struct ModalSlot {
    modal: ActiveModal,
    prompt: Option<ConsentPrompt>,
}

impl ActiveModalState {
    pub fn open_agent_consent(&self, prompt: ConsentPrompt) -> bool {
        let mut slot = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.is_some() {
            return false;
        }
        *slot = Some(ModalSlot {
            modal: ActiveModal {
                ext_id: "kylver.agent-consent".into(),
                args: Value::Null,
                monitor: None,
                spec: ModalSpec {
                    width: Some(500.0),
                    chrome: kylver_luau::ModalChrome::Card,
                    dismiss_on_outside_click: false,
                    ..Default::default()
                },
            },
            prompt: Some(prompt),
        });
        true
    }

    pub fn agent_consent(&self) -> Option<(u64, String, ConsentPurpose)> {
        let slot = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prompt = slot.as_ref()?.prompt.as_ref()?;
        Some((prompt.id(), prompt.caller().to_owned(), prompt.purpose()))
    }

    pub fn agent_consent_current(&self, id: u64) -> bool {
        let slot = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let check = slot
            .as_ref()
            .and_then(|s| s.prompt.as_ref())
            .filter(|prompt| prompt.id() == id)
            .map(ConsentPrompt::current_check);
        drop(slot);
        check.is_some_and(|current| current())
    }

    fn take_consent(&self, id: u64) -> Option<ConsentPrompt> {
        let mut slot = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.as_ref()?.prompt.as_ref()?.id() != id {
            return None;
        }
        slot.take()?.prompt
    }

    pub fn answer_agent_consent(&self, id: u64, allow: bool) -> bool {
        let Some(prompt) = self.take_consent(id) else {
            return false;
        };
        prompt.answer(allow);
        true
    }

    pub fn deny_agent_consent_by_user(&self, id: u64) -> bool {
        let Some(prompt) = self.take_consent(id) else {
            return false;
        };
        prompt.deny_by_user();
        true
    }

    pub fn deny_agent_consent(&self) -> bool {
        self.agent_consent()
            .is_some_and(|(id, ..)| self.answer_agent_consent(id, false))
    }

    /// Creates an empty [`ActiveModalState`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_protected(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|s| s.modal.is_protected())
    }

    /// Returns a clone of the currently active modal, if any.
    #[must_use]
    pub fn get(&self) -> Option<ActiveModal> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|s| s.modal.clone())
    }

    /// Sets the currently active modal, returning the previously active one if replaced.
    pub fn set(&self, modal: ActiveModal) -> Option<ActiveModal> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace(ModalSlot {
                modal,
                prompt: None,
            })
            .map(|s| s.modal)
    }

    /// Clears the active modal, returning it if one was open.
    pub fn clear(&self) -> Option<ActiveModal> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .map(|s| s.modal)
    }

    /// Clears the active modal only when owned by `ext_id`, returning `true` if cleared.
    pub fn clear_if_ext(&self, ext_id: &str) -> bool {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.as_ref().is_some_and(|s| s.modal.ext_id == ext_id) {
            *guard = None;
            true
        } else {
            false
        }
    }

    /// Returns `true` if a modal is currently active.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    /// Returns `true` if `ext_id` owns the currently active modal.
    #[must_use]
    pub fn is_active(&self, ext_id: &str) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|s| s.modal.ext_id == ext_id)
    }
}

struct PanelRequest {
    panel_id: Option<String>,
    monitor: Option<String>,
    toggle: bool,
    is_popup: bool,
}

struct ModalRequest {
    modal_id: String,
    args: Value,
    monitor: Option<String>,
    toggle: bool,
}

impl RealHostBridge {
    fn is_known_panel_extension(&self, id: &str) -> bool {
        self.modal_registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_panel_extension(id)
    }

    fn open_or_toggle_panel(&self, ext_id: &str, request: PanelRequest) -> HostResult<Value> {
        let PanelRequest {
            panel_id,
            monitor,
            toggle,
            is_popup,
        } = request;

        let requested = panel_id
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty());
        let (owner, content_panel_id) = match requested {
            None => (ext_id.to_owned(), None),
            Some(req) if req == ext_id => (ext_id.to_owned(), None),
            Some(req) if !is_popup && self.is_known_panel_extension(&req) => (req, None),
            Some(req) => (ext_id.to_owned(), Some(req)),
        };

        let spec = self.panel_spec(&owner, monitor.as_deref());

        let transition = {
            let mut popups = self
                .popups
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            popups.request_popout_with_content_id(
                PopoutKind::Card(spec),
                content_panel_id.clone(),
                toggle,
                Instant::now(),
            )
        };

        let visible = !matches!(transition, PopoutTransition::ToggledOff { .. });
        if visible {
            self.dispatcher
                .dispatch(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
        } else {
            self.dispatcher
                .dispatch(ShellAction::HidePanel(LUAU_PANEL_SURFACE_ID.to_owned()));
        }
        self.dispatcher.dispatch(ShellAction::RequestRedraw);

        Ok(json!({
            "panel_id": content_panel_id.as_deref().unwrap_or(&owner),
            "owner_id": owner,
            "visible": visible,
        }))
    }

    fn panel_spec(&self, owner: &str, monitor: Option<&str>) -> PopupCardSpec {
        let snap = self.hub.snapshot();
        // The global panel is mounted on the focused output. Never mix an
        // anchor on another display with that output's logical dimensions.
        let output = snap
            .compositor
            .focused_output()
            .or_else(|| snap.compositor.outputs().first());
        let monitor_size = output.map_or(
            (DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT),
            popup_monitor_size,
        );
        let name = output.map(|o| o.name.as_str()).or(monitor);
        self.bar_anchors
            .luau_panel_spec(owner, &snap, (name, monitor_size))
    }
}

fn popup_bar(snap: &ShellSnapshot) -> (&BarConfig, f32) {
    let config = &snap.config.bar;
    let thickness = base_bar_thickness(config.position)
        * (snap.theme.tokens.typography.base_size / 12.0)
        * config.bar_height_scale;
    (config, thickness)
}

impl BarAnchorRegistry {
    /// Resolve a Luau popup in the logical coordinate space of its host output.
    #[must_use]
    pub fn luau_panel_spec(
        &self,
        owner: &str,
        snap: &ShellSnapshot,
        output: (Option<&str>, (f32, f32)),
    ) -> PopupCardSpec {
        self.luau_panel_spec_for_bar(owner, popup_bar(snap), output)
    }

    /// Resolve a popup for a host supplying the bar configuration and raw
    /// chrome thickness directly, without a shell snapshot.
    #[must_use]
    pub fn luau_panel_spec_for_bar(
        &self,
        owner: &str,
        bar: (&BarConfig, f32),
        output: (Option<&str>, (f32, f32)),
    ) -> PopupCardSpec {
        let mut card = PopupCardSpec {
            panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
            owner_id: owner.to_owned(),
            section: BarSection::Right,
            anchor_rect: Default::default(),
            size: DEFAULT_LUAU_PANEL_SIZE,
            max_height: None,
            bar_edge: bar.0.position,
            bar_thickness: 0.0,
            gaps_out: 8.0,
            monitor_size: output.1,
            monitor_global_id: None,
            outside_click_dismiss: true,
        };
        self.place_card(&mut card, bar, output);
        card
    }

    pub(crate) fn update_luau_panel(&self, card: &mut PopupCardSpec, ctx: &crate::SurfaceContext) {
        self.place_card(
            card,
            popup_bar(&ctx.snapshot),
            (ctx.output_name(), ctx.output_size()),
        );
    }

    fn place_card(
        &self,
        card: &mut PopupCardSpec,
        (config, thickness): (&BarConfig, f32),
        (monitor, monitor_size): (Option<&str>, (f32, f32)),
    ) {
        let monitor = monitor.filter(|name| !name.is_empty());
        let fallback_id = if monitor.is_none() {
            card.monitor_global_id
        } else {
            None
        };
        let found_anchor = self.get(monitor, fallback_id, &card.owner_id);
        let name = monitor.or_else(|| found_anchor.as_ref().map(|a| a.monitor_name.as_str()));
        let margins = config
            .floating
            .then_some((config.floating_margin_x, config.floating_margin_y));
        let bar_edge = config.position;
        // Anchors use raw chrome thickness and margins separately. Popup offsets
        // are measured from the screen edge, so consume the entire span once.
        card.bar_thickness = name
            .and_then(|name| self.bar_zone(name))
            .filter(|(edge, _)| *edge == bar_edge)
            .map_or_else(
                || bar_edge_span(bar_edge, thickness, margins).ceil(),
                |(_, px)| px as f32,
            );
        // Preserve explicitly supplied anchors while their coordinate space
        // remains valid, even when there is no registered bar widget.
        let moved = card.monitor_size != monitor_size || card.bar_edge != bar_edge;
        if let Some(anchor) = found_anchor {
            card.section = anchor.section;
            card.anchor_rect = anchor.rect;
            card.monitor_global_id = anchor
                .monitor_global_id
                .filter(|&id| id != 0)
                .or(card.monitor_global_id);
        } else if moved || card.anchor_rect.width <= 0.0 {
            card.anchor_rect = fallback_anchor_for_section(
                card.section,
                bar_edge,
                thickness,
                margins,
                card.gaps_out,
                monitor_size,
            );
        }
        card.monitor_size = monitor_size;
        card.bar_edge = bar_edge;
    }
}

impl RealHostBridge {
    fn close_panel_cmd(&self, ext_id: &str, panel_id: Option<&str>) -> HostResult<Value> {
        let closed = {
            let mut popups = self
                .popups
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            popups.dismiss_if_owner_or_content(ext_id, panel_id)
        };
        if closed {
            self.dispatcher
                .dispatch(ShellAction::HidePanel(LUAU_PANEL_SURFACE_ID.to_owned()));
            self.dispatcher.dispatch(ShellAction::RequestRedraw);
        }
        Ok(json!({ "closed": closed }))
    }

    fn open_or_toggle_modal(&self, request: ModalRequest) -> HostResult<Value> {
        let ModalRequest {
            modal_id,
            args,
            monitor,
            toggle,
        } = request;

        let (resolved_id, spec) = self
            .modal_registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .resolve(&modal_id);

        if toggle && self.active_modal.is_active(&resolved_id) {
            return self.close_modal_cmd(Some(&resolved_id), Some("toggle"));
        }

        let previous = self.active_modal.set(ActiveModal {
            ext_id: resolved_id.clone(),
            args: args.clone(),
            monitor: monitor.clone(),
            spec,
        });

        if let Some(mgr_arc) = self.upgrade_extensions() {
            let snap = self.hub.snapshot();
            let modal_ctx = overlay_modal_ctx(
                monitor.unwrap_or_default(),
                snap.theme.tokens.base_radius,
                snap.theme.tokens.is_light,
                args.clone(),
            );
            let prev_id = previous
                .map(|p| p.ext_id)
                .filter(|prev| prev != &resolved_id);

            if let Ok(mgr) = mgr_arc.try_lock() {
                let prev_handle = prev_id.as_deref().and_then(|id| mgr.extension_handle(id));
                let target_handle = mgr.extension_handle(&resolved_id);
                drop(mgr);
                if let Some(prev) = prev_handle {
                    prev.try_on_modal_close("replaced");
                }
                if let Some(target) = target_handle {
                    let _ = target.on_modal_open(args, &modal_ctx);
                }
            } else {
                // Re-entrant call from inside a Luau extension turn: defer lifecycle hooks until
                // the outer `ExtensionManager` lock releases to avoid self-deadlock.
                let deferred_id = resolved_id.clone();
                let dispatcher = self.dispatcher.clone();
                drop(self.hub.spawn_blocking(move || {
                    let (prev_handle, target_handle) = {
                        let mgr = mgr_arc
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        (
                            prev_id.as_deref().and_then(|id| mgr.extension_handle(id)),
                            mgr.extension_handle(&deferred_id),
                        )
                    };
                    if let Some(prev) = prev_handle {
                        prev.try_on_modal_close("replaced");
                    }
                    if let Some(target) = target_handle {
                        let _ = target.on_modal_open(args, &modal_ctx);
                    }
                    dispatcher.dispatch(ShellAction::RequestRedraw);
                }));
            }
        }

        self.dispatcher
            .dispatch(ShellAction::ShowPanel(LUAU_MODAL_SURFACE_ID.to_owned()));
        self.dispatcher.dispatch(ShellAction::RequestRedraw);

        Ok(json!({
            "modal_id": resolved_id,
            "visible": true,
        }))
    }

    fn close_modal_cmd(&self, modal_id: Option<&str>, reason: Option<&str>) -> HostResult<Value> {
        let closed_modal = match modal_id.filter(|id| !id.trim().is_empty()) {
            Some(id) => {
                let (resolved_id, _) = self
                    .modal_registry
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .resolve(id);
                if self.active_modal.clear_if_ext(&resolved_id)
                    || self.active_modal.clear_if_ext(id)
                {
                    Some(resolved_id)
                } else {
                    None
                }
            }
            None => self.active_modal.clear().map(|m| m.ext_id),
        };

        if let Some(closed_id) = &closed_modal {
            self.notify_modal_closed(closed_id, reason);

            self.dispatcher
                .dispatch(ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned()));
            self.dispatcher.dispatch(ShellAction::RequestRedraw);
        }

        Ok(json!({
            "closed": closed_modal.is_some(),
            "modal_id": closed_modal,
        }))
    }

    fn notify_modal_closed(&self, closed_id: &str, reason: Option<&str>) {
        if let Some(mgr_arc) = self.upgrade_extensions() {
            let close_reason = reason.unwrap_or("closed").to_owned();
            if let Ok(mgr) = mgr_arc.try_lock() {
                let handle = mgr.extension_handle(closed_id);
                drop(mgr);
                if let Some(target) = handle {
                    target.try_on_modal_close(&close_reason);
                }
            } else {
                let deferred_id = closed_id.to_owned();
                let dispatcher = self.dispatcher.clone();
                drop(self.hub.spawn_blocking(move || {
                    let handle = {
                        let mgr = mgr_arc
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        mgr.extension_handle(&deferred_id)
                    };
                    if let Some(target) = handle {
                        target.try_on_modal_close(&close_reason);
                    }
                    dispatcher.dispatch(ShellAction::RequestRedraw);
                }));
            }
        }
    }

    pub(super) fn dispatch_ui(&self, ext_id: &str, command: UiCommand) -> HostResult<Value> {
        let toggle = matches!(
            command,
            UiCommand::TogglePanel { .. }
                | UiCommand::TogglePopup { .. }
                | UiCommand::ToggleModal { .. }
        );
        match command {
            UiCommand::TogglePanel { panel_id, monitor }
            | UiCommand::OpenPanel { panel_id, monitor } => self.open_or_toggle_panel(
                ext_id,
                PanelRequest {
                    panel_id,
                    monitor,
                    toggle,
                    is_popup: false,
                },
            ),
            UiCommand::TogglePopup { popup_id, monitor }
            | UiCommand::OpenPopup { popup_id, monitor } => self.open_or_toggle_panel(
                ext_id,
                PanelRequest {
                    panel_id: popup_id,
                    monitor,
                    toggle,
                    is_popup: true,
                },
            ),
            UiCommand::ClosePanel { panel_id } | UiCommand::ClosePopup { popup_id: panel_id } => {
                self.close_panel_cmd(ext_id, panel_id.as_deref())
            }
            UiCommand::ToggleModal {
                modal_id,
                args,
                monitor,
            }
            | UiCommand::OpenModal {
                modal_id,
                args,
                monitor,
            } => self.open_or_toggle_modal(ModalRequest {
                modal_id,
                args,
                monitor,
                toggle,
            }),
            UiCommand::CloseModal { modal_id, reason } => {
                self.close_modal_cmd(modal_id.as_deref(), reason.as_deref())
            }

            UiCommand::SetOverlay { visible, .. } => self.set_overlay(visible),
            UiCommand::SetInputMode { mode } => self.set_input_mode(mode),
            UiCommand::ClipboardCopy { text } => {
                self.copy_clipboard_text(&text)?;
                Ok(json!({"ok":true}))
            }
            UiCommand::ClipboardRead => self.read_clipboard(),
            UiCommand::ShowTooltip { text } => self.show_tooltip(ext_id, text),
            UiCommand::HideTooltip => self.hide_tooltip(ext_id),
            UiCommand::Custom { name, payload } => self.custom_command(ext_id, &name, payload),
        }
    }
}

fn overlay_modal_ctx(
    monitor_name: String,
    corner_radius: f32,
    is_light: bool,
    args: serde_json::Value,
) -> ModalCtx {
    ModalCtx {
        monitor_name,
        monitor_width: DEFAULT_OUTPUT_WIDTH as u32,
        monitor_height: DEFAULT_OUTPUT_HEIGHT as u32,
        scale: 1.0,
        font_scale: 1.0,
        corner_radius,
        reduce_motion: false,
        is_light,
        args,
        open_generation: 1,
        ..ModalCtx::default()
    }
}
