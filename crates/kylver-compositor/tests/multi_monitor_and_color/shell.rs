// SPDX-License-Identifier: MIT

use super::*;

#[derive(Default)]
pub(super) struct MultiOutputShellClient {
    pub(super) compositor: Option<WlCompositor>,
    pub(super) manager: Option<KylverShellManagerV1>,
    outputs: BTreeMap<u32, (WlOutput, String)>,
    removed_globals: Vec<u32>,
    closed_panels: Vec<String>,
    configured_panels: Vec<(String, u32, u32, u32, String)>,
}

wayland_client::delegate_dispatch!(MultiOutputShellClient: [WlRegistry: ()] => TestDispatch);
impl HandleEvent<WlRegistry> for MultiOutputShellClient {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        _: &(),
        (registry, qh): (&WlRegistry, &QueueHandle<Self>),
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_compositor" if self.compositor.is_none() => {
                    self.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
                }
                "kylver_shell_manager_v1" if self.manager.is_none() => {
                    self.manager = Some(registry.bind::<KylverShellManagerV1, _, _>(
                        name,
                        version.min(3),
                        qh,
                        (),
                    ));
                }
                "wl_output" => {
                    let out = registry.bind::<WlOutput, _, _>(name, version.min(4), qh, name);
                    self.outputs.insert(name, (out, String::new()));
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                self.removed_globals.push(name);
                if let Some((out, _)) = self.outputs.remove(&name)
                    && out.version() >= 3
                {
                    out.release();
                }
            }
            _ => {}
        }
    }
}

wayland_client::delegate_noop!(MultiOutputShellClient: ignore WlCompositor);

wayland_client::delegate_noop!(MultiOutputShellClient: ignore WlSurface);

wayland_client::delegate_dispatch!(MultiOutputShellClient: [WlOutput: u32] => TestDispatch);
impl HandleEvent<WlOutput, u32> for MultiOutputShellClient {
    fn handle(
        &mut self,
        event: wl_output::Event,
        global_name: &u32,
        _: (&WlOutput, &QueueHandle<Self>),
    ) {
        if let wl_output::Event::Name { name } = event
            && let Some((_, stored_name)) = self.outputs.get_mut(global_name)
        {
            *stored_name = name;
        }
    }
}

wayland_client::delegate_noop!(MultiOutputShellClient: ignore KylverShellManagerV1);

wayland_client::delegate_dispatch!(MultiOutputShellClient: [KylverShellPanelV1: String] => TestDispatch);
impl HandleEvent<KylverShellPanelV1, String> for MultiOutputShellClient {
    fn handle(
        &mut self,
        event: kylver_shell_panel_v1::Event,
        panel_id: &String,
        _: (&KylverShellPanelV1, &QueueHandle<Self>),
    ) {
        match event {
            kylver_shell_panel_v1::Event::Configure {
                width,
                height,
                scale_120,
                output_name,
            } => {
                self.configured_panels.push((
                    panel_id.clone(),
                    width,
                    height,
                    scale_120,
                    output_name,
                ));
            }
            kylver_shell_panel_v1::Event::Closed => {
                self.closed_panels.push(panel_id.clone());
            }
            _ => {}
        }
    }
}

impl Session<MultiOutputShellClient> {
    pub(super) fn mount_bar(&self, output: &WlOutput, id: &str) -> (WlSurface, KylverShellPanelV1) {
        let surface = self
            .data
            .compositor
            .as_ref()
            .expect("wl_compositor")
            .create_surface(&self.qh, ());
        let bar = self
            .data
            .manager
            .as_ref()
            .expect("shell manager")
            .create_panel(
                &surface,
                Some(output),
                PanelRole::Bar,
                PanelLayer::Bar,
                id.to_owned(),
                &self.qh,
                id.to_owned(),
            );

        (surface, bar)
    }
}
impl MultiOutputShellClient {
    pub(super) fn output(&self, target: &str) -> Option<(u32, WlOutput)> {
        self.outputs
            .iter()
            .find(|(_, (_, name))| name == target)
            .map(|(&global, (out, _))| (global, out.clone()))
    }
    pub(super) fn assert_hdmi_withdrawn(&self, hdmi_global_name: u32) {
        assert!(
            self.closed_panels.iter().any(|id| id == "bar:HDMI-A-1"),
            "kylver_shell_panel_v1::closed must fire for bar:HDMI-A-1, got {:?}",
            self.closed_panels
        );
        assert!(
            !self.closed_panels.iter().any(|id| id == "bar:DP-1"),
            "bar:DP-1 must stay open when HDMI-A-1 is unplugged"
        );
        assert!(
            self.removed_globals.contains(&hdmi_global_name),
            "HDMI-A-1 wl_output global ({hdmi_global_name}) must be withdrawn via global_remove, got {:?}",
            self.removed_globals
        );
    }
}
pub(super) fn open_window(state: &mut KylverState, id: OutputId, workspace: u32) -> WindowId {
    state.dispatch(Action::FocusOutput { id });
    state.dispatch(Action::SwitchWorkspace(workspace));
    let id = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id });
    id
}
pub(super) fn assert_workspaces(state: &KylverState, dp1_id: OutputId, hdmi_id: OutputId) {
    let dp1_ws = state
        .core
        .output(dp1_id)
        .expect("DP-1 core output")
        .active_workspace;
    let hdmi_ws = state
        .core
        .output(hdmi_id)
        .expect("HDMI-A-1 core output")
        .active_workspace;
    assert_eq!(dp1_ws, 1, "DP-1 must stay on workspace 1");
    assert_eq!(
        hdmi_ws, 2,
        "HDMI-A-1 must independently display workspace 2"
    );
}
pub(super) fn assert_output_snapshot(state: &KylverState) {
    let snap = state.compositor_snapshot();
    assert_eq!(snap.outputs.len(), 2);
    let dp1_snap = snap
        .outputs
        .iter()
        .find(|o| o.name == "DP-1")
        .expect("DP-1 in snapshot");
    let hdmi_snap = snap
        .outputs
        .iter()
        .find(|o| o.name == "HDMI-A-1")
        .expect("HDMI-A-1 in snapshot");
    assert_eq!(
        (dp1_snap.width, dp1_snap.height, dp1_snap.scale_120),
        (2560, 1440, 150)
    );
    assert_eq!(dp1_snap.active_workspace, 1);
    assert_eq!(
        (
            hdmi_snap.width,
            hdmi_snap.height,
            hdmi_snap.scale_120,
            hdmi_snap.x
        ),
        (1920, 1080, 120, 2048)
    );
    assert_eq!(hdmi_snap.active_workspace, 2);
}
pub(super) fn assert_windows_migrated(
    state: &KylverState,
    dp1_id: OutputId,
    win_dp1: WindowId,
    win_hdmi: WindowId,
) {
    assert!(
        state.core.window(win_dp1).is_some(),
        "DP-1 window must remain open after HDMI-A-1 unplug"
    );
    assert!(
        state.core.window(win_hdmi).is_some(),
        "HDMI-A-1 window must migrate cleanly to DP-1 instead of being dropped"
    );
    assert_eq!(state.core.focused_output(), dp1_id);
    assert_eq!(state.compositor_snapshot().outputs.len(), 1);
}
