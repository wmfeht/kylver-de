// SPDX-License-Identifier: MIT

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use kylver_core::Action;
use kylver_portal::{
    PORTAL_BUS_NAME, PORTAL_OBJECT_PATH, PORTAL_REMOTE_DESKTOP_INTERFACE,
    PORTAL_SCREENCAST_INTERFACE, PortalWaylandClient, RemoteDesktopBackend, RequestRegistry,
    ScreenCastBackend, SessionRegistry,
    picker_client::{
        OfferedCandidate, PickerError, PickerFuture, PortalPickerTransport,
        RemoteDesktopPickerOptions, ThumbnailDirGuard, populate_thumbnails_with_budget_cancellable,
    },
    remote_desktop::{DEVICE_TYPE_KEYBOARD, DEVICE_TYPE_POINTER, REMOTE_DESKTOP_VERSION},
    request::{
        PORTAL_RESPONSE_CANCELLED, PORTAL_RESPONSE_OTHER, PORTAL_RESPONSE_SUCCESS,
        RequestCancelToken, SessionWatcherHandle,
    },
    restore_tokens::{RestoreTokenStore, current_unix_ms},
    screencast::{
        MediaFuture, ResolvedCaptureSource, ScreenCastError, ScreenCastMediaBackend,
        ScreenCastStreamInfo, StartedMediaStream,
    },
    wayland_capture::{
        CaptureCatalog, CapturedImage, CursorMode, OutputCatalogEntry, ToplevelCatalogEntry,
    },
};
use serde::{Deserialize, Serialize};
use smithay::input::keyboard::xkb;
use tear_host::Failure;
use tempfile::TempDir;
use wayland_client::protocol::{wl_output, wl_pointer};
use zbus::{
    Connection as DbusConnection, Proxy as DbusProxy,
    zvariant::{OwnedObjectPath, OwnedValue},
};

use kylver_tear_support::dbus::DbusDaemonGuard;
use kylver_tear_support::portal::{CompositorServer, SurfacePeer};

use super::{
    actions::{
        BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, DEVICE_KEYBOARD, DEVICE_POINTER, DEVICE_TOUCH,
        DIRECT_VP_COUNT, DeviceMask, EV_A, KeySlot, PORTAL_SESSION_COUNT, PersistChoice,
        PickerMode, PointerBtn, PortalApp, RemoteDesktopAction, SourceChoice,
    },
    clients::{DirectVkPeer, DirectVpPeer, EisSenderClient, connect_and_focus},
    probes::{
        probe_axis_validation, probe_button_cap_32, probe_dbus_wire_and_wrong_caller,
        probe_eis_rejects_receiver, probe_keysym_with_shift_held, probe_restore_token_compat,
        probe_security_context_gating, probe_translate_and_bounds_hardening,
        probe_virtual_input_and_restore_hardening,
    },
};

const SYNC_TIMEOUT: Duration = Duration::from_secs(5);
const SESSION_INTERFACE: &str = "org.freedesktop.impl.portal.Session";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalRemoteDesktopSnap {
    pub locked: bool,
    pub direct_vps: usize,
    pub direct_vk: bool,
    pub portal_sessions: usize,
    pub started_sessions: usize,
    pub active_eis: usize,
    pub compositor_vps: usize,
    pub has_error: bool,
}

#[derive(Default)]
struct ControlledPicker {
    mode: Mutex<PickerMode>,
}

impl ControlledPicker {
    fn set(&self, mode: PickerMode) {
        *self
            .mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = mode;
    }
}

impl PortalPickerTransport for ControlledPicker {
    fn pick_sources<'a>(
        &'a self,
        _request_id: &'a str,
        _app_id: &'a str,
        _options_json: &'a str,
        _candidates_json: &'a str,
    ) -> PickerFuture<'a, (bool, String, bool)> {
        Box::pin(async {
            Err(PickerError::Unavailable(
                "unexpected pick_sources".to_owned(),
            ))
        })
    }

    fn cancel_pick<'a>(&'a self, _request_id: &'a str) -> PickerFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn pick_remote_desktop<'a>(
        &'a self,
        _request_id: &'a str,
        _app_id: &'a str,
        options_json: &'a str,
        candidates_json: &'a str,
    ) -> PickerFuture<'a, (bool, String, u32, bool)> {
        let mode = *self
            .mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let opts: RemoteDesktopPickerOptions = serde_json::from_str(options_json).unwrap();
        let candidates: Vec<kylver_portal::picker_client::PortalCandidate> =
            serde_json::from_str(candidates_json).unwrap_or_default();
        let res = match mode {
            PickerMode::Cancel => Ok((false, "[]".to_owned(), 0, false)),
            PickerMode::Unavailable => {
                Err(PickerError::Unavailable("picker unavailable".to_owned()))
            }
            PickerMode::ApproveAll
            | PickerMode::NoPersist
            | PickerMode::NarrowPointer
            | PickerMode::NarrowKeyboard => {
                let mut granted = match mode {
                    PickerMode::NarrowPointer => opts.device_types & DEVICE_TYPE_POINTER,
                    PickerMode::NarrowKeyboard => opts.device_types & DEVICE_TYPE_KEYBOARD,
                    _ => opts.device_types,
                };
                if granted == 0 && !opts.has_screencast {
                    granted = opts.device_types;
                }
                let selected: Vec<String> = if opts.has_screencast {
                    candidates
                        .first()
                        .map(|c| vec![c.id.clone()])
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                let persist = mode != PickerMode::NoPersist && opts.allow_persist;
                Ok((
                    true,
                    serde_json::to_string(&selected).unwrap_or_else(|_| "[]".to_owned()),
                    granted,
                    persist,
                ))
            }
        };
        Box::pin(async move { res })
    }
}

struct StubMediaBackend {
    catalog: CaptureCatalog,
    next_node_id: AtomicU32,
    started_total: Arc<AtomicUsize>,
    stopped_total: Arc<AtomicUsize>,
}

impl StubMediaBackend {
    fn sample() -> Self {
        let mut catalog = CaptureCatalog::new();
        catalog.upsert_output(OutputCatalogEntry {
            global_id: 1,
            connector_name: "DP-1".to_owned(),
            description: "Primary".to_owned(),
            logical_x: 0,
            logical_y: 0,
            logical_width: 1280,
            logical_height: 720,
            mode_width: 1280,
            mode_height: 720,
            refresh_mhz: 60_000,
            scale: 1,
            transform: wl_output::Transform::Normal,
            wl_output: None,
        });
        catalog.upsert_output(OutputCatalogEntry {
            global_id: 2,
            connector_name: "HDMI-A-1".to_owned(),
            description: "Secondary".to_owned(),
            logical_x: 1280,
            logical_y: 0,
            logical_width: 1920,
            logical_height: 1080,
            mode_width: 1920,
            mode_height: 1080,
            refresh_mhz: 60_000,
            scale: 1,
            transform: wl_output::Transform::Normal,
            wl_output: None,
        });
        catalog.upsert_toplevel(ToplevelCatalogEntry {
            identifier: "win-1".to_owned(),
            app_id: "org.tear.App".to_owned(),
            title: "Tear Window".to_owned(),
            handle: None,
        });
        Self {
            catalog,
            next_node_id: AtomicU32::new(100),
            started_total: Arc::new(AtomicUsize::new(0)),
            stopped_total: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl ScreenCastMediaBackend for StubMediaBackend {
    fn catalog(&self) -> Result<CaptureCatalog, ScreenCastError> {
        Ok(self.catalog.clone())
    }

    fn populate_thumbnails<'a>(
        &'a self,
        offered: &'a mut [OfferedCandidate],
        thumb_dir: &'a ThumbnailDirGuard,
        cancel_token: &'a RequestCancelToken,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            populate_thumbnails_with_budget_cancellable(
                offered,
                thumb_dir,
                Duration::from_millis(100),
                Some(cancel_token),
                |_target, _budget| async {
                    let rgba = [0x22_u8, 0x88_u8, 0xee_u8, 0xff_u8].repeat(16);
                    CapturedImage::new(4, 4, rgba)
                },
            )
            .await;
        })
    }

    fn start_stream<'a>(
        &'a self,
        _session_label: String,
        _stream_index: usize,
        source: ResolvedCaptureSource,
        _cursor_mode: CursorMode,
        cancel_token: RequestCancelToken,
        _on_target_closed: Arc<dyn Fn() + Send + Sync>,
    ) -> MediaFuture<'a, StartedMediaStream> {
        let node_id = self.next_node_id.fetch_add(1, Ordering::SeqCst);
        let started_total = Arc::clone(&self.started_total);
        let stopped_total = Arc::clone(&self.stopped_total);
        Box::pin(async move {
            if cancel_token.is_cancelled() {
                return Err(ScreenCastError::Cancelled);
            }
            started_total.fetch_add(1, Ordering::SeqCst);
            let info = ScreenCastStreamInfo {
                node_id,
                id: source.id,
                position: source.position,
                size: (
                    i32::try_from(source.width).unwrap_or(1280),
                    i32::try_from(source.height).unwrap_or(720),
                ),
                source_type: source.source_type,
                mapping_id: source.mapping_id,
            };
            Ok(StartedMediaStream::new(info, move || {
                stopped_total.fetch_add(1, Ordering::SeqCst);
            }))
        })
    }
}

#[derive(Default)]
struct ModelVp {
    peer: Option<DirectVpPeer>,
    pending_ops: bool,
    pending_buttons: Vec<(u32, bool)>,
    held_buttons: BTreeSet<u32>,
}

#[derive(Default)]
struct ModelVk {
    peer: Option<DirectVkPeer>,
    held_keys: BTreeSet<u32>,
}

struct ModelPortalSession {
    app: PortalApp,
    path: OwnedObjectPath,
    owner_conn: usize,
    requested_devices: Option<u32>,
    has_screencast: bool,
    started: bool,
    granted_devices: u32,
    stream_count: usize,
    persist_dev: PersistChoice,
    persist_sc: PersistChoice,
    held_buttons: BTreeSet<u32>,
    held_keys: BTreeSet<u32>,
    eis_held_buttons: BTreeSet<u32>,
    eis_held_keys: BTreeSet<u32>,
    eis: Option<EisSenderClient>,
    used_token: Option<String>,
}

impl ModelPortalSession {
    const fn wants_pointer(&self) -> bool {
        self.started && (self.granted_devices & (DEVICE_POINTER | DEVICE_TOUCH)) != 0
    }

    fn effective_persist(&self) -> PersistChoice {
        match (self.persist_dev, self.has_screencast, self.persist_sc) {
            (PersistChoice::None, true, sc) => sc,
            (dev, _, _) => dev,
        }
    }
}

pub struct PortalRemoteDesktopApp {
    _tmp: TempDir,
    rt: tokio::runtime::Runtime,
    dbus: DbusDaemonGuard,
    service_conn: Option<DbusConnection>,
    session_watcher: Option<SessionWatcherHandle>,
    sessions_reg: SessionRegistry,
    caller_conns: Vec<Option<DbusConnection>>,
    intruder_conn: Option<DbusConnection>,
    server: CompositorServer,
    surface: SurfacePeer,
    wayland: Arc<PortalWaylandClient>,
    media: Arc<StubMediaBackend>,
    picker: Arc<ControlledPicker>,
    backend: RemoteDesktopBackend,
    vps: Vec<ModelVp>,
    vk: ModelVk,
    sessions: BTreeMap<u8, ModelPortalSession>,
    saved_tokens: BTreeMap<PortalApp, (String, u32)>,
    locked: bool,
    now_ms: u32,
    next_seq: u64,
    translate_probed: bool,
    vi_probed: bool,
    pub err: Option<(String, String)>,
}

impl PortalRemoteDesktopApp {
    pub fn open() -> Result<Self, Failure> {
        let tmp = TempDir::new().map_err(|e| Failure::assert("tempdir", e.to_string()))?;
        let sock_path = tmp.path().join("kylver-rd.sock");
        let token_path = tmp.path().join("portal-restore-tokens.json");
        let thumb_root = tmp.path().join("thumbs");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| Failure::assert("tokio-rt", e.to_string()))?;
        let dbus = DbusDaemonGuard::spawn().map_err(|e| Failure::assert("dbus-daemon", e))?;
        let mut server = CompositorServer::start_with_workflows(sock_path.clone(), "tear-rd-0")
            .map_err(|e| Failure::assert("compositor-init", e))?;
        let surface =
            connect_and_focus(&mut server).map_err(|e| Failure::assert("surface-init", e))?;
        let wayland = Arc::new(
            PortalWaylandClient::connect_socket(sock_path)
                .map_err(|e| Failure::assert("portal-wl-init", e.to_string()))?,
        );
        wait_server_until(&mut server, SYNC_TIMEOUT, |_| {
            wayland.is_connected()
                && wayland.has_bridge_manager()
                && wayland.has_global("zwlr_virtual_pointer_manager_v1")
                && wayland.has_global("zwp_virtual_keyboard_manager_v1")
        })
        .map_err(|e| Failure::assert("portal-wl-connect", e))?;

        let media = Arc::new(StubMediaBackend::sample());
        let picker = Arc::new(ControlledPicker::default());
        let requests = RequestRegistry::new();
        let sessions_reg = SessionRegistry::new();
        let store = RestoreTokenStore::load_from_path(token_path, current_unix_ms());
        let sc_backend = ScreenCastBackend::with_components(
            requests.clone(),
            sessions_reg.clone(),
            store,
            Arc::clone(&media) as Arc<dyn ScreenCastMediaBackend>,
            Arc::clone(&picker) as Arc<dyn PortalPickerTransport>,
        )
        .with_thumbnail_root(thumb_root);
        let rd_backend = RemoteDesktopBackend::from_screencast(
            &sc_backend,
            requests,
            sessions_reg.clone(),
            Arc::clone(&wayland),
        );
        let sessions_reg_for_app = sessions_reg.clone();

        let addr = dbus.address.clone();
        let sc_for_svc = sc_backend.clone();
        let rd_for_svc = rd_backend.clone();
        let (service_conn, session_watcher, caller_conns, intruder_conn) = rt
            .block_on(async move {
                let svc = zbus::connection::Builder::address(addr.as_str())?
                    .name(PORTAL_BUS_NAME)?
                    .build()
                    .await?;
                sc_for_svc.register(&svc).await?;
                rd_for_svc.register(&svc).await?;
                let watcher = sessions_reg.spawn_owner_disconnect_watcher(svc.clone());
                tokio::time::sleep(Duration::from_millis(30)).await;
                let mut callers = Vec::with_capacity(PORTAL_SESSION_COUNT);
                for _ in 0..PORTAL_SESSION_COUNT {
                    let conn = zbus::connection::Builder::address(addr.as_str())?
                        .build()
                        .await?;
                    callers.push(Some(conn));
                }
                let intruder = zbus::connection::Builder::address(addr.as_str())?
                    .build()
                    .await?;
                let ver: u32 = DbusProxy::new(
                    callers[0].as_ref().unwrap(),
                    PORTAL_BUS_NAME,
                    PORTAL_OBJECT_PATH,
                    PORTAL_REMOTE_DESKTOP_INTERFACE,
                )
                .await?
                .get_property("version")
                .await?;
                if ver != REMOTE_DESKTOP_VERSION {
                    return Err(zbus::Error::Failure(format!("bad RD version {ver}")));
                }
                Ok::<_, zbus::Error>((svc, watcher, callers, intruder))
            })
            .map_err(|e| Failure::assert("dbus-setup", e.to_string()))?;

        Ok(Self {
            _tmp: tmp,
            rt,
            dbus,
            service_conn: Some(service_conn),
            session_watcher: Some(session_watcher),
            sessions_reg: sessions_reg_for_app,
            caller_conns,
            intruder_conn: Some(intruder_conn),
            server,
            surface,
            wayland,
            media,
            picker,
            backend: rd_backend,
            vps: (0..DIRECT_VP_COUNT).map(|_| ModelVp::default()).collect(),
            vk: ModelVk::default(),
            sessions: BTreeMap::new(),
            saved_tokens: BTreeMap::new(),
            locked: false,
            now_ms: 100,
            next_seq: 1,
            translate_probed: false,
            vi_probed: false,
            err: None,
        })
    }

    pub fn snapshot(&self) -> PortalRemoteDesktopSnap {
        PortalRemoteDesktopSnap {
            locked: self.locked,
            direct_vps: self.vps.iter().filter(|v| v.peer.is_some()).count(),
            direct_vk: self.vk.peer.is_some(),
            portal_sessions: self.sessions.len(),
            started_sessions: self.sessions.values().filter(|s| s.started).count(),
            active_eis: self.sessions.values().filter(|s| s.eis.is_some()).count(),
            compositor_vps: self.server.state.virtual_pointers.active_count(),
            has_error: self.err.is_some(),
        }
    }

    fn next_time(&mut self) -> u32 {
        self.now_ms = self.now_ms.saturating_add(10);
        self.now_ms
    }

    fn next_id(&mut self) -> u64 {
        let id = self.next_seq;
        self.next_seq += 1;
        id
    }

    fn fail(&mut self, name: &str, msg: impl Into<String>) {
        if self.err.is_none() {
            self.err = Some((name.to_owned(), msg.into()));
        }
    }

    pub fn step(&mut self, action: RemoteDesktopAction) {
        if self.err.is_some() {
            return;
        }
        if let Err((name, msg)) = self.run_action(action) {
            self.fail(&name, msg);
            return;
        }
        if let Err((name, msg)) = self.verify_invariants() {
            self.fail(&name, msg);
        }
    }

    fn pump_all(&mut self, ms: u64) -> Result<(), (String, String)> {
        let deadline = Instant::now() + Duration::from_millis(ms);
        loop {
            for vp in &self.vps {
                if let Some(peer) = vp.peer.as_ref() {
                    peer.flush_out();
                }
            }
            if let Some(vk) = self.vk.peer.as_ref() {
                vk.flush_out();
            }
            self.surface.flush_out();
            self.server
                .pump_once()
                .map_err(|e| ("pump-server".to_owned(), e))?;
            for vp in &mut self.vps {
                if let Some(peer) = vp.peer.as_mut() {
                    peer.read_in();
                }
            }
            if let Some(vk) = self.vk.peer.as_mut() {
                vk.read_in();
            }
            self.surface.read_in();
            self.rt
                .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
            if Instant::now() >= deadline {
                break;
            }
        }
        Ok(())
    }

    fn pump_until(
        &mut self,
        timeout: Duration,
        pred: impl Fn(&Self) -> bool,
    ) -> Result<(), (String, String)> {
        let deadline = Instant::now() + timeout;
        loop {
            self.pump_all(4)?;
            if pred(self) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err((
                    "sync-timeout".to_owned(),
                    "timed out waiting for sync".to_owned(),
                ));
            }
        }
    }

    fn ensure_caller(&mut self, idx: usize) -> Result<DbusConnection, (String, String)> {
        if let Some(conn) = self.caller_conns[idx].as_ref() {
            return Ok(conn.clone());
        }
        let addr = self.dbus.address.clone();
        let conn = self
            .rt
            .block_on(async move {
                zbus::connection::Builder::address(addr.as_str())?
                    .build()
                    .await
            })
            .map_err(|e| ("caller-reconnect".to_owned(), e.to_string()))?;
        self.caller_conns[idx] = Some(conn.clone());
        Ok(conn)
    }

    fn expected_vp_count(&self) -> usize {
        let direct = self.vps.iter().filter(|v| v.peer.is_some()).count();
        let portal = self.sessions.values().filter(|s| s.wants_pointer()).count();
        direct + portal
    }

    fn any_model_holds_button(&self, btn: u32) -> bool {
        self.vps.iter().any(|v| v.held_buttons.contains(&btn))
            || self
                .sessions
                .values()
                .any(|s| s.held_buttons.contains(&btn) || s.eis_held_buttons.contains(&btn))
    }

    fn any_model_holds_key(&self, evdev: u32) -> bool {
        self.vk.held_keys.contains(&evdev)
            || self
                .sessions
                .values()
                .any(|s| s.held_keys.contains(&evdev) || s.eis_held_keys.contains(&evdev))
    }

    fn verify_invariants(&mut self) -> Result<(), (String, String)> {
        if self.server.state.is_session_locked() != self.locked {
            return Err((
                "lock-drift".to_owned(),
                format!(
                    "compositor locked={} != model locked={}",
                    self.server.state.is_session_locked(),
                    self.locked
                ),
            ));
        }
        let expected_vps = self.expected_vp_count();
        let actual_vps = self.server.state.virtual_pointers.active_count();
        if actual_vps != expected_vps {
            return Err((
                "vp-count-drift".to_owned(),
                format!("compositor virtual_pointers={actual_vps}, model expects {expected_vps}"),
            ));
        }
        if self.locked {
            for btn in [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE] {
                if self.server.state.virtual_pointers.any_holds_button(btn) {
                    return Err((
                        "locked-vp-button".to_owned(),
                        format!("virtual pointer still holds button {btn} while locked"),
                    ));
                }
            }
            if self.sessions.values().any(|s| s.started) {
                return Err((
                    "locked-rd-active".to_owned(),
                    "RemoteDesktop session still started while locked".to_owned(),
                ));
            }
        }
        let active_streams: usize = self.sessions.values().map(|s| s.stream_count).sum();
        let started_total = self.media.started_total.load(Ordering::SeqCst);
        let stopped_total = self.media.stopped_total.load(Ordering::SeqCst);
        if started_total.saturating_sub(stopped_total) != active_streams {
            return Err((
                "stream-leak".to_owned(),
                format!(
                    "started={started_total} stopped={stopped_total} active_model={active_streams}"
                ),
            ));
        }
        if self
            .surface
            .data
            .motion_events
            .iter()
            .any(|(x, y)| !x.is_finite() || !y.is_finite())
        {
            return Err((
                "non-finite-motion".to_owned(),
                "received non-finite pointer motion".to_owned(),
            ));
        }
        let loc = self.server.state.pointer_location;
        if !loc.x.is_finite() || !loc.y.is_finite() {
            return Err((
                "non-finite-cursor".to_owned(),
                format!("pointer_location={loc:?}"),
            ));
        }
        Ok(())
    }

    fn run_action(&mut self, action: RemoteDesktopAction) -> Result<(), (String, String)> {
        match action {
            RemoteDesktopAction::VpConnect { slot, with_output } => {
                self.act_vp_connect(usize::from(slot), with_output)
            }
            RemoteDesktopAction::VpDestroy { slot } => self.act_vp_destroy(usize::from(slot)),
            RemoteDesktopAction::VpQueueMotion { slot, dx, dy } => {
                self.act_vp_queue_motion(usize::from(slot), dx, dy)
            }
            RemoteDesktopAction::VpQueueMotionAbs {
                slot,
                x,
                y,
                x_extent,
                y_extent,
            } => self.act_vp_queue_abs(usize::from(slot), x, y, x_extent, y_extent),
            RemoteDesktopAction::VpQueueButton { slot, btn, pressed } => {
                self.act_vp_queue_button(usize::from(slot), btn, pressed)
            }
            RemoteDesktopAction::VpQueueAxis { slot, discrete } => {
                self.act_vp_queue_axis(usize::from(slot), discrete)
            }
            RemoteDesktopAction::VpFrame { slot } => self.act_vp_frame(usize::from(slot)),
            RemoteDesktopAction::VkConnect => self.act_vk_connect(),
            RemoteDesktopAction::VkDisconnect => self.act_vk_disconnect(),
            RemoteDesktopAction::VkKey { key, pressed } => self.act_vk_key(key, pressed),
            RemoteDesktopAction::PortalCreate { sess, app } => self.act_portal_create(sess, app),
            RemoteDesktopAction::PortalSelectDevices {
                sess,
                mask,
                persist,
                use_saved_token,
            } => self.act_portal_select_devices(sess, mask, persist, use_saved_token),
            RemoteDesktopAction::PortalSelectSources {
                sess,
                source,
                persist,
            } => self.act_portal_select_sources(sess, source, persist),
            RemoteDesktopAction::PortalStart { sess, picker } => {
                self.act_portal_start(sess, picker)
            }
            RemoteDesktopAction::PortalNotifyMotion { sess } => self.act_portal_notify_motion(sess),
            RemoteDesktopAction::PortalNotifyButton { sess, btn, pressed } => {
                self.act_portal_notify_button(sess, btn, pressed)
            }
            RemoteDesktopAction::PortalNotifyAxis { sess } => self.act_portal_notify_axis(sess),
            RemoteDesktopAction::PortalNotifyKey { sess, key, pressed } => {
                self.act_portal_notify_key(sess, key, pressed)
            }
            RemoteDesktopAction::PortalNotifyKeysymUpperA { sess, pressed } => {
                self.act_portal_notify_keysym_upper_a(sess, pressed)
            }
            RemoteDesktopAction::PortalNotifyTouch { sess, down } => {
                self.act_portal_notify_touch(sess, down)
            }
            RemoteDesktopAction::PortalConnectEis { sess } => self.act_portal_connect_eis(sess),
            RemoteDesktopAction::PortalEisSendMotion { sess } => self.act_portal_eis_motion(sess),
            RemoteDesktopAction::PortalEisSendButton { sess, btn, pressed } => {
                self.act_portal_eis_button(sess, btn, pressed)
            }
            RemoteDesktopAction::PortalEisSendKey { sess, key, pressed } => {
                self.act_portal_eis_key(sess, key, pressed)
            }
            RemoteDesktopAction::PortalEisDisconnect { sess } => {
                self.act_portal_eis_disconnect(sess)
            }
            RemoteDesktopAction::PortalCloseSession { sess } => self.act_portal_close(sess),
            RemoteDesktopAction::PortalDisconnectCaller { sess } => {
                self.act_portal_disconnect(sess)
            }
            RemoteDesktopAction::LockSession => self.act_lock(),
            RemoteDesktopAction::UnlockSession => self.act_unlock(),
            RemoteDesktopAction::RestartCompositor => self.act_restart_compositor(),
            RemoteDesktopAction::ProbeSecurityContextGating => {
                probe_security_context_gating(&mut self.server)
            }
            RemoteDesktopAction::ProbeAxisValidation => probe_axis_validation(&mut self.server),
            RemoteDesktopAction::ProbeRestoreTokenCompat => probe_restore_token_compat(),
            RemoteDesktopAction::ProbeEisRejectsReceiver => self.act_probe_eis_receiver(),
            RemoteDesktopAction::ProbeDbusWireAndWrongCaller => self.act_probe_wire(),
            RemoteDesktopAction::ProbeButtonCap32 => {
                probe_button_cap_32(&mut self.server, &mut self.surface)
            }
            RemoteDesktopAction::ProbeKeysymWithShiftHeld => probe_keysym_with_shift_held(),
            RemoteDesktopAction::ProbeStartWhileLocked => self.act_probe_start_while_locked(),
            RemoteDesktopAction::ProbeTranslateAndBoundsHardening => {
                self.act_probe_translate_and_bounds_hardening()
            }
            RemoteDesktopAction::ProbeVirtualInputAndRestoreHardening => {
                if self.vi_probed {
                    return Ok(());
                }
                self.vi_probed = true;
                probe_virtual_input_and_restore_hardening()
            }
        }
    }

    fn act_vp_connect(&mut self, slot: usize, with_output: bool) -> Result<(), (String, String)> {
        if self.vps[slot].peer.is_some() {
            return Ok(());
        }
        let peer = DirectVpPeer::connect(&mut self.server, with_output)
            .map_err(|e| ("vp-connect".to_owned(), e))?;
        self.vps[slot] = ModelVp {
            peer: Some(peer),
            ..ModelVp::default()
        };
        Ok(())
    }

    fn act_vp_destroy(&mut self, slot: usize) -> Result<(), (String, String)> {
        if self.vps[slot].peer.take().is_none() {
            return Ok(());
        }
        let released = std::mem::take(&mut self.vps[slot].held_buttons);
        self.vps[slot].pending_ops = false;
        self.vps[slot].pending_buttons.clear();
        self.surface.clear();
        self.pump_all(10)?;
        if !self.locked {
            for btn in released {
                if self.any_model_holds_button(btn) {
                    if self
                        .surface
                        .data
                        .button_events
                        .iter()
                        .any(|&(b, down)| b == btn && !down)
                    {
                        return Err((
                            "vp-destroy-premature-release".to_owned(),
                            format!(
                                "destroying vp{slot} released button {btn} while another owner still held it"
                            ),
                        ));
                    }
                } else if !self.server.state.virtual_pointers.any_holds_button(btn)
                    && self
                        .surface
                        .data
                        .button_events
                        .iter()
                        .any(|&(b, down)| b == btn && down)
                {
                    return Err((
                        "vp-destroy-press".to_owned(),
                        "unexpected press on destroy".to_owned(),
                    ));
                }
            }
        }
        Ok(())
    }

    fn act_vp_queue_motion(
        &mut self,
        slot: usize,
        dx: i32,
        dy: i32,
    ) -> Result<(), (String, String)> {
        let time = self.next_time();
        let Some(peer) = self.vps[slot].peer.as_ref() else {
            return Ok(());
        };
        self.surface.clear();
        peer.vp.motion(time, f64::from(dx), f64::from(dy));
        self.vps[slot].pending_ops = true;
        self.pump_all(8)?;
        if !self.surface.data.motion_events.is_empty() {
            return Err((
                "vp-unframed-motion".to_owned(),
                "motion delivered before frame request".to_owned(),
            ));
        }
        Ok(())
    }

    fn act_vp_queue_abs(
        &mut self,
        slot: usize,
        x: u32,
        y: u32,
        x_extent: u32,
        y_extent: u32,
    ) -> Result<(), (String, String)> {
        let time = self.next_time();
        let Some(peer) = self.vps[slot].peer.as_ref() else {
            return Ok(());
        };
        peer.vp.motion_absolute(time, x, y, x_extent, y_extent);
        self.vps[slot].pending_ops = true;
        self.pump_all(4)
    }

    fn act_vp_queue_button(
        &mut self,
        slot: usize,
        btn: PointerBtn,
        pressed: bool,
    ) -> Result<(), (String, String)> {
        let time = self.next_time();
        let Some(peer) = self.vps[slot].peer.as_ref() else {
            return Ok(());
        };
        let st = if pressed {
            wl_pointer::ButtonState::Pressed
        } else {
            wl_pointer::ButtonState::Released
        };
        self.surface.clear();
        peer.vp.button(time, btn.evdev(), st);
        self.vps[slot].pending_ops = true;
        self.vps[slot].pending_buttons.push((btn.evdev(), pressed));
        self.pump_all(8)?;
        if !self.surface.data.button_events.is_empty() {
            return Err((
                "vp-unframed-button".to_owned(),
                "button delivered before frame request".to_owned(),
            ));
        }
        Ok(())
    }

    fn act_vp_queue_axis(&mut self, slot: usize, discrete: i32) -> Result<(), (String, String)> {
        let time = self.next_time();
        let Some(peer) = self.vps[slot].peer.as_ref() else {
            return Ok(());
        };
        peer.vp.axis_source(wl_pointer::AxisSource::Wheel);
        peer.vp.axis_discrete(
            time,
            wl_pointer::Axis::VerticalScroll,
            f64::from(discrete) * 15.0,
            discrete,
        );
        self.vps[slot].pending_ops = true;
        self.pump_all(4)
    }

    fn act_vp_frame(&mut self, slot: usize) -> Result<(), (String, String)> {
        if self.vps[slot].peer.is_none() {
            return Ok(());
        }
        let had_pending = self.vps[slot].pending_ops;
        let pending_btns = std::mem::take(&mut self.vps[slot].pending_buttons);
        self.vps[slot].pending_ops = false;
        self.surface.clear();
        if let Some(peer) = self.vps[slot].peer.as_ref() {
            peer.vp.frame();
        }
        self.pump_all(10)?;
        if self.locked {
            if !self.surface.data.motion_events.is_empty()
                || !self.surface.data.button_events.is_empty()
                || !self.surface.data.axis_events.is_empty()
            {
                return Err((
                    "vp-locked-leak".to_owned(),
                    "locked virtual pointer frame leaked input events to surface".to_owned(),
                ));
            }
            return Ok(());
        }
        if !had_pending
            && (!self.surface.data.motion_events.is_empty()
                || !self.surface.data.button_events.is_empty())
        {
            return Err((
                "vp-stale-pending".to_owned(),
                "frame delivered stale queued ops (e.g. from before session lock)".to_owned(),
            ));
        }
        for (btn, pressed) in pending_btns {
            let held_elsewhere =
                self.vps
                    .iter()
                    .enumerate()
                    .any(|(i, v)| i != slot && v.held_buttons.contains(&btn))
                    || self.sessions.values().any(|s| {
                        s.held_buttons.contains(&btn) || s.eis_held_buttons.contains(&btn)
                    });
            if pressed {
                self.vps[slot].held_buttons.insert(btn);
            } else {
                self.vps[slot].held_buttons.remove(&btn);
                if held_elsewhere
                    && self
                        .surface
                        .data
                        .button_events
                        .iter()
                        .any(|&(b, down)| b == btn && !down)
                {
                    return Err((
                        "vp-multi-owner-premature-release".to_owned(),
                        format!(
                            "explicit release of button {btn} on vp{slot} released seat button while another virtual pointer still held it"
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    fn act_vk_connect(&mut self) -> Result<(), (String, String)> {
        if self.vk.peer.is_some() {
            return Ok(());
        }
        let peer =
            DirectVkPeer::connect(&mut self.server).map_err(|e| ("vk-connect".to_owned(), e))?;
        self.vk.peer = Some(peer);
        Ok(())
    }

    fn act_vk_disconnect(&mut self) -> Result<(), (String, String)> {
        if self.vk.peer.take().is_none() {
            return Ok(());
        }
        let released = std::mem::take(&mut self.vk.held_keys);
        self.pump_all(10)?;
        if !self.locked {
            for evdev in released {
                if !self.any_model_holds_key(evdev)
                    && self
                        .server
                        .state
                        .keyboard
                        .pressed_keys()
                        .contains(&xkb::Keycode::new(evdev + 8))
                {
                    return Err((
                        "vk-disconnect-stuck-key".to_owned(),
                        format!(
                            "evdev key {evdev} remained stuck after virtual keyboard disconnect"
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    fn act_vk_key(&mut self, key: KeySlot, pressed: bool) -> Result<(), (String, String)> {
        let time = self.next_time();
        let Some(peer) = self.vk.peer.as_ref() else {
            return Ok(());
        };
        peer.vk.key(time, key.evdev(), u32::from(pressed));
        self.pump_all(8)?;
        if !self.locked {
            if pressed {
                self.vk.held_keys.insert(key.evdev());
            } else {
                self.vk.held_keys.remove(&key.evdev());
            }
        }
        Ok(())
    }

    fn act_portal_create(&mut self, sess: u8, app: PortalApp) -> Result<(), (String, String)> {
        if self.sessions.contains_key(&sess) {
            return Ok(());
        }
        let owner_conn = usize::from(sess) % PORTAL_SESSION_COUNT;
        let conn = self.ensure_caller(owner_conn)?;
        let seq = self.next_id();
        let path = OwnedObjectPath::try_from(format!(
            "/org/freedesktop/portal/desktop/session/tear_rd/s_{sess}_{seq}"
        ))
        .map_err(|e| ("sess-path".to_owned(), e.to_string()))?;
        let req = OwnedObjectPath::try_from(format!(
            "/org/freedesktop/portal/desktop/request/tear_rd/c_{sess}_{seq}"
        ))
        .map_err(|e| ("req-path".to_owned(), e.to_string()))?;
        let empty: HashMap<String, OwnedValue> = HashMap::new();
        let path_cl = path.clone();
        let (code, _): (u32, HashMap<String, OwnedValue>) = self
            .rt
            .block_on(async move {
                let rd = DbusProxy::new(
                    &conn,
                    PORTAL_BUS_NAME,
                    PORTAL_OBJECT_PATH,
                    PORTAL_REMOTE_DESKTOP_INTERFACE,
                )
                .await?;
                rd.call("CreateSession", &(req, path_cl, app.app_id(), &empty))
                    .await
            })
            .map_err(|e| ("rd-create".to_owned(), e.to_string()))?;
        if code != PORTAL_RESPONSE_SUCCESS {
            return Err(("rd-create-code".to_owned(), format!("code={code}")));
        }
        self.sessions.insert(
            sess,
            ModelPortalSession {
                app,
                path,
                owner_conn,
                requested_devices: None,
                has_screencast: false,
                started: false,
                granted_devices: 0,
                stream_count: 0,
                persist_dev: PersistChoice::None,
                persist_sc: PersistChoice::None,
                held_buttons: BTreeSet::new(),
                held_keys: BTreeSet::new(),
                eis_held_buttons: BTreeSet::new(),
                eis_held_keys: BTreeSet::new(),
                eis: None,
                used_token: None,
            },
        );
        Ok(())
    }

    fn act_portal_select_devices(
        &mut self,
        sess: u8,
        mask: DeviceMask,
        persist: PersistChoice,
        use_saved_token: bool,
    ) -> Result<(), (String, String)> {
        let Some((owner_conn, path, app)) = self.sessions.get(&sess).and_then(|ms| {
            (!ms.started && ms.requested_devices.is_none())
                .then(|| (ms.owner_conn, ms.path.clone(), ms.app))
        }) else {
            return Ok(());
        };
        let conn = self.ensure_caller(owner_conn)?;
        let saved = use_saved_token
            .then(|| self.saved_tokens.get(&app).map(|(t, _)| t.clone()))
            .flatten();
        let seq = self.next_id();
        let req = OwnedObjectPath::try_from(format!(
            "/org/freedesktop/portal/desktop/request/tear_rd/sd_{sess}_{seq}"
        ))
        .map_err(|e| ("req-path".to_owned(), e.to_string()))?;
        let mut opts = HashMap::new();
        opts.insert("types".to_owned(), OwnedValue::from(mask.bits()));
        opts.insert(
            "persist_mode".to_owned(),
            OwnedValue::from(persist.as_u32()),
        );
        if let Some(tok) = saved.as_ref() {
            opts.insert(
                "restore_token".to_owned(),
                OwnedValue::from(zbus::zvariant::Str::from(tok.as_str())),
            );
        }
        let (code, _): (u32, HashMap<String, OwnedValue>) = self
            .rt
            .block_on(async move {
                let rd = DbusProxy::new(
                    &conn,
                    PORTAL_BUS_NAME,
                    PORTAL_OBJECT_PATH,
                    PORTAL_REMOTE_DESKTOP_INTERFACE,
                )
                .await?;
                rd.call("SelectDevices", &(req, path, app.app_id(), &opts))
                    .await
            })
            .map_err(|e| ("rd-select-devices".to_owned(), e.to_string()))?;
        if code != PORTAL_RESPONSE_SUCCESS {
            return Err(("rd-select-devices-code".to_owned(), format!("code={code}")));
        }
        if let Some(ms) = self.sessions.get_mut(&sess) {
            ms.requested_devices = Some(mask.bits());
            ms.persist_dev = persist;
            ms.used_token = saved;
        }
        Ok(())
    }

    fn act_portal_select_sources(
        &mut self,
        sess: u8,
        source: SourceChoice,
        persist: PersistChoice,
    ) -> Result<(), (String, String)> {
        let Some((owner_conn, path, app)) = self.sessions.get(&sess).and_then(|ms| {
            (!ms.started && !ms.has_screencast).then(|| (ms.owner_conn, ms.path.clone(), ms.app))
        }) else {
            return Ok(());
        };
        let conn = self.ensure_caller(owner_conn)?;
        let seq = self.next_id();
        let req = OwnedObjectPath::try_from(format!(
            "/org/freedesktop/portal/desktop/request/tear_rd/ss_{sess}_{seq}"
        ))
        .map_err(|e| ("req-path".to_owned(), e.to_string()))?;
        let source_types = match source {
            SourceChoice::MonitorPrimary | SourceChoice::MonitorSecondary => 1_u32,
            SourceChoice::Window => 2_u32,
        };
        let mut opts = HashMap::new();
        opts.insert("types".to_owned(), OwnedValue::from(source_types));
        opts.insert("multiple".to_owned(), OwnedValue::from(false));
        opts.insert("cursor_mode".to_owned(), OwnedValue::from(2_u32));
        opts.insert(
            "persist_mode".to_owned(),
            OwnedValue::from(persist.as_u32()),
        );
        let (code, _): (u32, HashMap<String, OwnedValue>) = self
            .rt
            .block_on(async move {
                let sc = DbusProxy::new(
                    &conn,
                    PORTAL_BUS_NAME,
                    PORTAL_OBJECT_PATH,
                    PORTAL_SCREENCAST_INTERFACE,
                )
                .await?;
                sc.call("SelectSources", &(req, path, app.app_id(), &opts))
                    .await
            })
            .map_err(|e| ("sc-select-sources".to_owned(), e.to_string()))?;
        if code != PORTAL_RESPONSE_SUCCESS {
            return Err(("sc-select-sources-code".to_owned(), format!("code={code}")));
        }
        if let Some(ms) = self.sessions.get_mut(&sess) {
            ms.has_screencast = true;
            ms.persist_sc = persist;
        }
        Ok(())
    }

    fn act_portal_start(
        &mut self,
        sess: u8,
        picker_mode: PickerMode,
    ) -> Result<(), (String, String)> {
        let Some((owner_conn, path, app, requested, has_sc, persist, used_tok)) =
            self.sessions.get(&sess).and_then(|ms| {
                (!ms.started && (ms.requested_devices.is_some() || ms.has_screencast)).then(|| {
                    (
                        ms.owner_conn,
                        ms.path.clone(),
                        ms.app,
                        ms.requested_devices.unwrap_or(0),
                        ms.has_screencast,
                        ms.effective_persist(),
                        ms.used_token.clone(),
                    )
                })
            })
        else {
            return Ok(());
        };
        let conn = self.ensure_caller(owner_conn)?;
        let path_str = path.to_string();
        let saved_before = self.saved_tokens.get(&app).cloned();
        self.picker.set(picker_mode);
        let seq = self.next_id();
        let req = OwnedObjectPath::try_from(format!(
            "/org/freedesktop/portal/desktop/request/tear_rd/st_{sess}_{seq}"
        ))
        .map_err(|e| ("req-path".to_owned(), e.to_string()))?;
        let empty: HashMap<String, OwnedValue> = HashMap::new();
        let (code, results): (u32, HashMap<String, OwnedValue>) = self
            .rt
            .block_on(async move {
                let rd = DbusProxy::new(
                    &conn,
                    PORTAL_BUS_NAME,
                    PORTAL_OBJECT_PATH,
                    PORTAL_REMOTE_DESKTOP_INTERFACE,
                )
                .await?;
                rd.call("Start", &(req, path, app.app_id(), "", &empty))
                    .await
            })
            .map_err(|e| ("rd-start".to_owned(), e.to_string()))?;

        let will_restore = !has_sc
            && used_tok.is_some()
            && saved_before.as_ref().is_some_and(|(t, saved_mask)| {
                Some(t) == used_tok.as_ref() && (requested & !saved_mask) == 0
            });

        if !will_restore && matches!(picker_mode, PickerMode::Cancel) {
            if code != PORTAL_RESPONSE_CANCELLED {
                return Err((
                    "rd-start-cancel-code".to_owned(),
                    format!("expected cancelled, got {code}"),
                ));
            }
            return Ok(());
        }
        if !will_restore && matches!(picker_mode, PickerMode::Unavailable) {
            if code != PORTAL_RESPONSE_OTHER {
                return Err((
                    "rd-start-unavail-code".to_owned(),
                    format!("expected other, got {code}"),
                ));
            }
            return Ok(());
        }
        if code != PORTAL_RESPONSE_SUCCESS {
            return Err((
                "rd-start-code".to_owned(),
                format!("expected success, got {code}"),
            ));
        }

        let granted = results
            .get("devices")
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| {
                (
                    "rd-start-no-devices".to_owned(),
                    "Start missing devices".to_owned(),
                )
            })?;
        if (granted & !requested) != 0 {
            return Err((
                "rd-granted-exceeds-requested".to_owned(),
                format!("granted={granted} exceeds requested={requested}"),
            ));
        }
        let has_streams = results.contains_key("streams");
        if has_streams != has_sc {
            return Err((
                "rd-streams-mismatch".to_owned(),
                format!("has_streams={has_streams} != has_sc={has_sc}"),
            ));
        }
        if let Some(tok_val) = results.get("restore_token")
            && let Ok(tok) = <&str>::try_from(tok_val)
        {
            if let Some(old) = used_tok.as_deref()
                && old == tok
            {
                return Err((
                    "rd-token-not-rotated".to_owned(),
                    "restore token reused verbatim".to_owned(),
                ));
            }
            self.saved_tokens.insert(app, (tok.to_owned(), granted));
        } else if persist == PersistChoice::Persistent
            && picker_mode == PickerMode::NoPersist
            && !will_restore
        {
            // Picker declined persistence; no token should be issued.
        }

        if let Some(ms) = self.sessions.get_mut(&sess) {
            ms.started = true;
            ms.granted_devices = granted;
            ms.stream_count = usize::from(has_sc);
        }

        if self.locked {
            self.sessions.remove(&sess);
            let backend = self.backend.clone();
            let expected = self.expected_vp_count();
            self.pump_until(SYNC_TIMEOUT, |app| {
                backend.session_phase(&path_str).is_none()
                    && app.server.state.virtual_pointers.active_count() == expected
            })
            .map_err(|(_, msg)| ("rd-start-locked-not-aborted".to_owned(), msg))?;
            return Ok(());
        }

        let want_ptr = (granted & (DEVICE_POINTER | DEVICE_TOUCH)) != 0;
        if want_ptr {
            let expected = self.expected_vp_count();
            self.pump_until(SYNC_TIMEOUT, |app| {
                app.server.state.virtual_pointers.active_count() == expected
            })?;
        } else {
            self.pump_all(12)?;
        }
        Ok(())
    }

    fn act_portal_notify_motion(&mut self, sess: u8) -> Result<(), (String, String)> {
        let Some((owner_conn, path, allow_ptr)) = self.sessions.get(&sess).and_then(|ms| {
            ms.started.then(|| {
                (
                    ms.owner_conn,
                    ms.path.clone(),
                    (ms.granted_devices & DEVICE_POINTER) != 0,
                )
            })
        }) else {
            return Ok(());
        };
        let conn = self.ensure_caller(owner_conn)?;
        let empty: HashMap<String, OwnedValue> = HashMap::new();
        self.surface.clear();
        self.rt
            .block_on(async move {
                let rd = DbusProxy::new(
                    &conn,
                    PORTAL_BUS_NAME,
                    PORTAL_OBJECT_PATH,
                    PORTAL_REMOTE_DESKTOP_INTERFACE,
                )
                .await?;
                rd.call::<_, _, ()>("NotifyPointerMotion", &(path, &empty, 6.0_f64, -3.0_f64))
                    .await
            })
            .map_err(|e| ("rd-notify-motion".to_owned(), e.to_string()))?;
        self.pump_all(12)?;
        if !allow_ptr && !self.surface.data.motion_events.is_empty() {
            return Err((
                "rd-ungranted-motion".to_owned(),
                "NotifyPointerMotion reached surface without POINTER grant".to_owned(),
            ));
        }
        Ok(())
    }

    fn act_portal_notify_button(
        &mut self,
        sess: u8,
        btn: PointerBtn,
        pressed: bool,
    ) -> Result<(), (String, String)> {
        let Some((owner_conn, path, allow_ptr)) = self.sessions.get(&sess).and_then(|ms| {
            ms.started.then(|| {
                (
                    ms.owner_conn,
                    ms.path.clone(),
                    (ms.granted_devices & DEVICE_POINTER) != 0,
                )
            })
        }) else {
            return Ok(());
        };
        let conn = self.ensure_caller(owner_conn)?;
        let empty: HashMap<String, OwnedValue> = HashMap::new();
        self.surface.clear();
        let evdev = btn.evdev() as i32;
        self.rt
            .block_on(async move {
                let rd = DbusProxy::new(
                    &conn,
                    PORTAL_BUS_NAME,
                    PORTAL_OBJECT_PATH,
                    PORTAL_REMOTE_DESKTOP_INTERFACE,
                )
                .await?;
                rd.call::<_, _, ()>(
                    "NotifyPointerButton",
                    &(path, &empty, evdev, u32::from(pressed)),
                )
                .await
            })
            .map_err(|e| ("rd-notify-button".to_owned(), e.to_string()))?;
        self.pump_all(12)?;
        if !allow_ptr && !self.surface.data.button_events.is_empty() {
            return Err((
                "rd-ungranted-button".to_owned(),
                "NotifyPointerButton reached surface without POINTER grant".to_owned(),
            ));
        }
        if allow_ptr && let Some(ms) = self.sessions.get_mut(&sess) {
            if pressed {
                ms.held_buttons.insert(btn.evdev());
            } else {
                ms.held_buttons.remove(&btn.evdev());
            }
        }
        Ok(())
    }

    fn act_portal_notify_axis(&mut self, sess: u8) -> Result<(), (String, String)> {
        let Some((owner_conn, path, allow_ptr)) = self.sessions.get(&sess).and_then(|ms| {
            ms.started.then(|| {
                (
                    ms.owner_conn,
                    ms.path.clone(),
                    (ms.granted_devices & DEVICE_POINTER) != 0,
                )
            })
        }) else {
            return Ok(());
        };
        let conn = self.ensure_caller(owner_conn)?;
        let empty: HashMap<String, OwnedValue> = HashMap::new();
        self.surface.clear();
        self.rt
            .block_on(async move {
                let rd = DbusProxy::new(
                    &conn,
                    PORTAL_BUS_NAME,
                    PORTAL_OBJECT_PATH,
                    PORTAL_REMOTE_DESKTOP_INTERFACE,
                )
                .await?;
                rd.call::<_, _, ()>("NotifyPointerAxisDiscrete", &(path, &empty, 0_u32, 1_i32))
                    .await
            })
            .map_err(|e| ("rd-notify-axis".to_owned(), e.to_string()))?;
        self.pump_all(12)?;
        if !allow_ptr && !self.surface.data.axis_events.is_empty() {
            return Err((
                "rd-ungranted-axis".to_owned(),
                "NotifyPointerAxisDiscrete reached surface without POINTER grant".to_owned(),
            ));
        }
        Ok(())
    }

    fn act_portal_notify_key(
        &mut self,
        sess: u8,
        key: KeySlot,
        pressed: bool,
    ) -> Result<(), (String, String)> {
        let Some((owner_conn, path, allow_kbd)) = self.sessions.get(&sess).and_then(|ms| {
            ms.started.then(|| {
                (
                    ms.owner_conn,
                    ms.path.clone(),
                    (ms.granted_devices & DEVICE_KEYBOARD) != 0,
                )
            })
        }) else {
            return Ok(());
        };
        let conn = self.ensure_caller(owner_conn)?;
        let empty: HashMap<String, OwnedValue> = HashMap::new();
        self.surface.clear();
        let kc = key.evdev() as i32;
        self.rt
            .block_on(async move {
                let rd = DbusProxy::new(
                    &conn,
                    PORTAL_BUS_NAME,
                    PORTAL_OBJECT_PATH,
                    PORTAL_REMOTE_DESKTOP_INTERFACE,
                )
                .await?;
                rd.call::<_, _, ()>(
                    "NotifyKeyboardKeycode",
                    &(path, &empty, kc, u32::from(pressed)),
                )
                .await
            })
            .map_err(|e| ("rd-notify-key".to_owned(), e.to_string()))?;
        self.pump_all(12)?;
        if !allow_kbd && !self.surface.data.key_events.is_empty() {
            return Err((
                "rd-ungranted-key".to_owned(),
                "NotifyKeyboardKeycode reached surface without KEYBOARD grant".to_owned(),
            ));
        }
        if allow_kbd && let Some(ms) = self.sessions.get_mut(&sess) {
            if pressed {
                ms.held_keys.insert(key.evdev());
            } else {
                ms.held_keys.remove(&key.evdev());
            }
        }
        Ok(())
    }

    fn act_portal_notify_keysym_upper_a(
        &mut self,
        sess: u8,
        pressed: bool,
    ) -> Result<(), (String, String)> {
        let Some((owner_conn, path, allow_kbd)) = self.sessions.get(&sess).and_then(|ms| {
            ms.started.then(|| {
                (
                    ms.owner_conn,
                    ms.path.clone(),
                    (ms.granted_devices & DEVICE_KEYBOARD) != 0,
                )
            })
        }) else {
            return Ok(());
        };
        let conn = self.ensure_caller(owner_conn)?;
        let empty: HashMap<String, OwnedValue> = HashMap::new();
        self.surface.clear();
        self.rt
            .block_on(async move {
                let rd = DbusProxy::new(
                    &conn,
                    PORTAL_BUS_NAME,
                    PORTAL_OBJECT_PATH,
                    PORTAL_REMOTE_DESKTOP_INTERFACE,
                )
                .await?;
                rd.call::<_, _, ()>(
                    "NotifyKeyboardKeysym",
                    &(path, &empty, 0x0041_i32, u32::from(pressed)),
                )
                .await
            })
            .map_err(|e| ("rd-notify-keysym".to_owned(), e.to_string()))?;
        self.pump_all(12)?;
        if !allow_kbd && !self.surface.data.key_events.is_empty() {
            return Err((
                "rd-ungranted-keysym".to_owned(),
                "NotifyKeyboardKeysym reached surface without KEYBOARD grant".to_owned(),
            ));
        }
        if allow_kbd && let Some(ms) = self.sessions.get_mut(&sess) {
            if pressed {
                ms.held_keys.insert(EV_A);
            } else {
                ms.held_keys.remove(&EV_A);
            }
        }
        Ok(())
    }

    fn act_portal_notify_touch(&mut self, sess: u8, down: bool) -> Result<(), (String, String)> {
        let Some((owner_conn, path, allow_touch)) = self.sessions.get(&sess).and_then(|ms| {
            ms.started.then(|| {
                (
                    ms.owner_conn,
                    ms.path.clone(),
                    (ms.granted_devices & DEVICE_TOUCH) != 0,
                )
            })
        }) else {
            return Ok(());
        };
        let conn = self.ensure_caller(owner_conn)?;
        let empty: HashMap<String, OwnedValue> = HashMap::new();
        self.surface.clear();
        self.rt
            .block_on(async move {
                let rd = DbusProxy::new(
                    &conn,
                    PORTAL_BUS_NAME,
                    PORTAL_OBJECT_PATH,
                    PORTAL_REMOTE_DESKTOP_INTERFACE,
                )
                .await?;
                if down {
                    rd.call::<_, _, ()>(
                        "NotifyTouchDown",
                        &(path, &empty, 0_u32, 1_u32, 200.0_f64, 200.0_f64),
                    )
                    .await
                } else {
                    rd.call::<_, _, ()>("NotifyTouchUp", &(path, &empty, 1_u32))
                        .await
                }
            })
            .map_err(|e| ("rd-notify-touch".to_owned(), e.to_string()))?;
        self.pump_all(12)?;
        if !allow_touch && !self.surface.data.button_events.is_empty() {
            return Err((
                "rd-ungranted-touch".to_owned(),
                "NotifyTouch reached surface without TOUCHSCREEN grant".to_owned(),
            ));
        }
        if allow_touch && let Some(ms) = self.sessions.get_mut(&sess) {
            if down {
                ms.held_buttons.insert(BTN_LEFT);
            } else {
                ms.held_buttons.remove(&BTN_LEFT);
            }
        }
        Ok(())
    }

    fn act_portal_connect_eis(&mut self, sess: u8) -> Result<(), (String, String)> {
        let Some((granted, owner_conn, path, app, had_eis_held_btns, had_eis_held_keys)) =
            self.sessions.get_mut(&sess).and_then(|ms| {
                ms.started.then(|| {
                    (
                        ms.granted_devices,
                        ms.owner_conn,
                        ms.path.clone(),
                        ms.app,
                        std::mem::take(&mut ms.eis_held_buttons),
                        std::mem::take(&mut ms.eis_held_keys),
                    )
                })
            })
        else {
            return Ok(());
        };
        let conn = self.ensure_caller(owner_conn)?;
        let empty: HashMap<String, OwnedValue> = HashMap::new();
        let fd_res: Result<zbus::zvariant::OwnedFd, zbus::Error> = self.rt.block_on(async move {
            let rd = DbusProxy::new(
                &conn,
                PORTAL_BUS_NAME,
                PORTAL_OBJECT_PATH,
                PORTAL_REMOTE_DESKTOP_INTERFACE,
            )
            .await?;
            rd.call("ConnectToEIS", &(path, app.app_id(), &empty)).await
        });
        if granted == 0 {
            if fd_res.is_ok() {
                return Err((
                    "eis-zero-grant-ok".to_owned(),
                    "ConnectToEIS succeeded with 0 granted devices".to_owned(),
                ));
            }
            return Ok(());
        }
        let fd = fd_res.map_err(|e| ("rd-connect-eis".to_owned(), e.to_string()))?;
        let std_fd: std::os::fd::OwnedFd = fd.into();
        let client = self
            .rt
            .block_on(EisSenderClient::connect_and_negotiate(std_fd, granted))?;
        if let Some(ms) = self.sessions.get_mut(&sess) {
            ms.eis = Some(client);
        }
        self.pump_all(18)?;
        for btn in had_eis_held_btns {
            if !self.any_model_holds_button(btn)
                && self.server.state.virtual_pointers.any_holds_button(btn)
            {
                return Err((
                    "eis-replace-stuck-button".to_owned(),
                    format!("replacing EIS connection left button {btn} stuck held"),
                ));
            }
        }
        for evdev in had_eis_held_keys {
            if !self.any_model_holds_key(evdev)
                && self
                    .server
                    .state
                    .keyboard
                    .pressed_keys()
                    .contains(&xkb::Keycode::new(evdev + 8))
            {
                return Err((
                    "eis-replace-stuck-key".to_owned(),
                    format!("replacing EIS connection left evdev key {evdev} stuck held"),
                ));
            }
        }
        Ok(())
    }

    fn act_portal_eis_motion(&mut self, sess: u8) -> Result<(), (String, String)> {
        let time = u64::from(self.next_time()) * 1_000;
        let Some(ms) = self.sessions.get(&sess) else {
            return Ok(());
        };
        let Some(eis) = ms.eis.as_ref() else {
            return Ok(());
        };
        let _ = eis.send_motion(4.0, 2.0, time);
        self.pump_all(14)
    }

    fn act_portal_eis_button(
        &mut self,
        sess: u8,
        btn: PointerBtn,
        pressed: bool,
    ) -> Result<(), (String, String)> {
        let time = u64::from(self.next_time()) * 1_000;
        let Some(ms) = self.sessions.get(&sess) else {
            return Ok(());
        };
        let Some(eis) = ms.eis.as_ref() else {
            return Ok(());
        };
        let sent = eis.send_button(btn.evdev(), pressed, time);
        self.pump_all(14)?;
        if sent && let Some(ms) = self.sessions.get_mut(&sess) {
            if pressed {
                ms.eis_held_buttons.insert(btn.evdev());
            } else {
                ms.eis_held_buttons.remove(&btn.evdev());
            }
        }
        Ok(())
    }

    fn act_portal_eis_key(
        &mut self,
        sess: u8,
        key: KeySlot,
        pressed: bool,
    ) -> Result<(), (String, String)> {
        let time = u64::from(self.next_time()) * 1_000;
        let Some(ms) = self.sessions.get(&sess) else {
            return Ok(());
        };
        let Some(eis) = ms.eis.as_ref() else {
            return Ok(());
        };
        let sent = eis.send_key(key.evdev(), pressed, time);
        self.pump_all(14)?;
        if sent && let Some(ms) = self.sessions.get_mut(&sess) {
            if pressed {
                ms.eis_held_keys.insert(key.evdev());
            } else {
                ms.eis_held_keys.remove(&key.evdev());
            }
        }
        Ok(())
    }

    fn act_portal_eis_disconnect(&mut self, sess: u8) -> Result<(), (String, String)> {
        let Some(ms) = self.sessions.get_mut(&sess) else {
            return Ok(());
        };
        if ms.eis.take().is_none() {
            return Ok(());
        }
        let held_btns = std::mem::take(&mut ms.eis_held_buttons);
        let held_keys = std::mem::take(&mut ms.eis_held_keys);
        self.pump_all(25)?;
        for btn in held_btns {
            if !self.any_model_holds_button(btn)
                && self.server.state.virtual_pointers.any_holds_button(btn)
            {
                return Err((
                    "eis-disconnect-stuck-button".to_owned(),
                    format!("EIS disconnect left button {btn} stuck held"),
                ));
            }
        }
        for evdev in held_keys {
            if !self.any_model_holds_key(evdev)
                && self
                    .server
                    .state
                    .keyboard
                    .pressed_keys()
                    .contains(&xkb::Keycode::new(evdev + 8))
            {
                return Err((
                    "eis-disconnect-stuck-key".to_owned(),
                    format!("EIS disconnect left evdev key {evdev} stuck held"),
                ));
            }
        }
        Ok(())
    }

    fn act_portal_close(&mut self, sess: u8) -> Result<(), (String, String)> {
        let Some(ms) = self.sessions.remove(&sess) else {
            return Ok(());
        };
        let conn = self.ensure_caller(ms.owner_conn)?;
        let path = ms.path.clone();
        let path_str = path.to_string();
        drop(ms.eis);
        self.rt
            .block_on(async move {
                let proxy =
                    DbusProxy::new(&conn, PORTAL_BUS_NAME, path.as_str(), SESSION_INTERFACE)
                        .await?;
                proxy.call::<_, _, ()>("Close", &()).await
            })
            .map_err(|e| ("rd-close".to_owned(), e.to_string()))?;
        let backend = self.backend.clone();
        let expected_vps = self.expected_vp_count();
        self.pump_until(SYNC_TIMEOUT, |app| {
            backend.session_phase(&path_str).is_none()
                && app.server.state.virtual_pointers.active_count() == expected_vps
        })?;
        self.check_no_stuck_after_release(
            ms.held_buttons.union(&ms.eis_held_buttons).copied(),
            ms.held_keys.union(&ms.eis_held_keys).copied(),
            "session-close",
        )
    }

    fn act_portal_disconnect(&mut self, sess: u8) -> Result<(), (String, String)> {
        let Some(ms) = self.sessions.get(&sess) else {
            return Ok(());
        };
        let conn_idx = ms.owner_conn;
        let removed: Vec<ModelPortalSession> = self
            .sessions
            .iter()
            .filter(|(_, s)| s.owner_conn == conn_idx)
            .map(|(&k, _)| k)
            .collect::<Vec<_>>()
            .into_iter()
            .filter_map(|k| self.sessions.remove(&k))
            .collect();
        let old_conn = self.caller_conns[conn_idx].take();
        drop(old_conn);
        let paths: Vec<String> = removed.iter().map(|m| m.path.to_string()).collect();
        let backend = self.backend.clone();
        let expected_vps = self.expected_vp_count();
        self.pump_until(SYNC_TIMEOUT, |app| {
            paths.iter().all(|p| backend.session_phase(p).is_none())
                && app.server.state.virtual_pointers.active_count() == expected_vps
        })?;
        for m in removed {
            self.check_no_stuck_after_release(
                m.held_buttons.union(&m.eis_held_buttons).copied(),
                m.held_keys.union(&m.eis_held_keys).copied(),
                "dbus-disconnect",
            )?;
        }
        Ok(())
    }

    fn check_no_stuck_after_release(
        &self,
        btns: impl IntoIterator<Item = u32>,
        keys: impl IntoIterator<Item = u32>,
        ctx: &str,
    ) -> Result<(), (String, String)> {
        for btn in btns {
            if !self.any_model_holds_button(btn)
                && self.server.state.virtual_pointers.any_holds_button(btn)
            {
                return Err((
                    format!("{ctx}-stuck-button"),
                    format!("{ctx} left virtual pointer button {btn} held"),
                ));
            }
        }
        for evdev in keys {
            if !self.any_model_holds_key(evdev)
                && self
                    .server
                    .state
                    .keyboard
                    .pressed_keys()
                    .contains(&xkb::Keycode::new(evdev + 8))
            {
                return Err((
                    format!("{ctx}-stuck-key"),
                    format!("{ctx} left key evdev {evdev} held"),
                ));
            }
        }
        Ok(())
    }

    fn act_lock(&mut self) -> Result<(), (String, String)> {
        if self.locked {
            return Ok(());
        }
        self.server.state.dispatch(Action::LockSession);
        self.locked = true;
        for vp in &mut self.vps {
            vp.pending_ops = false;
            vp.pending_buttons.clear();
            vp.held_buttons.clear();
        }
        self.vk.held_keys.clear();
        let aborted_started: Vec<(u8, String)> = self
            .sessions
            .iter()
            .filter(|(_, s)| s.started)
            .map(|(&k, s)| (k, s.path.to_string()))
            .collect();
        for (k, _) in &aborted_started {
            self.sessions.remove(k);
        }
        let backend = self.backend.clone();
        let expected_vps = self.expected_vp_count();
        self.pump_until(SYNC_TIMEOUT, |app| {
            aborted_started
                .iter()
                .all(|(_, p)| backend.session_phase(p).is_none())
                && app.server.state.virtual_pointers.active_count() == expected_vps
        })?;
        for btn in [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE] {
            if self.server.state.virtual_pointers.any_holds_button(btn) {
                return Err((
                    "lock-stuck-button".to_owned(),
                    format!("button {btn} still held after ext-session-lock"),
                ));
            }
        }
        for evdev in [EV_A, 31, 32] {
            if self
                .server
                .state
                .keyboard
                .pressed_keys()
                .contains(&xkb::Keycode::new(evdev + 8))
            {
                return Err((
                    "lock-stuck-key".to_owned(),
                    format!("evdev key {evdev} still held after ext-session-lock"),
                ));
            }
        }
        Ok(())
    }

    fn act_unlock(&mut self) -> Result<(), (String, String)> {
        if !self.locked {
            return Ok(());
        }
        self.server.state.dispatch(Action::SessionUnlocked);
        self.locked = false;
        self.pump_all(12)
    }

    fn act_restart_compositor(&mut self) -> Result<(), (String, String)> {
        let prev_reconnects = self.wayland.reconnect_count();
        for vp in &mut self.vps {
            vp.peer = None;
            vp.pending_ops = false;
            vp.pending_buttons.clear();
            vp.held_buttons.clear();
        }
        self.vk.peer = None;
        self.vk.held_keys.clear();
        for ms in self.sessions.values_mut() {
            ms.held_buttons.clear();
            ms.held_keys.clear();
            ms.eis_held_buttons.clear();
            ms.eis_held_keys.clear();
        }
        self.locked = false;
        self.surface.teardown(&mut self.server);
        self.server
            .restart_in_place("tear-rd-restarted")
            .map_err(|e| ("restart-compositor".to_owned(), e))?;
        self.surface =
            connect_and_focus(&mut self.server).map_err(|e| ("restart-surface".to_owned(), e))?;
        let expected_vps = self.expected_vp_count();
        let wayland = Arc::clone(&self.wayland);
        self.pump_until(SYNC_TIMEOUT, |app| {
            wayland.reconnect_count() > prev_reconnects
                && wayland.is_connected()
                && wayland.has_bridge_manager()
                && wayland.has_global("zwlr_virtual_pointer_manager_v1")
                && wayland.has_global("zwp_virtual_keyboard_manager_v1")
                && app.server.state.virtual_pointers.active_count() == expected_vps
        })
    }

    fn act_probe_eis_receiver(&mut self) -> Result<(), (String, String)> {
        let Some((&sess, _)) = self
            .sessions
            .iter()
            .find(|(_, s)| s.started && s.granted_devices != 0)
        else {
            return Ok(());
        };
        let (owner_conn, path_str, app) = {
            let ms = self.sessions.get(&sess).unwrap();
            (ms.owner_conn, ms.path.to_string(), ms.app)
        };
        let conn = self.ensure_caller(owner_conn)?;
        let owner_name = conn
            .unique_name()
            .map(|n| n.as_str().to_owned())
            .ok_or_else(|| ("eis-recv-name".to_owned(), "missing unique name".to_owned()))?;
        if let Some(ms) = self.sessions.get_mut(&sess) {
            ms.eis = None;
            ms.eis_held_buttons.clear();
            ms.eis_held_keys.clear();
        }
        probe_eis_rejects_receiver(
            &self.rt,
            &self.backend,
            &path_str,
            &owner_name,
            app.app_id(),
        )
    }

    fn act_probe_wire(&mut self) -> Result<(), (String, String)> {
        let owner = self.ensure_caller(0)?;
        let seq = self.next_id();
        let intruder = self
            .intruder_conn
            .as_ref()
            .ok_or_else(|| ("intruder-missing".to_owned(), "intruder dropped".to_owned()))?;
        probe_dbus_wire_and_wrong_caller(&self.rt, &owner, intruder, seq)
    }

    fn act_probe_start_while_locked(&mut self) -> Result<(), (String, String)> {
        let was_locked = self.locked;
        if !was_locked {
            self.act_lock()?;
        }
        let sess_id = self.next_id();
        let conn = self.ensure_caller(0)?;
        let path = OwnedObjectPath::try_from(format!(
            "/org/freedesktop/portal/desktop/session/tear_rd/locked_{sess_id}"
        ))
        .map_err(|e| ("locked-path".to_owned(), e.to_string()))?;
        let path_str = path.to_string();
        let req_c = OwnedObjectPath::try_from(format!(
            "/org/freedesktop/portal/desktop/request/tear_rd/lc_{sess_id}"
        ))
        .unwrap();
        let req_d = OwnedObjectPath::try_from(format!(
            "/org/freedesktop/portal/desktop/request/tear_rd/ld_{sess_id}"
        ))
        .unwrap();
        let req_s = OwnedObjectPath::try_from(format!(
            "/org/freedesktop/portal/desktop/request/tear_rd/ls_{sess_id}"
        ))
        .unwrap();
        self.picker.set(PickerMode::ApproveAll);
        let empty: HashMap<String, OwnedValue> = HashMap::new();
        let mut dev_opts = HashMap::new();
        dev_opts.insert(
            "types".to_owned(),
            OwnedValue::from(DEVICE_TYPE_POINTER | DEVICE_TYPE_KEYBOARD),
        );
        self.rt
            .block_on(async move {
                let rd = DbusProxy::new(
                    &conn,
                    PORTAL_BUS_NAME,
                    PORTAL_OBJECT_PATH,
                    PORTAL_REMOTE_DESKTOP_INTERFACE,
                )
                .await?;
                let (c1, _): (u32, HashMap<String, OwnedValue>) = rd
                    .call(
                        "CreateSession",
                        &(req_c, path.clone(), "com.locked.App", &empty),
                    )
                    .await?;
                let (c2, _): (u32, HashMap<String, OwnedValue>) = rd
                    .call(
                        "SelectDevices",
                        &(req_d, path.clone(), "com.locked.App", &dev_opts),
                    )
                    .await?;
                let (c3, _): (u32, HashMap<String, OwnedValue>) = rd
                    .call("Start", &(req_s, path, "com.locked.App", "", &empty))
                    .await?;
                Ok::<_, zbus::Error>((c1, c2, c3))
            })
            .map_err(|e| ("locked-start-rpc".to_owned(), e.to_string()))?;
        let backend = self.backend.clone();
        let expected = self.expected_vp_count();
        self.pump_until(SYNC_TIMEOUT, |app| {
            backend.session_phase(&path_str).is_none()
                && app.server.state.virtual_pointers.active_count() == expected
        })
        .map_err(|(_, msg)| ("locked-start-not-aborted".to_owned(), msg))?;
        if !was_locked {
            self.act_unlock()?;
        }
        Ok(())
    }

    fn act_probe_translate_and_bounds_hardening(&mut self) -> Result<(), (String, String)> {
        if self.translate_probed {
            return Ok(());
        }
        self.translate_probed = true;
        probe_translate_and_bounds_hardening()?;

        // Exercise live D-Bus strict 0|1 state, -64..=64 step clamp, diagonal EIS ScrollDiscrete,
        // and DoNotPersist token revocation on an isolated backend/compositor stack.
        let dir = TempDir::new().map_err(|e| ("rd-wire-tmp".to_owned(), e.to_string()))?;
        let sock = dir.path().join("rd-harden.sock");
        let token_path = dir.path().join("tokens.json");
        let thumb_root = dir.path().join("thumbs");
        let mut srv = CompositorServer::start_with_workflows(sock.clone(), "tear-rd-harden")
            .map_err(|e| ("rd-harden-srv".to_owned(), e))?;
        let mut surf = connect_and_focus(&mut srv).map_err(|e| ("rd-harden-surf".to_owned(), e))?;
        let wl = Arc::new(
            PortalWaylandClient::connect_socket(sock)
                .map_err(|e| ("rd-harden-wl".to_owned(), e.to_string()))?,
        );
        wait_server_until(&mut srv, SYNC_TIMEOUT, |_| {
            wl.is_connected()
                && wl.has_bridge_manager()
                && wl.has_global("zwlr_virtual_pointer_manager_v1")
                && wl.has_global("zwp_virtual_keyboard_manager_v1")
        })
        .map_err(|e| ("rd-harden-wl-wait".to_owned(), e))?;
        let media = Arc::new(StubMediaBackend::sample());
        let picker = Arc::new(ControlledPicker::default());
        picker.set(PickerMode::ApproveAll);
        let reqs = RequestRegistry::new();
        let sess_reg = SessionRegistry::new();
        let store = RestoreTokenStore::load_from_path(token_path.clone(), current_unix_ms());
        let sc = ScreenCastBackend::with_components(
            reqs.clone(),
            sess_reg.clone(),
            store,
            Arc::clone(&media) as Arc<dyn ScreenCastMediaBackend>,
            Arc::clone(&picker) as Arc<dyn PortalPickerTransport>,
        )
        .with_thumbnail_root(thumb_root);
        let rd =
            RemoteDesktopBackend::from_screencast(&sc, reqs, sess_reg.clone(), Arc::clone(&wl));
        let dbus = DbusDaemonGuard::spawn().map_err(|e| ("rd-harden-dbus".to_owned(), e))?;
        let addr = dbus.address.clone();
        let rt_mt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| ("rd-harden-rt".to_owned(), e.to_string()))?;
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done_bg = Arc::clone(&done);
        let rd_bg = rd.clone();
        let sc_bg = sc.clone();
        let sr_bg = sess_reg.clone();
        let worker = std::thread::spawn(move || {
            let res = rt_mt.block_on(async move {
                let svc = zbus::connection::Builder::address(addr.as_str())
                    .map_err(|e| e.to_string())?
                    .name(PORTAL_BUS_NAME)
                    .map_err(|e| e.to_string())?
                    .build()
                    .await
                    .map_err(|e| e.to_string())?;
                sc_bg.register(&svc).await.map_err(|e| e.to_string())?;
                rd_bg.register(&svc).await.map_err(|e| e.to_string())?;
                let cli = zbus::connection::Builder::address(addr.as_str())
                    .map_err(|e| e.to_string())?
                    .build()
                    .await
                    .map_err(|e| e.to_string())?;
                let proxy = DbusProxy::new(
                    &cli,
                    PORTAL_BUS_NAME,
                    PORTAL_OBJECT_PATH,
                    PORTAL_REMOTE_DESKTOP_INTERFACE,
                )
                .await
                .map_err(|e| e.to_string())?;
                let empty: HashMap<String, OwnedValue> = HashMap::new();
                let req = |tag: &str| {
                    OwnedObjectPath::try_from(format!(
                        "/org/freedesktop/portal/desktop/request/rdh/{tag}"
                    ))
                    .expect("req path")
                };
                let s1 =
                    OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/rdh/s1")
                        .map_err(|e| e.to_string())?;
                let (c1, _): (u32, HashMap<String, OwnedValue>) = proxy
                    .call(
                        "CreateSession",
                        &(req("c1"), s1.clone(), "com.rdh.App", &empty),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                let mut sel = HashMap::new();
                sel.insert(
                    "types".to_owned(),
                    OwnedValue::from(DEVICE_POINTER | DEVICE_KEYBOARD),
                );
                sel.insert("persist_mode".to_owned(), OwnedValue::from(2_u32));
                let (c2, _): (u32, HashMap<String, OwnedValue>) = proxy
                    .call(
                        "SelectDevices",
                        &(req("d1"), s1.clone(), "com.rdh.App", &sel),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                let (c3, start_res): (u32, HashMap<String, OwnedValue>) = proxy
                    .call("Start", &(req("s1"), s1.clone(), "com.rdh.App", "", &empty))
                    .await
                    .map_err(|e| e.to_string())?;
                if c1 != PORTAL_RESPONSE_SUCCESS
                    || c2 != PORTAL_RESPONSE_SUCCESS
                    || c3 != PORTAL_RESPONSE_SUCCESS
                {
                    return Err(format!("s1 setup failed: {c1} {c2} {c3}"));
                }
                let tok = start_res
                    .get("restore_token")
                    .and_then(|v| <&str>::try_from(v).ok())
                    .ok_or_else(|| "missing restore_token on persistent Start".to_owned())?
                    .to_owned();

                // Strict state=2 must be ignored (#912 L1), steps=500 clamped to 64 (#912 L1).
                proxy
                    .call::<_, _, ()>(
                        "NotifyPointerButton",
                        &(s1.clone(), &empty, 0x110_i32, 2_u32),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                proxy
                    .call::<_, _, ()>(
                        "NotifyKeyboardKeycode",
                        &(s1.clone(), &empty, 30_i32, 2_u32),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                proxy
                    .call::<_, _, ()>(
                        "NotifyKeyboardKeysym",
                        &(s1.clone(), &empty, 0x61_i32, 2_u32),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                proxy
                    .call::<_, _, ()>(
                        "NotifyPointerAxisDiscrete",
                        &(s1.clone(), &empty, 0_u32, 500_i32),
                    )
                    .await
                    .map_err(|e| e.to_string())?;

                // Connect EIS and send diagonal ScrollDiscrete (#912 L2).
                let fd: zbus::zvariant::OwnedFd = proxy
                    .call("ConnectToEIS", &(s1.clone(), "com.rdh.App", &empty))
                    .await
                    .map_err(|e| e.to_string())?;
                let eis = EisSenderClient::connect_and_negotiate(
                    fd.into(),
                    DEVICE_POINTER | DEVICE_KEYBOARD,
                )
                .await
                .map_err(|(n, m)| format!("{n}: {m}"))?;
                if !eis.send_scroll_discrete(120, -240, 1000) {
                    return Err("EIS client missing Scroll interface".to_owned());
                }
                tokio::time::sleep(Duration::from_millis(60)).await;
                drop(eis);

                // Redeem token with persist_mode=0 (DoNotPersist) must revoke it (#912 M5).
                let s2 =
                    OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/rdh/s2")
                        .map_err(|e| e.to_string())?;
                let _: (u32, HashMap<String, OwnedValue>) = proxy
                    .call(
                        "CreateSession",
                        &(req("c2"), s2.clone(), "com.rdh.App", &empty),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                let mut sel2 = HashMap::new();
                sel2.insert(
                    "types".to_owned(),
                    OwnedValue::from(DEVICE_POINTER | DEVICE_KEYBOARD),
                );
                sel2.insert("persist_mode".to_owned(), OwnedValue::from(0_u32));
                sel2.insert(
                    "restore_token".to_owned(),
                    OwnedValue::from(zbus::zvariant::Str::from(tok.clone())),
                );
                let _: (u32, HashMap<String, OwnedValue>) = proxy
                    .call(
                        "SelectDevices",
                        &(req("d2"), s2.clone(), "com.rdh.App", &sel2),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                let (c_s2, _): (u32, HashMap<String, OwnedValue>) = proxy
                    .call("Start", &(req("s2"), s2.clone(), "com.rdh.App", "", &empty))
                    .await
                    .map_err(|e| e.to_string())?;
                if c_s2 != PORTAL_RESPONSE_SUCCESS {
                    return Err(format!("DoNotPersist restore Start failed: {c_s2}"));
                }
                if RestoreTokenStore::load_from_path(token_path, current_unix_ms())
                    .redeem("com.rdh.App", &tok, current_unix_ms())
                    .is_some()
                {
                    return Err("DoNotPersist redeem did not revoke old restore token".to_owned());
                }

                sr_bg.close_all().await;
                Ok(())
            });
            done_bg.store(true, std::sync::atomic::Ordering::Release);
            res
        });
        while !done.load(std::sync::atomic::Ordering::Acquire) {
            let _ = srv.pump_once();
            surf.read_in();
            std::thread::sleep(Duration::from_millis(2));
        }
        let wire_res = worker.join().map_err(|_| {
            (
                "rd-harden-join".to_owned(),
                "rd harden thread panicked".to_owned(),
            )
        })?;
        for _ in 0..8 {
            let _ = srv.pump_once();
            surf.read_in();
        }
        surf.teardown(&mut srv);
        wl.shutdown();
        wire_res.map_err(|e| ("rd-harden-wire".to_owned(), e))?;

        if !surf.data.button_events.is_empty() || !surf.data.key_events.is_empty() {
            return Err((
                "rd-state-2-accepted".to_owned(),
                format!(
                    "strict 0|1 state rejected failed: buttons={:?} keys={:?}",
                    surf.data.button_events, surf.data.key_events
                ),
            ));
        }
        let saw_v = surf
            .data
            .axis_discrete_events
            .iter()
            .any(|&(ax, _)| ax == 0);
        let saw_h = surf
            .data
            .axis_discrete_events
            .iter()
            .any(|&(ax, _)| ax == 1);
        let saw_clamped_64 = surf
            .data
            .axis_discrete_events
            .iter()
            .any(|&(ax, steps)| ax == 0 && steps == 64);
        let saw_over_64 = surf
            .data
            .axis_discrete_events
            .iter()
            .any(|&(_, steps)| steps.abs() > 64);
        if !saw_v || !saw_h || !saw_clamped_64 || saw_over_64 {
            return Err((
                "rd-diagonal-scroll-dropped".to_owned(),
                format!(
                    "expected both vertical (0) clamped to 64 and horizontal (1) discrete scroll events, got {:?}",
                    surf.data.axis_discrete_events
                ),
            ));
        }
        Ok(())
    }
}

impl Drop for PortalRemoteDesktopApp {
    fn drop(&mut self) {
        self.sessions.clear();
        self.rt.block_on(self.sessions_reg.close_all());
        if let Some(watcher) = self.session_watcher.take() {
            self.rt.block_on(watcher.shutdown());
        }
        self.caller_conns.clear();
        drop(self.intruder_conn.take());
        drop(self.service_conn.take());
        self.vps.clear();
        self.vk.peer = None;
        self.surface.teardown(&mut self.server);
        self.wayland.shutdown();
    }
}

fn wait_server_until(
    server: &mut CompositorServer,
    timeout: Duration,
    pred: impl Fn(&CompositorServer) -> bool,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        server.pump_once()?;
        if pred(server) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("timed out waiting for compositor/portal condition".to_owned());
        }
        std::thread::sleep(Duration::from_millis(4));
    }
}
