// SPDX-License-Identifier: MIT

//! Drive Polkit and portal modals from service subscriptions without blocking on reentrant callbacks.

use std::sync::{Arc, Mutex};

use kylver_luau::{ExtensionManager, ModalCtx, ModalSpec};
use kylver_services::polkit::PolkitPromptKind;
use kylver_services::{ServiceHub, ServiceSlice};

use crate::luau_host::{ActiveModal, ActiveModalState, LUAU_MODAL_SURFACE_ID};
use crate::surface::{DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, ShellAction, ShellDispatcher};

use super::transport::HostTransport;
use super::{HostRuntime, POLKIT_MODAL_EXTENSION_ID, PORTAL_PICKER_MODAL_EXTENSION_ID, ShellHost};

impl ShellHost {
    pub fn attach_agent_consent_auto_modal(&self) {
        let active = self.active_modal();
        let dispatcher = self.dispatcher();
        let dismiss = active.clone();
        let hide = dispatcher.clone();
        self.hub.start_agent_consent(
            move |prompt| {
                if !active.open_agent_consent(prompt) {
                    return false;
                }
                dispatcher.dispatch(ShellAction::ShowPanel(LUAU_MODAL_SURFACE_ID.to_owned()));
                dispatcher.dispatch(ShellAction::RequestRedraw);
                true
            },
            move |id| {
                let dismissed = match id {
                    Some(id) => dismiss.answer_agent_consent(id, false),
                    None => dismiss.deny_agent_consent(),
                };
                if dismissed {
                    hide.dispatch(ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned()));
                    hide.dispatch(ShellAction::RequestRedraw);
                }
            },
        );
    }

    /// Subscribes to [`ServiceSlice::Polkit`] on [`ServiceHub`] so incoming PolicyKit1 and LUKS
    /// encrypted drive-unlock prompts automatically open the `kylver.polkit` modal and close it
    /// with reason `"polkit-cleared"` once the prompt queue empties.
    ///
    /// Uses `try_lock()` + `hub.spawn_blocking(...)` around [`ExtensionManager`] so re-entrant
    /// cancellation or prompt transitions triggered from inside a Luau turn never self-deadlock.
    pub fn attach_polkit_auto_modal(&self) {
        let modal = AutoModal::new(self);

        self.hub
            .subscribe_slices(&[ServiceSlice::Polkit], move |snap| {
                if let Some(active) = &snap.polkit.active {
                    let args = match &active.kind {
                        PolkitPromptKind::DriveUnlock { device, label } => serde_json::json!({
                            "mode": "drive_unlock",
                            "cookie": active.cookie,
                            "action_id": active.action_id,
                            "message": active.message,
                            "device": device,
                            "label": label,
                        }),
                        PolkitPromptKind::Polkit => serde_json::json!({
                            "mode": "polkit",
                            "cookie": active.cookie,
                            "action_id": active.action_id,
                            "message": active.message,
                        }),
                    };
                    modal.open(POLKIT_MODAL_EXTENSION_ID, args, |h| {
                        h.polkit().snapshot().active.is_some()
                    });
                } else {
                    modal.close(POLKIT_MODAL_EXTENSION_ID, "polkit-cleared", |h| {
                        h.polkit().snapshot().active.is_none()
                    });
                }
            });
    }

    /// Subscribes to [`ServiceSlice::PortalPicker`] on [`ServiceHub`] so incoming XDG Desktop
    /// Portal `PickSources` requests automatically open the `kylver.portal-picker` modal and
    /// close it with reason `"portal-cancelled"` when `CancelPick` or completion clears the queue.
    ///
    /// Uses `try_lock()` + `hub.spawn_blocking(...)` around [`ExtensionManager`] so re-entrant
    /// confirmation or cancellation triggered from inside a Luau turn never self-deadlock.
    pub fn attach_portal_picker_auto_modal(&self) {
        let modal = AutoModal::new(self);

        self.hub
            .subscribe_slices(&[ServiceSlice::PortalPicker], move |snap| {
                if let Some(active) = &snap.portal_picker.active {
                    let args = serde_json::json!({
                        "request_id": active.request_id,
                        "app_id": active.app_id,
                        "allow_monitors": active.allow_monitors,
                        "allow_windows": active.allow_windows,
                        "multiple": active.multiple,
                        "allow_persist": active.allow_persist,
                        "cursor_mode": active.cursor_mode,
                    });
                    modal.open(PORTAL_PICKER_MODAL_EXTENSION_ID, args, |h| {
                        h.portal_picker().snapshot().active.is_some()
                    });
                } else {
                    modal.close(PORTAL_PICKER_MODAL_EXTENSION_ID, "portal-cancelled", |h| {
                        h.portal_picker().snapshot().active.is_none()
                    });
                }
            });
    }
}

fn build_auto_modal_ctx(hub: &ServiceHub, args: serde_json::Value) -> ModalCtx {
    let snap = hub.snapshot();
    ModalCtx {
        monitor_name: snap
            .compositor
            .focused_output()
            .map(|o| o.name.clone())
            .unwrap_or_default(),
        monitor_width: DEFAULT_OUTPUT_WIDTH as u32,
        monitor_height: DEFAULT_OUTPUT_HEIGHT as u32,
        scale: 1.0,
        font_scale: 1.0,
        corner_radius: snap.theme.tokens.base_radius,
        reduce_motion: false,
        is_light: snap.theme.tokens.is_light,
        args,
        open_generation: 1,
        ..ModalCtx::default()
    }
}

#[derive(Clone)]
pub(super) struct AutoModal {
    hub: ServiceHub,
    active_modal: ActiveModalState,
    extensions: Option<Arc<Mutex<ExtensionManager>>>,
    dispatcher: ShellDispatcher,
}

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn auto_modal(&self) -> AutoModal {
        AutoModal {
            hub: self.hub.clone(),
            active_modal: self.active_modal.clone(),
            extensions: self.extensions.clone(),
            dispatcher: self.dispatcher.clone(),
        }
    }
}

impl AutoModal {
    fn new(host: &ShellHost) -> Self {
        Self {
            hub: host.hub.clone(),
            active_modal: host.active_modal.clone(),
            extensions: host.extensions.clone(),
            dispatcher: host.dispatcher(),
        }
    }

    fn open_with_handles(
        &self,
        modal_id: &str,
        args: serde_json::Value,
        prev_handle: Option<kylver_luau::ExtensionHandle>,
        target_handle: Option<kylver_luau::ExtensionHandle>,
    ) {
        let spec = target_handle
            .as_ref()
            .and_then(kylver_luau::ExtensionHandle::modal_spec)
            .unwrap_or_default();
        let previous = self.active_modal.set(ActiveModal {
            ext_id: modal_id.to_owned(),
            args: args.clone(),
            monitor: None,
            spec,
        });
        let modal_ctx = build_auto_modal_ctx(&self.hub, args.clone());

        if previous.is_some_and(|prev| prev.ext_id != modal_id)
            && let Some(handle) = prev_handle
        {
            handle.try_on_modal_close("replaced");
        }
        if let Some(handle) = target_handle {
            let _ = handle.on_modal_open(args, &modal_ctx);
        }
    }

    pub(super) fn open(
        &self,
        modal_id: &'static str,
        args: serde_json::Value,
        is_still_active: impl Fn(&ServiceHub) -> bool + Send + 'static,
    ) {
        if self.active_modal.is_active(modal_id) {
            return;
        }
        let Some(ext_arc) = &self.extensions else {
            let _ = self.active_modal.set(ActiveModal {
                ext_id: modal_id.to_owned(),
                args,
                monitor: None,
                spec: ModalSpec::default(),
            });

            self.show();
            return;
        };
        let prev_ext_id = self
            .active_modal
            .get()
            .map(|m| m.ext_id)
            .filter(|id| id != modal_id);
        let (prev_handle, target_handle) = match ext_arc.try_lock() {
            Ok(mgr) => (
                prev_ext_id
                    .as_deref()
                    .and_then(|id| mgr.extension_handle(id)),
                mgr.extension_handle(modal_id),
            ),
            Err(std::sync::TryLockError::Poisoned(p)) => {
                let mgr = p.into_inner();
                (
                    prev_ext_id
                        .as_deref()
                        .and_then(|id| mgr.extension_handle(id)),
                    mgr.extension_handle(modal_id),
                )
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                let modal = self.clone();
                let ext_bg = Arc::clone(ext_arc);
                drop(self.hub.spawn_blocking(move || {
                    let stale =
                        || !is_still_active(&modal.hub) || modal.active_modal.is_active(modal_id);
                    if stale() {
                        return;
                    }
                    let (prev_h, target_h) = {
                        let mgr = ext_bg
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        (
                            prev_ext_id
                                .as_deref()
                                .and_then(|id| mgr.extension_handle(id)),
                            mgr.extension_handle(modal_id),
                        )
                    };
                    if stale() {
                        return;
                    }
                    modal.open_with_handles(modal_id, args, prev_h, target_h);
                    modal.show();
                }));
                return;
            }
        };
        self.open_with_handles(modal_id, args, prev_handle, target_handle);
        self.show();
    }

    fn show(&self) {
        self.dispatcher
            .dispatch(ShellAction::ShowPanel(LUAU_MODAL_SURFACE_ID.to_owned()));
        self.dispatcher.dispatch(ShellAction::RequestRedraw);
    }

    pub(super) fn close(
        &self,
        modal_id: &'static str,
        reason: &'static str,
        is_still_cleared: impl Fn(&ServiceHub) -> bool + Send + 'static,
    ) {
        if !self.active_modal.is_active(modal_id) {
            return;
        }
        let Some(ext_arc) = &self.extensions else {
            self.close_without_manager(modal_id);
            return;
        };
        let handle = match ext_arc.try_lock() {
            Ok(mgr) => mgr.extension_handle(modal_id),
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner().extension_handle(modal_id),
            Err(std::sync::TryLockError::WouldBlock) => {
                let modal = self.clone();
                let ext_bg = Arc::clone(ext_arc);
                drop(self.hub.spawn_blocking(move || {
                    if !is_still_cleared(&modal.hub) {
                        return;
                    }
                    let target = {
                        let mgr = ext_bg
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        mgr.extension_handle(modal_id)
                    };
                    if !is_still_cleared(&modal.hub) {
                        return;
                    }
                    if modal.active_modal.clear_if_ext(modal_id) {
                        if let Some(h) = target {
                            h.try_on_modal_close(reason);
                        }
                        modal.hide();
                    }
                }));
                return;
            }
        };
        if self.active_modal.clear_if_ext(modal_id) {
            if let Some(h) = handle {
                h.try_on_modal_close(reason);
            }
            self.hide();
        }
    }

    fn close_without_manager(&self, modal_id: &str) {
        if self.active_modal.clear_if_ext(modal_id) {
            self.hide();
        }
    }

    fn hide(&self) {
        self.dispatcher
            .dispatch(ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned()));
        self.dispatcher.dispatch(ShellAction::RequestRedraw);
    }
}
