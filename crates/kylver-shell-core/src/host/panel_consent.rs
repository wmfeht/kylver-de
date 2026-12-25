// SPDX-License-Identifier: MIT

use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use kylver_services::ConsentPrompt;
use rustix::net::{RecvFlags, SendFlags, recv, send};
use tokio::sync::oneshot::{Receiver, error::TryRecvError};

use super::{HostRuntime, HostTransport, OutputInfo, ShellAction, SurfaceKey, observation};
use crate::luau_host::LUAU_MODAL_SURFACE_ID;
use crate::surface::PanelRole;
use crate::wayland::InspectionTarget;

pub(super) struct PanelConsent {
    surface: SurfaceKey,
    launcher: Option<SurfaceKey>,
    output: OutputInfo,
    id: u64,
    deadline: Instant,
    decision: OwnedFd,
    answer: Receiver<bool>,
    caller_current: Box<dyn Fn() -> bool>,
}

fn listening(decision: &OwnedFd) -> bool {
    matches!(
        recv(
            decision,
            &mut [0u8][..],
            RecvFlags::DONTWAIT | RecvFlags::PEEK
        ),
        Err(rustix::io::Errno::AGAIN)
    )
}

impl PanelConsent {
    pub(super) fn next_check(&self, now: Instant) -> Instant {
        self.deadline.min(now + Duration::from_millis(20))
    }

    pub(super) fn targets(&self, surface: &SurfaceKey) -> bool {
        self.surface == *surface || self.launcher.as_ref() == Some(surface)
    }

    fn current<T: HostTransport>(&self, host: &HostRuntime<T>, now: Instant) -> bool {
        now < self.deadline
            && listening(&self.decision)
            && host.bar_output(&self.surface) == Some(&self.output)
            && self
                .launcher
                .as_ref()
                .is_none_or(|surface| host.launcher_surface(&self.output).as_ref() == Some(surface))
    }
}

impl<T: HostTransport> HostRuntime<T> {
    fn bar_output(&self, surface: &SurfaceKey) -> Option<&OutputInfo> {
        if self.idle_daemon.lock_status().locked || self.observation.is_some() {
            return None;
        }
        let id = self.wayland.panel_id_for_surface(surface)?;
        let panel = self.panels.get(id)?;
        let output = panel.output.as_ref()?;
        let registered = self.outputs.get(&panel.output_global_name?)?;
        (panel.wayland.surface_key() == *surface
            && registered.global_name == output.global_name
            && registered.connector_name == output.connector_name
            && id.strip_prefix("bar:") == Some(output.connector_name.as_str())
            && panel.driver.spec().role == PanelRole::Bar
            && observation::eligible(panel))
        .then_some(output)
    }

    fn launcher_surface(&self, output: &OutputInfo) -> Option<SurfaceKey> {
        let panel = self.panels.get(super::DEFAULT_LAUNCHER_PANEL_ID)?;
        (cfg!(debug_assertions)
            && self.hub.sync().is_offline()
            && observation::default_launcher(panel, &self.launcher_panel_id)
            && panel.output.as_ref().is_none_or(|bound| bound == output)
            && observation::eligible(panel))
        .then(|| panel.wayland.surface_key())
    }

    fn protected_prompt_visible(&self) -> bool {
        self.panels
            .get(LUAU_MODAL_SURFACE_ID)
            .is_some_and(|modal| modal.last_visible == Some(true) && modal.protected)
    }

    pub(super) fn request_panel_consent(
        &mut self,
        target: InspectionTarget,
        surface: SurfaceKey,
        client: OwnedFd,
        decision: OwnedFd,
        deadline: Instant,
    ) {
        if self.panel_consent.is_some() || Instant::now() >= deadline || !listening(&decision) {
            return;
        }
        let Some(output) = self.bar_output(&surface).cloned() else {
            return;
        };
        let client = UnixStream::from(client);
        let name = &output.connector_name;
        let (request, launcher) = match target {
            InspectionTarget::StatusBar => (ConsentPrompt::panel_for_client(&client, name), None),
            #[cfg(debug_assertions)]
            InspectionTarget::FocusedWindow => {
                (ConsentPrompt::window_for_client(&client, name), None)
            }
            #[cfg(debug_assertions)]
            InspectionTarget::FocusedWindowUpdates => (
                ConsentPrompt::window_updates_for_client(&client, name),
                None,
            ),
            #[cfg(debug_assertions)]
            InspectionTarget::XWaylandWindow => (
                ConsentPrompt::xwayland_window_for_client(&client, name),
                None,
            ),
            #[cfg(debug_assertions)]
            InspectionTarget::XWaylandWindowUpdates => (
                ConsentPrompt::xwayland_window_updates_for_client(&client, name),
                None,
            ),
            #[cfg(debug_assertions)]
            InspectionTarget::Launcher => {
                let Some(key) = self.launcher_surface(&output) else {
                    return;
                };
                (ConsentPrompt::launcher_for_client(&client, name), Some(key))
            }
        };
        let Some((prompt, answer)) = request else {
            return;
        };
        let pending = PanelConsent {
            surface,
            launcher,
            output,
            id: prompt.id(),
            deadline,
            decision,
            answer,
            caller_current: Box::new(prompt.current_check()),
        };
        if !self.active_modal.open_agent_consent(prompt) {
            return;
        }
        self.panel_consent = Some(pending);
        self.handle_action(ShellAction::ShowPanel(LUAU_MODAL_SURFACE_ID.to_owned()));
        self.handle_action(ShellAction::RequestRedraw);
        if !self.protected_prompt_visible() {
            self.cancel_panel_consent();
        }
    }

    pub(super) fn cancel_panel_consent(&mut self) {
        if let Some(pending) = self.panel_consent.take() {
            self.dismiss_panel_consent(pending.id);
        }
    }

    fn dismiss_panel_consent(&mut self, id: u64) {
        if self.active_modal.answer_agent_consent(id, false) {
            self.handle_action(ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned()));
            self.handle_action(ShellAction::RequestRedraw);
        }
    }

    pub(super) fn tick_panel_consent(&mut self, now: Instant) {
        let Some(mut pending) = self.panel_consent.take() else {
            return;
        };
        if !pending.current(self, now) {
            self.dismiss_panel_consent(pending.id);
            return;
        }
        // A completed answer has already retired its slot.
        match pending.answer.try_recv() {
            Ok(allow) => {
                let approved = allow
                    && !self.active_modal.is_open()
                    && (pending.caller_current)()
                    && Instant::now() < pending.deadline;
                let _ = send(
                    &pending.decision,
                    &[u8::from(approved)],
                    SendFlags::DONTWAIT | SendFlags::NOSIGNAL,
                );
            }
            Err(TryRecvError::Empty)
                if self.protected_prompt_visible()
                    && self.active_modal.agent_consent_current(pending.id) =>
            {
                self.panel_consent = Some(pending);
            }
            Err(_) => self.dismiss_panel_consent(pending.id),
        }
    }
}
