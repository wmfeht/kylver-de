// SPDX-License-Identifier: MIT

use super::*;

#[derive(Default)]
pub(super) struct MirrorObserverOutput {
    proxy: Option<WlOutput>,
    xdg_output: Option<ZxdgOutputV1>,
    name: Option<String>,
    pub(super) logical_pos: Option<(i32, i32)>,
    pub(super) logical_size: Option<(i32, i32)>,
}

#[derive(Default)]
pub(super) struct MirrorObserverClient {
    compositor: Option<WlCompositor>,
    shell_manager: Option<KylverShellManagerV1>,
    xdg_output_mgr: Option<ZxdgOutputManagerV1>,
    pub(super) wlr_mgr_global: Option<(u32, u32)>,
    outputs: HashMap<u32, MirrorObserverOutput>,
    removed_globals: Vec<u32>,
    closed_panels: Vec<String>,
}

impl MirrorObserverClient {
    pub(super) fn active_output_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .outputs
            .values()
            .filter_map(|o| o.name.clone())
            .collect();
        names.sort();
        names
    }

    pub(super) fn find_output(&self, target_name: &str) -> Option<(u32, &MirrorObserverOutput)> {
        self.outputs
            .iter()
            .find(|(_, o)| o.name.as_deref() == Some(target_name))
            .map(|(&gname, o)| (gname, o))
    }
}

wayland_client::delegate_dispatch!(MirrorObserverClient: [WlRegistry: ()] => TestDispatch);
impl HandleEvent<WlRegistry> for MirrorObserverClient {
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
                "wl_compositor" => {
                    self.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "kylver_shell_manager_v1" => {
                    self.shell_manager = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "zxdg_output_manager_v1" => {
                    let mgr: ZxdgOutputManagerV1 = registry.bind(name, version.min(3), qh, ());
                    self.observe_existing_outputs(mgr, qh);
                }
                "zwlr_output_manager_v1" => {
                    self.wlr_mgr_global = Some((name, version));
                }
                "wl_output" => {
                    let out: WlOutput = registry.bind(name, version.min(4), qh, name);
                    let xdg_output = self
                        .xdg_output_mgr
                        .as_ref()
                        .map(|mgr| mgr.get_xdg_output(&out, qh, name));
                    self.outputs.insert(
                        name,
                        MirrorObserverOutput {
                            proxy: Some(out),
                            xdg_output,
                            ..MirrorObserverOutput::default()
                        },
                    );
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                self.withdraw(name);
            }
            _ => {}
        }
    }
}

wayland_client::delegate_noop!(MirrorObserverClient: ignore WlCompositor);

wayland_client::delegate_noop!(MirrorObserverClient: ignore WlSurface);

wayland_client::delegate_noop!(MirrorObserverClient: ignore KylverShellManagerV1);

wayland_client::delegate_dispatch!(MirrorObserverClient: [KylverShellPanelV1: String] => TestDispatch);
impl HandleEvent<KylverShellPanelV1, String> for MirrorObserverClient {
    fn handle(
        &mut self,
        event: kylver_shell_panel_v1::Event,
        panel_id: &String,
        _: (&KylverShellPanelV1, &QueueHandle<Self>),
    ) {
        if matches!(event, kylver_shell_panel_v1::Event::Closed) {
            self.closed_panels.push(panel_id.clone());
        }
    }
}

wayland_client::delegate_noop!(MirrorObserverClient: ignore ZxdgOutputManagerV1);

wayland_client::delegate_dispatch!(MirrorObserverClient: [WlOutput: u32] => TestDispatch);
impl HandleEvent<WlOutput, u32> for MirrorObserverClient {
    fn handle(
        &mut self,
        event: wl_output::Event,
        global_name: &u32,
        _: (&WlOutput, &QueueHandle<Self>),
    ) {
        if let wl_output::Event::Name { name } = event
            && let Some(entry) = self.outputs.get_mut(global_name)
        {
            entry.name = Some(name);
        }
    }
}

wayland_client::delegate_dispatch!(MirrorObserverClient: [ZxdgOutputV1: u32] => TestDispatch);
impl HandleEvent<ZxdgOutputV1, u32> for MirrorObserverClient {
    fn handle(
        &mut self,
        event: zxdg_output_v1::Event,
        global_name: &u32,
        _: (&ZxdgOutputV1, &QueueHandle<Self>),
    ) {
        let Some(entry) = self.outputs.get_mut(global_name) else {
            return;
        };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                entry.logical_pos = Some((x, y));
            }
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                entry.logical_size = Some((width, height));
            }
            zxdg_output_v1::Event::Name { name } if entry.name.is_none() => {
                entry.name = Some(name);
            }
            _ => {}
        }
    }
}

impl MirrorObserverClient {
    fn observe_existing_outputs(&mut self, mgr: ZxdgOutputManagerV1, qh: &QueueHandle<Self>) {
        for (&global_name, entry) in &mut self.outputs {
            if entry.xdg_output.is_none()
                && let Some(ref wl_out) = entry.proxy
            {
                entry.xdg_output = Some(mgr.get_xdg_output(wl_out, qh, global_name));
            }
        }
        self.xdg_output_mgr = Some(mgr);
    }
    fn withdraw(&mut self, name: u32) {
        self.removed_globals.push(name);
        let Some(removed) = self.outputs.remove(&name) else {
            return;
        };
        if let Some(xdg_out) = removed.xdg_output {
            xdg_out.destroy();
        }
        if let Some(wl_out) = removed.proxy
            && wl_out.version() >= 3
        {
            wl_out.release();
        }
    }
    pub(super) fn assert_only_source_visible(&self) {
        assert_eq!(
            self.active_output_names(),
            vec!["DP-1".to_owned()],
            "clients must only see independent wl_output DP-1 while HDMI-A-1 mirrors DP-1"
        );
        let (_, dp1_entry) = self.find_output("DP-1").expect("DP-1 wl_output");
        assert_eq!(dp1_entry.logical_pos, Some((0, 0)));
        assert_eq!(dp1_entry.logical_size, Some((2048, 1152)));
    }
    pub(super) fn assert_remirrored(&self, hdmi_global_name: u32) {
        assert!(
            self.removed_globals.contains(&hdmi_global_name),
            "re-mirroring HDMI-A-1 must withdraw its wl_output global ({hdmi_global_name}), removed={:?}",
            self.removed_globals
        );
        assert_eq!(
            self.active_output_names(),
            vec!["DP-1".to_owned()],
            "Wayland client must only see DP-1 after HDMI-A-1 enters mirror mode"
        );
        assert!(
            self.closed_panels.iter().any(|p| p == "bar:HDMI-A-1"),
            "bar:HDMI-A-1 must close when HDMI-A-1 enters mirror mode: {:?}",
            self.closed_panels
        );
        assert!(
            !self.closed_panels.iter().any(|p| p == "bar:DP-1"),
            "bar:DP-1 must stay open when HDMI-A-1 enters mirror mode"
        );
    }
    pub(super) fn assert_hdmi_restored(&self, state: &KylverState, hdmi_id: OutputId) {
        assert_eq!(
            self.active_output_names(),
            vec!["HDMI-A-1".to_owned()],
            "disconnecting mirror source DP-1 must restore HDMI-A-1 wl_output global"
        );
        let (_, restored_hdmi) = self.find_output("HDMI-A-1").expect("restored HDMI-A-1");
        assert_eq!(restored_hdmi.logical_pos, Some((2048, 0)));
        assert_eq!(restored_hdmi.logical_size, Some((1920, 1080)));
        assert_eq!(
            state.outputs.get(hdmi_id).expect("HDMI-A-1").mirror_of,
            None
        );
    }
}

pub(super) fn assert_initial_ipc(ipc_initial: &[OutputSummary]) {
    let hdmi_ipc = ipc_initial
        .iter()
        .find(|o| o.name == "HDMI-A-1")
        .expect("HDMI-A-1 must remain visible in IPC monitor list");
    assert_eq!(hdmi_ipc.mirror_of.as_deref(), Some("DP-1"));
    assert!(hdmi_ipc.enabled);
}
pub(super) fn assert_mirrored_ipc(ipc_mirrored: &[OutputSummary]) {
    assert_eq!(
        ipc_mirrored
            .iter()
            .find(|o| o.name == "HDMI-A-1")
            .and_then(|o| o.mirror_of.as_deref()),
        Some("DP-1"),
        "IPC monitor list must still report HDMI-A-1 mirroring DP-1"
    );
}
pub(super) fn set_hdmi_mirror(state: &mut KylverState, source: &str, context: &str) {
    state
        .apply_monitor_set(
            "HDMI-A-1",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(source.to_owned()),
            None,
            None,
            None,
        )
        .expect(context);
}
type Bar = (WlSurface, KylverShellPanelV1);
impl Session<MirrorObserverClient> {
    pub(super) fn mount_independent_bars(&self) -> (u32, [Bar; 2]) {
        let obs = &self.data;
        assert_eq!(
            obs.active_output_names(),
            vec!["DP-1".to_owned(), "HDMI-A-1".to_owned()],
            "unmirroring HDMI-A-1 must immediately restore its wl_output global"
        );
        let (hdmi_global_name, hdmi_entry) =
            obs.find_output("HDMI-A-1").expect("HDMI-A-1 wl_output");
        assert_eq!(hdmi_entry.logical_pos, Some((2048, 0)));
        assert_eq!(hdmi_entry.logical_size, Some((1920, 1080)));
        let hdmi_wl_out = hdmi_entry.proxy.as_ref().expect("HDMI-A-1 proxy").clone();
        let dp1_wl_out = obs
            .find_output("DP-1")
            .and_then(|(_, e)| e.proxy.clone())
            .expect("DP-1 proxy");

        // Mount per-output shell bars on both independent outputs.
        let comp = obs.compositor.as_ref().expect("wl_compositor").clone();
        let sm = obs.shell_manager.as_ref().expect("shell manager").clone();

        let mount = |out: &WlOutput, id: &str| {
            let surf = comp.create_surface(&self.qh, ());
            let panel = sm.create_panel(
                &surf,
                Some(out),
                PanelRole::Bar,
                PanelLayer::Bar,
                id.to_owned(),
                &self.qh,
                id.to_owned(),
            );
            (surf, panel)
        };
        let bars = [
            mount(&dp1_wl_out, "bar:DP-1"),
            mount(&hdmi_wl_out, "bar:HDMI-A-1"),
        ];
        (hdmi_global_name, bars)
    }
}
pub(super) fn add_mirror_and_independent_output(state: &mut KylverState) {
    let mut dp2 = hdmi1_summary();
    dp2.name = "DP-2".to_owned();
    dp2.x = 3968;
    dp2.mirror_of = Some("HDMI-A-1".to_owned());
    let _dp2_id = state.add_output(dp2);

    let mut dp3 = hdmi1_summary();
    dp3.name = "DP-3".to_owned();
    dp3.x = 5888;
    dp3.mirror_of = None;
    let _dp3_id = state.add_output(dp3);
}
pub(super) fn disable_hdmi_source(state: &mut KylverState) {
    state
        .apply_monitor_set(
            "HDMI-A-1",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(false),
            None,
            None,
        )
        .expect("disable mirror source HDMI-A-1 while DP-3 remains independent");
}
