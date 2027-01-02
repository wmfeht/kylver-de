// SPDX-License-Identifier: MIT

use std::{
    net::Shutdown,
    os::unix::net::{UnixListener, UnixStream},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use kylver_protocol::wayland::{
    client::kylver_portal_wallpaper_request_v1::ErrorCode as ClientErrorCode,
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
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch as SrvDispatch, Display, DisplayHandle, GlobalDispatch, New,
    Resource, WEnum as SrvWEnum,
    backend::{ClientData, ClientId, DisconnectReason, GlobalId},
};
pub const fn _check_error_code_variants(code: ClientErrorCode) -> u32 {
    code as u32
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
