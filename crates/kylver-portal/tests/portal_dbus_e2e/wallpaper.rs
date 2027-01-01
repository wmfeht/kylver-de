// SPDX-License-Identifier: MIT

use std::{
    os::unix::{fs::PermissionsExt, net::UnixListener},
    sync::atomic::{AtomicBool, Ordering},
};

use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use kylver_portal::{
    PORTAL_WALLPAPER_INTERFACE, PortalWaylandClient, WallpaperBackend,
    request::PORTAL_RESPONSE_OTHER,
    screenshot::path_to_file_uri,
    wallpaper::{WALLPAPER_VERSION, WallpaperTarget},
};
use kylver_protocol::wayland::server::{
    kylver_portal_bridge_manager_v1::{
        self, KylverPortalBridgeManagerV1, WallpaperTarget as WireTarget,
    },
    kylver_portal_inhibit_v1::{self, KylverPortalInhibitV1},
    kylver_portal_session_monitor_v1::{self, KylverPortalSessionMonitorV1},
    kylver_portal_wallpaper_request_v1::{self, ErrorCode, KylverPortalWallpaperRequestV1},
};
use wayland_server::{
    Client, DataInit, Dispatch, Display, DisplayHandle, GlobalDispatch, New, WEnum,
    backend::{ClientData, ClientId, DisconnectReason},
};

use super::*;

#[derive(Default)]
struct MockClientData;

impl ClientData for MockClientData {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedWallpaper {
    app_id: String,
    path: String,
    target: u32,
}

#[derive(Default)]
struct MockWallpaperBridgeState {
    calls: Vec<RecordedWallpaper>,
    reject_next: Option<(ErrorCode, String)>,
    destroyed_requests: usize,
}

struct MockWallpaperBridgeServer {
    calls: Arc<Mutex<Vec<RecordedWallpaper>>>,
    reject_next: Arc<Mutex<Option<(ErrorCode, String)>>>,
    destroyed_requests: Arc<AtomicUsize>,
    stop_flag: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl GlobalDispatch<KylverPortalBridgeManagerV1, ()> for MockWallpaperBridgeState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<KylverPortalBridgeManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let _ = data_init.init(resource, ());
    }
}

impl Dispatch<KylverPortalBridgeManagerV1, ()> for MockWallpaperBridgeState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &KylverPortalBridgeManagerV1,
        request: kylver_portal_bridge_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            kylver_portal_bridge_manager_v1::Request::CreateInhibitHandle { id, .. } => {
                let _ = data_init.init(id, ());
            }
            kylver_portal_bridge_manager_v1::Request::CreateSessionMonitor { id } => {
                let _ = data_init.init(id, ());
            }
            kylver_portal_bridge_manager_v1::Request::SetWallpaper {
                id,
                app_id,
                path,
                target,
            } => {
                let req = data_init.init(id, ());
                let target_u32 = match target {
                    WEnum::Value(WireTarget::Background) => 1,
                    WEnum::Value(WireTarget::Lockscreen) => 2,
                    WEnum::Value(WireTarget::Both) => 3,
                    WEnum::Value(_) => 0,
                    WEnum::Unknown(raw) => raw,
                };
                state.calls.push(RecordedWallpaper {
                    app_id,
                    path,
                    target: target_u32,
                });
                if let Some((code, msg)) = state.reject_next.take() {
                    req.failed(code, msg);
                } else {
                    req.done();
                }
            }
            kylver_portal_bridge_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<KylverPortalInhibitV1, ()> for MockWallpaperBridgeState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &KylverPortalInhibitV1,
        _request: kylver_portal_inhibit_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<KylverPortalSessionMonitorV1, ()> for MockWallpaperBridgeState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &KylverPortalSessionMonitorV1,
        _request: kylver_portal_session_monitor_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<KylverPortalWallpaperRequestV1, ()> for MockWallpaperBridgeState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &KylverPortalWallpaperRequestV1,
        request: kylver_portal_wallpaper_request_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(
            request,
            kylver_portal_wallpaper_request_v1::Request::Destroy
        ) {
            state.destroyed_requests += 1;
        }
    }
}

impl MockWallpaperBridgeServer {
    fn spawn(sock_path: &Path, version: u32) -> Self {
        let _ = fs::remove_file(sock_path);
        let listener = UnixListener::bind(sock_path).expect("bind mock Wayland socket");
        listener.set_nonblocking(true).expect("nonblocking");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let reject_next = Arc::new(Mutex::new(None));
        let destroyed_requests = Arc::new(AtomicUsize::new(0));
        let stop_flag = Arc::new(AtomicBool::new(false));

        let calls_bg = Arc::clone(&calls);
        let reject_bg = Arc::clone(&reject_next);
        let destroyed_bg = Arc::clone(&destroyed_requests);
        let stop_bg = Arc::clone(&stop_flag);
        let thread = std::thread::spawn(move || {
            let mut display: Display<MockWallpaperBridgeState> = Display::new().expect("display");
            let mut dh = display.handle();
            let _ = dh.create_global::<MockWallpaperBridgeState, KylverPortalBridgeManagerV1, ()>(
                version,
                (),
            );
            let mut state = MockWallpaperBridgeState::default();
            while !stop_bg.load(Ordering::Acquire) {
                if let Ok((stream, _)) = listener.accept() {
                    let _ = dh.insert_client(stream, Arc::new(MockClientData));
                }
                if let Some(rej) = reject_bg
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
                {
                    state.reject_next = Some(rej);
                }
                let _ = display.dispatch_clients(&mut state);
                let _ = display.flush_clients();
                *calls_bg
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = state.calls.clone();
                destroyed_bg.store(state.destroyed_requests, Ordering::Release);
                std::thread::sleep(Duration::from_millis(5));
            }
        });

        Self {
            calls,
            reject_next,
            destroyed_requests,
            stop_flag,
            thread: Some(thread),
        }
    }

    fn calls(&self) -> Vec<RecordedWallpaper> {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn reject_next(&self, code: ErrorCode, msg: &str) {
        *self
            .reject_next
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((code, msg.to_owned()));
    }
}

impl Drop for MockWallpaperBridgeServer {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

struct IncomingPreviewCall {
    request_id: String,
    app_id: String,
    target: String,
    options: serde_json::Value,
    reply_tx: oneshot::Sender<bool>,
}

struct TestWallpaperPreviewInterface {
    incoming_tx: mpsc::UnboundedSender<IncomingPreviewCall>,
    cancelled_tx: mpsc::UnboundedSender<String>,
    pending_cancel: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
}

#[zbus::interface(name = "org.kylver.Shell.PortalPicker")]
impl TestWallpaperPreviewInterface {
    #[zbus(name = "PreviewWallpaper")]
    async fn preview_wallpaper(
        &self,
        request_id: String,
        app_id: String,
        target: String,
        options_json: String,
    ) -> zbus::fdo::Result<bool> {
        let options: serde_json::Value = serde_json::from_str(&options_json)
            .map_err(|e| zbus::fdo::Error::InvalidArgs(e.to_string()))?;
        let (cancel_tx, cancel_rx) = oneshot::channel();
        self.pending_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(request_id.clone(), cancel_tx);
        let (reply_tx, reply_rx) = oneshot::channel();
        let _ = self.incoming_tx.send(IncomingPreviewCall {
            request_id: request_id.clone(),
            app_id,
            target,
            options,
            reply_tx,
        });
        let accepted = tokio::select! {
            res = reply_rx => res.unwrap_or(false),
            _ = cancel_rx => false,
        };
        self.pending_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&request_id);
        Ok(accepted)
    }

    #[zbus(name = "CancelPick")]
    async fn cancel_pick(&self, request_id: String) -> zbus::fdo::Result<()> {
        let _ = self.cancelled_tx.send(request_id.clone());
        if let Some(tx) = self
            .pending_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&request_id)
        {
            let _ = tx.send(());
        }
        Ok(())
    }
}

fn save_png(path: &Path, w: u32, h: u32) {
    let img = RgbaImage::from_pixel(w, h, Rgba([0x44, 0xaa, 0x66, 0xff]));
    let mut f = fs::File::create(path).expect("create png");
    DynamicImage::ImageRgba8(img)
        .write_to(&mut f, ImageFormat::Png)
        .expect("write png");
}

async fn wait_for_bridge_v2(client: &PortalWaylandClient) {
    let deadline = Instant::now() + RPC_TIMEOUT;
    while !client.has_bridge_manager() || client.bridge_manager_version() < 2 {
        assert!(Instant::now() < deadline, "timed out waiting for bridge v2");
        sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_for_bridge_v1(client: &PortalWaylandClient) {
    let deadline = Instant::now() + RPC_TIMEOUT;
    while !client.has_bridge_manager() {
        assert!(Instant::now() < deadline, "timed out waiting for bridge v1");
        sleep(Duration::from_millis(20)).await;
    }
}

fn make_opts(set_on: Option<&str>, show_preview: bool) -> HashMap<String, OwnedValue> {
    let mut opts = HashMap::new();
    if let Some(target) = set_on {
        opts.insert("set-on".to_owned(), OwnedValue::from(Str::from(target)));
    }
    opts.insert("show-preview".to_owned(), OwnedValue::from(show_preview));
    opts
}

fn spawn_set_wallpaper(
    proxy: Proxy<'static>,
    handle: OwnedObjectPath,
    app_id: &'static str,
    uri: String,
    opts: HashMap<String, OwnedValue>,
) -> tokio::task::JoinHandle<Result<zbus::Result<u32>, tokio::time::error::Elapsed>> {
    tokio::spawn(async move {
        timeout(
            RPC_TIMEOUT,
            proxy.call("SetWallpaperURI", &(handle, app_id, "", uri, opts)),
        )
        .await
    })
}

pub(super) async fn run(tmp: &IsolatedTempDir, bus: &PrivateDbusDaemon) {
    let wp_path = tmp.root.join("sample.png");
    save_png(&wp_path, 64, 48);
    let wp_uri = path_to_file_uri(&wp_path).expect("uri");
    let wp_canon = fs::canonicalize(&wp_path)
        .expect("canon")
        .to_string_lossy()
        .into_owned();

    let sock_path = tmp.runtime_dir.join("wayland-wallpaper-test.sock");
    let bridge_server = MockWallpaperBridgeServer::spawn(&sock_path, 2);
    let wayland = Arc::new(PortalWaylandClient::connect_socket(sock_path).expect("wl client"));
    wait_for_bridge_v2(&wayland).await;

    let picker_conn = bus.connect().await;
    let (preview_tx, mut preview_rx) = mpsc::unbounded_channel();
    let (cancel_tx, mut cancel_rx) = mpsc::unbounded_channel();
    picker_conn
        .object_server()
        .at(
            PORTAL_PICKER_OBJECT_PATH,
            TestWallpaperPreviewInterface {
                incoming_tx: preview_tx,
                cancelled_tx: cancel_tx,
                pending_cancel: Arc::new(Mutex::new(HashMap::new())),
            },
        )
        .await
        .expect("export mock preview picker");
    claim_name(&picker_conn, PORTAL_PICKER_BUS_NAME).await;

    let portal_conn = bus.connect().await;
    let requests = RequestRegistry::new();
    let backend = WallpaperBackend::live(portal_conn.clone(), requests, Arc::clone(&wayland))
        .with_preview_root(tmp.runtime_dir.join("wp-previews"));
    backend
        .register(&portal_conn)
        .await
        .expect("register Wallpaper portal");
    claim_name(&portal_conn, PORTAL_BUS_NAME).await;

    let client_conn = bus.connect().await;
    let proxy = build_proxy(
        &client_conn,
        PORTAL_BUS_NAME,
        PORTAL_OBJECT_PATH,
        PORTAL_WALLPAPER_INTERFACE,
    )
    .await;
    let version: u32 = proxy.get_property("version").await.expect("version");
    assert_eq!(version, WALLPAPER_VERSION);

    let bad_uri_h =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/wp/bad1").expect("bad1");
    let code: u32 = timeout(
        RPC_TIMEOUT,
        proxy.call(
            "SetWallpaperURI",
            &(
                bad_uri_h,
                "org.example.App",
                "",
                "https://evil/a.png",
                make_opts(None, false),
            ),
        ),
    )
    .await
    .expect("bad uri timeout")
    .expect("bad uri rpc");
    assert_eq!(code, PORTAL_RESPONSE_OTHER);

    let fake_path = tmp.root.join("fake.png");
    fs::write(&fake_path, b"plain text").expect("fake");
    let fake_h =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/wp/bad2").expect("bad2");
    let code: u32 = timeout(
        RPC_TIMEOUT,
        proxy.call(
            "SetWallpaperURI",
            &(
                fake_h,
                "org.example.App",
                "",
                path_to_file_uri(&fake_path).expect("fake uri"),
                make_opts(None, false),
            ),
        ),
    )
    .await
    .expect("fake timeout")
    .expect("fake rpc");
    assert_eq!(code, PORTAL_RESPONSE_OTHER);
    assert!(bridge_server.calls().is_empty());

    let direct_h = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/wp/direct")
        .expect("direct");
    let code: u32 = timeout(
        RPC_TIMEOUT,
        proxy.call(
            "SetWallpaperURI",
            &(
                direct_h,
                "org.example.Browser",
                "",
                wp_uri.clone(),
                make_opts(Some("background"), false),
            ),
        ),
    )
    .await
    .expect("direct timeout")
    .expect("direct rpc");
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);
    let bridge_calls = bridge_server.calls();
    assert_eq!(bridge_calls.len(), 1);
    assert_eq!(bridge_calls[0].app_id, "org.example.Browser");
    assert_eq!(
        bridge_calls[0].target,
        WallpaperTarget::Background.as_wire()
    );
    let pinned_path = Path::new(&bridge_calls[0].path);
    assert_ne!(pinned_path, Path::new(&wp_canon));
    assert_eq!(
        fs::metadata(pinned_path)
            .expect("pinned meta")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        fs::read(pinned_path).expect("read pinned"),
        fs::read(&wp_canon).expect("read orig")
    );

    let cancel_h = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/wp/cancel")
        .expect("cancel");
    let call_task = spawn_set_wallpaper(
        proxy.clone(),
        cancel_h,
        "org.example.Viewer",
        wp_uri.clone(),
        make_opts(Some("lockscreen"), true),
    );
    let incoming = timeout(RPC_TIMEOUT, preview_rx.recv())
        .await
        .expect("preview recv timeout")
        .expect("preview call");
    assert_eq!(incoming.app_id, "org.example.Viewer");
    assert_eq!(incoming.target, "lockscreen");
    let preview_path = incoming.options["preview_path"]
        .as_str()
        .expect("preview_path");
    let preview_mode = fs::metadata(preview_path)
        .expect("preview meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(preview_mode, 0o600);
    let _ = incoming.reply_tx.send(false);
    let code = call_task
        .await
        .expect("join")
        .expect("timeout")
        .expect("rpc");
    assert_eq!(code, PORTAL_RESPONSE_CANCELLED);
    assert!(!Path::new(preview_path).exists());
    assert_eq!(bridge_server.calls().len(), 1);

    let approve_h = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/wp/approve")
        .expect("approve");
    let call_task = spawn_set_wallpaper(
        proxy.clone(),
        approve_h,
        "org.example.Viewer",
        wp_uri.clone(),
        make_opts(Some("lockscreen"), true),
    );
    let incoming = timeout(RPC_TIMEOUT, preview_rx.recv())
        .await
        .expect("approve recv timeout")
        .expect("approve call");
    let _ = incoming.reply_tx.send(true);
    let code = call_task
        .await
        .expect("join")
        .expect("timeout")
        .expect("rpc");
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);
    assert_eq!(bridge_server.calls().len(), 2);
    assert_eq!(
        bridge_server.calls()[1].target,
        WallpaperTarget::Lockscreen.as_wire()
    );

    let close_h = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/wp/close")
        .expect("close");
    let close_h_for_req = close_h.clone();
    let call_task = spawn_set_wallpaper(
        proxy.clone(),
        close_h,
        "org.example.Viewer",
        wp_uri.clone(),
        make_opts(Some("both"), true),
    );
    let incoming = timeout(RPC_TIMEOUT, preview_rx.recv())
        .await
        .expect("close preview timeout")
        .expect("close preview");
    let req_obj = request_proxy(&client_conn, close_h_for_req)
        .await
        .expect("request proxy");
    let _: () = timeout(RPC_TIMEOUT, req_obj.call("Close", &()))
        .await
        .expect("Request.Close timeout")
        .expect("Request.Close rpc");
    let cancelled_id = timeout(RPC_TIMEOUT, cancel_rx.recv())
        .await
        .expect("CancelPick timeout")
        .expect("CancelPick id");
    assert_eq!(cancelled_id, incoming.request_id);
    let code = call_task
        .await
        .expect("join")
        .expect("timeout")
        .expect("rpc");
    assert_eq!(code, PORTAL_RESPONSE_CANCELLED);

    bridge_server.reject_next(ErrorCode::UnsupportedFormat, "rejected by compositor");
    let rej_h = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/wp/reject")
        .expect("rej");
    let code: u32 = timeout(
        RPC_TIMEOUT,
        proxy.call(
            "SetWallpaperURI",
            &(
                rej_h,
                "org.example.App",
                "",
                wp_uri.clone(),
                make_opts(None, false),
            ),
        ),
    )
    .await
    .expect("reject timeout")
    .expect("reject rpc");
    assert_eq!(code, PORTAL_RESPONSE_OTHER);
    assert!(wayland.is_connected());

    let ok_after_rej =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/wp/after_rej")
            .expect("after_rej");
    let code: u32 = timeout(
        RPC_TIMEOUT,
        proxy.call(
            "SetWallpaperURI",
            &(
                ok_after_rej,
                "org.example.App",
                "",
                wp_uri.clone(),
                make_opts(Some("both"), false),
            ),
        ),
    )
    .await
    .expect("after reject timeout")
    .expect("after reject rpc");
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);
    assert!(bridge_server.destroyed_requests.load(Ordering::Acquire) >= 1);

    drop(bridge_server);
    let v1_sock = tmp.runtime_dir.join("wayland-wallpaper-v1.sock");
    let _v1_server = MockWallpaperBridgeServer::spawn(&v1_sock, 1);
    let v1_client = Arc::new(PortalWaylandClient::connect_socket(v1_sock).expect("v1 client"));
    wait_for_bridge_v1(&v1_client).await;
    let v1_backend = WallpaperBackend::live(portal_conn, RequestRegistry::new(), v1_client);
    let v1_h =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/wp/v1").expect("v1");
    let code = v1_backend
        .set_wallpaper_uri(
            kylver_portal::request::PortalCallContext::local(),
            v1_h,
            "org.example.App".to_owned(),
            String::new(),
            wp_uri,
            make_opts(None, false),
        )
        .await;
    assert_eq!(code, PORTAL_RESPONSE_OTHER);

    wayland.shutdown();
}
