//! Panel placement, modal ownership and deferred lifecycle callbacks.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use kylver_luau::{HostResult, ModalCtx, ModalSpec, UiCommand};
use serde_json::{Value, json};

use super::{
    DEFAULT_LUAU_PANEL_SIZE, LUAU_MODAL_SURFACE_ID, LUAU_PANEL_SURFACE_ID, RealHostBridge,
};
use crate::overlay_host::{
    BarSection, LogicalRect, PopoutKind, PopoutTransition, PopupCardSpec,
    fallback_anchor_for_section,
};
use crate::surface::{BarEdge, DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, ShellAction};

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

/// Thread-safe handle storing the single currently active Luau modal (if any).
#[derive(Clone, Debug, Default)]
pub struct ActiveModalState {
    inner: Arc<Mutex<Option<ActiveModal>>>,
}

impl ActiveModalState {
    /// Creates an empty [`ActiveModalState`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a clone of the currently active modal, if any.
    #[must_use]
    pub fn get(&self) -> Option<ActiveModal> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Sets the currently active modal, returning the previously active one if replaced.
    pub fn set(&self, modal: ActiveModal) -> Option<ActiveModal> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace(modal)
    }

    /// Clears the active modal, returning it if one was open.
    pub fn clear(&self) -> Option<ActiveModal> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    /// Clears the active modal only when owned by `ext_id`, returning `true` if cleared.
    pub fn clear_if_ext(&self, ext_id: &str) -> bool {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.as_ref().is_some_and(|m| m.ext_id == ext_id) {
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
            .is_some_and(|m| m.ext_id == ext_id)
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

        let (anchor_rect, monitor_size, monitor_global_id, section, bar_edge, bar_thickness) =
            self.resolve_panel_anchor(&owner, monitor.as_deref());

        let spec = PopupCardSpec {
            panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
            owner_id: owner.clone(),
            section,
            anchor_rect,
            size: DEFAULT_LUAU_PANEL_SIZE,
            max_height: None,
            bar_edge,
            bar_thickness,
            gaps_out: 8.0,
            monitor_size,
            monitor_global_id,
            outside_click_dismiss: true,
        };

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

    fn resolve_panel_anchor(
        &self,
        owner: &str,
        monitor: Option<&str>,
    ) -> (
        LogicalRect,
        (f32, f32),
        Option<u32>,
        BarSection,
        BarEdge,
        f32,
    ) {
        let snap = self.hub.snapshot();
        let bar_edge = snap.config.bar.position;
        let bar_thickness =
            (snap.theme.tokens.space.bar_height * snap.config.bar.bar_height_scale).max(24.0);
        let default_monitor = snap
            .compositor
            .focused_output()
            .or_else(|| snap.compositor.outputs().first())
            .map(|o| {
                let scale = if o.scale_120 > 0 {
                    (o.scale_120 as f32) / 120.0
                } else {
                    1.0
                };
                (
                    (o.width as f32 / scale).max(320.0),
                    (o.height as f32 / scale).max(240.0),
                )
            })
            .unwrap_or((DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT));

        let found_anchor = monitor
            .and_then(|m| self.bar_anchors.get(Some(m), None, owner))
            .or_else(|| self.bar_anchors.any_for_owner(owner));

        if let Some(anchor) = found_anchor {
            (
                anchor.rect,
                default_monitor,
                anchor.monitor_global_id,
                anchor.section,
                bar_edge,
                bar_thickness,
            )
        } else {
            let floating_margins = snap.config.bar.floating.then_some((
                snap.config.bar.floating_margin_x,
                snap.config.bar.floating_margin_y,
            ));
            let fallback = fallback_anchor_for_section(
                BarSection::Right,
                bar_edge,
                bar_thickness,
                floating_margins,
                8.0,
                default_monitor,
            );
            (
                fallback,
                default_monitor,
                None,
                BarSection::Right,
                bar_edge,
                bar_thickness,
            )
        }
    }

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
            let modal_ctx = ModalCtx {
                monitor_name: monitor.unwrap_or_default(),
                monitor_width: DEFAULT_OUTPUT_WIDTH as u32,
                monitor_height: DEFAULT_OUTPUT_HEIGHT as u32,
                scale: 1.0,
                font_scale: 1.0,
                corner_radius: snap.theme.tokens.base_radius,
                reduce_motion: false,
                is_light: snap.theme.tokens.is_light,
                args: args.clone(),
                open_generation: 1,
            };
            let prev_id = previous
                .map(|p| p.ext_id)
                .filter(|prev| prev != &resolved_id);

            if let Ok(mut mgr) = mgr_arc.try_lock() {
                if let Some(prev) = prev_id {
                    mgr.on_modal_close(&prev, "replaced");
                }
                let _ = mgr.on_modal_open(&resolved_id, args, &modal_ctx);
            } else {
                // Re-entrant call from inside a Luau extension turn: defer lifecycle hooks until
                // the outer `ExtensionManager` lock releases to avoid self-deadlock.
                let deferred_id = resolved_id.clone();
                let dispatcher = self.dispatcher.clone();
                drop(self.hub.spawn_blocking(move || {
                    let mut mgr = mgr_arc
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(prev) = prev_id {
                        mgr.on_modal_close(&prev, "replaced");
                    }
                    let _ = mgr.on_modal_open(&deferred_id, args, &modal_ctx);
                    drop(mgr);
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
            if let Ok(mut mgr) = mgr_arc.try_lock() {
                mgr.on_modal_close(closed_id, &close_reason);
            } else {
                let deferred_id = closed_id.to_owned();
                let dispatcher = self.dispatcher.clone();
                drop(self.hub.spawn_blocking(move || {
                    let mut mgr = mgr_arc
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    mgr.on_modal_close(&deferred_id, &close_reason);
                    drop(mgr);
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
