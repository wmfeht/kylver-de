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
pub(super) struct Launcher {
    pub(super) id: PanelId,
    surface: ObjectId,
    resource: ObjectId,
    epoch: u64,
    geometry: PanelGeometry,
    scale_120: u32,
}

impl Launcher {
    fn capture(state: &KylverState, bar: &ShellPanelRecord, output: OutputId) -> Option<Self> {
        let manager = state.shell.launcher_consent_manager(bar)?;
        let mut launchers = state
            .shell
            .panels()
            .filter(|p| p.visible && (p.role == PanelRole::Launcher || p.panel_key == "launcher"));
        let panel = inspectable_panel(state, launchers.next()?.id)?;
        if launchers.next().is_some()
            || panel.role != PanelRole::Launcher
            || panel.panel_key != "launcher"
            || panel.client_id != bar.client_id
            || !manager.id().same_client_as(&panel.resource.id())
            || panel_output_id(state, panel)? != u64::from(output.0)
            || panel.last_frame_seq.is_none()
        {
            return None;
        }
        Some(Self {
            id: panel.id,
            surface: panel.surface.id(),
            resource: panel.resource.id(),
            epoch: panel.inspection_epoch,
            geometry: panel.geometry,
            scale_120: panel.scale_120,
        })
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct Target {
    pub(super) launcher: Option<Launcher>,
    pub(super) bar: PanelId,
    pub(super) generation: u64,
    surface: ObjectId,
    bar_epoch: u64,
    owner: ClientId,
    pub(super) output: OutputId,
    epoch: u32,
    geometry: PanelGeometry,
    modal: ObjectId,
}

impl Target {
    pub(super) fn ready(state: &KylverState, launcher: bool) -> Option<(Self, Option<u32>)> {
        let (target, modal) = Self::capture(state, launcher)?;
        let bar = state.shell.panel(target.bar)?;
        state.shell.panel_consent_manager(bar)?;
        if modal.visible || !target.settled(state)? || bar.last_frame_seq.is_none() {
            return None;
        }
        Some((target, modal.last_frame_seq))
    }

    pub(super) fn settled(&self, state: &KylverState) -> Option<bool> {
        if let Some(launcher) = &self.launcher
            && state.shell.panel(launcher.id)?.pending_commit.is_some()
        {
            return Some(false);
        }
        Some(state.shell.panel(self.bar)?.pending_commit.is_none())
    }

    fn capture(state: &KylverState, launcher: bool) -> Option<(Self, &ShellPanelRecord)> {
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
                launcher: if launcher {
                    Some(Launcher::capture(state, bar, output)?)
                } else {
                    None
                },
                bar: bar.id,
                bar_epoch: bar.inspection_epoch,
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
        let (target, modal) = Self::capture(state, self.launcher.is_some())?;
        (*self == target).then_some(modal)
    }
}
