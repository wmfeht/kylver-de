// SPDX-License-Identifier: MIT

use std::{
    collections::BTreeSet,
    net::Shutdown,
    os::unix::net::{UnixListener, UnixStream},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use kylver_compositor::state::{ClientState, KylverState};
use kylver_core::Size;
use kylver_protocol::wayland::{
    client::{
        kylver_portal_bridge_manager_v1::KylverPortalBridgeManagerV1,
        kylver_portal_inhibit_v1::KylverPortalInhibitV1,
        kylver_portal_session_monitor_v1::KylverPortalSessionMonitorV1,
        kylver_portal_wallpaper_request_v1::{
            self, ErrorCode as ClientErrorCode, KylverPortalWallpaperRequestV1,
        },
    },
    server::{
        kylver_portal_bridge_manager_v1::{
            self as srv_mgr, KylverPortalBridgeManagerV1 as SrvBridgeManager,
            WallpaperTarget as SrvWallpaperTarget,
        },
        kylver_portal_inhibit_v1::{self as srv_inhibit, KylverPortalInhibitV1 as SrvInhibit},
        kylver_portal_session_monitor_v1::{
            self as srv_mon, KylverPortalSessionMonitorV1 as SrvMonitor,
        },
        kylver_portal_wallpaper_request_v1::{
            self as srv_wp, ErrorCode as SrvErrorCode,
            KylverPortalWallpaperRequestV1 as SrvWallpaperReq,
        },
    },
};
use kylver_tokens::ThemeStore;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch as SrvDispatch, Display, DisplayHandle, GlobalDispatch, New,
    Resource, WEnum as SrvWEnum,
    backend::{ClientData, ClientId, DisconnectReason, GlobalId},
};
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop,
    protocol::{wl_compositor::WlCompositor, wl_registry},
};
use wayland_protocols::wp::security_context::v1::client::{
    wp_security_context_manager_v1::WpSecurityContextManagerV1,
    wp_security_context_v1::WpSecurityContextV1,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WallpaperReply {
    Done,
    Failed(u32, String),
}

#[derive(Default)]
pub struct BridgeClientState {
    pub globals: BTreeSet<String>,
    pub manager: Option<KylverPortalBridgeManagerV1>,
    pub compositor: Option<WlCompositor>,
    pub sec_ctx_mgr: Option<WpSecurityContextManagerV1>,
    pub wallpaper_replies: Vec<(u64, WallpaperReply)>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for BridgeClientState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.globals.insert(interface.clone());
            match interface.as_str() {
                "kylver_portal_bridge_manager_v1" if state.manager.is_none() => {
                    state.manager = Some(registry.bind(name, version.min(2), qh, ()));
                }
                "wl_compositor" if state.compositor.is_none() => {
                    state.compositor = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "wp_security_context_manager_v1" if state.sec_ctx_mgr.is_none() => {
                    state.sec_ctx_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<KylverPortalWallpaperRequestV1, u64> for BridgeClientState {
    fn event(
        state: &mut Self,
        _proxy: &KylverPortalWallpaperRequestV1,
        event: kylver_portal_wallpaper_request_v1::Event,
        tag: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            kylver_portal_wallpaper_request_v1::Event::Done => {
                state.wallpaper_replies.push((*tag, WallpaperReply::Done));
            }
            kylver_portal_wallpaper_request_v1::Event::Failed { code, message } => {
                let raw = match code {
                    WEnum::Value(val) => val as u32,
                    WEnum::Unknown(raw) => raw,
                };
                state
                    .wallpaper_replies
                    .push((*tag, WallpaperReply::Failed(raw, message)));
            }
            _ => {}
        }
    }
}

pub const fn _check_error_code_variants(code: ClientErrorCode) -> u32 {
    code as u32
}

delegate_noop!(BridgeClientState: ignore KylverPortalBridgeManagerV1);
delegate_noop!(BridgeClientState: ignore KylverPortalInhibitV1);
delegate_noop!(BridgeClientState: ignore KylverPortalSessionMonitorV1);
delegate_noop!(BridgeClientState: ignore WlCompositor);
delegate_noop!(BridgeClientState: ignore WpSecurityContextManagerV1);
delegate_noop!(BridgeClientState: ignore WpSecurityContextV1);

#[derive(Default)]
pub struct RegistryOnlyClient {
    pub globals: BTreeSet<String>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for RegistryOnlyClient {
    fn event(
        state: &mut Self,
        _registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global { interface, .. } = event {
            state.globals.insert(interface);
        }
    }
}

pub struct BridgePeer {
    pub conn: Connection,
    pub queue: EventQueue<BridgeClientState>,
    pub qh: QueueHandle<BridgeClientState>,
    pub state: BridgeClientState,
    _registry: wl_registry::WlRegistry,
}

impl BridgePeer {
    pub fn connect(server: &mut CompositorServer) -> Result<Self, String> {
        let conn =
            crate::wayland_util::connect_pair(&mut server.display, ClientState::trusted_portal())?;
        let mut queue: EventQueue<BridgeClientState> = conn.new_event_queue();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut state = BridgeClientState::default();
        let _ = conn.flush();
        for _ in 0..6 {
            server.pump_once()?;
            let _ = queue.dispatch_pending(&mut state);
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = queue.dispatch_pending(&mut state);
        }
        Ok(Self {
            conn,
            queue,
            qh,
            state,
            _registry: registry,
        })
    }

    pub fn pump(&mut self, server: &mut CompositorServer) -> Result<(), String> {
        for _ in 0..4 {
            let _ = self.conn.flush();
            server.pump_once()?;
            let _ = self.queue.dispatch_pending(&mut self.state);
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.queue.dispatch_pending(&mut self.state);
        }
        Ok(())
    }

    pub fn manager(&self) -> Result<KylverPortalBridgeManagerV1, String> {
        self.state
            .manager
            .clone()
            .ok_or_else(|| "kylver_portal_bridge_manager_v1 not advertised".to_owned())
    }
}

pub struct CompositorServer {
    pub display: Display<KylverState>,
    pub state: KylverState,
    pub _tmp: TempDir,
    listener: UnixListener,
    pub socket_path: std::path::PathBuf,
}

impl CompositorServer {
    pub fn start(socket_path: std::path::PathBuf, label: &str) -> Result<Self, String> {
        let store = ThemeStore::load_from_paths_full(None, None, Vec::new(), None, Vec::new());
        Self::start_with_theme_store(socket_path, label, store)
    }

    pub fn start_with_theme_store(
        socket_path: std::path::PathBuf,
        label: &str,
        store: ThemeStore,
    ) -> Result<Self, String> {
        let _ = std::fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path)
            .map_err(|e| format!("bind {} failed: {e}", socket_path.display()))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("set_nonblocking failed: {e}"))?;
        let tmp = TempDir::new().map_err(|e| format!("tempdir failed: {e}"))?;
        let display: Display<KylverState> =
            Display::new().map_err(|e| format!("Display::new failed: {e}"))?;
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            label.to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
            store,
        )
        .map_err(|e| format!("KylverState::new_with_theme_store failed: {e}"))?;
        state.headless_mode = true;
        Ok(Self {
            display,
            state,
            _tmp: tmp,
            listener,
            socket_path,
        })
    }

    pub fn pump_once(&mut self) -> Result<(), String> {
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    self.display
                        .handle()
                        .insert_client(stream, Arc::new(ClientState::trusted_portal()))
                        .map_err(|e| format!("insert_client failed: {e}"))?;
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(err) => return Err(format!("accept failed: {err}")),
            }
        }
        self.display
            .dispatch_clients(&mut self.state)
            .map_err(|e| format!("dispatch_clients failed: {e}"))?;
        let _ = self.state.poll_portal_wallpaper_requests();
        self.display
            .flush_clients()
            .map_err(|e| format!("flush_clients failed: {e}"))?;
        Ok(())
    }

    pub fn pump_until(
        &mut self,
        timeout: Duration,
        mut pred: impl FnMut(&Self) -> bool,
    ) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        loop {
            self.pump_once()?;
            if pred(self) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("timed out pumping compositor server".to_owned());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    pub fn pump_ms(&mut self, dur: Duration) -> Result<(), String> {
        let deadline = Instant::now() + dur;
        while Instant::now() < deadline {
            self.pump_once()?;
            std::thread::sleep(Duration::from_millis(2));
        }
        self.pump_once()
    }
}

impl Drop for CompositorServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlledBehavior {
    Done,
    Failed(u32, String),
    Hold,
    DisconnectClient,
    RemoveGlobal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedWallpaperCall {
    pub app_id: String,
    pub path: String,
    pub target: u32,
}

#[derive(Default)]
struct ControlledClientData;

impl ClientData for ControlledClientData {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

struct ControlledState {
    behavior: ControlledBehavior,
    manager_global: Option<GlobalId>,
    held: Vec<SrvWallpaperReq>,
    inhibit_count: usize,
    wallpaper_calls: Vec<RecordedWallpaperCall>,
    destroyed_requests: usize,
    client_streams: Vec<UnixStream>,
    drop_client: bool,
    remove_global: bool,
    shared_calls: Arc<Mutex<Vec<RecordedWallpaperCall>>>,
    shared_inhibits: Arc<AtomicUsize>,
    shared_destroyed: Arc<AtomicUsize>,
    shared_held_count: Arc<AtomicUsize>,
    shared_protocol_errors: Arc<AtomicUsize>,
}

impl GlobalDispatch<SrvBridgeManager, ()> for ControlledState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<SrvBridgeManager>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let _ = data_init.init(resource, ());
    }
}

impl SrvDispatch<SrvBridgeManager, ()> for ControlledState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &SrvBridgeManager,
        request: srv_mgr::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let _ = client;
        match request {
            srv_mgr::Request::CreateInhibitHandle { id, .. } => {
                let _ = data_init.init(id, ());
                state.inhibit_count += 1;
                state
                    .shared_inhibits
                    .store(state.inhibit_count, Ordering::Release);
            }
            srv_mgr::Request::CreateSessionMonitor { id } => {
                let _ = data_init.init(id, ());
            }
            srv_mgr::Request::SetWallpaper {
                id,
                app_id,
                path,
                target,
            } => {
                let req = data_init.init(id, ());
                let target_u32 = match target {
                    SrvWEnum::Value(SrvWallpaperTarget::Background) => 1,
                    SrvWEnum::Value(SrvWallpaperTarget::Lockscreen) => 2,
                    SrvWEnum::Value(SrvWallpaperTarget::Both) => 3,
                    SrvWEnum::Value(_) => 0,
                    SrvWEnum::Unknown(raw) => raw,
                };
                state.wallpaper_calls.push(RecordedWallpaperCall {
                    app_id,
                    path,
                    target: target_u32,
                });
                *state
                    .shared_calls
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    state.wallpaper_calls.clone();
                match state.behavior.clone() {
                    ControlledBehavior::Done => req.done(),
                    ControlledBehavior::Failed(code, msg) => {
                        let err_code = match code {
                            0 => SrvErrorCode::InvalidTarget,
                            1 => SrvErrorCode::InvalidPath,
                            2 => SrvErrorCode::UnsupportedFormat,
                            3 => SrvErrorCode::FileTooLarge,
                            4 => SrvErrorCode::ApplyFailed,
                            _ => SrvErrorCode::LimitExceeded,
                        };
                        req.failed(err_code, msg);
                    }
                    ControlledBehavior::Hold => {
                        state.held.push(req);
                        state
                            .shared_held_count
                            .store(state.held.len(), Ordering::Release);
                    }
                    ControlledBehavior::DisconnectClient => {
                        state.held.push(req);
                        state
                            .shared_held_count
                            .store(state.held.len(), Ordering::Release);
                        state.drop_client = true;
                    }
                    ControlledBehavior::RemoveGlobal => {
                        state.held.push(req);
                        state
                            .shared_held_count
                            .store(state.held.len(), Ordering::Release);
                        state.remove_global = true;
                    }
                }
            }
            srv_mgr::Request::Destroy => {}
            _ => {}
        }
    }
}

impl SrvDispatch<SrvInhibit, ()> for ControlledState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &SrvInhibit,
        request: srv_inhibit::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, srv_inhibit::Request::Destroy) {
            state.inhibit_count = state.inhibit_count.saturating_sub(1);
            state
                .shared_inhibits
                .store(state.inhibit_count, Ordering::Release);
        }
    }

    fn destroyed(state: &mut Self, _client_id: ClientId, _resource: &SrvInhibit, _data: &()) {
        state.inhibit_count = state.inhibit_count.saturating_sub(1);
        state
            .shared_inhibits
            .store(state.inhibit_count, Ordering::Release);
    }
}

impl SrvDispatch<SrvMonitor, ()> for ControlledState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &SrvMonitor,
        _request: srv_mon::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl SrvDispatch<SrvWallpaperReq, ()> for ControlledState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &SrvWallpaperReq,
        request: srv_wp::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, srv_wp::Request::Destroy) {
            state.destroyed_requests += 1;
            state
                .shared_destroyed
                .store(state.destroyed_requests, Ordering::Release);
        }
    }
}

enum ServerCmd {
    SetBehavior(ControlledBehavior),
    ResolveHeldDone,
    ResolveHeldFailed(u32, String),
}

pub struct ControlledBridgeServer {
    cmds: Arc<Mutex<Vec<ServerCmd>>>,
    calls: Arc<Mutex<Vec<RecordedWallpaperCall>>>,
    inhibits: Arc<AtomicUsize>,
    destroyed: Arc<AtomicUsize>,
    held_count: Arc<AtomicUsize>,
    protocol_errors: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl ControlledBridgeServer {
    pub fn spawn(
        sock_path: &Path,
        version: u32,
        initial: ControlledBehavior,
    ) -> Result<Self, String> {
        let _ = std::fs::remove_file(sock_path);
        let listener = UnixListener::bind(sock_path)
            .map_err(|e| format!("bind {}: {e}", sock_path.display()))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("set_nonblocking: {e}"))?;

        let cmds = Arc::new(Mutex::new(Vec::new()));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let inhibits = Arc::new(AtomicUsize::new(0));
        let destroyed = Arc::new(AtomicUsize::new(0));
        let held_count = Arc::new(AtomicUsize::new(0));
        let protocol_errors = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let cmds_bg = Arc::clone(&cmds);
        let calls_bg = Arc::clone(&calls);
        let inhibits_bg = Arc::clone(&inhibits);
        let destroyed_bg = Arc::clone(&destroyed);
        let held_bg = Arc::clone(&held_count);
        let proto_bg = Arc::clone(&protocol_errors);
        let stop_bg = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            let mut display: Display<ControlledState> = match Display::new() {
                Ok(d) => d,
                Err(_) => return,
            };
            let mut dh = display.handle();
            let global_id = dh.create_global::<ControlledState, SrvBridgeManager, ()>(version, ());
            let mut state = ControlledState {
                behavior: initial,
                manager_global: Some(global_id),
                held: Vec::new(),
                inhibit_count: 0,
                wallpaper_calls: Vec::new(),
                destroyed_requests: 0,
                client_streams: Vec::new(),
                drop_client: false,
                remove_global: false,
                shared_calls: calls_bg,
                shared_inhibits: inhibits_bg,
                shared_destroyed: destroyed_bg,
                shared_held_count: held_bg,
                shared_protocol_errors: proto_bg,
            };
            while !stop_bg.load(Ordering::Acquire) {
                while let Ok((stream, _)) = listener.accept() {
                    if let Ok(dup) = stream.try_clone() {
                        state.client_streams.push(dup);
                    }
                    let _ = dh.insert_client(stream, Arc::new(ControlledClientData));
                }
                let pending_cmds: Vec<ServerCmd> = {
                    let mut guard = cmds_bg
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    std::mem::take(&mut *guard)
                };
                for cmd in pending_cmds {
                    match cmd {
                        ServerCmd::SetBehavior(b) => state.behavior = b,
                        ServerCmd::ResolveHeldDone => {
                            for req in state.held.drain(..) {
                                if req.is_alive() {
                                    req.done();
                                }
                            }
                            state.shared_held_count.store(0, Ordering::Release);
                        }
                        ServerCmd::ResolveHeldFailed(code, msg) => {
                            let err_code = match code {
                                0 => SrvErrorCode::InvalidTarget,
                                1 => SrvErrorCode::InvalidPath,
                                2 => SrvErrorCode::UnsupportedFormat,
                                3 => SrvErrorCode::FileTooLarge,
                                4 => SrvErrorCode::ApplyFailed,
                                _ => SrvErrorCode::LimitExceeded,
                            };
                            for req in state.held.drain(..) {
                                if req.is_alive() {
                                    req.failed(err_code, msg.clone());
                                }
                            }
                            state.shared_held_count.store(0, Ordering::Release);
                        }
                    }
                }
                if display.dispatch_clients(&mut state).is_err() {
                    state.shared_protocol_errors.fetch_add(1, Ordering::AcqRel);
                }
                if state.remove_global {
                    state.remove_global = false;
                    if let Some(gid) = state.manager_global.take() {
                        dh.remove_global::<ControlledState>(gid);
                    }
                }
                if state.drop_client {
                    state.drop_client = false;
                    for stream in state.client_streams.drain(..) {
                        let _ = stream.shutdown(Shutdown::Both);
                    }
                }
                let _ = display.flush_clients();
                thread::sleep(Duration::from_millis(2));
            }
        });

        Ok(Self {
            cmds,
            calls,
            inhibits,
            destroyed,
            held_count,
            protocol_errors,
            stop,
            handle: Some(handle),
        })
    }

    pub fn set_behavior(&self, behavior: ControlledBehavior) {
        self.cmds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(ServerCmd::SetBehavior(behavior));
    }

    pub fn resolve_held_done(&self) {
        self.cmds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(ServerCmd::ResolveHeldDone);
    }

    pub fn resolve_held_failed(&self, code: u32, msg: &str) {
        self.cmds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(ServerCmd::ResolveHeldFailed(code, msg.to_owned()));
    }

    pub fn calls(&self) -> Vec<RecordedWallpaperCall> {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn inhibit_count(&self) -> usize {
        self.inhibits.load(Ordering::Acquire)
    }

    pub fn destroyed_count(&self) -> usize {
        self.destroyed.load(Ordering::Acquire)
    }

    pub fn held_count(&self) -> usize {
        self.held_count.load(Ordering::Acquire)
    }

    pub fn protocol_error_count(&self) -> usize {
        self.protocol_errors.load(Ordering::Acquire)
    }
}

impl Drop for ControlledBridgeServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}
