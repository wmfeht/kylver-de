// SPDX-License-Identifier: MIT

//! End-to-end integration test suite for `ext-idle-notify-v1` (v2), `zwp_idle_inhibit_manager_v1`
//! workspace-scoped inhibition, DPMS off/on + wake-on-input, and `SleepInhibitCoordinator` /
//! `LogindBridge` pre-suspend lock readiness gating.

#[path = "lifecycle/dispatch.rs"]
mod dispatch;

use dispatch::{EventContext, Global, HandleEvent, HandleGlobal};
use std::{
    fs::File,
    io::Write,
    os::{fd::AsFd, unix::net::UnixStream},
    path::Path,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use kylver_compositor::{
    BackendKind, CompositorConfig, ShellOwnershipMode,
    backend::nested::{
        NestedDpmsRenderAction, NestedInputAdapter, SsdButtonTracker, apply_nested_event_with_dpms,
        plan_nested_dpms_render,
    },
    dpms::{DpmsController, OutputPowerState},
    logind::{
        DEFAULT_SLEEP_LOCK_TIMEOUT, LogindBridge, LogindConfig, SleepInhibitAction,
        SleepInhibitCoordinator, SleepInhibitState,
    },
    spawn_headless,
    ssd_input::SsdHoverState,
    state::{ClientState, KylverState},
};
use kylver_core::{Action, DpmsMode, SessionLockPhase, Size};
use kylver_protocol::ipc::{
    CompositorSnapshot, ControlRequest, ControlResponse, DpmsAction, LockAction, send_request,
};
use kylver_ssd::SsdNegotiationPolicy;
use smithay::reexports::wayland_server::Display;
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_dispatch, delegate_noop,
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_output::WlOutput,
        wl_registry::WlRegistry,
        wl_seat::WlSeat,
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::{
    ext::{
        idle_notify::v1::client::{
            ext_idle_notification_v1::{self, ExtIdleNotificationV1},
            ext_idle_notifier_v1::ExtIdleNotifierV1,
        },
        session_lock::v1::client::{
            ext_session_lock_manager_v1::ExtSessionLockManagerV1,
            ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
            ext_session_lock_v1::{self, ExtSessionLockV1},
        },
    },
    wp::idle_inhibit::zv1::client::{
        zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1,
        zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
    },
    xdg::shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::XdgToplevel,
        xdg_wm_base::{self, XdgWmBase},
    },
};
use winit::{
    dpi::PhysicalPosition,
    event::ElementState,
    keyboard::{KeyCode, PhysicalKey},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IdleKind {
    Standard,
    InputOnly,
}

#[derive(Default)]
struct SurfaceGlobals {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
}

impl SurfaceGlobals {
    fn bind<C>(&mut self, registry: &WlRegistry, global: Global, qh: &QueueHandle<C>)
    where
        C: Dispatch<WlCompositor, ()> + Dispatch<WlShm, ()> + 'static,
    {
        let Global {
            name,
            interface,
            version,
        } = global;
        match interface.as_str() {
            "wl_compositor" => self.compositor = Some(registry.bind(name, version.min(6), qh, ())),
            "wl_shm" => self.shm = Some(registry.bind(name, version.min(1), qh, ())),
            _ => {}
        }
    }
}

#[derive(Default)]
struct IdleClient {
    surfaces: SurfaceGlobals,
    wm_base: Option<XdgWmBase>,
    seat: Option<WlSeat>,
    idle_notifier: Option<ExtIdleNotifierV1>,
    inhibit_manager: Option<ZwpIdleInhibitManagerV1>,
    configured: bool,
    standard_idled: usize,
    standard_resumed: usize,
    input_idled: usize,
    input_resumed: usize,
}

// Both clients share Wayland's fixed callback, including the idle notification tag.
struct TestDispatch;

impl<I: Proxy, D, C: Dispatch<I, D> + HandleEvent<I, D>> Dispatch<I, D, C> for TestDispatch {
    fn event(
        client: &mut C,
        proxy: &I,
        event: I::Event,
        data: &D,
        _: &Connection,
        queue: &QueueHandle<C>,
    ) {
        client.handle(proxy, event, (queue, data));
    }
}

delegate_dispatch!(IdleClient: [WlRegistry: ()] => TestDispatch);
delegate_noop!(IdleClient: ignore WlCompositor);
delegate_noop!(IdleClient: ignore WlSurface);
delegate_noop!(IdleClient: ignore WlShm);
delegate_noop!(IdleClient: ignore WlShmPool);
delegate_noop!(IdleClient: ignore WlBuffer);
delegate_dispatch!(IdleClient: [XdgWmBase: ()] => TestDispatch);
delegate_dispatch!(IdleClient: [XdgSurface: ()] => TestDispatch);
delegate_noop!(IdleClient: ignore XdgToplevel);
delegate_noop!(IdleClient: ignore WlSeat);
delegate_noop!(IdleClient: ignore ExtIdleNotifierV1);
delegate_dispatch!(IdleClient: [ExtIdleNotificationV1: IdleKind] => TestDispatch);
delegate_noop!(IdleClient: ignore ZwpIdleInhibitManagerV1);
delegate_noop!(IdleClient: ignore ZwpIdleInhibitorV1);

impl HandleGlobal for IdleClient {
    fn global(&mut self, registry: &WlRegistry, global: Global, qh: &QueueHandle<Self>) {
        let Global {
            name,
            ref interface,
            version,
        } = global;
        match interface.as_str() {
            "xdg_wm_base" => {
                self.wm_base = Some(registry.bind(name, version.min(5), qh, ()));
            }
            "wl_seat" => {
                self.seat = Some(registry.bind(name, version.min(7), qh, ()));
            }
            "ext_idle_notifier_v1" => {
                self.idle_notifier = Some(registry.bind(name, version.min(2), qh, ()));
            }
            "zwp_idle_inhibit_manager_v1" => {
                self.inhibit_manager = Some(registry.bind(name, version.min(1), qh, ()));
            }
            _ => self.surfaces.bind(registry, global, qh),
        }
    }
}

impl HandleEvent<XdgWmBase> for IdleClient {
    fn handle(&mut self, wm: &XdgWmBase, event: xdg_wm_base::Event, _: EventContext<'_, Self>) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl HandleEvent<XdgSurface> for IdleClient {
    fn handle(&mut self, surf: &XdgSurface, event: xdg_surface::Event, _: EventContext<'_, Self>) {
        if let xdg_surface::Event::Configure { serial } = event {
            surf.ack_configure(serial);
            self.configured = true;
        }
    }
}

impl HandleEvent<ExtIdleNotificationV1, IdleKind> for IdleClient {
    fn handle(
        &mut self,
        _: &ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        (_, kind): EventContext<'_, Self, IdleKind>,
    ) {
        match (kind, event) {
            (IdleKind::Standard, ext_idle_notification_v1::Event::Idled) => {
                self.standard_idled += 1;
            }
            (IdleKind::Standard, ext_idle_notification_v1::Event::Resumed) => {
                self.standard_resumed += 1;
            }
            (IdleKind::InputOnly, ext_idle_notification_v1::Event::Idled) => {
                self.input_idled += 1;
            }
            (IdleKind::InputOnly, ext_idle_notification_v1::Event::Resumed) => {
                self.input_resumed += 1;
            }
            _ => {}
        }
    }
}

fn create_shm_buffer<D>(
    shm: &WlShm,
    qh: &QueueHandle<D>,
    width: u32,
    height: u32,
) -> (File, WlShmPool, WlBuffer)
where
    D: Dispatch<WlShmPool, ()> + Dispatch<WlBuffer, ()> + 'static,
{
    let stride = width * 4;
    let size = (stride * height) as usize;
    let mut file = tempfile::tempfile().expect("create shm tempfile");
    file.write_all(&vec![0xFF_u8; size]).expect("write pixels");
    file.flush().expect("flush");
    let pool = shm.create_pool(file.as_fd(), i32::try_from(size).expect("size"), qh, ());
    let buf = pool.create_buffer(
        0,
        i32::try_from(width).expect("w"),
        i32::try_from(height).expect("h"),
        i32::try_from(stride).expect("stride"),
        wl_shm::Format::Argb8888,
        qh,
        (),
    );
    (file, pool, buf)
}

fn wait_for_client(
    queue: &mut EventQueue<IdleClient>,
    client: &mut IdleClient,
    timeout: Duration,
    mut pred: impl FnMut(&IdleClient) -> bool,
) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let _ = queue.roundtrip(client);
        if pred(client) {
            return true;
        }
        thread::sleep(Duration::from_millis(15));
    }
    pred(client)
}

fn spawn_test_compositor(tmp: &TempDir, name: &str) -> kylver_compositor::HeadlessHandle {
    let wayland_sock = tmp.path().join(format!("{name}.sock"));
    let control_sock = tmp.path().join(format!("{name}-ctl.sock"));
    let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    let workflows_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows");

    spawn_headless(CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(wayland_sock.to_string_lossy().into_owned()),
        initial_size: Size::new(1280, 720),
        layouts_dir: Some(layouts_dir),
        workflows_dir: Some(workflows_dir),
        control_socket: Some(control_sock),
        user_theme_path: Some(tmp.path().join("theme.toml")),
        shell_ownership: ShellOwnershipMode::Disabled,
        ..CompositorConfig::default()
    })
    .expect("spawn headless compositor")
}

// ---------------------------------------------------------------------------
// Test 1: ext-idle-notify-v1 fires `idled` after timeout and `resumed` on input
// ---------------------------------------------------------------------------

#[test]
fn ext_idle_notify_fires_idled_after_timeout_and_resumed_on_keyboard_and_pointer_input() {
    let tmp = TempDir::new().expect("tempdir");
    let handle = spawn_test_compositor(&tmp, "idle-notify-e2e");

    let stream = UnixStream::connect(handle.socket_path()).expect("connect idle client");
    let conn = Connection::from_socket(stream).expect("Wayland conn");
    let mut queue = conn.new_event_queue::<IdleClient>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut client = IdleClient::default();
    queue.roundtrip(&mut client).expect("registry roundtrip");

    let notifier = client
        .idle_notifier
        .clone()
        .expect("ext_idle_notifier_v1 must be advertised");
    let seat = client.seat.clone().expect("wl_seat must be advertised");

    // Register a short 80 ms idle notification.
    let _notif = notifier.get_idle_notification(80, &seat, &qh, IdleKind::Standard);
    queue.roundtrip(&mut client).expect("register notification");

    assert!(
        wait_for_client(&mut queue, &mut client, Duration::from_secs(2), |c| {
            c.standard_idled == 1
        }),
        "ext_idle_notification_v1 must emit `idled` after 80 ms timeout"
    );
    assert_eq!(client.standard_resumed, 0);

    // Keyboard input immediately resumes the notification.
    handle.send_key(30, true).expect("send key press");
    handle.send_key(30, false).expect("send key release");
    assert!(
        wait_for_client(&mut queue, &mut client, Duration::from_secs(2), |c| {
            c.standard_resumed == 1
        }),
        "keyboard input must emit `resumed` on idled notification"
    );

    // Wait for second idle cycle, then verify pointer motion also resumes it.
    assert!(
        wait_for_client(&mut queue, &mut client, Duration::from_secs(2), |c| {
            c.standard_idled == 2
        }),
        "second idle cycle must emit `idled` after inactivity"
    );
    handle
        .send_pointer_motion(320.0, 240.0)
        .expect("send pointer motion");
    assert!(
        wait_for_client(&mut queue, &mut client, Duration::from_secs(2), |c| {
            c.standard_resumed == 2
        }),
        "pointer motion must emit `resumed` on idled notification"
    );
}

// ---------------------------------------------------------------------------
// Test 2: zwp_idle_inhibit_manager_v1 suppresses standard idle, not input idle,
//         and workspace switching un-inhibits immediately
// ---------------------------------------------------------------------------

#[test]
fn idle_inhibit_suppresses_standard_idle_not_input_idle_and_uninhibits_on_workspace_switch() {
    let tmp = TempDir::new().expect("tempdir");
    let handle = spawn_test_compositor(&tmp, "idle-inhibit-e2e");
    let ctl = handle.control_socket_path().expect("control socket");

    let stream = UnixStream::connect(handle.socket_path()).expect("connect client");
    let conn = Connection::from_socket(stream).expect("Wayland conn");
    let mut queue = conn.new_event_queue::<IdleClient>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut client = IdleClient::default();
    queue.roundtrip(&mut client).expect("registry roundtrip");

    let comp = client.surfaces.compositor.clone().expect("wl_compositor");
    let shm = client.surfaces.shm.clone().expect("wl_shm");
    let wm = client.wm_base.clone().expect("xdg_wm_base");
    let seat = client.seat.clone().expect("wl_seat");
    let notifier = client.idle_notifier.clone().expect("ext_idle_notifier_v1");
    let inhibit_mgr = client
        .inhibit_manager
        .clone()
        .expect("zwp_idle_inhibit_manager_v1");

    // Map a visible window on workspace 1 and attach an idle inhibitor to its surface.
    let surface = comp.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg.get_toplevel(&qh, ());
    surface.commit();
    queue.roundtrip(&mut client).expect("xdg configure");
    assert!(client.configured);

    let (_f, _p, buf) = create_shm_buffer(&shm, &qh, 400, 300);
    surface.attach(Some(&buf), 0, 0);
    surface.commit();
    let _inhibitor = inhibit_mgr.create_inhibitor(&surface, &qh, ());
    queue.roundtrip(&mut client).expect("inhibitor commit");

    // Register BOTH standard (respects inhibitors) and v2 input-only (ignores inhibitors) timers.
    let _std_notif = notifier.get_idle_notification(80, &seat, &qh, IdleKind::Standard);
    let _inp_notif = notifier.get_input_idle_notification(80, &seat, &qh, IdleKind::InputOnly);
    queue.roundtrip(&mut client).expect("register timers");

    // Input-only notification must fire while standard notification stays suppressed!
    assert!(
        wait_for_client(&mut queue, &mut client, Duration::from_secs(2), |c| {
            c.input_idled == 1
        }),
        "get_input_idle_notification MUST still fire while surface inhibits idle"
    );
    thread::sleep(Duration::from_millis(120));
    let _ = queue.roundtrip(&mut client);
    assert_eq!(
        client.standard_idled, 0,
        "get_idle_notification MUST remain suppressed while inhibiting surface is on active workspace"
    );

    // Switch to workspace 2 -> inhibiting surface on workspace 1 is no longer visible ->
    // idle inhibition drops immediately and standard notification fires after 80 ms.
    let sw2 = send_request(
        ctl,
        &ControlRequest::SwitchWorkspace {
            id: 2,
            output: None,
        },
    )
    .expect("switch ws 2");
    assert!(sw2.is_ok(), "SwitchWorkspace(2) failed: {sw2:?}");

    assert!(
        wait_for_client(&mut queue, &mut client, Duration::from_secs(2), |c| {
            c.standard_idled == 1
        }),
        "switching away from inhibiting surface's workspace must un-inhibit standard idle"
    );

    // Switching back to workspace 1 re-activates inhibition and resumes the idled notification.
    let sw1 = send_request(
        ctl,
        &ControlRequest::SwitchWorkspace {
            id: 1,
            output: None,
        },
    )
    .expect("switch ws 1");
    assert!(sw1.is_ok(), "SwitchWorkspace(1) failed: {sw1:?}");
    assert!(
        wait_for_client(&mut queue, &mut client, Duration::from_secs(2), |c| {
            c.standard_resumed == 1
        }),
        "returning to inhibiting surface's workspace must emit `resumed` on standard idle"
    );
}

// ---------------------------------------------------------------------------
// Test 3: ControlRequest::Dpms { Off } -> dpms_on == false, pauses redraws,
//         and incoming pointer/key input restores dpms_on == true
// ---------------------------------------------------------------------------

#[test]
fn dpms_off_via_ipc_pauses_redraws_and_wakes_on_input() {
    // Part A: Live Control IPC DPMS round-trip against headless compositor.
    let tmp = TempDir::new().expect("tempdir");
    let handle = spawn_test_compositor(&tmp, "dpms-ipc-e2e");
    let ctl = handle.control_socket_path().expect("control socket");

    let initial_status = match send_request(ctl, &ControlRequest::Status).expect("Status") {
        ControlResponse::Ok {
            data: Some(val), ..
        } => serde_json::from_value::<CompositorSnapshot>(val).expect("decode snapshot"),
        other => panic!("unexpected status reply: {other:?}"),
    };
    assert!(initial_status.dpms_on, "DPMS must default to on");

    let off_resp = send_request(
        ctl,
        &ControlRequest::Dpms {
            action: DpmsAction::Off,
            output: None,
        },
    )
    .expect("DPMS off");
    assert!(off_resp.is_ok());

    let off_status = match send_request(ctl, &ControlRequest::Status).expect("Status after off") {
        ControlResponse::Ok {
            data: Some(val), ..
        } => serde_json::from_value::<CompositorSnapshot>(val).expect("decode snapshot"),
        other => panic!("unexpected status reply: {other:?}"),
    };
    assert!(
        !off_status.dpms_on,
        "ControlRequest::Dpms::Off must set dpms_on == false"
    );

    let wake_resp = send_request(
        ctl,
        &ControlRequest::Lock {
            action: LockAction::Wake,
        },
    )
    .expect("Lock::Wake");
    assert!(wake_resp.is_ok());
    let awake_snap = handle.compositor_snapshot().expect("snapshot after wake");
    assert!(
        awake_snap.dpms_on,
        "Lock::Wake must restore dpms_on == true"
    );

    check_nested_input_wake();
}

fn check_redraw_pause(state: &mut KylverState, dpms: &mut DpmsController, t0: Instant) {
    state.dispatch(Action::SetDpms(DpmsMode::Off));
    let _ = dpms.apply_mode(DpmsMode::Off, t0);
    assert!(!state.core.is_dpms_on());
    assert_eq!(
        plan_nested_dpms_render(false, false, false),
        NestedDpmsRenderAction::RenderBlackClear,
        "first frame after DPMS off must clear swapchain to black once"
    );
    assert_eq!(
        plan_nested_dpms_render(false, true, false),
        NestedDpmsRenderAction::PauseRedraw,
        "subsequent frames while DPMS off must pause redraws completely"
    );
}

fn test_display(name: &str) -> (Display<KylverState>, KylverState) {
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let state = KylverState::new(
        display.handle(),
        name.to_owned(),
        Size::new(1280, 720),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    (display, state)
}

fn check_nested_input_wake() {
    // Part B: Redraw pause plan + incoming pointer/key input wakes dpms_on == true.
    let (_display, mut state) = test_display("kylver-dpms-wake-e2e");
    let mut dpms = DpmsController::new();
    dpms.register_output("nested-0", OutputPowerState::On);
    let mut adapter = NestedInputAdapter::new(1280, 720, false);
    let mut ssd_hover = SsdHoverState::default();
    let mut ssd_buttons = SsdButtonTracker::new();
    let ssd_policy = SsdNegotiationPolicy::default();

    let t0 = Instant::now();
    check_redraw_pause(&mut state, &mut dpms, t0);

    // Pointer motion wakes DPMS immediately.
    let pointer_ev = adapter.translate_cursor_moved(PhysicalPosition::new(420.0, 260.0), 10);
    let pointer_wake = apply_nested_event_with_dpms(
        pointer_ev,
        &mut state,
        &mut ssd_hover,
        &mut ssd_buttons,
        ssd_policy,
        &mut dpms,
        t0 + Duration::from_millis(50),
    );
    assert!(pointer_wake.dpms_woken);
    assert!(state.core.is_dpms_on());
    assert_eq!(
        plan_nested_dpms_render(true, false, false),
        NestedDpmsRenderAction::RenderScene
    );

    // DPMS off again -> keyboard press restores dpms_on == true.
    state.dispatch(Action::SetDpms(DpmsMode::Off));
    let _ = dpms.apply_mode(DpmsMode::Off, t0 + Duration::from_millis(100));
    assert!(!state.core.is_dpms_on());

    let key_ev = adapter
        .translate_keyboard_input(
            PhysicalKey::Code(KeyCode::KeyA),
            ElementState::Pressed,
            false,
            false,
            20,
        )
        .expect("translate KeyA");
    let key_wake = apply_nested_event_with_dpms(
        key_ev,
        &mut state,
        &mut ssd_hover,
        &mut ssd_buttons,
        ssd_policy,
        &mut dpms,
        t0 + Duration::from_millis(150),
    );
    assert!(key_wake.dpms_woken);
    assert!(state.core.is_dpms_on());
}

// ---------------------------------------------------------------------------
// Test 4: SleepInhibitCoordinator + LogindBridge pre-suspend lock readiness
// ---------------------------------------------------------------------------

#[derive(Default)]
struct SleepLockClient {
    surfaces: SurfaceGlobals,
    output: Option<WlOutput>,
    lock_manager: Option<ExtSessionLockManagerV1>,
    locked: bool,
    last_configure: Option<(u32, u32)>,
}

delegate_dispatch!(SleepLockClient: [WlRegistry: ()] => TestDispatch);
delegate_noop!(SleepLockClient: ignore WlCompositor);
delegate_noop!(SleepLockClient: ignore WlSurface);
delegate_noop!(SleepLockClient: ignore WlShm);
delegate_noop!(SleepLockClient: ignore WlShmPool);
delegate_noop!(SleepLockClient: ignore WlBuffer);
delegate_noop!(SleepLockClient: ignore WlOutput);
delegate_noop!(SleepLockClient: ignore ExtSessionLockManagerV1);
delegate_dispatch!(SleepLockClient: [ExtSessionLockV1: ()] => TestDispatch);
delegate_dispatch!(SleepLockClient: [ExtSessionLockSurfaceV1: ()] => TestDispatch);

impl HandleGlobal for SleepLockClient {
    fn global(&mut self, registry: &WlRegistry, global: Global, qh: &QueueHandle<Self>) {
        let Global {
            name,
            ref interface,
            version,
        } = global;
        match interface.as_str() {
            "wl_output" if self.output.is_none() => {
                self.output = Some(registry.bind(name, version.min(4), qh, ()));
            }
            "ext_session_lock_manager_v1" => {
                self.lock_manager = Some(registry.bind(name, version.min(1), qh, ()));
            }
            _ => self.surfaces.bind(registry, global, qh),
        }
    }
}

impl HandleEvent<ExtSessionLockV1> for SleepLockClient {
    fn handle(
        &mut self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        _: EventContext<'_, Self>,
    ) {
        if matches!(event, ext_session_lock_v1::Event::Locked) {
            self.locked = true;
        }
    }
}

impl HandleEvent<ExtSessionLockSurfaceV1> for SleepLockClient {
    fn handle(
        &mut self,
        surf: &ExtSessionLockSurfaceV1,
        event: ext_session_lock_surface_v1::Event,
        _: EventContext<'_, Self>,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            surf.ack_configure(serial);
            self.last_configure = Some((width, height));
        }
    }
}

fn prepare_sleep_lock(
    state: &mut KylverState,
    coordinator: &mut SleepInhibitCoordinator,
    t0: Instant,
) {
    // 1. PrepareForSleep(true) while unlocked triggers Action::LockSession and HOLDS inhibitor.
    let act = coordinator.on_prepare_for_sleep(true, state.is_session_lock_secure(), true, t0);
    assert_eq!(act, SleepInhibitAction::TriggerLockAndWait);
    assert!(matches!(
        coordinator.state(),
        SleepInhibitState::WaitingForLock { .. }
    ));
    assert_eq!(
        coordinator.next_deadline(t0),
        Some(DEFAULT_SLEEP_LOCK_TIMEOUT)
    );
    state.dispatch(Action::LockSession);
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locking);
}

fn check_frame_release_and_resume(
    state: &KylverState,
    coordinator: &mut SleepInhibitCoordinator,
    t0: Instant,
) {
    let locked_frame_submitted = false;
    assert_eq!(
        coordinator
            .on_lock_secure_changed(state.is_session_lock_secure() && locked_frame_submitted),
        SleepInhibitAction::Noop,
        "sleep inhibitor must stay held until locked frame is submitted"
    );

    // 4. Once locked frame is submitted, inhibitor releases immediately and state -> Suspended.
    let locked_frame_submitted = true;
    assert_eq!(
        coordinator
            .on_lock_secure_changed(state.is_session_lock_secure() && locked_frame_submitted),
        SleepInhibitAction::ReleaseInhibitorNow
    );
    assert_eq!(coordinator.state(), SleepInhibitState::Suspended);
    assert_eq!(coordinator.next_deadline(t0), None);

    // 5. System resume (`PrepareForSleep(false)`) reacquires inhibitor and wakes displays.
    let resume_act =
        coordinator.on_prepare_for_sleep(false, true, true, t0 + Duration::from_secs(10));
    assert_eq!(resume_act, SleepInhibitAction::ReacquireInhibitorAndWake);
    assert_eq!(coordinator.state(), SleepInhibitState::Armed);
}

fn check_lock_timeout(
    state: &mut KylverState,
    coordinator: &mut SleepInhibitCoordinator,
    t_sleep2: Instant,
) {
    assert_eq!(
        coordinator.on_prepare_for_sleep(true, false, true, t_sleep2),
        SleepInhibitAction::TriggerLockAndWait
    );
    state.dispatch(Action::LockSession);
    assert_eq!(
        coordinator.on_deadline_tick(t_sleep2 + Duration::from_secs(3)),
        SleepInhibitAction::Noop
    );
    assert_eq!(
        coordinator.on_deadline_tick(t_sleep2 + DEFAULT_SLEEP_LOCK_TIMEOUT),
        SleepInhibitAction::ReleaseInhibitorNow
    );
    assert_eq!(coordinator.state(), SleepInhibitState::Suspended);
    assert!(
        state.core.is_locked(),
        "compositor must keep outputs censored solid black even after safety timeout"
    );
}

fn connect_locker(display: &Display<KylverState>) -> Connection {
    let (srv_sock, cli_sock) = UnixStream::pair().expect("socket pair");
    display
        .handle()
        .insert_client(srv_sock, Arc::new(ClientState::default()))
        .expect("insert lock client");
    Connection::from_socket(cli_sock).expect("conn")
}

#[test]
fn sleep_inhibit_coordinator_holds_inhibitor_until_locked_secure_and_frame_submitted() {
    let (mut display, mut state) = test_display("kylver-sleep-inhibit-e2e");

    // Offline LogindBridge degrades gracefully without panicking.
    let mut offline_bridge = LogindBridge::offline(LogindConfig::default());
    let t0 = Instant::now();
    assert_eq!(offline_bridge.sleep_state(), SleepInhibitState::Offline);
    assert!(!offline_bridge.poll(&mut state, false, t0).handled_any);

    // Armed SleepInhibitCoordinator paired with real ext_session_lock_v1 handshake.
    let mut coordinator = SleepInhibitCoordinator::new();
    assert_eq!(coordinator.state(), SleepInhibitState::Armed);

    prepare_sleep_lock(&mut state, &mut coordinator, t0);

    // 2. Locker binds ext_session_lock_manager_v1 and calls lock() -> `locked` event sent,
    //    but NO lock surface committed yet -> inhibitor MUST stay held!
    let conn = connect_locker(&display);
    let mut queue = conn.new_event_queue::<SleepLockClient>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut locker = SleepLockClient::default();
    let mut pump = |state: &mut KylverState, client: &mut SleepLockClient| {
        for _ in 0..8 {
            let _ = conn.flush();
            display.dispatch_clients(state).expect("dispatch");
            display.flush_clients().expect("flush");
            let _ = queue.dispatch_pending(client);
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = queue.dispatch_pending(client);
        }
    };
    pump(&mut state, &mut locker);

    let lock = locker
        .lock_manager
        .as_ref()
        .expect("ext_session_lock_manager_v1")
        .lock(&qh, ());
    pump(&mut state, &mut locker);
    assert!(
        !locker.locked,
        "locked() must stay deferred until a locked frame presents"
    );
    assert!(state.mark_all_outputs_locked_frame_presented());
    pump(&mut state, &mut locker);
    assert!(locker.locked);
    assert!(!state.is_session_lock_secure());
    assert_eq!(
        coordinator.on_lock_secure_changed(state.is_session_lock_secure()),
        SleepInhibitAction::Noop,
        "sleep inhibitor must stay held before lock surface commits"
    );

    // 3. Locker commits lock surface -> is_session_lock_secure() == true, but before locked frame
    //    is presented (`frame_submitted == false`), inhibitor STILL stays held.
    let surf = locker
        .surfaces
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&qh, ());
    let _role = lock.get_lock_surface(&surf, locker.output.as_ref().expect("wl_output"), &qh, ());
    pump(&mut state, &mut locker);
    let (w, h) = locker.last_configure.expect("configure");
    let (_f, _p, buf) = create_shm_buffer(locker.surfaces.shm.as_ref().expect("wl_shm"), &qh, w, h);
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    pump(&mut state, &mut locker);
    assert!(state.is_session_lock_secure());

    check_frame_release_and_resume(&state, &mut coordinator, t0);

    // 6. Safety ceiling: if a future suspend starts while unlocked and no locker commits within
    //    4 seconds, the inhibitor releases at the 4 s deadline while keeping the session locked.
    lock.unlock_and_destroy();
    pump(&mut state, &mut locker);
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);

    check_lock_timeout(&mut state, &mut coordinator, t0 + Duration::from_secs(20));
}
