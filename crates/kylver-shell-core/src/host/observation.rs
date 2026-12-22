// SPDX-License-Identifier: MIT

use std::os::fd::OwnedFd;
use std::time::Instant;

use kylver_protocol::automation::write_frame;
use kylver_protocol::ipc::broker::panel::TREE_BYTES;
use rustix::net::{SendFlags, send};

use super::{HostRuntime, HostTransport, MountedPanel, SurfaceKey, panels::guard_panel_call};

pub(super) struct Observation {
    surface: SurfaceKey,
    reply: OwnedFd,
    pub(super) deadline: Instant,
    frame: Option<(u32, u32)>,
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
        if self.targets(panel) && self.frame.is_none() {
            self.frame = Some((slot, seq));
        }
    }

    pub(super) fn submitted(&self) -> bool {
        self.frame.is_some()
    }

    pub(super) fn deliver(self, panel: &MountedPanel, slot: u32, seq: u32) {
        if self.frame != Some((slot, seq)) || !eligible(panel) || Instant::now() >= self.deadline {
            return;
        }
        let _ = guard_panel_call(&panel.panel_id, "panel_tree", || {
            let tree = panel.driver.panel_tree(self.surface_id(), seq)?;
            if tree.wl_surface_id != self.surface_id() || tree.frame_seq != seq {
                return None;
            }
            tree.validate_tree().ok()?;
            let mut bytes = Vec::new();
            write_frame(&mut bytes, tree, TREE_BYTES).ok()?;
            if Instant::now() < self.deadline {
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

pub(super) fn eligible(panel: &MountedPanel) -> bool {
    panel.last_visible == Some(true)
        && !panel.protected
        && guard_panel_call(&panel.panel_id, "check visibility", || {
            panel.driver.is_visible() && !panel.driver.is_protected()
        })
        .unwrap_or(false)
}

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn request_observation(
        &mut self,
        surface: SurfaceKey,
        reply: OwnedFd,
        deadline: Instant,
    ) {
        if self.observation.is_some()
            || self.panel_consent.is_some()
            || self.active_modal.is_protected()
            || self.idle_daemon.lock_status().locked
            || Instant::now() >= deadline
        {
            return;
        }
        let Some(panel) = self
            .wayland
            .panel_id_for_surface(&surface)
            .and_then(|id| self.panels.get_mut(id))
        else {
            return;
        };
        let observation = Observation {
            surface,
            reply,
            deadline,
            frame: None,
        };
        if panel.in_flight_seq.is_some() || !observation.targets(panel) || !eligible(panel) {
            return;
        }
        if guard_panel_call(&panel.panel_id, "observe_next_frame", || {
            panel.driver.observe_next_frame(observation.surface_id());
        })
        .is_some()
        {
            self.observation = Some(observation);
        }
    }
}
