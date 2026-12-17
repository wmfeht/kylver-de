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

    fn open_with_manager(
        &self,
        modal_id: &str,
        args: serde_json::Value,
        mgr: &mut ExtensionManager,
    ) {
        let spec = mgr.modal_spec(modal_id).unwrap_or_default();
        let previous = self.active_modal.set(ActiveModal {
            ext_id: modal_id.to_owned(),
            args: args.clone(),
            monitor: None,
            spec,
        });
        let modal_ctx = build_auto_modal_ctx(&self.hub, args.clone());

        if let Some(prev) = previous.filter(|prev| prev.ext_id != modal_id)
            && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                mgr.on_modal_close(&prev.ext_id, "replaced");
            }))
            .is_err()
        {
            tracing::error!(
                target: super::LOG_TARGET,
                extension = %prev.ext_id,
                "isolated panic inside Luau extension on_modal_close(replaced)"
            );
        }
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = mgr.on_modal_open(modal_id, args, &modal_ctx);
        }))
        .is_err()
        {
            tracing::error!(
                target: super::LOG_TARGET,
                extension = %modal_id,
                "isolated panic inside Luau extension on_modal_open"
            );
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
        let mut mgr = match ext_arc.try_lock() {
            Ok(mgr) => mgr,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                // Re-entrant trigger while a Luau turn already holds `ExtensionManager`'s mutex:
                // offload to the blocking pool so the outer turn releases the lock first.
                let modal = self.clone();
                let ext_bg = Arc::clone(ext_arc);
                drop(self.hub.spawn_blocking(move || {
                    let stale =
                        || !is_still_active(&modal.hub) || modal.active_modal.is_active(modal_id);
                    if stale() {
                        return;
                    }
                    let mut mgr = ext_bg
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if stale() {
                        return;
                    }
                    modal.open_with_manager(modal_id, args, &mut mgr);
                    drop(mgr);
                    modal.show();
                }));
                return;
            }
        };
        self.open_with_manager(modal_id, args, &mut mgr);
        drop(mgr);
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
        let mut mgr = match ext_arc.try_lock() {
            Ok(mgr) => mgr,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                // Re-entrant cancellation from inside a Luau turn: defer `on_modal_close` to the
                // blocking pool so the current thread never self-deadlocks on `ExtensionManager`.
                let modal = self.clone();
                let ext_bg = Arc::clone(ext_arc);
                drop(self.hub.spawn_blocking(move || {
                    if !is_still_cleared(&modal.hub) {
                        return;
                    }
                    let mut mgr = ext_bg
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if !is_still_cleared(&modal.hub) {
                        return;
                    }
                    let closed =
                        close_auto_modal_with_mgr(modal_id, reason, &modal.active_modal, &mut mgr);
                    drop(mgr);
                    if closed {
                        modal.hide();
                    }
                }));
                return;
            }
        };
        let closed = close_auto_modal_with_mgr(modal_id, reason, &self.active_modal, &mut mgr);
        drop(mgr);
        if closed {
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

fn close_auto_modal_with_mgr(
    modal_id: &str,
    reason: &str,
    active_modal: &ActiveModalState,
    mgr: &mut ExtensionManager,
) -> bool {
    if !active_modal.clear_if_ext(modal_id) {
        return false;
    }
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        mgr.on_modal_close(modal_id, reason);
    }))
    .is_err()
    {
        tracing::error!(
            target: super::LOG_TARGET,
            extension = %modal_id,
            reason = reason,
            "isolated panic inside Luau extension on_modal_close"
        );
    }
    true
}
