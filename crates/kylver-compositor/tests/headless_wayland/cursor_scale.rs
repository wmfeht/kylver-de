// SPDX-License-Identifier: MIT

use super::*;

use outputs::{OutputNames, TrackedSurfaceEvents};

#[path = "cursor_scale/events.rs"]
mod events;

#[derive(Default)]
struct CursorScaleTestClient {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    fractional_scale_manager: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    outputs: Vec<wl_output::WlOutput>,
    output_names: OutputNames,
    output_scales: HashMap<ObjectId, i32>,
    pending_configure_serial: Option<u32>,
    pointer_enter_serial: Option<u32>,
    pointer_entered_surface: Option<ObjectId>,
    surfaces: HashMap<u32, TrackedSurfaceEvents>,
}

impl CursorScaleTestClient {
    fn connect(handle: &HeadlessHandle) -> (Connection, EventQueue<Self>, Self) {
        let stream =
            UnixStream::connect(handle.socket_path()).expect("connect cursor scale client");
        let conn = Connection::from_socket(stream).expect("create Wayland connection");
        let mut queue = conn.new_event_queue::<Self>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut state = Self::default();
        queue.roundtrip(&mut state).expect("registry roundtrip 1");
        queue.roundtrip(&mut state).expect("registry roundtrip 2");
        (conn, queue, state)
    }

    fn surface_events(&self, tag: u32) -> TrackedSurfaceEvents {
        self.surfaces.get(&tag).cloned().unwrap_or_default()
    }
}

fn create_cursor_test_shm_buffer(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<CursorScaleTestClient>,
    w: i32,
    h: i32,
) -> (File, wl_shm_pool::WlShmPool, wl_buffer::WlBuffer) {
    let fd = rustix::fs::memfd_create("kylver-cursor-test-buf", MemfdFlags::CLOEXEC)
        .expect("create memfd");
    let mut memfd = File::from(fd);
    let stride = w * 4;
    memfd
        .write_all(&vec![0xff_u8; (stride * h) as usize])
        .expect("write shm bytes");
    let pool = shm.create_pool(memfd.as_fd(), stride * h, qh, ());
    let buffer = pool.create_buffer(0, w, h, stride, wl_shm::Format::Argb8888, qh, ());
    (memfd, pool, buffer)
}

const TAG_TOPLEVEL: u32 = 1;
const TAG_CURSOR_A: u32 = 2;
const TAG_CURSOR_B: u32 = 3;
const TAG_CURSOR: u32 = TAG_CURSOR_A;

struct CursorScene {
    fs_mgr: wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    pointer: wl_pointer::WlPointer,
    wm_base: xdg_wm_base::XdgWmBase,
    shm: wl_shm::WlShm,
    compositor: wl_compositor::WlCompositor,
    qh: QueueHandle<CursorScaleTestClient>,
    client: CursorScaleTestClient,
    queue: EventQueue<CursorScaleTestClient>,
    _conn: Connection,
}

struct Window {
    surface: wl_surface::WlSurface,
    xdg_surface: xdg_surface::XdgSurface,
    toplevel: xdg_toplevel::XdgToplevel,
    win_buf: wl_buffer::WlBuffer,
    win_pool: wl_shm_pool::WlShmPool,
    _win_memfd: File,
}

struct Cursor {
    surface: wl_surface::WlSurface,
    fractional: wp_fractional_scale_v1::WpFractionalScaleV1,
    buffer: wl_buffer::WlBuffer,
    pool: wl_shm_pool::WlShmPool,
    _memfd: File,
}

impl Cursor {
    fn destroy(&self) {
        self.fractional.destroy();
        self.surface.destroy();
        self.buffer.destroy();
        self.pool.destroy();
    }
}

impl CursorScene {
    fn connect(harness: &TestHarness) -> Self {
        let (_conn, queue, client) = CursorScaleTestClient::connect(&harness.handle);
        let qh = queue.handle();
        let compositor = client.compositor.clone().expect("wl_compositor");
        let shm = client.shm.clone().expect("wl_shm");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base");
        let pointer = client.pointer.clone().expect("wl_pointer");
        let fs_mgr = client
            .fractional_scale_manager
            .clone()
            .expect("wp_fractional_scale_manager_v1");

        Self {
            fs_mgr,
            pointer,
            wm_base,
            shm,
            compositor,
            qh,
            client,
            queue,
            _conn,
        }
    }

    fn wait(&mut self, mut predicate: impl FnMut(&CursorScaleTestClient) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            self.queue
                .roundtrip(&mut self.client)
                .expect("cursor scale roundtrip");
            if predicate(&self.client) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!(
            "timed out waiting for cursor scale event: surfaces={:?}, pointer_enter_serial={:?}, pointer_entered_surface={:?}",
            self.client.surfaces,
            self.client.pointer_enter_serial,
            self.client.pointer_entered_surface,
        );
    }

    fn map_window(
        &mut self,
        size: (i32, i32),
        ready: impl FnMut(&CursorScaleTestClient) -> bool,
        commit: &str,
    ) -> Window {
        let surface = self.compositor.create_surface(&self.qh, TAG_TOPLEVEL);
        let xdg_surface = self.wm_base.get_xdg_surface(&surface, &self.qh, ());
        let toplevel = xdg_surface.get_toplevel(&self.qh, ());
        let (_win_memfd, win_pool, win_buf) =
            create_cursor_test_shm_buffer(&self.shm, &self.qh, size.0, size.1);
        surface.commit();
        self.wait(ready);
        let configure_serial = self
            .client
            .pending_configure_serial
            .take()
            .expect("configure serial");
        xdg_surface.ack_configure(configure_serial);
        surface.attach(Some(&win_buf), 0, 0);
        surface.commit();
        self.queue.roundtrip(&mut self.client).expect(commit);
        Window {
            surface,
            xdg_surface,
            toplevel,
            win_buf,
            win_pool,
            _win_memfd,
        }
    }

    fn close_window(&mut self, window: &Window) {
        window.toplevel.destroy();
        window.xdg_surface.destroy();
        window.win_buf.destroy();
        window.win_pool.destroy();
        window.surface.destroy();
        let _ = self.queue.roundtrip(&mut self.client);
    }

    fn enter_center(&mut self, harness: &TestHarness, window: &Window, timeout: &str) -> u32 {
        // Wait for window fade-in so hit-testing sees it, then move pointer inside.
        let pose = harness.wait_for_window("query poses", timeout, |p| p.visual.opacity > 0.5);
        let px = f64::from(pose.visual.rect.x + pose.visual.rect.width * 0.5);
        let py = f64::from(pose.visual.rect.y + pose.visual.rect.height * 0.5);
        harness
            .handle
            .send_pointer_motion(px, py)
            .expect("move pointer into toplevel");
        self.enter_serial(window)
    }

    fn enter_serial(&mut self, window: &Window) -> u32 {
        self.wait(|c| {
            c.pointer_enter_serial.is_some()
                && c.pointer_entered_surface == Some(window.surface.id())
        });
        self.client
            .pointer_enter_serial
            .expect("pointer enter serial")
    }

    fn set_cursor_a(&mut self, enter_serial: u32) -> Cursor {
        // 1. Set cursor surface A (fractional scale requested BEFORE set_cursor).
        let cursor_a = self.compositor.create_surface(&self.qh, TAG_CURSOR_A);
        let cursor_a_fs = self
            .fs_mgr
            .get_fractional_scale(&cursor_a, &self.qh, TAG_CURSOR_A);
        let (_ca_memfd, ca_pool, ca_buf) =
            create_cursor_test_shm_buffer(&self.shm, &self.qh, 48, 48);
        cursor_a.set_buffer_scale(2);
        cursor_a.attach(Some(&ca_buf), 0, 0);
        cursor_a.commit();
        self.pointer.set_cursor(enter_serial, Some(&cursor_a), 0, 0);

        self.wait(|c| {
            let ev = c.surface_events(TAG_CURSOR_A);
            ev.entered_outputs == vec!["kylver-0"]
                && ev.preferred_buffer_scales.last() == Some(&2)
                && ev.preferred_scales.last() == Some(&240)
        });
        Cursor {
            surface: cursor_a,
            fractional: cursor_a_fs,
            buffer: ca_buf,
            pool: ca_pool,
            _memfd: _ca_memfd,
        }
    }

    fn switch_to_cursor_b(&mut self, enter_serial: u32) -> Cursor {
        // 2. Switch to cursor surface B BEFORE requesting wp_fractional_scale_v1:
        //    cursor A must leave kylver-0, and cursor B must immediately receive wl_surface.enter
        //    and preferred_buffer_scale(2) even without wp_fractional_scale_v1.
        let cursor_b = self.compositor.create_surface(&self.qh, TAG_CURSOR_B);
        let (_cb_memfd, cb_pool, cb_buf) =
            create_cursor_test_shm_buffer(&self.shm, &self.qh, 48, 48);
        cursor_b.set_buffer_scale(2);
        cursor_b.attach(Some(&cb_buf), 0, 0);
        cursor_b.commit();
        self.pointer.set_cursor(enter_serial, Some(&cursor_b), 0, 0);

        self.wait(|c| {
            let ev_a = c.surface_events(TAG_CURSOR_A);
            let ev_b = c.surface_events(TAG_CURSOR_B);
            ev_a.left_outputs == vec!["kylver-0"]
                && ev_b.entered_outputs == vec!["kylver-0"]
                && ev_b.preferred_buffer_scales.last() == Some(&2)
        });

        // Requesting wp_fractional_scale_v1 after set_cursor must immediately report 240.
        let cursor_b_fs = self
            .fs_mgr
            .get_fractional_scale(&cursor_b, &self.qh, TAG_CURSOR_B);
        self.wait(|c| c.surface_events(TAG_CURSOR_B).preferred_scales.last() == Some(&240));
        Cursor {
            surface: cursor_b,
            fractional: cursor_b_fs,
            buffer: cb_buf,
            pool: cb_pool,
            _memfd: _cb_memfd,
        }
    }

    fn hide_and_reactivate(&mut self, enter_serial: u32, a: &Cursor, b: &Cursor) {
        // 3. Hide cursor (surface = None): cursor B must leave kylver-0.
        self.pointer.set_cursor(enter_serial, None, 0, 0);
        self.wait(|c| c.surface_events(TAG_CURSOR_B).left_outputs == vec!["kylver-0"]);

        // 4. Re-activate cursor A, then destroy it while active: compositor must not retain dead handles.
        self.pointer
            .set_cursor(enter_serial, Some(&a.surface), 0, 0);
        self.wait(|c| {
            c.surface_events(TAG_CURSOR_A).entered_outputs == vec!["kylver-0", "kylver-0"]
        });
        a.fractional.destroy();
        a.surface.destroy();
        self.queue
            .roundtrip(&mut self.client)
            .expect("destroy active cursor A");

        // Re-activating cursor B after A's destruction must still cleanly enter kylver-0.
        self.pointer
            .set_cursor(enter_serial, Some(&b.surface), 0, 0);
        self.wait(|c| {
            c.surface_events(TAG_CURSOR_B).entered_outputs == vec!["kylver-0", "kylver-0"]
        });

        b.fractional.destroy();
        b.surface.destroy();
        a.buffer.destroy();
        a.pool.destroy();
        b.buffer.destroy();
        b.pool.destroy();
    }

    fn set_unscaled_cursor(&mut self, enter_serial: u32) -> Cursor {
        let cursor = self.compositor.create_surface(&self.qh, TAG_CURSOR);
        let cursor_fs = self
            .fs_mgr
            .get_fractional_scale(&cursor, &self.qh, TAG_CURSOR);
        let (_c_memfd, c_pool, c_buf) = create_cursor_test_shm_buffer(&self.shm, &self.qh, 24, 24);
        cursor.attach(Some(&c_buf), 0, 0);
        cursor.commit();
        self.pointer.set_cursor(enter_serial, Some(&cursor), 0, 0);

        self.wait(|c| {
            let ev = c.surface_events(TAG_CURSOR);
            ev.entered_outputs == vec!["kylver-0"]
                && ev.preferred_scales.last() == Some(&120)
                && ev.preferred_buffer_scales.last() == Some(&1)
        });
        Cursor {
            surface: cursor,
            fractional: cursor_fs,
            buffer: c_buf,
            pool: c_pool,
            _memfd: _c_memfd,
        }
    }

    fn cross_outputs(&mut self, harness: &TestHarness, mid_y: f64) {
        // Move pointer across into the DP-2 (2.0x) half of the same window: cursor stays active and
        // must leave kylver-0, enter DP-2, and update preferred scale to 240 / 2.
        harness
            .handle
            .send_pointer_motion(1360.0, mid_y)
            .expect("move pointer to DP-2 half");
        self.wait(|c| {
            let ev = c.surface_events(TAG_CURSOR);
            ev.left_outputs.last().map(String::as_str) == Some("kylver-0")
                && ev.entered_outputs.last().map(String::as_str) == Some("DP-2")
                && ev.preferred_scales.last() == Some(&240)
                && ev.preferred_buffer_scales.last() == Some(&2)
        });

        // Move pointer back to kylver-0 (1.0x): must leave DP-2, enter kylver-0, scale back to 120 / 1.
        harness
            .handle
            .send_pointer_motion(1200.0, mid_y)
            .expect("move pointer back to kylver-0 half");
        self.wait_for_primary();
    }

    fn wait_for_primary(&mut self) {
        self.wait(|c| {
            let ev = c.surface_events(TAG_CURSOR);
            ev.left_outputs.last().map(String::as_str) == Some("DP-2")
                && ev.entered_outputs.last().map(String::as_str) == Some("kylver-0")
                && ev.preferred_scales.last() == Some(&120)
                && ev.preferred_buffer_scales.last() == Some(&1)
        });
    }

    fn unplug_dp2(&mut self, harness: &TestHarness, mid_y: f64, out2_id: OutputId) {
        // Cross back to DP-2, then hot-unplug DP-2: cursor must leave DP-2, enter kylver-0, and
        // drop preferred scale back to 120 / 1.
        harness
            .handle
            .send_pointer_motion(1360.0, mid_y)
            .expect("move pointer to DP-2 before removal");
        self.wait(|c| {
            let ev = c.surface_events(TAG_CURSOR);
            ev.entered_outputs.last().map(String::as_str) == Some("DP-2")
                && ev.preferred_scales.last() == Some(&240)
        });

        assert!(
            harness
                .handle
                .remove_virtual_output(out2_id)
                .expect("remove DP-2")
        );
        self.wait_for_primary();
    }
}

fn configured_on_primary(c: &CursorScaleTestClient) -> bool {
    c.pending_configure_serial.is_some()
        && c.surface_events(TAG_TOPLEVEL)
            .entered_outputs
            .iter()
            .any(|n| n == "kylver-0")
}

#[test]
fn cursor_surface_enters_scaled_output_and_switches_or_hides_cleanly() {
    let harness = TestHarness::start(Size::new(1920, 1080));
    harness.configure_primary(240, 0, "reconfigure kylver-0 to 2.0x");
    let mut scene = CursorScene::connect(&harness);
    // Verify wl_output.scale = 2 is advertised for kylver-0.
    assert!(
        scene.client.output_scales.values().any(|&s| s == 2),
        "expected wl_output.scale = 2 on kylver-0, got {:?}",
        scene.client.output_scales
    );
    let window = scene.map_window((400, 300), configured_on_primary, "commit toplevel");
    let serial = scene.enter_center(&harness, &window, "timed out waiting for window visibility");
    let a = scene.set_cursor_a(serial);
    let b = scene.switch_to_cursor_b(serial);
    scene.hide_and_reactivate(serial, &a, &b);
    scene.close_window(&window);
    harness.handle.stop().expect("clean cursor scale shutdown");
}

#[test]
fn cursor_surface_tracks_pointer_crossing_different_scale_outputs_and_output_removal() {
    let harness = TestHarness::start_with_layout(Size::new(1280, 720), Some("kylver.floating"));

    // Add second output DP-2 at x = 1280 with 2.0x scale (1920x1080 -> logical 960x540).
    let out2_id = harness.add_dp2(240, "add DP-2 at 2.0x");
    let mut scene = CursorScene::connect(&harness);
    let window = scene.map_window((600, 400), configured_on_primary, "commit floating window");
    drag_across_boundary(&harness);
    let mid_y = straddling_midpoint(&harness);
    // Place pointer on the kylver-0 (1.0x) half of the window and set a custom cursor surface.
    harness
        .handle
        .send_pointer_motion(1200.0, mid_y)
        .expect("move pointer to kylver-0 half");
    let serial = scene.enter_serial(&window);
    let cursor = scene.set_unscaled_cursor(serial);
    scene.cross_outputs(&harness, mid_y);
    scene.unplug_dp2(&harness, mid_y, out2_id);
    cursor.destroy();
    scene.close_window(&window);
    harness
        .handle
        .stop()
        .expect("clean cross-output cursor shutdown");
}

fn drag_across_boundary(harness: &TestHarness) {
    let pose = harness.wait_for_window(
        "query poses",
        "timed out waiting for floating window fade-in",
        |p| p.visual.opacity > 0.5,
    );
    // Drag the floating window so it straddles the boundary x = 1280 between kylver-0 and DP-2
    // while keeping its center on kylver-0 (workspace 1).
    let start_x = f64::from(pose.visual.rect.x + pose.visual.rect.width * 0.5);
    let start_y = f64::from(pose.visual.rect.y + pose.visual.rect.height * 0.5);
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
        .expect("begin drag");
    harness
        .handle
        .send_pointer_motion(1160.0, 260.0)
        .expect("drag window across boundary");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, false)
        .expect("end drag");
    harness
        .handle
        .send_key(KEY_LEFTMETA, false)
        .expect("release Mod");
}

fn straddling_midpoint(harness: &TestHarness) -> f64 {
    // Wait for spring settle so the window spans both outputs around x = 1280.
    let straddling = harness.wait_for_window(
        "query poses",
        "timed out waiting for straddling window pose",
        |p| p.visual.rect.x < 1200.0 && p.visual.rect.x + p.visual.rect.width > 1360.0,
    );
    f64::from(straddling.visual.rect.y + straddling.visual.rect.height * 0.5)
}

#[test]
fn cursor_surface_updates_preferred_scale_and_transform_on_live_output_reconfigure() {
    let harness = TestHarness::start(Size::new(1920, 1080));
    let mut scene = CursorScene::connect(&harness);
    let window = scene.map_window(
        (400, 300),
        |c| c.pending_configure_serial.is_some(),
        "commit toplevel",
    );
    let serial = scene.enter_center(&harness, &window, "timed out waiting for window fade-in");
    let cursor = scene.set_unscaled_cursor(serial);
    // Live reconfigure output to 1.5x (180) + 90-degree transform while cursor surface is active.
    harness.configure_primary(180, 1, "reconfigure kylver-0 to 1.5x rotated 90");
    scene.wait(|c| {
        let ev = c.surface_events(TAG_CURSOR);
        ev.preferred_scales.last() == Some(&180)
            && ev.preferred_buffer_scales.last() == Some(&2)
            && ev.preferred_buffer_transforms.last() == Some(&wl_output::Transform::_90)
    });

    // Live reconfigure output to 2.0x (240) + Normal transform.
    harness.configure_primary(240, 0, "reconfigure kylver-0 to 2.0x normal");
    scene.wait(|c| {
        let ev = c.surface_events(TAG_CURSOR);
        ev.preferred_scales.last() == Some(&240)
            && ev.preferred_buffer_scales.last() == Some(&2)
            && ev.preferred_buffer_transforms.last() == Some(&wl_output::Transform::Normal)
    });

    cursor.destroy();
    scene.close_window(&window);
    harness
        .handle
        .stop()
        .expect("clean live reconfigure cursor shutdown");
}
