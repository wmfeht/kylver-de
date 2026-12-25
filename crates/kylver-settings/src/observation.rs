// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::broker::panel::PanelTree;
use kylver_protocol::shm_ring::FrameCommitMeta;
use kylver_shell_core::panel_runtime::PanelObservation;
use kylver_shell_core::{CpuPanelRuntime, PanelRuntimeError};

use crate::state::SettingsState;

#[derive(Default)]
pub struct SettingsObservation {
    inner: PanelObservation,
    protected: bool,
    revoked: bool,
}

impl SettingsObservation {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_protected(&mut self, protected: bool) {
        self.protected = protected;
        if protected {
            self.inner.revoke();
        }
    }

    #[must_use]
    pub const fn is_protected(&self) -> bool {
        self.protected
    }

    pub fn revoke(&mut self) {
        self.revoked = true;
        self.inner.revoke();
    }

    pub fn allow(&mut self) {
        self.revoked = false;
    }

    pub fn request(&mut self, runtime: &mut CpuPanelRuntime<SettingsState>, wl_surface_id: u32) {
        let allowed = !self.revoked && !self.protected;
        self.inner.request(runtime, wl_surface_id, allowed);
    }

    pub fn step_frame(
        &mut self,
        runtime: &mut CpuPanelRuntime<SettingsState>,
        dt: f64,
    ) -> Result<Option<FrameCommitMeta>, PanelRuntimeError> {
        let glass = runtime.inspect_state(|state| state.glass_spec());
        if self.revoked || self.protected {
            self.inner.revoke();
        }
        let frame = self.inner.step(runtime, dt, glass);
        if self.revoked || self.protected {
            self.inner.revoke();
        }
        frame
    }

    #[must_use]
    pub fn panel_tree(
        &self,
        runtime: &CpuPanelRuntime<SettingsState>,
        wl_surface_id: u32,
        frame_seq: u32,
    ) -> Option<&PanelTree> {
        if self.revoked || self.protected {
            self.inner.revoke_read();
            return None;
        }
        self.inner.get(runtime, wl_surface_id, frame_seq)
    }
}
