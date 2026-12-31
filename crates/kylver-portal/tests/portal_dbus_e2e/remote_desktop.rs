// SPDX-License-Identifier: MIT

use std::{
    os::unix::net::{UnixListener, UnixStream},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

use kylver_portal::{
    PORTAL_REMOTE_DESKTOP_INTERFACE, PortalWaylandClient, RemoteDesktopBackend,
    remote_desktop::{
        AVAILABLE_DEVICE_TYPES, DEVICE_TYPE_KEYBOARD, DEVICE_TYPE_POINTER, DEVICE_TYPE_TOUCHSCREEN,
        REMOTE_DESKTOP_VERSION,
    },
    restore_tokens::PERSIST_MODE_PERSISTENT,
};
use kylver_protocol::wayland::server::{
    kylver_portal_bridge_manager_v1::{self, KylverPortalBridgeManagerV1},
    kylver_portal_session_monitor_v1::{self, KylverPortalSessionMonitorV1, SessionState},
    zwlr_virtual_pointer_manager_v1::{self, ZwlrVirtualPointerManagerV1},
    zwlr_virtual_pointer_v1::{self, ZwlrVirtualPointerV1},
    zwp_virtual_keyboard_manager_v1::{self, ZwpVirtualKeyboardManagerV1},
    zwp_virtual_keyboard_v1::{self, ZwpVirtualKeyboardV1},
};
use reis::{
    ei,
    event::{DeviceCapability, EiEvent},
};
use wayland_server::{
    Client, DataInit, Dispatch, Display, DisplayHandle, GlobalDispatch, New, Resource,
    backend::{ClientData, ClientId, DisconnectReason},
    protocol::{wl_pointer, wl_seat::WlSeat},
};

use super::*;

#[derive(Default)]
struct RdClientData;

impl ClientData for RdClientData {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

#[derive(Debug, Default)]
struct RecordedWayland {
    events: Vec<String>,
    monitors: Vec<KylverPortalSessionMonitorV1>,
    keymaps_received: usize,
    vp_destroyed: usize,
    vk_destroyed: usize,
}

struct MockRdCompositor {
    recorded: Arc<Mutex<RecordedWayland>>,
}

impl GlobalDispatch<WlSeat, ()> for MockRdCompositor {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WlSeat>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let seat = data_init.init(resource, ());
        seat.name("seat-0".to_owned());
    }
}

impl Dispatch<WlSeat, ()> for MockRdCompositor {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlSeat,
        _req: wayland_server::protocol::wl_seat::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl GlobalDispatch<KylverPortalBridgeManagerV1, ()> for MockRdCompositor {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<KylverPortalBridgeManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let _ = data_init.init(resource, ());
    }
}

impl Dispatch<KylverPortalBridgeManagerV1, ()> for MockRdCompositor {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &KylverPortalBridgeManagerV1,
        request: kylver_portal_bridge_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let kylver_portal_bridge_manager_v1::Request::CreateSessionMonitor { id } = request {
            let mon = data_init.init(id, ());
            mon.state_changed(SessionState::Running);
            mon.screensaver_active_changed(0);
            state
                .recorded
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .monitors
                .push(mon);
        }
    }
}

impl Dispatch<KylverPortalSessionMonitorV1, ()> for MockRdCompositor {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &KylverPortalSessionMonitorV1,
        _request: kylver_portal_session_monitor_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl GlobalDispatch<ZwlrVirtualPointerManagerV1, ()> for MockRdCompositor {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrVirtualPointerManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let _ = data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrVirtualPointerManagerV1, ()> for MockRdCompositor {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwlrVirtualPointerManagerV1,
        request: zwlr_virtual_pointer_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_virtual_pointer_manager_v1::Request::CreateVirtualPointer { id, .. }
            | zwlr_virtual_pointer_manager_v1::Request::CreateVirtualPointerWithOutput {
                id, ..
            } => {
                let _ = data_init.init(id, ());
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrVirtualPointerV1, ()> for MockRdCompositor {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrVirtualPointerV1,
        request: zwlr_virtual_pointer_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let mut rec = state
            .recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match request {
            zwlr_virtual_pointer_v1::Request::Motion { dx, dy, .. } => {
                rec.events.push(format!("vp:motion:{dx:.1},{dy:.1}"));
            }
            zwlr_virtual_pointer_v1::Request::MotionAbsolute {
                x,
                y,
                x_extent,
                y_extent,
                ..
            } => {
                rec.events
                    .push(format!("vp:abs:{x},{y}/{x_extent},{y_extent}"));
            }
            zwlr_virtual_pointer_v1::Request::Button {
                button,
                state: wayland_server::WEnum::Value(st),
                ..
            } => {
                let pressed = st == wl_pointer::ButtonState::Pressed;
                rec.events.push(format!("vp:btn:{button}:{pressed}"));
            }
            zwlr_virtual_pointer_v1::Request::Axis { value, .. } => {
                rec.events.push(format!("vp:axis:{value:.1}"));
            }
            zwlr_virtual_pointer_v1::Request::AxisDiscrete { discrete, .. } => {
                rec.events.push(format!("vp:discrete:{discrete}"));
            }
            zwlr_virtual_pointer_v1::Request::Frame => {
                rec.events.push("vp:frame".to_owned());
            }
            zwlr_virtual_pointer_v1::Request::Destroy => {
                rec.vp_destroyed += 1;
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ZwlrVirtualPointerV1,
        _data: &(),
    ) {
        state
            .recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .vp_destroyed += 1;
    }
}

impl GlobalDispatch<ZwpVirtualKeyboardManagerV1, ()> for MockRdCompositor {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpVirtualKeyboardManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let _ = data_init.init(resource, ());
    }
}

impl Dispatch<ZwpVirtualKeyboardManagerV1, ()> for MockRdCompositor {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwpVirtualKeyboardManagerV1,
        request: zwp_virtual_keyboard_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwp_virtual_keyboard_manager_v1::Request::CreateVirtualKeyboard { id, .. } = request
        {
            let _ = data_init.init(id, ());
        }
    }
}

impl Dispatch<ZwpVirtualKeyboardV1, ()> for MockRdCompositor {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwpVirtualKeyboardV1,
        request: zwp_virtual_keyboard_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let mut rec = state
            .recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match request {
            zwp_virtual_keyboard_v1::Request::Keymap { .. } => {
                rec.keymaps_received += 1;
            }
            zwp_virtual_keyboard_v1::Request::Key {
                key,
                state: key_state,
                ..
            } => {
                rec.events.push(format!("vk:key:{key}:{key_state}"));
            }
            zwp_virtual_keyboard_v1::Request::Destroy => {
                rec.vk_destroyed += 1;
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ZwpVirtualKeyboardV1,
        _data: &(),
    ) {
        state
            .recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .vk_destroyed += 1;
    }
}

struct MockWaylandServer {
    socket_path: PathBuf,
    recorded: Arc<Mutex<RecordedWayland>>,
    stop: Arc<AtomicBool>,
    lock_requested: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MockWaylandServer {
    fn spawn(tmp: &IsolatedTempDir) -> Self {
        let socket_path = tmp.runtime_dir.join("mock-rd-wayland.sock");
        let _ = std::fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path).expect("bind mock wl socket");
        listener.set_nonblocking(true).expect("nonblocking");
        let recorded = Arc::new(Mutex::new(RecordedWayland::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let lock_requested = Arc::new(AtomicBool::new(false));

        let rec_bg = Arc::clone(&recorded);
        let stop_bg = Arc::clone(&stop);
        let lock_bg = Arc::clone(&lock_requested);
        let thread = std::thread::spawn(move || {
            let mut display: Display<MockRdCompositor> = Display::new().expect("display");
            let dh = display.handle();
            let _ = dh.create_global::<MockRdCompositor, WlSeat, ()>(8, ());
            let _ = dh.create_global::<MockRdCompositor, KylverPortalBridgeManagerV1, ()>(3, ());
            let _ = dh.create_global::<MockRdCompositor, ZwlrVirtualPointerManagerV1, ()>(2, ());
            let _ = dh.create_global::<MockRdCompositor, ZwpVirtualKeyboardManagerV1, ()>(1, ());
            let mut state = MockRdCompositor { recorded: rec_bg };

            while !stop_bg.load(Ordering::Acquire) {
                while let Ok((stream, _)) = listener.accept() {
                    let _ = display
                        .handle()
                        .insert_client(stream, Arc::new(RdClientData));
                }
                if lock_bg.swap(false, Ordering::AcqRel) {
                    let monitors = state
                        .recorded
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .monitors
                        .clone();
                    for mon in monitors {
                        if mon.is_alive() {
                            mon.screensaver_active_changed(1);
                        }
                    }
                }
                let _ = display.dispatch_clients(&mut state);
                let _ = display.flush_clients();
                std::thread::sleep(Duration::from_millis(5));
            }
        });

        Self {
            socket_path,
            recorded,
            stop,
            lock_requested,
            thread: Some(thread),
        }
    }

    fn trigger_lock(&self) {
        self.lock_requested.store(true, Ordering::Release);
    }

    fn has_event(&self, needle: &str) -> bool {
        self.recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .events
            .iter()
            .any(|ev| ev == needle)
    }

    async fn wait_for_event(&self, needle: &str) {
        let deadline = Instant::now() + RPC_TIMEOUT;
        while !self.has_event(needle) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for Wayland event `{needle}`; saw {:?}",
                self.recorded
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .events
            );
            sleep(Duration::from_millis(10)).await;
        }
    }
}

impl Drop for MockWaylandServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

struct RdMockPicker {
    calls: Arc<AtomicUsize>,
    last_has_screencast: Arc<AtomicBool>,
    next_granted: Arc<Mutex<u32>>,
    next_sources: Arc<Mutex<Vec<String>>>,
    next_persist: Arc<AtomicBool>,
}

#[zbus::interface(name = "org.kylver.Shell.PortalPicker")]
impl RdMockPicker {
    #[zbus(name = "PickRemoteDesktop")]
    fn pick_remote_desktop(
        &self,
        _request_id: String,
        _app_id: String,
        options_json: String,
        _candidates_json: String,
    ) -> (bool, String, u32, bool) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let opts: serde_json::Value = serde_json::from_str(&options_json).expect("options json");
        let has_sc = opts["has_screencast"].as_bool().unwrap_or(false);
        self.last_has_screencast.store(has_sc, Ordering::SeqCst);
        let granted = *self
            .next_granted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let sources = if has_sc {
            self.next_sources
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        } else {
            Vec::new()
        };
        let persist = self.next_persist.load(Ordering::SeqCst);
        (
            true,
            serde_json::to_string(&sources).expect("sources json"),
            granted,
            persist,
        )
    }
}

async fn wait_for_wayland_globals(wayland: &PortalWaylandClient) {
    let deadline = Instant::now() + RPC_TIMEOUT;
    loop {
        if wayland.is_connected()
            && wayland.has_global("zwlr_virtual_pointer_manager_v1")
            && wayland.has_global("zwp_virtual_keyboard_manager_v1")
            && wayland.has_global("wl_seat")
            && wayland.has_global("kylver_portal_bridge_manager_v1")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for mock Wayland virtual input globals"
        );
        sleep(Duration::from_millis(15)).await;
    }
}

async fn exercise_reis_sender_fd(
    eis_fd: zbus::zvariant::OwnedFd,
    wl: &MockWaylandServer,
) -> reis::tokio::EiConvertEventStream {
    let std_fd: std::os::fd::OwnedFd = eis_fd.into();
    let stream = UnixStream::from(std_fd);
    stream.set_nonblocking(true).expect("nonblocking eis");
    let ctx = ei::Context::new(stream).expect("ei context");
    let (_conn, mut events) = ctx
        .handshake_tokio("kylver-rd-test-client", ei::handshake::ContextType::Sender)
        .await
        .expect("EIS sender handshake");

    let mut sent_ptr = false;
    let mut sent_kbd = false;
    let deadline = Instant::now() + RPC_TIMEOUT;
    while !(sent_ptr && sent_kbd) {
        let ev = timeout(RPC_TIMEOUT, events.next())
            .await
            .expect("EIS event timeout")
            .expect("EIS stream open")
            .expect("EIS event ok");
        match ev {
            EiEvent::SeatAdded(seat_ev) => {
                seat_ev.seat.bind_capabilities(
                    DeviceCapability::Keyboard
                        | DeviceCapability::Pointer
                        | DeviceCapability::PointerAbsolute
                        | DeviceCapability::Scroll
                        | DeviceCapability::Button,
                );
                let _ = ctx.flush();
            }
            EiEvent::DeviceResumed(dev_ev) => {
                if let Some(ptr) = dev_ev.device.interface::<ei::Pointer>() {
                    dev_ev.device.device().start_emulating(dev_ev.serial, 1);
                    ptr.motion_relative(12.5, -7.5);
                    dev_ev.device.device().frame(dev_ev.serial, 1_000);
                    if let Some(btn) = dev_ev.device.interface::<ei::Button>() {
                        btn.button(0x111, ei::button::ButtonState::Press);
                        dev_ev.device.device().frame(dev_ev.serial, 2_000);
                    }
                    let _ = ctx.flush();
                    sent_ptr = true;
                } else if let Some(kbd) = dev_ev.device.interface::<ei::Keyboard>() {
                    dev_ev.device.device().start_emulating(dev_ev.serial, 1);
                    kbd.key(30, ei::keyboard::KeyState::Press);
                    dev_ev.device.device().frame(dev_ev.serial, 3_000);
                    kbd.key(30, ei::keyboard::KeyState::Released);
                    dev_ev.device.device().frame(dev_ev.serial, 4_000);
                    let _ = ctx.flush();
                    sent_kbd = true;
                }
            }
            _ => {}
        }
        assert!(
            Instant::now() < deadline,
            "EIS device negotiation timed out"
        );
    }

    wl.wait_for_event("vp:motion:12.5,-7.5").await;
    wl.wait_for_event("vp:btn:273:true").await;
    wl.wait_for_event("vk:key:30:1").await;
    wl.wait_for_event("vk:key:30:0").await;
    events
}

pub(super) async fn run(tmp: &IsolatedTempDir, bus: &PrivateDbusDaemon) {
    let wl = MockWaylandServer::spawn(tmp);
    let wayland = Arc::new(
        PortalWaylandClient::connect_socket(wl.socket_path.clone()).expect("portal wl client"),
    );
    wait_for_wayland_globals(&wayland).await;

    let picker_calls = Arc::new(AtomicUsize::new(0));
    let last_has_sc = Arc::new(AtomicBool::new(false));
    let next_granted = Arc::new(Mutex::new(DEVICE_TYPE_KEYBOARD | DEVICE_TYPE_POINTER));
    let next_sources = Arc::new(Mutex::new(vec!["monitor:DP-1".to_owned()]));
    let next_persist = Arc::new(AtomicBool::new(true));

    let picker_conn = bus.connect().await;
    picker_conn
        .object_server()
        .at(
            PORTAL_PICKER_OBJECT_PATH,
            RdMockPicker {
                calls: Arc::clone(&picker_calls),
                last_has_screencast: Arc::clone(&last_has_sc),
                next_granted: Arc::clone(&next_granted),
                next_sources: Arc::clone(&next_sources),
                next_persist: Arc::clone(&next_persist),
            },
        )
        .await
        .expect("export mock picker");
    claim_name(&picker_conn, PORTAL_PICKER_BUS_NAME).await;

    let service_conn = bus.connect().await;
    let requests = RequestRegistry::new();
    let sessions = SessionRegistry::new();
    let media = Arc::new(MockMediaBackend::sample());
    let store = RestoreTokenStore::load_from_path(
        tmp.state_dir.join("rd-restore-tokens.json"),
        current_unix_ms(),
    );
    let sc_backend = ScreenCastBackend::with_components(
        requests.clone(),
        sessions.clone(),
        store,
        Arc::clone(&media) as Arc<dyn ScreenCastMediaBackend>,
        Arc::new(DbusPickerClient::new(service_conn.clone())),
    )
    .with_thumbnail_root(tmp.runtime_dir.join("thumbs"));
    sc_backend.register(&service_conn).await.expect("reg sc");

    let rd_backend = RemoteDesktopBackend::from_screencast(
        &sc_backend,
        requests.clone(),
        sessions.clone(),
        Arc::clone(&wayland),
    );
    rd_backend.register(&service_conn).await.expect("reg rd");
    claim_name(&service_conn, PORTAL_BUS_NAME).await;

    let client_conn = bus.connect().await;
    let rd = build_proxy(
        &client_conn,
        PORTAL_BUS_NAME,
        PORTAL_OBJECT_PATH,
        PORTAL_REMOTE_DESKTOP_INTERFACE,
    )
    .await;
    let sc = build_proxy(
        &client_conn,
        PORTAL_BUS_NAME,
        PORTAL_OBJECT_PATH,
        PORTAL_SCREENCAST_INTERFACE,
    )
    .await;

    let ver: u32 = rd.get_property("version").await.expect("rd version");
    let avail: u32 = rd
        .get_property("AvailableDeviceTypes")
        .await
        .expect("AvailableDeviceTypes");
    assert_eq!(ver, REMOTE_DESKTOP_VERSION);
    assert_eq!(avail, AVAILABLE_DEVICE_TYPES);

    // 1. Standalone RemoteDesktop session + legacy Notify* + ConnectToEIS.
    let s1 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/rd/s1").expect("s1");
    let empty: HashMap<String, OwnedValue> = HashMap::new();
    let (code, _): (u32, HashMap<String, OwnedValue>) = rd
        .call(
            "CreateSession",
            &(
                OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/rd/c1")
                    .expect("c1"),
                s1.clone(),
                "com.example.Remote",
                &empty,
            ),
        )
        .await
        .expect("CreateSession");
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);

    let mut dev_opts = HashMap::new();
    dev_opts.insert(
        "types".to_owned(),
        OwnedValue::from(DEVICE_TYPE_KEYBOARD | DEVICE_TYPE_POINTER),
    );
    dev_opts.insert(
        "persist_mode".to_owned(),
        OwnedValue::from(PERSIST_MODE_PERSISTENT),
    );
    let (code, _): (u32, HashMap<String, OwnedValue>) = rd
        .call(
            "SelectDevices",
            &(
                OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/rd/d1")
                    .expect("d1"),
                s1.clone(),
                "com.example.Remote",
                &dev_opts,
            ),
        )
        .await
        .expect("SelectDevices");
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);

    let (code, start_res): (u32, HashMap<String, OwnedValue>) = rd
        .call(
            "Start",
            &(
                OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/rd/st1")
                    .expect("st1"),
                s1.clone(),
                "com.example.Remote",
                "",
                &empty,
            ),
        )
        .await
        .expect("Start");
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);
    assert_eq!(picker_calls.load(Ordering::SeqCst), 1);
    assert!(!last_has_sc.load(Ordering::SeqCst));
    let devices: u32 = start_res
        .get("devices")
        .expect("devices")
        .try_into()
        .expect("u32");
    assert_eq!(devices, DEVICE_TYPE_KEYBOARD | DEVICE_TYPE_POINTER);
    assert!(!start_res.contains_key("streams"));

    // Legacy Notify* calls translate into zwlr_virtual_pointer_v1 / zwp_virtual_keyboard_v1.
    rd.call::<_, _, ()>(
        "NotifyPointerMotion",
        &(s1.clone(), &empty, 5.0_f64, -3.0_f64),
    )
    .await
    .expect("NotifyPointerMotion");
    wl.wait_for_event("vp:motion:5.0,-3.0").await;

    rd.call::<_, _, ()>(
        "NotifyPointerButton",
        &(s1.clone(), &empty, 0x110_i32, 1_u32),
    )
    .await
    .expect("NotifyPointerButton");
    wl.wait_for_event("vp:btn:272:true").await;

    rd.call::<_, _, ()>(
        "NotifyPointerAxisDiscrete",
        &(s1.clone(), &empty, 0_u32, 1_i32),
    )
    .await
    .expect("NotifyPointerAxisDiscrete");
    wl.wait_for_event("vp:discrete:1").await;

    rd.call::<_, _, ()>(
        "NotifyKeyboardKeysym",
        &(s1.clone(), &empty, 0x0061_i32, 1_u32),
    )
    .await
    .expect("NotifyKeyboardKeysym");
    wl.wait_for_event("vk:key:30:1").await;

    // ConnectToEIS with real reis sender client.
    let eis_fd: zbus::zvariant::OwnedFd = rd
        .call("ConnectToEIS", &(s1.clone(), "com.example.Remote", &empty))
        .await
        .expect("ConnectToEIS");
    let _eis_stream = exercise_reis_sender_fd(eis_fd, &wl).await;

    // Close s1 and verify virtual devices are torn down.
    let sp1 = session_proxy(&client_conn, &s1).await;
    sp1.call::<_, _, ()>("Close", &()).await.expect("Close s1");
    let deadline = Instant::now() + RPC_TIMEOUT;
    while wl
        .recorded
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .vp_destroyed
        == 0
    {
        assert!(
            Instant::now() < deadline,
            "virtual pointer not destroyed on Close"
        );
        sleep(Duration::from_millis(10)).await;
    }

    // 2. Combined RemoteDesktop + ScreenCast session with ONE unified modal + restore token rotation.
    *next_granted
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        DEVICE_TYPE_KEYBOARD | DEVICE_TYPE_POINTER | DEVICE_TYPE_TOUCHSCREEN;
    let s2 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/rd/s2").expect("s2");
    let (code, _): (u32, HashMap<String, OwnedValue>) = rd
        .call(
            "CreateSession",
            &(
                OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/rd/c2")
                    .expect("c2"),
                s2.clone(),
                "com.example.Combo",
                &empty,
            ),
        )
        .await
        .expect("CreateSession s2");
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);

    let mut comb_dev_opts = HashMap::new();
    comb_dev_opts.insert("types".to_owned(), OwnedValue::from(AVAILABLE_DEVICE_TYPES));
    comb_dev_opts.insert(
        "persist_mode".to_owned(),
        OwnedValue::from(PERSIST_MODE_PERSISTENT),
    );
    let (code, _): (u32, HashMap<String, OwnedValue>) = rd
        .call(
            "SelectDevices",
            &(
                OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/rd/d2")
                    .expect("d2"),
                s2.clone(),
                "com.example.Combo",
                &comb_dev_opts,
            ),
        )
        .await
        .expect("SelectDevices s2");
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);

    let mut src_opts = HashMap::new();
    src_opts.insert("types".to_owned(), OwnedValue::from(SOURCE_TYPE_MONITOR));
    src_opts.insert("cursor_mode".to_owned(), OwnedValue::from(2_u32));
    let (code, _): (u32, HashMap<String, OwnedValue>) = sc
        .call(
            "SelectSources",
            &(
                OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/rd/sc2")
                    .expect("sc2"),
                s2.clone(),
                "com.example.Combo",
                &src_opts,
            ),
        )
        .await
        .expect("ScreenCast.SelectSources on shared session");
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);

    let (code, s2_res): (u32, HashMap<String, OwnedValue>) = rd
        .call(
            "Start",
            &(
                OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/rd/st2")
                    .expect("st2"),
                s2.clone(),
                "com.example.Combo",
                "",
                &empty,
            ),
        )
        .await
        .expect("Start s2");
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);
    assert_eq!(picker_calls.load(Ordering::SeqCst), 2);
    assert!(last_has_sc.load(Ordering::SeqCst));
    let streams: Vec<(u32, HashMap<String, OwnedValue>)> = s2_res
        .get("streams")
        .expect("streams present on combined session")
        .clone()
        .try_into()
        .expect("decode streams");
    assert_eq!(streams.len(), 1);
    let node_id = streams[0].0;
    let token1: String = s2_res
        .get("restore_token")
        .expect("restore_token")
        .clone()
        .try_into()
        .expect("token string");

    // Stream-relative absolute pointer motion & touch emulation on combined session.
    rd.call::<_, _, ()>(
        "NotifyPointerMotionAbsolute",
        &(s2.clone(), &empty, node_id, 100.0_f64, 50.0_f64),
    )
    .await
    .expect("NotifyPointerMotionAbsolute");
    wl.wait_for_event("vp:abs:100,50/2560,1440").await;

    rd.call::<_, _, ()>(
        "NotifyTouchDown",
        &(s2.clone(), &empty, node_id, 0_u32, 200.0_f64, 300.0_f64),
    )
    .await
    .expect("NotifyTouchDown");
    wl.wait_for_event("vp:abs:200,300/2560,1440").await;
    rd.call::<_, _, ()>("NotifyTouchUp", &(s2.clone(), &empty, 0_u32))
        .await
        .expect("NotifyTouchUp");
    wl.wait_for_event("vp:btn:272:false").await;

    // 3. Simulate ext-session-lock and verify active RemoteDesktop session aborts and closes.
    let sp2 = session_proxy(&client_conn, &s2).await;
    let mut closed_stream = sp2
        .receive_signal("Closed")
        .await
        .expect("subscribe Closed");
    wl.trigger_lock();
    let _ = timeout(RPC_TIMEOUT, closed_stream.next())
        .await
        .expect("Session.Closed on ext-session-lock")
        .expect("Closed signal");
    assert_eq!(media.stopped_count.load(Ordering::SeqCst), 1);

    // 4. Redeem restore_token in s3: skips picker entirely and rotates token.
    let s3 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/rd/s3").expect("s3");
    let (code, _): (u32, HashMap<String, OwnedValue>) = rd
        .call(
            "CreateSession",
            &(
                OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/rd/c3")
                    .expect("c3"),
                s3.clone(),
                "com.example.Combo",
                &empty,
            ),
        )
        .await
        .expect("CreateSession s3");
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);

    let mut restore_dev_opts = comb_dev_opts;
    restore_dev_opts.insert(
        "restore_token".to_owned(),
        OwnedValue::from(Str::from(token1.clone())),
    );
    let (code, _): (u32, HashMap<String, OwnedValue>) = rd
        .call(
            "SelectDevices",
            &(
                OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/rd/d3")
                    .expect("d3"),
                s3.clone(),
                "com.example.Combo",
                &restore_dev_opts,
            ),
        )
        .await
        .expect("SelectDevices s3");
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);
    let (code, _): (u32, HashMap<String, OwnedValue>) = sc
        .call(
            "SelectSources",
            &(
                OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/rd/sc3")
                    .expect("sc3"),
                s3.clone(),
                "com.example.Combo",
                &src_opts,
            ),
        )
        .await
        .expect("SelectSources s3");
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);

    let (code, s3_res): (u32, HashMap<String, OwnedValue>) = rd
        .call(
            "Start",
            &(
                OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/rd/st3")
                    .expect("st3"),
                s3.clone(),
                "com.example.Combo",
                "",
                &empty,
            ),
        )
        .await
        .expect("Start s3");
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);
    assert_eq!(
        picker_calls.load(Ordering::SeqCst),
        2,
        "restore token redemption must skip consent modal"
    );
    let token2: String = s3_res
        .get("restore_token")
        .expect("rotated restore_token")
        .clone()
        .try_into()
        .expect("token2 string");
    assert_ne!(token1, token2, "restore token must rotate on redemption");

    let sp3 = session_proxy(&client_conn, &s3).await;
    sp3.call::<_, _, ()>("Close", &()).await.expect("Close s3");
    wayland.shutdown();
}
