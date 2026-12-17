// SPDX-License-Identifier: MIT

use super::*;

use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface as ServerSurface;
#[derive(Default)]
struct PerSurfaceScaleRecord {
    entered: Vec<String>,
    left: Vec<String>,
    preferred_scales: Vec<u32>,
    preferred_buffer_scales: Vec<i32>,
}

#[derive(Default)]
pub(super) struct MultiWindowScaleClient {
    compositor: Option<WlCompositor>,
    wm_base: Option<XdgWmBase>,
    fractional_mgr: Option<WpFractionalScaleManagerV1>,
    output_names: HashMap<ClientObjectId, String>,
    surfaces: HashMap<usize, PerSurfaceScaleRecord>,
}

wayland_client::delegate_dispatch!(MultiWindowScaleClient: [WlRegistry: ()] => TestDispatch);
impl HandleEvent<WlRegistry> for MultiWindowScaleClient {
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
                "wl_compositor" => {
                    self.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "xdg_wm_base" => {
                    self.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wp_fractional_scale_manager_v1" => {
                    self.fractional_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_output" => {
                    let _out: WlOutput = registry.bind(name, version.min(4), qh, ());
                }
                _ => {}
            }
        }
    }
}

wayland_client::delegate_noop!(MultiWindowScaleClient: ignore WlCompositor);

wayland_client::delegate_dispatch!(MultiWindowScaleClient: [WlOutput: ()] => TestDispatch);
impl HandleEvent<WlOutput> for MultiWindowScaleClient {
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

wayland_client::delegate_noop!(MultiWindowScaleClient: ignore WpFractionalScaleManagerV1);

wayland_client::delegate_dispatch!(MultiWindowScaleClient: [WpFractionalScaleV1: usize] => TestDispatch);
impl HandleEvent<WpFractionalScaleV1, usize> for MultiWindowScaleClient {
    fn handle(
        &mut self,
        event: wp_fractional_scale_v1::Event,
        &idx: &usize,
        _: (&WpFractionalScaleV1, &QueueHandle<Self>),
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            self.surfaces
                .entry(idx)
                .or_default()
                .preferred_scales
                .push(scale);
        }
    }
}

wayland_client::delegate_dispatch!(MultiWindowScaleClient: [WlSurface: usize] => TestDispatch);
impl HandleEvent<WlSurface, usize> for MultiWindowScaleClient {
    fn handle(
        &mut self,
        event: wl_surface::Event,
        &idx: &usize,
        _: (&WlSurface, &QueueHandle<Self>),
    ) {
        let rec = self.surfaces.entry(idx).or_default();
        match event {
            wl_surface::Event::Enter { output } => {
                if let Some(name) = self.output_names.get(&output.id()).cloned() {
                    rec.entered.push(name);
                }
            }
            wl_surface::Event::Leave { output } => {
                if let Some(name) = self.output_names.get(&output.id()).cloned() {
                    rec.left.push(name);
                }
            }
            wl_surface::Event::PreferredBufferScale { factor } => {
                rec.preferred_buffer_scales.push(factor);
            }
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(MultiWindowScaleClient: [XdgWmBase: ()] => TestDispatch);

wayland_client::delegate_dispatch!(MultiWindowScaleClient: [XdgSurface: ()] => TestDispatch);
impl HandleEvent<XdgSurface> for MultiWindowScaleClient {
    fn handle(
        &mut self,
        event: xdg_surface::Event,
        _: &(),
        (xdg, _): (&XdgSurface, &QueueHandle<Self>),
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
        }
    }
}

wayland_client::delegate_noop!(MultiWindowScaleClient: ignore XdgToplevel);

type SurfaceHandles = (WlSurface, WpFractionalScaleV1, XdgSurface, XdgToplevel);
impl Session<MultiWindowScaleClient> {
    pub(super) fn map_columns(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) -> (Vec<SurfaceHandles>, Vec<WindowId>) {
        let client = &self.data;
        let qh = self.qh.clone();
        let comp = client.compositor.clone().expect("wl_compositor");
        let wm = client.wm_base.clone().expect("xdg_wm_base");
        let fs_mgr = client
            .fractional_mgr
            .clone()
            .expect("wp_fractional_scale_manager_v1");

        // (a) Map 4 windows on output A (1600x900 @ 1.0x) in `kylver.scroll` and focus window 2 so
        //     that window 4 extends past x=1600 into output B's logical rect (1600..2880 @ 1.5x).
        let mut handles = Vec::new();
        let mut win_ids = Vec::new();
        for idx in 0..4 {
            let surf = comp.create_surface(&qh, idx);
            let fs = fs_mgr.get_fractional_scale(&surf, &qh, idx);
            let xdg = wm.get_xdg_surface(&surf, &qh, ());
            let top = xdg.get_toplevel(&qh, ());
            surf.commit();
            self.pump(display, state, 4);
            let wid = state
                .windows
                .keys()
                .copied()
                .find(|id| !win_ids.contains(id))
                .expect("new window registered");
            win_ids.push(wid);
            handles.push((surf, fs, xdg, top));
        }

        (handles, win_ids)
    }
}
fn membership(wl: &ServerSurface) -> (Vec<OutputId>, u32) {
    use kylver_compositor::state::SurfaceOutputState;
    use smithay::wayland::compositor::with_states;
    with_states(wl, |states| {
        let lock = states
            .data_map
            .get::<Mutex<SurfaceOutputState>>()
            .expect("SurfaceOutputState");
        let guard = lock.lock().expect("lock");
        (guard.entered.clone(), guard.last_scale_120)
    })
}
pub(super) fn assert_overhang(state: &KylverState, win_ids: &[WindowId]) {
    // Confirm the layout genuinely placed at least one column overhanging into output B's rect.
    let overhanging_scroll_col = win_ids.iter().any(|&wid| {
        let r = state
            .core
            .window(wid)
            .expect("window state")
            .desired_pose
            .rect;
        r.x + r.width > 1600.0
    });
    assert!(
        overhanging_scroll_col,
        "expected at least one kylver.scroll column to overhang past x=1600 into DP-2's logical rect"
    );
}
impl MultiWindowScaleClient {
    pub(super) fn assert_columns(
        &self,
        state: &KylverState,
        win_ids: &[WindowId],
        (out_a, out_b): (OutputId, OutputId),
    ) {
        // Every scroll column owned by output A must enter ONLY output A and keep scale 120 (1.0x).
        for (idx, &wid) in win_ids.iter().enumerate() {
            let wl = state
                .windows
                .get(&wid)
                .and_then(|w| w.wl_surface())
                .expect("window wl_surface");

            let (entered, scale_120) = membership(&wl);
            assert_eq!(
                entered,
                vec![out_a],
                "scroll column {idx} (rect={:?}) must enter ONLY output A ({out_a:?}), not neighbour output B ({out_b:?})",
                state.core.window(wid).map(|w| w.desired_pose.rect)
            );
            assert_eq!(
                scale_120, 120,
                "scroll column {idx} must keep preferred scale 120 (1.0x), not DP-2's 180 (1.5x)"
            );

            let rec = self.surfaces.get(&idx).expect("client surface record");
            assert!(
                !rec.entered.iter().any(|n| n == "DP-2"),
                "scroll column {idx} must never receive wl_surface.enter(DP-2): {:?}",
                rec.entered
            );
            assert_eq!(
                rec.preferred_scales.last().copied(),
                Some(120),
                "scroll column {idx} client fractional scale must stay 120: {:?}",
                rec.preferred_scales
            );
        }
    }
    pub(super) fn assert_floating(
        &self,
        state: &KylverState,
        (float_idx, float_win): (usize, WindowId),
        out_a: OutputId,
    ) -> ServerSurface {
        let float_rect = state
            .core
            .window(float_win)
            .expect("floating window")
            .desired_pose
            .rect;
        assert!(
            float_rect.x + float_rect.width > 1600.0,
            "floating window must overhang into output B's logical rect: {float_rect:?}"
        );
        let float_wl = state
            .windows
            .get(&float_win)
            .and_then(|w| w.wl_surface())
            .expect("floating wl_surface");

        let (float_entered, float_scale) = membership(&float_wl);
        assert_eq!(
            float_entered,
            vec![out_a],
            "overhanging floating window on output A must enter ONLY output A"
        );
        assert_eq!(
            float_scale, 120,
            "overhanging floating window on output A must keep preferred scale 120"
        );
        let float_rec = self
            .surfaces
            .get(&float_idx)
            .expect("floating client record");
        assert!(
            !float_rec.entered.iter().any(|n| n == "DP-2"),
            "overhanging floating window must not receive wl_surface.enter(DP-2): {:?}",
            float_rec.entered
        );
        assert_eq!(
            float_rec.preferred_scales.last().copied(),
            Some(120),
            "overhanging floating window must keep preferred scale 120: {:?}",
            float_rec.preferred_scales
        );

        float_wl
    }
    pub(super) fn assert_moved(&self, float_wl: &ServerSurface, float_idx: usize, out_b: OutputId) {
        let (moved_entered, moved_scale) = membership(float_wl);
        assert_eq!(
            moved_entered,
            vec![out_b],
            "moved window must enter ONLY output B"
        );
        assert_eq!(
            moved_scale, 180,
            "moved window must adopt output B's preferred scale 180 (1.5x)"
        );
        let moved_rec = self.surfaces.get(&float_idx).expect("moved client record");

        moved_rec.assert_left_primary();
        moved_rec.assert_dp2_scales();
    }
}
impl PerSurfaceScaleRecord {
    fn assert_left_primary(&self) {
        assert!(
            self.left.iter().any(|n| n == "kylver-0"),
            "moving window to DP-2 must emit wl_surface.leave(kylver-0): {:?}",
            self.left
        );
        assert!(
            self.entered.iter().any(|n| n == "DP-2"),
            "moving window to DP-2 must emit wl_surface.enter(DP-2): {:?}",
            self.entered
        );
    }
    fn assert_dp2_scales(&self) {
        assert_eq!(
            self.preferred_scales.last().copied(),
            Some(180),
            "moving window to DP-2 must update fractional scale to 180: {:?}",
            self.preferred_scales
        );
        assert_eq!(
            self.preferred_buffer_scales.last().copied(),
            Some(2),
            "moving window to DP-2 must update preferred_buffer_scale to 2: {:?}",
            self.preferred_buffer_scales
        );
    }
}
