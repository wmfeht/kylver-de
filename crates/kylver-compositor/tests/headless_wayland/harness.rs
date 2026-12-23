// SPDX-License-Identifier: MIT

use std::sync::{Condvar, Mutex, PoisonError};

use super::*;

// Each headless compositor spawns multiple notify watchers, epoll fds, eventfds, and
// memfds (~55 fds per test). Bounding concurrency prevents EMFILE under the default 1024 limit.
const MAX_CONCURRENT_HARNESSES: usize = 8;

static HARNESS_SLOTS: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

struct HarnessSlot;

impl HarnessSlot {
    fn acquire() -> Self {
        let (lock, cvar) = &HARNESS_SLOTS;
        let guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut active = cvar
            .wait_while(guard, |count| *count >= MAX_CONCURRENT_HARNESSES)
            .unwrap_or_else(PoisonError::into_inner);
        *active += 1;
        Self
    }
}

impl Drop for HarnessSlot {
    fn drop(&mut self) {
        let (lock, cvar) = &HARNESS_SLOTS;
        let mut active = lock.lock().unwrap_or_else(PoisonError::into_inner);
        *active -= 1;
        drop(active);
        cvar.notify_one();
    }
}

pub(super) struct TestHarness {
    pub(super) tmp: TempDir,
    pub(super) handle: HeadlessHandle,
    _slot: HarnessSlot,
}

impl TestHarness {
    pub(super) fn start(size: Size) -> Self {
        Self::start_with_layout(size, None)
    }

    pub(super) fn start_with_layout(size: Size, active_layout: Option<&str>) -> Self {
        Self::start_configured(size, active_layout, None)
    }

    pub(super) fn start_configured(
        size: Size,
        active_layout: Option<&str>,
        bindings: Option<&str>,
    ) -> Self {
        Self::start_inner(size, active_layout, bindings, false, spawn_headless)
    }

    pub(super) fn start_with_control(size: Size) -> Self {
        Self::start_inner(size, Some("kylver.master"), None, true, spawn_headless)
    }

    pub(super) fn start_virtual(size: Size) -> Self {
        Self::start_inner(
            size,
            None,
            None,
            false,
            kylver_compositor::backend::headless::spawn_headless_virtual,
        )
    }

    fn start_inner(
        size: Size,
        active_layout: Option<&str>,
        bindings: Option<&str>,
        control: bool,
        spawn: fn(CompositorConfig) -> anyhow::Result<HeadlessHandle>,
    ) -> Self {
        let slot = HarnessSlot::acquire();
        let tmp = TempDir::new().expect("create temp dir for headless Wayland socket");
        let keybinds_path = bindings.map(|toml| {
            let path = tmp.path().join("keybinds.toml");
            std::fs::write(&path, toml).expect("write test keybinds");
            path
        });
        let sock = tmp.path().join("kylver-test.sock");
        let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let workflows_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
        let config = CompositorConfig {
            backend: BackendKind::Headless,
            socket_name: Some(sock.to_string_lossy().into_owned()),
            initial_size: size,
            control_socket: control.then(|| tmp.path().join("control.sock")),
            layouts_dir: Some(layouts_dir),
            workflows_dir: Some(workflows_dir),
            keybinds_path,
            active_layout: active_layout.map(ToOwned::to_owned),
            user_theme_path: Some(tmp.path().join("theme.toml")),
            ..CompositorConfig::default()
        };
        let handle = spawn(config).expect("spawn headless compositor");
        Self {
            tmp,
            handle,
            _slot: slot,
        }
    }

    pub(super) fn connect(&self) -> Session {
        Session::connect(self.handle.socket_path())
    }
}

impl Session {
    pub(super) fn connect(path: &Path) -> Self {
        let stream = UnixStream::connect(path).expect("connect to headless socket");
        let conn = Connection::from_socket(stream).expect("create Wayland connection");
        let mut queue = conn.new_event_queue::<TestClient>();
        let qh = queue.handle();
        let display = conn.display();
        let _registry = display.get_registry(&qh, ());
        let mut state = TestClient::default();
        queue
            .roundtrip(&mut state)
            .expect("initial registry roundtrip");
        Session {
            qh,
            state,
            queue,
            conn,
        }
    }
}

pub(super) struct ManagedTestWindow {
    tag: u32,
    pub(super) surface: wl_surface::WlSurface,
    pub(super) xdg_surface: xdg_surface::XdgSurface,
    pub(super) toplevel: xdg_toplevel::XdgToplevel,
    decoration: zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
    _pool: wl_shm_pool::WlShmPool,
    pub(super) buffer: wl_buffer::WlBuffer,
    _memfd: File,
}

impl ManagedTestWindow {
    fn create(tag: u32, state: &mut TestClient, qh: &QueueHandle<TestClient>) -> Self {
        let compositor = state.compositor.as_ref().expect("wl_compositor bound");
        let shm = state.shm.as_ref().expect("wl_shm bound");
        let wm_base = state.wm_base.as_ref().expect("xdg_wm_base bound");
        let deco_mgr = state
            .decoration_manager
            .as_ref()
            .expect("zxdg_decoration_manager_v1 bound");

        let surface = compositor.create_surface(qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, qh, tag);
        let toplevel = xdg_surface.get_toplevel(qh, tag);
        let decoration = deco_mgr.get_toplevel_decoration(&toplevel, qh, tag);
        decoration.set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide);

        // Allocate a real 4x4 ARGB8888 wl_shm buffer via safe memfd_create.
        let fd =
            rustix::fs::memfd_create("kylver-test-buf", MemfdFlags::CLOEXEC).expect("create memfd");
        let mut memfd = File::from(fd);
        let stride = 4 * 4;
        let bytes = vec![0xff_u8; (stride * 4) as usize];
        memfd.write_all(&bytes).expect("write shm pixels");

        let pool = shm.create_pool(memfd.as_fd(), stride * 4, qh, ());
        let buffer = pool.create_buffer(0, 4, 4, stride, wl_shm::Format::Argb8888, qh, ());

        state.windows.insert(tag, WindowEvents::default());
        surface.commit();

        Self {
            tag,
            surface,
            xdg_surface,
            toplevel,
            decoration,
            _pool: pool,
            buffer,
            _memfd: memfd,
        }
    }

    pub(super) fn ack_and_attach(&self, state: &mut TestClient) {
        if let Some(serial) = state.pending_serials.remove(&self.tag) {
            self.xdg_surface.ack_configure(serial);
            self.surface.attach(Some(&self.buffer), 0, 0);
            self.surface.commit();
        }
    }

    pub(super) fn destroy(self) {
        self.decoration.destroy();
        self.toplevel.destroy();
        self.xdg_surface.destroy();
        self.buffer.destroy();
        self.surface.destroy();
    }
}

// Keep the queue and its event state together. Each session is an independent
// socket, so multi-client tests can choose which side to flush at each step.
pub(super) struct Session {
    pub(super) qh: QueueHandle<TestClient>,
    pub(super) state: TestClient,
    pub(super) queue: EventQueue<TestClient>,
    pub(super) conn: Connection,
}

impl Session {
    pub(super) fn sync(&mut self, message: &str) {
        self.queue.roundtrip(&mut self.state).expect(message);
    }

    pub(super) fn try_roundtrip(&mut self) {
        let _ = self.queue.roundtrip(&mut self.state);
    }

    pub(super) fn bind_pointer(&mut self, message: &str) {
        let seat = self.state.seat.as_ref().expect(message);
        self.state.pointer = Some(seat.get_pointer(&self.qh, ()));
    }

    pub(super) fn bind_keyboard(&mut self, message: &str) {
        let seat = self.state.seat.as_ref().expect(message);
        self.state.keyboard = Some(seat.get_keyboard(&self.qh, ()));
    }

    pub(super) fn create(&mut self, tag: u32) -> ManagedTestWindow {
        ManagedTestWindow::create(tag, &mut self.state, &self.qh)
    }

    pub(super) fn map(&mut self, tag: u32) -> ManagedTestWindow {
        let window = self.create(tag);
        self.wait(|s| s.windows.get(&tag).is_some_and(|w| w.last_size.is_some()));
        window.ack_and_attach(&mut self.state);
        window
    }

    pub(super) fn named_window(
        &mut self,
        tag: u32,
        title: &str,
        app_id: &str,
    ) -> ManagedTestWindow {
        let window = self.create(tag);
        window.toplevel.set_title(title.to_owned());
        window.toplevel.set_app_id(app_id.to_owned());
        window.surface.commit();
        window
    }

    pub(super) fn wait(&mut self, mut predicate: impl FnMut(&TestClient) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            self.sync("Wayland roundtrip");
            if predicate(&self.state) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out waiting for expected Wayland compositor state");
    }

    pub(super) fn wait_for_poses(
        &mut self,
        handle: &HeadlessHandle,
        mut pred: impl FnMut(&[HeadlessWindowPose]) -> bool,
    ) -> Vec<HeadlessWindowPose> {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            self.sync("Wayland roundtrip");
            let poses = handle.window_poses().expect("query window poses");
            if pred(&poses) {
                return poses;
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        panic!("timed out waiting for expected compositor window poses");
    }
}

pub(super) fn visual_rect_of(pose: &kylver_core::WindowPose) -> (f64, f64, f64, f64) {
    let vis_w = f64::from((pose.rect.width * pose.scale).max(1.0));
    let vis_h = f64::from((pose.rect.height * pose.scale).max(1.0));
    let vis_x =
        f64::from(pose.rect.x) + (f64::from(pose.rect.width) - vis_w) * f64::from(pose.anchor.x);
    let vis_y =
        f64::from(pose.rect.y) + (f64::from(pose.rect.height) - vis_h) * f64::from(pose.anchor.y);
    (vis_x, vis_y, vis_w, vis_h)
}
