// SPDX-License-Identifier: MIT

use kylver_core::OutputId;
use kylver_gpu::PanelId;
use kylver_protocol::wayland::server::kylver_shell_manager_v1::PanelRole;
use smithay::reexports::wayland_server::{
    Resource,
    backend::{ClientId, ObjectId},
};

use crate::{
    shell_protocol::{PanelGeometry, ShellPanelRecord},
    state::KylverState,
};

use super::super::{inspectable_panel, panel_output_id};

#[derive(PartialEq, Eq)]
pub(super) struct Target {
    pub(super) bar: PanelId,
    pub(super) generation: u64,
    surface: ObjectId,
    owner: ClientId,
    pub(super) output: OutputId,
    epoch: u32,
    geometry: PanelGeometry,
    modal: ObjectId,
}

impl Target {
    pub(super) fn ready(state: &KylverState) -> Option<(Self, Option<u32>)> {
        let (target, modal) = Self::capture(state)?;
        let bar = state.shell.panel(target.bar)?;
        state.shell.panel_consent_manager(bar)?;
        if modal.visible || bar.pending_commit.is_some() || bar.last_frame_seq.is_none() {
            return None;
        }
        Some((target, modal.last_frame_seq))
    }

    fn capture(state: &KylverState) -> Option<(Self, &ShellPanelRecord)> {
        if state.core.is_locked() || !state.core.is_dpms_on() || !state.shell.supports_protection()
        {
            return None;
        }
        let mut bars = state
            .shell
            .panels()
            .filter(|p| p.visible && p.role == PanelRole::Bar);
        let bar = inspectable_panel(state, bars.next()?.id)?;
        let output = bar.effective_output_id()?;
        let name = &state.outputs.get(output)?.info.name;
        if bars.next().is_some()
            || bar.panel_key.strip_prefix("bar:") != Some(name)
            || bar.output_name.as_ref() != Some(name)
            || panel_output_id(state, bar)? != u64::from(output.0)
        {
            return None;
        }
        let mut modals = state
            .shell
            .panels()
            .filter(|p| p.role == PanelRole::Modal && p.panel_key == "luau-modal");
        let modal = modals.next()?;
        if modals.next().is_some()
            || !modal.resource.is_alive()
            || !modal.surface.is_alive()
            || modal.client_id != bar.client_id
            || state
                .shell
                .panels()
                .any(|p| p.visible && p.protection.blocked() && p.id != modal.id)
        {
            return None;
        }
        Some((
            Self {
                bar: bar.id,
                generation: state.shell.manager_connect_seq(),
                surface: bar.surface.id(),
                owner: bar.client_id.clone(),
                output,
                epoch: state.output_management.serial(),
                geometry: bar.geometry,
                modal: modal.surface.id(),
            },
            modal,
        ))
    }

    pub(super) fn current<'a>(&self, state: &'a KylverState) -> Option<&'a ShellPanelRecord> {
        let (target, modal) = Self::capture(state)?;
        (*self == target).then_some(modal)
    }
}
