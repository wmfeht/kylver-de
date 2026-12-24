// SPDX-License-Identifier: MIT

use std::os::fd::OwnedFd;
use std::time::Instant;

use kylver_protocol::automation::write_frame;
use kylver_protocol::ipc::broker::panel::TREE_BYTES;
use rustix::net::{SendFlags, send};

use super::{HostRuntime, HostTransport, MountedPanel, SurfaceKey, panels::guard_panel_call};

#[derive(PartialEq)]
enum Frame {
    WaitingForPrior { slot: u32, seq: u32 },
    Requested,
    Submitted { slot: u32, seq: u32 },
}

pub(super) struct Observation {
    surface: SurfaceKey,
    reply: OwnedFd,
    pub(super) deadline: Instant,
    frame: Frame,
}

impl Observation {
    fn surface_id(&self) -> u32 {
        match &self.surface {
            SurfaceKey::Wayland(id) => id.protocol_id(),
            #[cfg(test)]
            SurfaceKey::Mock(id) => u32::try_from(*id).expect("mock surface"),
        }
    }

    pub(super) fn targets(&self, panel: &MountedPanel) -> bool {
        self.surface == panel.wayland.surface_key()
    }

    pub(super) fn committed(&mut self, panel: &MountedPanel, slot: u32, seq: u32) {
        if self.targets(panel) && self.needs_commit() {
            self.frame = Frame::Submitted { slot, seq };
        }
    }

    pub(super) fn needs_commit(&self) -> bool {
        self.frame == Frame::Requested
    }

    fn start(mut self, panel: &mut MountedPanel) -> Option<Self> {
        guard_panel_call(&panel.panel_id, "observe_next_frame", || {
            panel.driver.observe_next_frame(self.surface_id());
        })?;
        self.frame = Frame::Requested;
        Some(self)
    }

    pub(super) fn acknowledged(
        self,
        panel: &mut MountedPanel,
        slot: u32,
        seq: u32,
    ) -> Option<Self> {
        if !eligible(panel) || Instant::now() >= self.deadline {
            revoke_panel_driver(panel);
            return None;
        }
        if self.frame == (Frame::WaitingForPrior { slot, seq }) {
            let next = self.start(panel);
            if next.is_none() {
                revoke_panel_driver(panel);
            }
            return next;
        }
        if self.frame == (Frame::Submitted { slot, seq }) {
            self.deliver(panel, seq);
        }
        revoke_panel_driver(panel);
        None
    }

    fn deliver(self, panel: &MountedPanel, seq: u32) {
        let _ = guard_panel_call(&panel.panel_id, "panel_tree", || {
            let tree = panel.driver.panel_tree(self.surface_id(), seq)?;
            if tree.wl_surface_id != self.surface_id() || tree.frame_seq != seq {
                return None;
            }
            tree.validate_tree().ok()?;
            let mut bytes = Vec::new();
            write_frame(&mut bytes, tree, TREE_BYTES).ok()?;
            if eligible(panel) && Instant::now() < self.deadline {
                let _ = send(
                    &self.reply,
                    &bytes,
                    SendFlags::DONTWAIT | SendFlags::NOSIGNAL,
                );
            }
            Some(())
        });
    }
}

pub(super) fn default_launcher(panel: &MountedPanel, launcher_id: &str) -> bool {
    launcher_id == super::DEFAULT_LAUNCHER_PANEL_ID
        && panel.panel_id == launcher_id
        && panel.driver.spec().role == crate::surface::PanelRole::Launcher
}

pub(super) fn eligible(panel: &MountedPanel) -> bool {
    panel.last_visible == Some(true)
        && !panel.protected
        && guard_panel_call(&panel.panel_id, "check visibility", || {
            panel.driver.is_visible() && !panel.driver.is_protected()
        })
        .unwrap_or(false)
}

fn revoke_panel_driver(panel: &mut MountedPanel) {
    let _ = guard_panel_call(&panel.panel_id, "revoke_observation", || {
        panel.driver.revoke_observation();
    });
}

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn revoke_observation(&mut self) {
        let Some(obs) = self.observation.take() else {
            return;
        };
        if let Some(panel) = self
            .wayland
            .panel_id_for_surface(&obs.surface)
            .and_then(|id| self.panels.get_mut(id))
        {
            revoke_panel_driver(panel);
        }
    }

    pub(super) fn revoke_observation_if_targeting(&mut self, panel: &mut MountedPanel) {
        if self.observation.take_if(|r| r.targets(panel)).is_some() {
            revoke_panel_driver(panel);
        }
    }

    pub(super) fn complete_observation_frame(&mut self, panel_id: &str, frame: Option<(u32, u32)>) {
        let Some(panel) = self.panels.get_mut(panel_id) else {
            return;
        };
        let Some(request) = self.observation.take_if(|r| r.targets(panel)) else {
            return;
        };
        let Some((slot_idx, frame_seq)) = frame else {
            revoke_panel_driver(panel);
            return;
        };
        self.observation = request.acknowledged(panel, slot_idx, frame_seq);
    }

    pub(super) fn prune_observation(&mut self, now: Instant) {
        let Some(obs) = self.observation.as_ref() else {
            return;
        };
        let expired = now >= obs.deadline;
        let target = obs.surface.clone();
        if expired || !self.observation_allowed() {
            self.revoke_observation();
            return;
        }
        if !self.target_eligible(&target) {
            self.revoke_observation();
        }
    }

    fn target_eligible(&self, surface: &SurfaceKey) -> bool {
        self.wayland
            .panel_id_for_surface(surface)
            .and_then(|id| self.panels.get(id))
            .is_some_and(eligible)
    }

    fn can_defer_busy(&self, panel: &MountedPanel) -> bool {
        let is_bar = panel.driver.spec().role == crate::surface::PanelRole::Bar;
        let is_launcher = default_launcher(panel, &self.launcher_panel_id);
        cfg!(debug_assertions) && self.hub.sync().is_offline() && (is_bar || is_launcher)
    }

    fn begin_observation(&mut self, observation: Observation, surface: &SurfaceKey) {
        let Some(panel_id) = self
            .wayland
            .panel_id_for_surface(surface)
            .map(str::to_owned)
        else {
            return;
        };
        let can_defer = self
            .panels
            .get(&panel_id)
            .is_some_and(|panel| self.can_defer_busy(panel));
        let Some(panel) = self.panels.get_mut(&panel_id) else {
            return;
        };
        if !observation.targets(panel) || !eligible(panel) {
            return;
        }
        let Some(seq) = panel.in_flight_seq else {
            self.observation = observation.start(panel);
            return;
        };
        if can_defer {
            self.observation = Some(Observation {
                frame: Frame::WaitingForPrior {
                    slot: panel.last_frame_slot,
                    seq,
                },
                ..observation
            });
        }
    }

    pub(super) fn request_observation(
        &mut self,
        surface: SurfaceKey,
        reply: OwnedFd,
        deadline: Instant,
    ) {
        if !self.observation_allowed() {
            self.revoke_observation();
            return;
        }
        if self.observation.is_some() || Instant::now() >= deadline {
            return;
        }
        let observation = Observation {
            surface: surface.clone(),
            reply,
            deadline,
            frame: Frame::Requested,
        };
        self.begin_observation(observation, &surface);
    }
}
