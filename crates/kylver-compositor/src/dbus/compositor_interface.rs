// SPDX-License-Identifier: MIT

use std::sync::{Arc, RwLock, mpsc};

use kylver_protocol::ipc::CompositorSnapshot;
use zbus::object_server::SignalEmitter;

use super::{DbusCommand, PortalSettings, WakeCallback};

pub(super) struct CompositorDbusInterface {
    pub(super) snapshot: Arc<RwLock<CompositorSnapshot>>,
    pub(super) portal_settings: Arc<RwLock<PortalSettings>>,
    pub(super) cmd_tx: mpsc::Sender<DbusCommand>,
    pub(super) waker: Option<WakeCallback>,
}

impl CompositorDbusInterface {
    fn send_cmd(&self, cmd: DbusCommand) {
        let _ = self.cmd_tx.send(cmd);
        if let Some(ref waker) = self.waker {
            waker();
        }
    }
}

#[zbus::interface(name = "org.kylver.Compositor")]
impl CompositorDbusInterface {
    #[zbus(name = "GetStatusJson")]
    pub(super) fn get_status_json(&self) -> String {
        let snapshot = self
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        serde_json::to_string(&snapshot).unwrap_or_else(|_| "{}".to_owned())
    }

    /// Returns the active appearance settings `(color_scheme, accent_color, contrast)`
    /// consumed by the out-of-process `kylver-portal`
    /// (`org.freedesktop.impl.portal.Settings`) backend.
    ///
    /// Deliberately remains readable while the session is locked because polarity, accent
    /// color, and contrast preference are non-secret theme metadata (matching `theme_name` in
    /// `GetStatusJson`), while all mutating commands remain blocked in
    /// [`super::apply_dbus_command`].
    #[zbus(name = "GetAppearanceSettings")]
    pub(super) fn get_appearance_settings(&self) -> (u32, (f64, f64, f64), u32) {
        self.portal_settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_dbus_tuple()
    }

    #[zbus(name = "SwitchWorkspace")]
    pub(super) fn switch_workspace(&self, workspace_id: u32) {
        self.send_cmd(DbusCommand::SwitchWorkspace(workspace_id));
    }

    #[zbus(name = "CycleLayout")]
    pub(super) fn cycle_layout(&self) {
        self.send_cmd(DbusCommand::CycleLayout);
    }

    #[zbus(name = "SetLayout")]
    pub(super) fn set_layout(&self, layout_id: String) {
        self.send_cmd(DbusCommand::SetLayout(layout_id));
    }

    #[zbus(name = "ToggleLauncher")]
    pub(super) fn toggle_launcher(&self, route: String) {
        self.send_cmd(DbusCommand::ToggleLauncher(route));
    }

    #[zbus(name = "ReloadTheme")]
    pub(super) fn reload_theme(&self) {
        self.send_cmd(DbusCommand::ReloadTheme);
    }

    #[zbus(name = "LockSession")]
    pub(super) fn lock_session(&self) {
        self.send_cmd(DbusCommand::LockSession);
    }

    /// Emitted whenever the active theme changes one or more appearance settings
    /// (`color-scheme`, `accent-color`, or `contrast`).
    #[zbus(signal, name = "AppearanceChanged")]
    pub(super) async fn appearance_changed(
        emitter: &SignalEmitter<'_>,
        color_scheme: u32,
        accent_color: (f64, f64, f64),
        contrast: u32,
    ) -> zbus::Result<()>;
}
