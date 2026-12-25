// SPDX-License-Identifier: MIT

use super::*;

use outputs::{OutputNames, TrackedSurfaceEvents};

#[derive(Default)]
struct FractionalScaleTestClient {
    compositor_version_cap: u32,
    compositor: Option<wl_compositor::WlCompositor>,
    subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    fractional_scale_manager: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    outputs: Vec<wl_output::WlOutput>,
    output_names: OutputNames,
    parent: TrackedSurfaceEvents,
    child: TrackedSurfaceEvents,
    pending_configure_serial: Option<u32>,
}

impl FractionalScaleTestClient {
    fn connect(handle: &HeadlessHandle) -> (Connection, EventQueue<Self>, Self) {
        Self::connect_with_compositor_version(handle, 6)
    }

    fn connect_with_compositor_version(
        handle: &HeadlessHandle,
        compositor_version_cap: u32,
    ) -> (Connection, EventQueue<Self>, Self) {
        let stream =
            UnixStream::connect(handle.socket_path()).expect("connect fractional scale client");
        let conn = Connection::from_socket(stream).expect("create Wayland connection");
        let mut queue = conn.new_event_queue::<Self>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut state = Self {
            compositor_version_cap,
            ..Self::default()
        };
        queue.roundtrip(&mut state).expect("registry roundtrip 1");
        queue.roundtrip(&mut state).expect("registry roundtrip 2");
        (conn, queue, state)
    }
}

dispatch!(FractionalScaleTestClient, wl_registry::WlRegistry, () => on_wl_registry(proxy, queue));

fn on_wl_registry(
    state: &mut FractionalScaleTestClient,
    event: wl_registry::Event,
    registry: &wl_registry::WlRegistry,
    qh: &QueueHandle<FractionalScaleTestClient>,
) {
    if let wl_registry::Event::Global {
        name,
        interface,
        version,
    } = event
    {
        match interface.as_str() {
            "wl_compositor" => {
                let cap = state.compositor_version_cap.max(1);
                state.compositor = Some(registry.bind(name, version.min(cap), qh, ()));
            }
            "wl_subcompositor" => {
                state.subcompositor = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "wl_shm" => {
                state.shm = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "xdg_wm_base" => {
                state.wm_base = Some(registry.bind(name, version.min(5), qh, ()));
            }
            "wp_fractional_scale_manager_v1" => {
                state.fractional_scale_manager = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "wl_output" => {
                let out = registry.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, ());
                state.outputs.push(out);
            }
            _ => {}
        }
    }
}

dispatch!(FractionalScaleTestClient, wl_output::WlOutput, () => on_wl_output(proxy));

fn on_wl_output(
    state: &mut FractionalScaleTestClient,
    event: wl_output::Event,
    output: &wl_output::WlOutput,
) {
    if let wl_output::Event::Name { name } = event {
        state.output_names.insert(output.id(), name);
    }
}

dispatch!(FractionalScaleTestClient, wl_surface::WlSurface, () => on_wl_surface);

fn on_wl_surface(state: &mut FractionalScaleTestClient, event: wl_surface::Event) {
    state.parent.record(event, &state.output_names);
}

dispatch!(FractionalScaleTestClient, wl_surface::WlSurface, u32 => on_wl_surface_child);

fn on_wl_surface_child(state: &mut FractionalScaleTestClient, event: wl_surface::Event) {
    if !matches!(event, wl_surface::Event::PreferredBufferTransform { .. }) {
        state.child.record(event, &state.output_names);
    }
}

dispatch!(FractionalScaleTestClient, wp_fractional_scale_v1::WpFractionalScaleV1, () => on_wp_fractional_scale_v1);

fn on_wp_fractional_scale_v1(
    state: &mut FractionalScaleTestClient,
    event: wp_fractional_scale_v1::Event,
) {
    if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
        state.parent.preferred_scales.push(scale);
    }
}

dispatch!(FractionalScaleTestClient, wp_fractional_scale_v1::WpFractionalScaleV1, u32 => on_wp_fractional_scale_v1_child);

fn on_wp_fractional_scale_v1_child(
    state: &mut FractionalScaleTestClient,
    event: wp_fractional_scale_v1::Event,
) {
    if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
        state.child.preferred_scales.push(scale);
    }
}

dispatch!(FractionalScaleTestClient, xdg_wm_base::XdgWmBase, () => pong(proxy));

dispatch!(FractionalScaleTestClient, xdg_surface::XdgSurface, () => on_xdg_surface);

fn on_xdg_surface(state: &mut FractionalScaleTestClient, event: xdg_surface::Event) {
    if let xdg_surface::Event::Configure { serial } = event {
        state.pending_configure_serial = Some(serial);
    }
}

wayland_client::delegate_noop!(FractionalScaleTestClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(FractionalScaleTestClient: ignore wl_subcompositor::WlSubcompositor);
wayland_client::delegate_noop!(FractionalScaleTestClient: ignore wl_subsurface::WlSubsurface);
wayland_client::delegate_noop!(FractionalScaleTestClient: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(FractionalScaleTestClient: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(FractionalScaleTestClient: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(FractionalScaleTestClient: ignore xdg_toplevel::XdgToplevel);
wayland_client::delegate_noop!(FractionalScaleTestClient: ignore wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);

fn pump_fractional_until(
    queue: &mut EventQueue<FractionalScaleTestClient>,
    state: &mut FractionalScaleTestClient,
    mut predicate: impl FnMut(&FractionalScaleTestClient) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        queue.roundtrip(state).expect("fractional scale roundtrip");
        if predicate(state) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!(
        "timed out waiting for fractional scale event: scales={:?}, buffer_scales={:?}, \
         transforms={:?}, entered={:?}, left={:?}",
        state.parent.preferred_scales,
        state.parent.preferred_buffer_scales,
        state.parent.preferred_buffer_transforms,
        state.parent.entered_outputs,
        state.parent.left_outputs,
    );
}

#[test]
fn fractional_scale_sends_150_immediately_on_1_25x_output_and_live_updates_to_240() {
    let harness = TestHarness::start(Size::new(1920, 1080));

    // Configure primary output to 1.25x (scale_120 = 150) before client binds/maps surface.
    harness.configure_primary(150, 0, "reconfigure kylver-0 to 1.25x");

    let (_conn, mut queue, mut client) = FractionalScaleTestClient::connect(&harness.handle);
    let qh = queue.handle();
    let compositor = client.compositor.clone().expect("wl_compositor");
    let wm_base = client.wm_base.clone().expect("xdg_wm_base");
    let fs_mgr = client
        .fractional_scale_manager
        .clone()
        .expect("wp_fractional_scale_manager_v1");

    // (a) Client binding wp_fractional_scale_manager_v1 receives preferred_scale(150) immediately.
    let surface = compositor.create_surface(&qh, ());
    let fractional = fs_mgr.get_fractional_scale(&surface, &qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();

    pump_fractional_until(&mut queue, &mut client, |c| {
        c.parent.preferred_scales.last() == Some(&150)
            && c.parent.preferred_buffer_scales.last() == Some(&2)
            && c.parent.entered_outputs.iter().any(|n| n == "kylver-0")
    });

    // (b) Reconfigure output to 1.0x (120) then 2.0x (240) + Rotate90 without recreating surface:
    //     pushes preferred_scale(120) + preferred_buffer_scale(1), then preferred_scale(240) +
    //     preferred_buffer_scale(2) + preferred_buffer_transform(_90).
    harness.configure_primary(120, 0, "reconfigure kylver-0 to 1.0x");
    pump_fractional_until(&mut queue, &mut client, |c| {
        c.parent.preferred_scales.last() == Some(&120)
            && c.parent.preferred_buffer_scales.last() == Some(&1)
    });

    harness.configure_primary(240, 1, "reconfigure kylver-0 to 2.0x rotated 90");
    pump_fractional_until(&mut queue, &mut client, |c| {
        c.parent.preferred_scales.last() == Some(&240)
            && c.parent.preferred_buffer_scales.last() == Some(&2)
            && c.parent.preferred_buffer_transforms.last() == Some(&wl_output::Transform::_90)
    });

    fractional.destroy();
    toplevel.destroy();
    xdg_surface.destroy();
    surface.destroy();
    let _ = queue.roundtrip(&mut client);
    harness
        .handle
        .stop()
        .expect("clean fractional scale shutdown");
}

#[test]
fn moving_window_from_1x_output_to_1_5x_output_sends_leave_enter_and_preferred_scale_180() {
    let harness = TestHarness::start_with_layout(Size::new(1280, 720), Some("kylver.floating"));

    // Add second output DP-2 to the right of kylver-0 at 1.5x (1920x1080 -> logical 1280x720).
    harness.add_dp2(180, "add DP-2 at 1.5x");

    let (_conn, mut queue, mut client) = FractionalScaleTestClient::connect(&harness.handle);
    let qh = queue.handle();
    let compositor = client.compositor.clone().expect("wl_compositor");
    let shm = client.shm.clone().expect("wl_shm");
    let wm_base = client.wm_base.clone().expect("xdg_wm_base");
    let fs_mgr = client
        .fractional_scale_manager
        .clone()
        .expect("wp_fractional_scale_manager_v1");

    let surface = compositor.create_surface(&qh, ());
    let fractional = fs_mgr.get_fractional_scale(&surface, &qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());

    let (_memfd, _pool, buffer) = create_buffer(&shm, &qh, "kylver-fs-move-buf", "create memfd");
    surface.commit();
    pump_fractional_until(&mut queue, &mut client, |c| {
        c.pending_configure_serial.is_some()
            && c.parent.preferred_scales.last() == Some(&120)
            && c.parent.entered_outputs.iter().any(|n| n == "kylver-0")
    });
    if let Some(serial) = client.pending_configure_serial.take() {
        xdg_surface.ack_configure(serial);
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        queue.roundtrip(&mut client).expect("roundtrip attach");
    }

    drag_window_to_dp2(&harness);
    pump_fractional_until(&mut queue, &mut client, |c| {
        c.parent.left_outputs.iter().any(|n| n == "kylver-0")
            && c.parent.entered_outputs.iter().any(|n| n == "DP-2")
            && c.parent.preferred_scales.last() == Some(&180)
            && c.parent.preferred_buffer_scales.last() == Some(&2)
    });

    fractional.destroy();
    toplevel.destroy();
    xdg_surface.destroy();
    buffer.destroy();
    surface.destroy();
    let _ = queue.roundtrip(&mut client);
    harness
        .handle
        .stop()
        .expect("clean cross-output move shutdown");
}

fn create_buffer(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<FractionalScaleTestClient>,
    name: &str,
    message: &str,
) -> (File, wl_shm_pool::WlShmPool, wl_buffer::WlBuffer) {
    let fd = rustix::fs::memfd_create(name, MemfdFlags::CLOEXEC).expect(message);
    let mut memfd = File::from(fd);
    let stride = 4 * 4;
    memfd
        .write_all(&vec![0xff_u8; (stride * 4) as usize])
        .expect("write shm bytes");
    let pool = shm.create_pool(memfd.as_fd(), stride * 4, qh, ());
    let buffer = pool.create_buffer(0, 4, 4, stride, wl_shm::Format::Argb8888, qh, ());
    (memfd, pool, buffer)
}

fn drag_window_to_dp2(harness: &TestHarness) {
    // Wait for the open fade-in animation to make the window hit-testable (`opacity > 0.5`),
    // then Mod+LeftClick drag it completely onto DP-2.
    let pose = harness.wait_for_window(
        "query window poses",
        "timed out waiting for floating window fade-in opacity > 0.5",
        |p| p.visual.opacity > 0.5,
    );
    let start_x = f64::from(pose.visual.rect.x + pose.visual.rect.width * 0.5);
    let start_y = f64::from(pose.visual.rect.y + pose.visual.rect.height * 0.5);
    let target_x = start_x + 1280.0;

    const KEY_LEFTMETA: u32 = 125;
    const BTN_LEFT: u32 = 0x110;
    harness
        .handle
        .send_pointer_motion(start_x, start_y)
        .expect("move pointer onto window");
    harness
        .handle
        .send_key(KEY_LEFTMETA, true)
        .expect("press Mod");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, true)
        .expect("begin Mod+LeftClick move");
    harness
        .handle
        .send_pointer_motion(target_x, start_y)
        .expect("drag window onto DP-2");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, false)
        .expect("end Mod+LeftClick move");
    harness
        .handle
        .send_key(KEY_LEFTMETA, false)
        .expect("release Mod");

    let snap_after = harness
        .handle
        .compositor_snapshot()
        .expect("snap after drag");
    let poses_after = harness.handle.window_poses().expect("poses after drag");
    assert!(
        snap_after
            .outputs
            .iter()
            .any(|o| o.focused && o.name == "DP-2"),
        "dragging window onto DP-2 must migrate it onto DP-2 (poses_before={pose:?}, poses_after={poses_after:?}, snap_after={snap_after:?})"
    );
}

#[test]
fn fractional_scale_v5_compositor_client_receives_no_v6_surface_events_without_error() {
    let harness = TestHarness::start(Size::new(1920, 1080));

    harness.configure_primary(180, 0, "reconfigure kylver-0 to 1.5x");

    let (_conn, mut queue, mut client) =
        FractionalScaleTestClient::connect_with_compositor_version(&harness.handle, 5);
    let qh = queue.handle();
    let compositor = client.compositor.clone().expect("wl_compositor v5");
    assert_eq!(compositor.version(), 5);
    let wm_base = client.wm_base.clone().expect("xdg_wm_base");
    let fs_mgr = client
        .fractional_scale_manager
        .clone()
        .expect("wp_fractional_scale_manager_v1");

    let surface = compositor.create_surface(&qh, ());
    assert_eq!(surface.version(), 5);
    let fractional = fs_mgr.get_fractional_scale(&surface, &qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();

    pump_fractional_until(&mut queue, &mut client, |c| {
        c.parent.preferred_scales.last() == Some(&180)
            && c.parent.entered_outputs.iter().any(|n| n == "kylver-0")
    });
    assert!(
        client.parent.preferred_buffer_scales.is_empty(),
        "wl_surface v5 must never receive v6 preferred_buffer_scale"
    );
    assert!(
        client.parent.preferred_buffer_transforms.is_empty(),
        "wl_surface v5 must never receive v6 preferred_buffer_transform"
    );

    // Live reconfigure both scale and transform on v5 client: must push preferred_scale(240)
    // cleanly without any protocol error or v6 surface events.
    harness.configure_primary(240, 1, "reconfigure kylver-0 to 2.0x rotated 90");
    pump_fractional_until(&mut queue, &mut client, |c| {
        c.parent.preferred_scales.last() == Some(&240)
    });
    assert!(client.parent.preferred_buffer_scales.is_empty());
    assert!(client.parent.preferred_buffer_transforms.is_empty());

    fractional.destroy();
    toplevel.destroy();
    xdg_surface.destroy();
    surface.destroy();
    queue
        .roundtrip(&mut client)
        .expect("v5 client remains connected without protocol error");
    harness.handle.stop().expect("clean v5 client shutdown");
}

#[test]
fn subsurface_inherits_enter_leave_scale_and_remove_output_prunes_and_resyncs_scale() {
    let harness = TestHarness::start_with_layout(Size::new(1280, 720), Some("kylver.floating"));

    // Add second output DP-2 at 1.5x to the right of kylver-0 (1.0x).
    let out2_id = harness.add_dp2(180, "add DP-2 at 1.5x");

    let (_conn, mut queue, mut client) = FractionalScaleTestClient::connect(&harness.handle);
    let qh = queue.handle();
    let compositor = client.compositor.clone().expect("wl_compositor");
    let subcompositor = client.subcompositor.clone().expect("wl_subcompositor");
    let shm = client.shm.clone().expect("wl_shm");
    let wm_base = client.wm_base.clone().expect("xdg_wm_base");
    let fs_mgr = client
        .fractional_scale_manager
        .clone()
        .expect("wp_fractional_scale_manager_v1");

    let parent_surface = compositor.create_surface(&qh, ());
    let parent_fractional = fs_mgr.get_fractional_scale(&parent_surface, &qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&parent_surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());

    // Attach a child subsurface with its own wp_fractional_scale_v1 tracker (tag = 1).
    let child_surface = compositor.create_surface(&qh, 1_u32);
    let child_fractional = fs_mgr.get_fractional_scale(&child_surface, &qh, 1_u32);
    let subsurface = subcompositor.get_subsurface(&child_surface, &parent_surface, &qh, ());

    let (_memfd, _pool, buffer) = create_buffer(&shm, &qh, "kylver-fs-subsurf-buf", "memfd");
    child_surface.attach(Some(&buffer), 0, 0);
    child_surface.commit();
    parent_surface.commit();

    pump_fractional_until(&mut queue, &mut client, parent_and_child_configured);
    if let Some(serial) = client.pending_configure_serial.take() {
        xdg_surface.ack_configure(serial);
        parent_surface.attach(Some(&buffer), 0, 0);
        parent_surface.commit();
        queue.roundtrip(&mut client).expect("roundtrip attach");
    }

    drag_parent_to_dp2(&harness);
    // Both parent and subsurface must leave kylver-0, enter DP-2, and receive preferred_scale(180).
    pump_fractional_until(&mut queue, &mut client, both_on_dp2);
    unplug_dp2(&harness, &mut queue, &mut client, out2_id);

    child_fractional.destroy();
    subsurface.destroy();
    child_surface.destroy();
    parent_fractional.destroy();
    toplevel.destroy();
    xdg_surface.destroy();
    buffer.destroy();
    parent_surface.destroy();
    let _ = queue.roundtrip(&mut client);
    harness
        .handle
        .stop()
        .expect("clean subsurface and remove_output shutdown");
}

fn parent_and_child_configured(c: &FractionalScaleTestClient) -> bool {
    c.pending_configure_serial.is_some()
        && c.parent.preferred_scales.last() == Some(&120)
        && c.parent.entered_outputs.iter().any(|n| n == "kylver-0")
        && c.child.preferred_scales.last() == Some(&120)
        && c.child.entered_outputs.iter().any(|n| n == "kylver-0")
}

fn drag_parent_to_dp2(harness: &TestHarness) {
    // Wait for fade-in opacity > 0.5, then Mod+LeftClick drag parent window onto DP-2 (1.5x).
    let pose = harness.wait_for_window(
        "query window poses",
        "timed out waiting for floating window fade-in",
        |p| p.visual.opacity > 0.5,
    );
    let start_x = f64::from(pose.visual.rect.x + pose.visual.rect.width * 0.5);
    let start_y = f64::from(pose.visual.rect.y + pose.visual.rect.height * 0.5);
    let target_x = start_x + 1280.0;

    const KEY_LEFTMETA: u32 = 125;
    const BTN_LEFT: u32 = 0x110;
    harness
        .handle
        .send_pointer_motion(start_x, start_y)
        .expect("pointer onto window");
    harness
        .handle
        .send_key(KEY_LEFTMETA, true)
        .expect("press Mod");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, true)
        .expect("begin drag");
    harness
        .handle
        .send_pointer_motion(target_x, start_y)
        .expect("drag to DP-2");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, false)
        .expect("end drag");
    harness
        .handle
        .send_key(KEY_LEFTMETA, false)
        .expect("release Mod");
}

fn both_on_dp2(c: &FractionalScaleTestClient) -> bool {
    c.parent.left_outputs.iter().any(|n| n == "kylver-0")
        && c.parent.entered_outputs.iter().any(|n| n == "DP-2")
        && c.parent.preferred_scales.last() == Some(&180)
        && c.child.left_outputs.iter().any(|n| n == "kylver-0")
        && c.child.entered_outputs.iter().any(|n| n == "DP-2")
        && c.child.preferred_scales.last() == Some(&180)
        && c.child.preferred_buffer_scales.last() == Some(&2)
}

fn both_back_on_primary(c: &FractionalScaleTestClient) -> bool {
    c.parent.left_outputs.iter().any(|n| n == "DP-2")
        && c.parent.entered_outputs.iter().any(|n| n == "kylver-0")
        && c.parent.preferred_scales.last() == Some(&120)
        && c.parent.preferred_buffer_scales.last() == Some(&1)
        && c.child.left_outputs.iter().any(|n| n == "DP-2")
        && c.child.entered_outputs.iter().any(|n| n == "kylver-0")
        && c.child.preferred_scales.last() == Some(&120)
        && c.child.preferred_buffer_scales.last() == Some(&1)
}

fn unplug_dp2(
    harness: &TestHarness,
    queue: &mut EventQueue<FractionalScaleTestClient>,
    client: &mut FractionalScaleTestClient,
    out2_id: OutputId,
) {
    // Clear event history, then hot-unplug DP-2: dead OutputId(2) must be pruned and both parent
    // and child subsurface must leave DP-2, re-enter kylver-0, and scale back down to 120 (1.0x).
    client.parent.entered_outputs.clear();
    client.parent.left_outputs.clear();
    client.child.entered_outputs.clear();
    client.child.left_outputs.clear();

    assert!(
        harness
            .handle
            .remove_virtual_output(out2_id)
            .expect("remove DP-2")
    );
    pump_fractional_until(queue, client, both_back_on_primary);
}

#[test]
fn headless_clock_samples_child_damage_position_and_removal() {
    let harness = TestHarness::start_virtual(Size::new(1000, 600));
    let (_conn, mut queue, mut client) = FractionalScaleTestClient::connect(&harness.handle);
    let qh = queue.handle();
    let compositor = client.compositor.clone().expect("wl_compositor");
    let subcompositor = client.subcompositor.clone().expect("wl_subcompositor");
    let wm_base = client.wm_base.clone().expect("xdg_wm_base");
    let parent = compositor.create_surface(&qh, ());
    let xdg = wm_base.get_xdg_surface(&parent, &qh, ());
    let _toplevel = xdg.get_toplevel(&qh, ());
    parent.commit();
    pump_fractional_until(&mut queue, &mut client, |c| {
        c.pending_configure_serial.is_some()
    });
    xdg.ack_configure(
        client
            .pending_configure_serial
            .take()
            .expect("configure serial"),
    );
    let (_fd, _pool, buffer) =
        create_buffer(client.shm.as_ref().expect("shm"), &qh, "clock", "shm");
    parent.attach(Some(&buffer), 0, 0);
    parent.commit();
    queue.roundtrip(&mut client).expect("sync");
    let id = harness.handle.window_poses().expect("window poses")[0].id;
    let sample = || {
        harness
            .handle
            .sample_window(id)
            .expect("sample")
            .expect("mapped")
    };
    let before = sample();
    let child = compositor.create_surface(&qh, 1u32);
    let sub = subcompositor.get_subsurface(&child, &parent, &qh, ());
    sub.set_desync();
    child.attach(Some(&buffer), 0, 0);
    child.commit();
    parent.commit();
    queue.roundtrip(&mut client).expect("sync");
    let mapped = sample();
    assert!(mapped > before);
    child.damage(0, 0, 1, 1);
    child.commit();
    queue.roundtrip(&mut client).expect("sync");
    let damaged = sample();
    assert!(damaged > mapped);
    sub.set_position(2, 1);
    child.commit();
    parent.commit();
    queue.roundtrip(&mut client).expect("sync");
    let moved = sample();
    assert!(moved > damaged);
    child.attach(None, 0, 0);
    child.commit();
    queue.roundtrip(&mut client).expect("sync");
    assert!(sample() > moved);
}
