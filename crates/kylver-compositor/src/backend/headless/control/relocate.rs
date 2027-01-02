// SPDX-License-Identifier: MIT

use kylver_core::{Action, WindowId, WorkspaceKey};

use super::{ClientState, HeadlessControl, HeadlessHandle, LoopData, click};

#[derive(serde::Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Relocation {
    Workspace(u32),
    Output(String),
}

impl HeadlessHandle {
    pub fn relocate_window(
        &self,
        window: WindowId,
        revision: u64,
        destination: Relocation,
        dry_run: bool,
    ) -> anyhow::Result<bool> {
        self.request(
            |reply| HeadlessControl::Relocate {
                window,
                revision,
                destination,
                dry_run,
                reply,
            },
            "relocate fixture window",
        )
    }
}

impl LoopData {
    pub(super) fn relocate_window(
        &mut self,
        window: WindowId,
        revision: u64,
        destination: Relocation,
        dry_run: bool,
    ) -> bool {
        let Some(source) = self.fixture_workspace(window, revision) else {
            return false;
        };
        let Some((expected, action)) = self.relocation(window, source, destination) else {
            return false;
        };
        if dry_run || source == expected {
            return true;
        }
        self.state.dispatch(action);
        self.state
            .core
            .window(window)
            .is_some_and(|w| w.workspace_key() == expected)
    }

    fn fixture_workspace(&self, window: WindowId, revision: u64) -> Option<WorkspaceKey> {
        self.virtual_ms?;
        let state = &self.state;
        if state.capture_blocked()
            || !state.core.is_dpms_on()
            || state.core.is_overview_active()
            || state.keyboard.is_grabbed()
            || click::pointer_blocked(state)
            || !state.modal_windows.is_empty()
        {
            return None;
        }
        let scene = state.compositor_snapshot();
        if scene.structural_revision != revision || scene.blocking_modal.is_some() {
            return None;
        }
        let target = scene.windows.iter().find(|w| w.id == window.0)?;
        let slot = target.app_id.strip_prefix("org.kylver.Fixture")?;
        let client = self.window_client(window)?;
        if !matches!(slot, "1" | "2" | "3" | "4")
            || target.is_hidden()
            || target.modal_parent.is_some()
            || client.get_data::<ClientState>()?.security_context.is_some()
        {
            return None;
        }
        let source = state.core.window(window)?.workspace_key();
        state
            .core
            .output(source.output)?
            .is_independent()
            .then_some(source)
    }

    fn relocation(
        &self,
        window: WindowId,
        source: WorkspaceKey,
        destination: Relocation,
    ) -> Option<(WorkspaceKey, Action)> {
        match destination {
            Relocation::Workspace(workspace) => {
                if !(1..=WorkspaceKey::MAX_INDEX).contains(&workspace) {
                    return None;
                }
                // The ordinary workspace move follows the focused output.
                let action = Action::RelocateWindowToWorkspace {
                    windows: vec![window],
                    output: Some(source.output),
                    workspace,
                    restore_focus: None,
                    restore_fullscreen: Box::default(),
                    restore_last_fullscreen_focus: None,
                    restore_maximized: Box::default(),
                    restore_last_maximized_focus: None,
                };
                Some((WorkspaceKey::new(source.output, workspace), action))
            }
            Relocation::Output(name) => {
                let output = self.state.outputs.output_by_name(&name)?.id;
                let target = self.state.core.output(output)?;
                target.is_independent().then_some((
                    WorkspaceKey::new(output, target.active_workspace),
                    Action::MoveWindowToOutput { window, output },
                ))
            }
        }
    }
}
