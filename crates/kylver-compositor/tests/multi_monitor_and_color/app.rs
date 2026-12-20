// SPDX-License-Identifier: MIT

use super::*;

#[derive(Default)]
pub(super) struct FractionalAppClient {
    pub(super) compositor: Option<WlCompositor>,
    pub(super) shm: Option<WlShm>,
    pub(super) wm_base: Option<XdgWmBase>,
    pub(super) fractional_mgr: Option<WpFractionalScaleManagerV1>,
    output_names: HashMap<ClientObjectId, String>,
    entered_outputs: Vec<String>,
    left_outputs: Vec<String>,
    preferred_scales: Vec<u32>,
    pub(super) configured_serials: Vec<u32>,
}

wayland_client::delegate_dispatch!(FractionalAppClient: [WlRegistry: ()] => TestDispatch);
impl HandleEvent<WlRegistry> for FractionalAppClient {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        _: &(),
        (registry, qh): (&WlRegistry, &QueueHandle<Self>),
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" if self.compositor.is_none() => {
                    self.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
                }
                "wl_shm" if self.shm.is_none() => {
                    self.shm = Some(registry.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" if self.wm_base.is_none() => {
                    self.wm_base =
                        Some(registry.bind::<XdgWmBase, _, _>(name, version.min(5), qh, ()));
                }
                "wp_fractional_scale_manager_v1" if self.fractional_mgr.is_none() => {
                    self.fractional_mgr = Some(registry.bind::<WpFractionalScaleManagerV1, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
                "wl_output" => {
                    let out = registry.bind::<WlOutput, _, _>(name, version.min(4), qh, ());
                    self.output_names.insert(out.id(), String::new());
                }
                _ => {}
            }
        }
    }
}

wayland_client::delegate_noop!(FractionalAppClient: ignore WlCompositor);

wayland_client::delegate_noop!(FractionalAppClient: ignore WlShm);

wayland_client::delegate_noop!(FractionalAppClient: ignore WlShmPool);

wayland_client::delegate_noop!(FractionalAppClient: ignore WlBuffer);

wayland_client::delegate_dispatch!(FractionalAppClient: [WlOutput: ()] => TestDispatch);
impl HandleEvent<WlOutput> for FractionalAppClient {
    fn handle(
        &mut self,
        event: wl_output::Event,
        _: &(),
        (proxy, _): (&WlOutput, &QueueHandle<Self>),
    ) {
        if let wl_output::Event::Name { name } = event {
            self.output_names.insert(proxy.id(), name);
        }
    }
}

wayland_client::delegate_dispatch!(FractionalAppClient: [XdgWmBase: ()] => TestDispatch);

wayland_client::delegate_dispatch!(FractionalAppClient: [XdgSurface: ()] => TestDispatch);
impl HandleEvent<XdgSurface> for FractionalAppClient {
    fn handle(
        &mut self,
        event: xdg_surface::Event,
        _: &(),
        (xdg_surface, _): (&XdgSurface, &QueueHandle<Self>),
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surface.ack_configure(serial);
            self.configured_serials.push(serial);
        }
    }
}

wayland_client::delegate_noop!(FractionalAppClient: ignore XdgToplevel);

wayland_client::delegate_noop!(FractionalAppClient: ignore WpFractionalScaleManagerV1);

wayland_client::delegate_dispatch!(FractionalAppClient: [WpFractionalScaleV1: ()] => TestDispatch);
impl HandleEvent<WpFractionalScaleV1> for FractionalAppClient {
    fn handle(
        &mut self,
        event: wp_fractional_scale_v1::Event,
        _: &(),
        _: (&WpFractionalScaleV1, &QueueHandle<Self>),
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            self.preferred_scales.push(scale);
        }
    }
}

wayland_client::delegate_dispatch!(FractionalAppClient: [WlSurface: ()] => TestDispatch);
impl HandleEvent<WlSurface> for FractionalAppClient {
    fn handle(&mut self, event: wl_surface::Event, _: &(), _: (&WlSurface, &QueueHandle<Self>)) {
        match event {
            wl_surface::Event::Enter { output } => {
                let name = self
                    .output_names
                    .get(&output.id())
                    .cloned()
                    .unwrap_or_default();
                self.entered_outputs.push(name);
            }
            wl_surface::Event::Leave { output } => {
                let name = self
                    .output_names
                    .get(&output.id())
                    .cloned()
                    .unwrap_or_default();
                self.left_outputs.push(name);
            }
            _ => {}
        }
    }
}

impl FractionalAppClient {
    pub(super) fn assert_on_dp1(&self) {
        assert!(
            self.entered_outputs.iter().any(|n| n == "DP-1"),
            "window on DP-1 must receive wl_surface::enter(DP-1), got {:?}",
            self.entered_outputs
        );
        assert_eq!(
            self.preferred_scales.last().copied(),
            Some(150),
            "window on DP-1 (1.25x) must receive preferred_scale=150, got {:?}",
            self.preferred_scales
        );
    }
    pub(super) fn assert_crossed_to_hdmi(&self) {
        assert!(
            self.left_outputs.iter().any(|n| n == "DP-1"),
            "client must receive wl_surface::leave(DP-1), got {:?}",
            self.left_outputs
        );
        assert!(
            self.entered_outputs.iter().any(|n| n == "HDMI-A-1"),
            "client must receive wl_surface::enter(HDMI-A-1), got {:?}",
            self.entered_outputs
        );
        assert_eq!(
            self.preferred_scales.last().copied(),
            Some(120),
            "preferred_scale must transition 150 -> 120 after crossing onto HDMI-A-1, got {:?}",
            self.preferred_scales
        );
    }
}
pub(super) fn drag_to_hdmi(state: &mut KylverState) {
    // Drag the floating window across the shared x=2048 boundary onto HDMI-A-1 using Mod+LeftDrag.
    state.apply_pointer_motion((600.0, 350.0).into(), 100);
    state.modifiers.logo = true;
    state.apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 110);
    assert!(
        state.core.active_grab().is_some(),
        "Mod+LeftDrag on floating window must begin move grab"
    );
    // Cross the x=2048 boundary onto HDMI-A-1 (window center lands cleanly inside HDMI-A-1).
    state.apply_pointer_motion((2450.0, 350.0).into(), 120);
    state.apply_pointer_button(BTN_LEFT, ButtonState::Released, 130);
    state.modifiers.logo = false;
}
pub(super) fn assert_pointer_on_hdmi(state: &KylverState, hdmi_id: OutputId) {
    assert_eq!(
        state.core.focused_output(),
        hdmi_id,
        "pointer drag across x=2048 must focus HDMI-A-1"
    );
    assert!(
        state.pointer_location.x >= 2048.0,
        "pointer must reside on HDMI-A-1, got {:?}",
        state.pointer_location
    );
}
