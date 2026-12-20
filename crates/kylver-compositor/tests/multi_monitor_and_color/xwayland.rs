// SPDX-License-Identifier: MIT

use super::*;

use mirror::MirrorObserverClient;
use smithay::reexports::wayland_server::Client;

type Observer = Session<MirrorObserverClient>;

pub(super) fn connect_observers(
    display: &Display<KylverState>,
    state: &mut KylverState,
) -> (Client, Observer, Observer) {
    let (wl_srv, wl_cli) = UnixStream::pair().expect("wl socketpair");
    let wl_handle = display
        .handle()
        .insert_client(wl_srv, Arc::new(ClientState::default()))
        .expect("insert regular wl client");
    let wl = Observer::new(Connection::from_socket(wl_cli).expect("wl conn"));

    let (xw_srv, xw_cli) = UnixStream::pair().expect("xw socketpair");
    let xw_handle = display
        .handle()
        .insert_client(xw_srv, Arc::new(ClientState::default()))
        .expect("insert mock xwayland client");
    state.xwayland_client = Some(xw_handle);
    state.sync_xwayland_scale();
    let xw = Observer::new(Connection::from_socket(xw_cli).expect("xw conn"));
    (wl_handle, wl, xw)
}

impl Observer {
    pub(super) fn switch_mode(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        mode: kylver_compositor::xwayland::XWaylandScaleMode,
    ) {
        state.xwayland_scale_mode = mode;
        state.sync_xwayland_scale();
        self.pump(display, state, 6);
    }
}

pub(super) fn make_summary(
    name: &str,
    x: i32,
    (width, height): (u32, u32),
    scale_120: u32,
) -> OutputSummary {
    OutputSummary {
        name: name.to_owned(),
        width,
        height,
        refresh_mhz: 60_000,
        scale_120,
        x,
        y: 0,
        enabled: true,
        ..OutputSummary::default()
    }
}
pub(super) fn assert_single_native(wl_obs: &MirrorObserverClient, xw_obs: &MirrorObserverClient) {
    // Regular Wayland client sees logical 2560x1440; XWayland sees exact native 3840x2160
    // (NOT inflated 5120x2880 and NOT downscaled 2560x1440!).
    let (_, wl_dp1) = wl_obs.find_output("DP-1").expect("wl DP-1");
    assert_eq!(wl_dp1.logical_pos, Some((0, 0)));
    assert_eq!(wl_dp1.logical_size, Some((2560, 1440)));

    let (_, xw_dp1) = xw_obs.find_output("DP-1").expect("xw DP-1");
    assert_eq!(xw_dp1.logical_pos, Some((0, 0)));
    assert_eq!(
        xw_dp1.logical_size,
        Some((3840, 2160)),
        "single 4K @ 1.5x output must report native 3840x2160 to XWayland"
    );
}
pub(super) fn assert_portrait(wl_obs: &MirrorObserverClient, xw_obs: &MirrorObserverClient) {
    let (_, wl_dp1_rot) = wl_obs.find_output("DP-1").expect("wl DP-1 rotated");
    assert_eq!(wl_dp1_rot.logical_size, Some((1440, 2560)));
    let (_, xw_dp1_rot) = xw_obs.find_output("DP-1").expect("xw DP-1 rotated");
    assert_eq!(
        xw_dp1_rot.logical_size,
        Some((2160, 3840)),
        "rotated 4K @ 1.5x portrait output must report native 2160x3840 to XWayland"
    );
}
pub(super) fn assert_mixed_logical(wl_obs: &MirrorObserverClient) {
    // Wayland client sees standard logical geometry on both outputs.
    let (_, wl_a) = wl_obs.find_output("HDMI-A-1").expect("wl HDMI-A-1");
    let (_, wl_b) = wl_obs.find_output("DP-1").expect("wl DP-1");
    assert_eq!(wl_a.logical_pos, Some((0, 0)));
    assert_eq!(wl_a.logical_size, Some((1600, 900)));
    assert_eq!(wl_b.logical_pos, Some((1600, 0)));
    assert_eq!(wl_b.logical_size, Some((2560, 1440)));
}
pub(super) fn assert_mixed_native(xw_obs: &MirrorObserverClient) {
    // XWayland client sees EACH output's exact native physical resolution, non-overlapping!
    let (_, xw_a) = xw_obs.find_output("HDMI-A-1").expect("xw HDMI-A-1");
    let (_, xw_b) = xw_obs.find_output("DP-1").expect("xw DP-1");
    assert_eq!(xw_a.logical_pos, Some((0, 0)));
    assert_eq!(
        xw_a.logical_size,
        Some((1600, 900)),
        "unscaled output A must report native 1600x900 to XWayland"
    );
    assert_eq!(xw_b.logical_pos, Some((1600, 0)));
    assert_eq!(
        xw_b.logical_size,
        Some((3840, 2160)),
        "scaled 4K output B must report native 3840x2160 to XWayland"
    );
}
pub(super) fn assert_x11_mapping(state: &KylverState, out_a: OutputId, out_b: OutputId) {
    // Verify per-output fullscreen configure & pointer/scene scale factors on BOTH outputs.
    assert_eq!(
        state.logical_rect_to_x11(Rect::new(0.0, 0.0, 1600.0, 900.0), Some(out_a)),
        smithay::utils::Rectangle::new((0, 0).into(), (1600, 900).into())
    );
    assert_eq!(
        state.logical_rect_to_x11(Rect::new(1600.0, 0.0, 2560.0, 1440.0), Some(out_b)),
        smithay::utils::Rectangle::new((1600, 0).into(), (3840, 2160).into())
    );
    let (sx_a, sy_a) = state.xwayland_scale_for_output(out_a);
    let (sx_b, sy_b) = state.xwayland_scale_for_output(out_b);
    assert!((sx_a - 1.0).abs() < 1e-9 && (sy_a - 1.0).abs() < 1e-9);
    assert!((sx_b - 1.5).abs() < 1e-9 && (sy_b - 1.5).abs() < 1e-9);
}
pub(super) fn assert_swapped(xw_obs: &MirrorObserverClient) {
    let (_, xw_b_left) = xw_obs.find_output("DP-1").expect("xw DP-1 left");
    let (_, xw_a_right) = xw_obs.find_output("HDMI-A-1").expect("xw HDMI-A-1 right");
    assert_eq!(xw_b_left.logical_pos, Some((0, 0)));
    assert_eq!(xw_b_left.logical_size, Some((3840, 2160)));
    assert_eq!(xw_a_right.logical_pos, Some((3840, 0)));
    assert_eq!(xw_a_right.logical_size, Some((1600, 900)));
}

pub(super) fn assert_legacy_sizes(
    xw_obs: &MirrorObserverClient,
    mode: &str,
    dp_size: (i32, i32),
    hdmi_size: (i32, i32),
) {
    let (_, dp) = xw_obs
        .find_output("DP-1")
        .unwrap_or_else(|| panic!("{mode} DP-1"));
    assert_eq!(dp.logical_size, Some(dp_size));
    let (_, hdmi) = xw_obs
        .find_output("HDMI-A-1")
        .unwrap_or_else(|| panic!("{mode} HDMI-A-1"));
    assert_eq!(hdmi.logical_size, Some(hdmi_size));
}

pub(super) fn assert_restored(xw_obs: &MirrorObserverClient) {
    assert_eq!(
        xw_obs
            .find_output("DP-1")
            .expect("restored DP-1")
            .1
            .logical_size,
        Some((3840, 2160))
    );
    assert_eq!(
        xw_obs
            .find_output("HDMI-A-1")
            .expect("restored HDMI-A-1")
            .1
            .logical_pos,
        Some((3840, 0))
    );
    assert_eq!(
        xw_obs
            .find_output("HDMI-A-1")
            .expect("restored HDMI-A-1")
            .1
            .logical_size,
        Some((1600, 900))
    );
}
