// SPDX-License-Identifier: MIT

use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
enum DeadOutputTraceEvent {
    GlobalRemove(u32),
    OutputEvent {
        global_name: u32,
        kind: &'static str,
    },
    SurfaceEnter {
        global_name: u32,
    },
    SurfaceLeave {
        global_name: u32,
    },
}

#[derive(Default)]
pub(super) struct DeadOutputTraceClient {
    pub(super) compositor: Option<WlCompositor>,
    pub(super) wm_base: Option<XdgWmBase>,
    /// Keep every bound `WlOutput` alive (intentionally never calling `.release()` on
    /// `global_remove`, simulating a busy sctk client or same-turn disable+enable).
    bound_outputs: Vec<(u32, WlOutput)>,
    global_by_proxy: HashMap<ClientObjectId, u32>,
    name_by_global: HashMap<u32, String>,
    trace: Vec<DeadOutputTraceEvent>,
    pending_configure: Option<u32>,
}

impl DeadOutputTraceClient {
    pub(super) fn latest_global_for_name(&self, name: &str) -> Option<u32> {
        self.bound_outputs.iter().rev().find_map(|(global, _)| {
            self.name_by_global
                .get(global)
                .filter(|n| n.as_str() == name)
                .map(|_| *global)
        })
    }

    fn assert_no_events_after_global_remove(&self, removed_global: u32, context: &str) {
        let remove_pos = self
            .trace
            .iter()
            .position(|ev| *ev == DeadOutputTraceEvent::GlobalRemove(removed_global))
            .unwrap_or_else(|| {
                panic!(
                    "{context}: expected wl_registry.global_remove({removed_global}), trace={:?}",
                    self.trace
                )
            });
        let violations: Vec<&DeadOutputTraceEvent> = self.trace[remove_pos + 1..]
            .iter()
            .filter(|event| event.concerns(removed_global))
            .collect();
        assert!(
            violations.is_empty(),
            "{context}: received events for removed wl_output global {removed_global} after global_remove: {violations:?}\nfull trace: {:?}",
            self.trace
        );
    }
}

wayland_client::delegate_dispatch!(DeadOutputTraceClient: [WlRegistry: ()] => TestDispatch);
impl HandleEvent<WlRegistry> for DeadOutputTraceClient {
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
                "xdg_wm_base" => {
                    self.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_output" => {
                    let proxy: WlOutput = registry.bind(name, version.min(4), qh, name);
                    self.global_by_proxy.insert(proxy.id(), name);
                    self.bound_outputs.push((name, proxy));
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                // Intentionally do NOT release the old `WlOutput` proxy so any server-side
                // reuse of the old Smithay `Output` immediately shows up in `self.trace`.
                self.trace.push(DeadOutputTraceEvent::GlobalRemove(name));
            }
            _ => {}
        }
    }
}

wayland_client::delegate_noop!(DeadOutputTraceClient: ignore WlCompositor);

wayland_client::delegate_dispatch!(DeadOutputTraceClient: [WlOutput: u32] => TestDispatch);
impl HandleEvent<WlOutput, u32> for DeadOutputTraceClient {
    fn handle(
        &mut self,
        event: wl_output::Event,
        &global_name: &u32,
        _: (&WlOutput, &QueueHandle<Self>),
    ) {
        let kind = match event {
            wl_output::Event::Geometry { .. } => "geometry",
            wl_output::Event::Mode { .. } => "mode",
            wl_output::Event::Done => "done",
            wl_output::Event::Scale { .. } => "scale",
            wl_output::Event::Name { name } => {
                self.name_by_global.insert(global_name, name);
                "name"
            }
            wl_output::Event::Description { .. } => "description",
            _ => "other",
        };
        self.trace
            .push(DeadOutputTraceEvent::OutputEvent { global_name, kind });
    }
}

wayland_client::delegate_dispatch!(DeadOutputTraceClient: [WlSurface: ()] => TestDispatch);
impl HandleEvent<WlSurface> for DeadOutputTraceClient {
    fn handle(&mut self, event: wl_surface::Event, _: &(), _: (&WlSurface, &QueueHandle<Self>)) {
        match event {
            wl_surface::Event::Enter { output } => {
                if let Some(&global_name) = self.global_by_proxy.get(&output.id()) {
                    self.trace
                        .push(DeadOutputTraceEvent::SurfaceEnter { global_name });
                }
            }
            wl_surface::Event::Leave { output } => {
                if let Some(&global_name) = self.global_by_proxy.get(&output.id()) {
                    self.trace
                        .push(DeadOutputTraceEvent::SurfaceLeave { global_name });
                }
            }
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(DeadOutputTraceClient: [XdgWmBase: ()] => TestDispatch);

wayland_client::delegate_dispatch!(DeadOutputTraceClient: [XdgSurface: ()] => TestDispatch);
impl HandleEvent<XdgSurface> for DeadOutputTraceClient {
    fn handle(
        &mut self,
        event: xdg_surface::Event,
        _: &(),
        (xdg, _): (&XdgSurface, &QueueHandle<Self>),
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            self.pending_configure = Some(serial);
            xdg.ack_configure(serial);
        }
    }
}

wayland_client::delegate_noop!(DeadOutputTraceClient: ignore XdgToplevel);

impl DeadOutputTraceEvent {
    fn concerns(&self, global: u32) -> bool {
        match self {
            Self::OutputEvent { global_name, .. }
            | Self::SurfaceEnter { global_name }
            | Self::SurfaceLeave { global_name } => *global_name == global,
            Self::GlobalRemove(_) => false,
        }
    }
}
pub(super) struct RetiredOutputTrace<'a> {
    pub(super) display: &'a mut Display<KylverState>,
    pub(super) state: &'a mut KylverState,
    pub(super) client: Session<DeadOutputTraceClient>,
    pub(super) hdmi_id: OutputId,
    pub(super) hdmi_summary: OutputSummary,
    pub(super) win_id: WindowId,
}
impl RetiredOutputTrace<'_> {
    fn pump(&mut self, rounds: usize) {
        self.client.pump(self.display, self.state, rounds);
    }
    fn move_back_to_hdmi(&mut self) {
        self.state.dispatch(Action::MoveWindowToOutput {
            window: self.win_id,
            output: self.hdmi_id,
        });
        self.pump(6);
    }
    pub(super) fn enter_hdmi(&mut self, g1: u32) {
        self.state.dispatch(Action::MoveWindowToOutput {
            window: self.win_id,
            output: self.hdmi_id,
        });
        self.pump(5);
        assert!(
            self.client
                .data
                .trace
                .contains(&DeadOutputTraceEvent::SurfaceEnter { global_name: g1 }),
            "surface must initially enter HDMI-A-8 global {g1}: {:?}",
            self.client.data.trace
        );
    }
    pub(super) fn reenable_same_turn(&mut self, g1: u32) -> u32 {
        // (a) Disable + re-enable in the SAME turn (before client reads or releases old wl_output).
        self.client.data.trace.clear();
        let mut hdmi_disabled = self.hdmi_summary.clone();
        hdmi_disabled.enabled = false;
        self.state
            .reconfigure_output(self.hdmi_id, hdmi_disabled)
            .expect("disable HDMI-A-8");
        self.state
            .reconfigure_output(self.hdmi_id, self.hdmi_summary.clone())
            .expect("re-enable HDMI-A-8 in same turn");
        self.move_back_to_hdmi();

        self.client
            .data
            .assert_no_events_after_global_remove(g1, "same-turn disable+re-enable");
        let g2 = self
            .client
            .data
            .latest_global_for_name("HDMI-A-8")
            .expect("new HDMI-A-8 global after same-turn re-enable");
        assert_ne!(
            g2, g1,
            "re-enabled output must advertise a new wl_output global"
        );
        assert!(
            self.client
                .data
                .trace
                .contains(&DeadOutputTraceEvent::SurfaceEnter { global_name: g2 }),
            "surface must enter new HDMI-A-8 global {g2}: {:?}",
            self.client.data.trace
        );

        g2
    }
    pub(super) fn reenable_later(&mut self, g1: u32, g2: u32) -> u32 {
        let mut hdmi_disabled = self.hdmi_summary.clone();
        hdmi_disabled.enabled = false;
        // (b) Disable, flush to client (without releasing g2), then re-enable in a LATER turn.
        self.client.data.trace.clear();
        self.state
            .reconfigure_output(self.hdmi_id, hdmi_disabled)
            .expect("disable HDMI-A-8");
        self.pump(5);
        self.client
            .data
            .assert_no_events_after_global_remove(g2, "disable phase before later re-enable");
        assert!(
            self.client
                .data
                .trace
                .contains(&DeadOutputTraceEvent::SurfaceLeave { global_name: g2 }),
            "disabling output must emit wl_surface.leave for {g2} before global_remove: {:?}",
            self.client.data.trace
        );

        self.state
            .reconfigure_output(self.hdmi_id, self.hdmi_summary.clone())
            .expect("re-enable HDMI-A-8 later");
        self.move_back_to_hdmi();

        self.client
            .data
            .assert_no_events_after_global_remove(g2, "later-turn re-enable without release");
        assert!(
            !self
                .client
                .data
                .trace
                .iter()
                .any(|event| event.concerns(g1)),
            "removed global {g1} must stay completely silent on later re-enable: {:?}",
            self.client.data.trace
        );
        let g3 = self
            .client
            .data
            .latest_global_for_name("HDMI-A-8")
            .expect("new HDMI-A-8 global after later re-enable");
        assert_ne!(g3, g2);
        assert!(
            self.client
                .data
                .trace
                .contains(&DeadOutputTraceEvent::SurfaceEnter { global_name: g3 }),
            "surface must enter new HDMI-A-8 global {g3}: {:?}",
            self.client.data.trace
        );

        g3
    }
    pub(super) fn unmirror(&mut self, g3: u32) -> u32 {
        // (c) Enter mirror mode, flush (without releasing g3), then exit mirror mode.
        self.client.data.trace.clear();
        let mut hdmi_mirrored = self.hdmi_summary.clone();
        hdmi_mirrored.mirror_of = Some("kylver-0".to_owned());
        self.state
            .reconfigure_output(self.hdmi_id, hdmi_mirrored)
            .expect("mirror HDMI-A-8 onto kylver-0");
        self.pump(5);
        self.client
            .data
            .assert_no_events_after_global_remove(g3, "entering mirror mode");

        self.state
            .reconfigure_output(self.hdmi_id, self.hdmi_summary.clone())
            .expect("unmirror HDMI-A-8");
        self.move_back_to_hdmi();

        self.client
            .data
            .assert_no_events_after_global_remove(g3, "exiting mirror mode without release");
        let g4 = self
            .client
            .data
            .latest_global_for_name("HDMI-A-8")
            .expect("new HDMI-A-8 global after unmirror");
        assert_ne!(g4, g3);
        assert!(
            self.client
                .data
                .trace
                .contains(&DeadOutputTraceEvent::SurfaceEnter { global_name: g4 }),
            "surface must enter new HDMI-A-8 global {g4} after unmirror: {:?}",
            self.client.data.trace
        );

        g4
    }
    pub(super) fn remove_mirror_source(&mut self, g4: u32) {
        // (d) Enter mirror mode onto a third output DP-3, then remove DP-3 so HDMI-A-8 is
        //     automatically unmirrored via `OutputRegistry::remove_output`: g4 must stay silent after
        //     its global_remove and HDMI-A-8 must publish a fresh global g5.

        let dp3_id = self.state.add_output(OutputSummary {
            name: "DP-3".to_owned(),
            x: 3520,
            ..self.hdmi_summary.clone()
        });
        self.pump(5);
        self.client.data.trace.clear();
        let hdmi_mirror_dp3 = OutputSummary {
            mirror_of: Some("DP-3".to_owned()),
            ..self.hdmi_summary.clone()
        };
        self.state
            .reconfigure_output(self.hdmi_id, hdmi_mirror_dp3)
            .expect("mirror HDMI-A-8 onto DP-3");
        self.pump(5);
        self.client
            .data
            .assert_no_events_after_global_remove(g4, "mirroring HDMI-A-8 onto DP-3");

        assert!(self.state.remove_output(dp3_id).is_some());
        self.move_back_to_hdmi();

        self.client
            .data
            .assert_no_events_after_global_remove(g4, "auto-unmirror via mirror-source removal");
        let g5 = self
            .client
            .data
            .latest_global_for_name("HDMI-A-8")
            .expect("new HDMI-A-8 global after mirror-source removal");
        assert_ne!(g5, g4);
        assert!(
            self.client
                .data
                .trace
                .contains(&DeadOutputTraceEvent::SurfaceEnter { global_name: g5 }),
            "surface must enter new HDMI-A-8 global {g5} after mirror-source removal: {:?}",
            self.client.data.trace
        );
    }
}
