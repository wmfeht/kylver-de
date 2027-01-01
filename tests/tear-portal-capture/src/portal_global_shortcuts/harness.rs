// SPDX-License-Identifier: MIT

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    future::poll_fn,
    io::{BufRead, BufReader},
    path::PathBuf,
    pin::Pin,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    task::Poll,
    time::{Duration, Instant},
};

use kylver_core::Action;
use kylver_portal::{
    GlobalShortcutsBackend, PORTAL_BUS_NAME, PORTAL_OBJECT_PATH, PortalWaylandClient,
    RequestRegistry, SessionRegistry,
    global_shortcuts::{
        AppShortcutsStore, GLOBAL_SHORTCUTS_VERSION, GlobalShortcutsPromptClient, PromptFuture,
        ShortcutApprovalDecision, ShortcutApprovalItem, ShortcutsPromptError,
        WaylandGlobalShortcutsBridge,
    },
    request::{
        PORTAL_RESPONSE_CANCELLED, PORTAL_RESPONSE_OTHER, PORTAL_RESPONSE_SUCCESS,
        PortalCallContext, RequestCancelToken, validate_object_path,
    },
};
use kylver_protocol::{
    ipc::{AppHotkeySource, ControlRequest, ControlResponse, InputCommand},
    wayland::client::xx_hotkey_v1::{DenyReason as XxDenyReason, Modifier},
};
use serde::{Deserialize, Serialize};
use smithay::{
    backend::input::{ButtonState, KeyState, Keycode},
    input::keyboard::xkb,
};
use tear_host::Failure;
use tempfile::TempDir;
use zbus::{
    Connection as DbusConnection, MessageStream, Proxy as DbusProxy,
    export::futures_core::Stream,
    zvariant::{OwnedObjectPath, OwnedValue, Str},
};

use super::{
    actions::{
        CanonicalTrigger, EV_LEFTALT, EV_LEFTCTRL, EV_LEFTMETA, EV_LEFTSHIFT,
        GlobalShortcutsAction, InputButton, InputKey, PORTAL_SESSION_COUNT, PortalApp,
        PortalShortcutSlot, PromptMode, TriggerSpec, XX_CLIENT_COUNT,
    },
    clients::{CompositorServer, SurfacePeer, XxPeer, inject_pointer_axis},
    probes::{
        probe_bridge_limits_and_cleanup, probe_security_context_gating, probe_trigger_policy_matrix,
    },
};

const SYNC_TIMEOUT: Duration = Duration::from_secs(5);
const GS_INTERFACE: &str = "org.freedesktop.impl.portal.GlobalShortcuts";
const SESSION_INTERFACE: &str = "org.freedesktop.impl.portal.Session";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalGlobalShortcutsSnap {
    pub compositor_online: bool,
    pub locked: bool,
    pub inhibited: bool,
    pub overview: bool,
    pub override_f9: bool,
    pub xx_clients_connected: usize,
    pub portal_sessions_open: usize,
    pub active_hotkeys: usize,
    pub model_hotkeys: usize,
    pub has_error: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owner {
    Xx { client: u8, slot: u8 },
    Portal { sess: u8, sc: PortalShortcutSlot },
}

#[derive(Clone, Debug)]
struct ModelBinding {
    owner: Owner,
    trigger: CanonicalTrigger,
    held_by_keycode: Option<u32>,
    held_by_button: Option<u32>,
}

#[derive(Clone, Debug)]
struct ModelPortalSession {
    app: PortalApp,
    session_path: OwnedObjectPath,
    owner_conn_idx: usize,
    owner_bus_name: String,
    bindings: BTreeMap<PortalShortcutSlot, CanonicalTrigger>,
}

#[derive(Clone, Debug)]
struct DbusSignals {
    activated: Vec<(String, String, u64, String)>,
    deactivated: Vec<(String, String, u64)>,
    changed: Vec<(String, Vec<(String, String)>)>,
}

impl DbusSignals {
    fn new() -> Self {
        Self {
            activated: Vec::new(),
            deactivated: Vec::new(),
            changed: Vec::new(),
        }
    }

    fn clear(&mut self) {
        self.activated.clear();
        self.deactivated.clear();
        self.changed.clear();
    }
}

struct DbusDaemonGuard {
    child: Child,
    address: String,
}

impl DbusDaemonGuard {
    fn spawn() -> Result<Self, String> {
        let mut child = Command::new("/usr/bin/dbus-daemon")
            .args([
                "--session",
                "--address=unix:tmpdir=/tmp",
                "--print-address=1",
                "--nofork",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("spawn dbus-daemon failed: {e}"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "dbus-daemon missing stdout".to_owned())?;
        let mut address = String::new();
        BufReader::new(stdout)
            .read_line(&mut address)
            .map_err(|e| format!("read dbus-daemon address failed: {e}"))?;
        let address = address.trim().to_owned();
        if address.is_empty() {
            let _ = child.kill();
            let _ = child.wait();
            return Err("dbus-daemon returned empty address".to_owned());
        }
        Ok(Self { child, address })
    }
}

impl Drop for DbusDaemonGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Default)]
struct ControlledPrompt {
    next_mode: Mutex<PromptMode>,
}

impl ControlledPrompt {
    fn set(&self, mode: PromptMode) {
        *self
            .next_mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = mode;
    }
}

impl GlobalShortcutsPromptClient for ControlledPrompt {
    fn prompt_shortcuts<'a>(
        &'a self,
        _request_id: &'a str,
        _app_id: &'a str,
        _configure_only: bool,
        items: &'a [ShortcutApprovalItem],
        _cancel_token: &'a RequestCancelToken,
    ) -> PromptFuture<'a, Result<Option<Vec<ShortcutApprovalDecision>>, ShortcutsPromptError>> {
        let mode = *self
            .next_mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let res = match mode {
            PromptMode::Approve => Ok(Some(
                items
                    .iter()
                    .map(|item| ShortcutApprovalDecision {
                        id: item.id.clone(),
                        trigger: item.trigger.clone(),
                        enabled: item.enabled,
                    })
                    .collect(),
            )),
            PromptMode::RebindToV => Ok(Some(
                items
                    .iter()
                    .map(|item| ShortcutApprovalDecision {
                        id: item.id.clone(),
                        trigger: "CTRL+ALT+v".to_owned(),
                        enabled: true,
                    })
                    .collect(),
            )),
            PromptMode::Disable => Ok(Some(
                items
                    .iter()
                    .map(|item| ShortcutApprovalDecision {
                        id: item.id.clone(),
                        trigger: item.trigger.clone(),
                        enabled: false,
                    })
                    .collect(),
            )),
            PromptMode::Cancel => Ok(None),
            PromptMode::Unavailable => Err(ShortcutsPromptError::Unavailable),
        };
        Box::pin(async move { res })
    }
}

type ShortcutWireList = Vec<(String, HashMap<String, OwnedValue>)>;

fn decode_changed_shortcuts(body: &zbus::message::Body) -> Option<(String, Vec<(String, String)>)> {
    let (sess, list): (OwnedObjectPath, ShortcutWireList) = body.deserialize().ok()?;
    let decoded = list
        .into_iter()
        .map(|(id, props)| {
            let trig = props
                .get("trigger_description")
                .and_then(|v| <&str>::try_from(v).ok())
                .unwrap_or("")
                .to_owned();
            (id, trig)
        })
        .collect();
    Some((sess.to_string(), decoded))
}

fn decode_list_response(results: &HashMap<String, OwnedValue>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(raw) = results.get("shortcuts") else {
        return out;
    };
    let Ok(entries) = <Vec<(String, HashMap<String, OwnedValue>)>>::try_from(raw.clone()) else {
        return out;
    };
    for (id, props) in entries {
        let trig = props
            .get("trigger_description")
            .and_then(|v| <&str>::try_from(v).ok())
            .unwrap_or("")
            .to_owned();
        out.insert(id, trig);
    }
    out
}

pub struct PortalGlobalShortcutsApp {
    _tmp: TempDir,
    keybinds_path: PathBuf,
    settings_sock_path: PathBuf,
    rt: tokio::runtime::Runtime,
    _dbus: DbusDaemonGuard,
    _service_conn: DbusConnection,
    caller_conns: Vec<DbusConnection>,
    signal_stream: MessageStream,
    signals: DbusSignals,
    server: CompositorServer,
    surface: SurfacePeer,
    xx_clients: Vec<Option<XxPeer>>,
    wayland: Arc<PortalWaylandClient>,
    store: AppShortcutsStore,
    prompt: Arc<ControlledPrompt>,
    backend: GlobalShortcutsBackend,
    portal_sessions: BTreeMap<u8, ModelPortalSession>,
    bindings: BTreeMap<CanonicalTrigger, ModelBinding>,
    pending_lone_mod: Option<(u32, CanonicalTrigger, bool)>,
    held_keys: BTreeSet<u32>,
    held_buttons: BTreeSet<u32>,
    suppressed_held_buttons: BTreeSet<u32>,
    ctrl_ref: u32,
    alt_ref: u32,
    meta_ref: u32,
    override_f9: bool,
    locked: bool,
    inhibited: bool,
    overview: bool,
    now_ms: u32,
    next_seq: u64,
    next_server_id: u64,
    hardening_probed: bool,
    pub err: Option<(String, String)>,
}

impl PortalGlobalShortcutsApp {
    pub fn open() -> Result<Self, Failure> {
        if GLOBAL_SHORTCUTS_VERSION != 2 {
            return Err(Failure::assert(
                "wrong-gs-version",
                format!("expected GLOBAL_SHORTCUTS_VERSION == 2, got {GLOBAL_SHORTCUTS_VERSION}"),
            ));
        }
        let tmp = TempDir::new().map_err(|e| Failure::assert("tempdir", e.to_string()))?;
        let sock_path = tmp.path().join("kylver-gs.sock");
        let keybinds_path = tmp.path().join("keybinds.toml");
        let settings_sock_path = tmp.path().join("settings.sock");
        let store_path = tmp.path().join("app-shortcuts.toml");
        std::fs::write(&keybinds_path, "[bindings]\noverview_toggle = \"Mod+O\"\n")
            .map_err(|e| Failure::assert("write-keybinds", e.to_string()))?;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| Failure::assert("tokio-rt", e.to_string()))?;
        let dbus = DbusDaemonGuard::spawn().map_err(|e| Failure::assert("dbus-daemon", e))?;

        let mut server = CompositorServer::start(
            sock_path.clone(),
            keybinds_path.clone(),
            settings_sock_path.clone(),
            "tear-gs-0",
        )
        .map_err(|e| Failure::assert("compositor-init", e))?;
        let surface = SurfacePeer::connect_and_focus(&mut server)
            .map_err(|e| Failure::assert("surface-init", e))?;
        let wayland = Arc::new(
            PortalWaylandClient::connect_socket(sock_path.clone())
                .map_err(|e| Failure::assert("portal-wl-init", e.to_string()))?,
        );
        wait_server_until(&mut server, SYNC_TIMEOUT, |_| {
            wayland.is_connected()
                && wayland.has_bridge_manager()
                && wayland.bridge_manager_version() >= 3
        })
        .map_err(|e| Failure::assert("portal-wl-connect", e))?;

        let store = AppShortcutsStore::at_path(store_path.clone());
        let prompt = Arc::new(ControlledPrompt::default());
        let bridge = Arc::new(WaylandGlobalShortcutsBridge::new(Arc::clone(&wayland)));
        let backend = GlobalShortcutsBackend::with_deps(
            RequestRegistry::new(),
            SessionRegistry::new(),
            bridge,
            store.clone(),
            Arc::clone(&prompt) as Arc<dyn GlobalShortcutsPromptClient>,
        );

        let addr = dbus.address.clone();
        let backend_for_svc = backend.clone();
        let (service_conn, caller_conns, signal_stream) = rt
            .block_on(async move {
                let svc = zbus::connection::Builder::address(addr.as_str())?
                    .name(PORTAL_BUS_NAME)?
                    .build()
                    .await?;
                backend_for_svc.register(&svc).await?;
                let mut callers = Vec::with_capacity(PORTAL_SESSION_COUNT);
                for _ in 0..PORTAL_SESSION_COUNT {
                    let conn = zbus::connection::Builder::address(addr.as_str())?
                        .build()
                        .await?;
                    callers.push(conn);
                }
                let watcher = zbus::connection::Builder::address(addr.as_str())?
                    .build()
                    .await?;
                let rule = zbus::MatchRule::builder()
                    .msg_type(zbus::message::Type::Signal)
                    .interface(GS_INTERFACE)?
                    .path(PORTAL_OBJECT_PATH)?
                    .build();
                let dbus_proxy = zbus::fdo::DBusProxy::new(&watcher).await?;
                dbus_proxy.add_match_rule(rule).await?;
                let stream = MessageStream::from(&watcher);
                let version: u32 = DbusProxy::new(
                    &callers[0],
                    PORTAL_BUS_NAME,
                    PORTAL_OBJECT_PATH,
                    GS_INTERFACE,
                )
                .await?
                .get_property("version")
                .await?;
                if version != 2 {
                    return Err(zbus::Error::Failure(format!(
                        "expected D-Bus version=2, got {version}"
                    )));
                }
                Ok::<_, zbus::Error>((svc, callers, stream))
            })
            .map_err(|e| Failure::assert("dbus-setup", e.to_string()))?;

        Ok(Self {
            _tmp: tmp,
            keybinds_path,
            settings_sock_path,
            rt,
            _dbus: dbus,
            _service_conn: service_conn,
            caller_conns,
            signal_stream,
            signals: DbusSignals::new(),
            server,
            surface,
            xx_clients: (0..XX_CLIENT_COUNT).map(|_| None).collect(),
            wayland,
            store,
            prompt,
            backend,
            portal_sessions: BTreeMap::new(),
            bindings: BTreeMap::new(),
            pending_lone_mod: None,
            held_keys: BTreeSet::new(),
            held_buttons: BTreeSet::new(),
            suppressed_held_buttons: BTreeSet::new(),
            ctrl_ref: 0,
            alt_ref: 0,
            meta_ref: 0,
            override_f9: false,
            locked: false,
            inhibited: false,
            overview: false,
            now_ms: 100,
            next_seq: 1,
            next_server_id: 1,
            hardening_probed: false,
            err: None,
        })
    }

    pub fn snapshot(&self) -> PortalGlobalShortcutsSnap {
        PortalGlobalShortcutsSnap {
            compositor_online: true,
            locked: self.locked,
            inhibited: self.inhibited,
            overview: self.overview,
            override_f9: self.override_f9,
            xx_clients_connected: self.xx_clients.iter().filter(|c| c.is_some()).count(),
            portal_sessions_open: self.portal_sessions.len(),
            active_hotkeys: self.server.state.hotkeys.len(),
            model_hotkeys: self.bindings.len(),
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

    pub fn step(&mut self, action: GlobalShortcutsAction) {
        if self.err.is_some() {
            return;
        }
        let res = self.run_action(action);
        if let Err((name, msg)) = res {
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
            for peer in self.xx_clients.iter_mut().flatten() {
                peer.flush_out();
            }
            self.surface.flush_out();
            self.server
                .pump_once()
                .map_err(|e| ("pump-server".to_owned(), e))?;
            for peer in self.xx_clients.iter_mut().flatten() {
                peer.read_in();
            }
            self.surface.read_in();
            self.rt
                .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
            self.drain_dbus_signals();
            if Instant::now() >= deadline {
                break;
            }
        }
        Ok(())
    }

    fn pump_until_pred(
        &mut self,
        timeout: Duration,
        pred: impl Fn(&Self) -> bool,
    ) -> Result<(), (String, String)> {
        let deadline = Instant::now() + timeout;
        loop {
            for peer in self.xx_clients.iter_mut().flatten() {
                peer.flush_out();
            }
            self.surface.flush_out();
            self.server
                .pump_once()
                .map_err(|e| ("pump-server".to_owned(), e))?;
            for peer in self.xx_clients.iter_mut().flatten() {
                peer.read_in();
            }
            self.surface.read_in();
            self.rt
                .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
            self.drain_dbus_signals();
            if pred(self) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err((
                    "sync-timeout".to_owned(),
                    "timed out waiting for compositor/portal sync".to_owned(),
                ));
            }
        }
    }

    fn drain_dbus_signals(&mut self) {
        let stream = &mut self.signal_stream;
        let signals = &mut self.signals;
        self.rt.block_on(async {
            for _ in 0..64 {
                let maybe_msg = poll_fn(|cx| match Pin::new(&mut *stream).poll_next(cx) {
                    Poll::Ready(item) => Poll::Ready(item),
                    Poll::Pending => Poll::Ready(None),
                })
                .await;
                let Some(Ok(msg)) = maybe_msg else {
                    break;
                };
                let member = msg
                    .header()
                    .member()
                    .map(|m| m.to_string())
                    .unwrap_or_default();
                match member.as_str() {
                    "Activated" => {
                        if let Ok((sess, id, ts, opts)) = msg.body().deserialize::<(
                            OwnedObjectPath,
                            String,
                            u64,
                            HashMap<String, OwnedValue>,
                        )>() {
                            let token = opts
                                .get("activation_token")
                                .and_then(|v| <&str>::try_from(v).ok())
                                .unwrap_or("")
                                .to_owned();
                            signals.activated.push((sess.to_string(), id, ts, token));
                        }
                    }
                    "Deactivated" => {
                        if let Ok((sess, id, ts, _opts)) = msg.body().deserialize::<(
                            OwnedObjectPath,
                            String,
                            u64,
                            HashMap<String, OwnedValue>,
                        )>() {
                            signals.deactivated.push((sess.to_string(), id, ts));
                        }
                    }
                    "ShortcutsChanged" => {
                        if let Some((sess, list)) = decode_changed_shortcuts(&msg.body()) {
                            signals.changed.push((sess, list));
                        }
                    }
                    _ => {}
                }
            }
        });
    }

    fn clear_all_observed(&mut self) {
        for peer in self.xx_clients.iter_mut().flatten() {
            peer.clear_all_events();
        }
        self.surface.clear_input();
        self.signals.clear();
    }

    fn verify_invariants(&mut self) -> Result<(), (String, String)> {
        let summaries = self.server.state.hotkeys.summaries();
        let actual_count = self.server.state.hotkeys.len();
        if summaries.len() != actual_count {
            return Err((
                "summary-count-mismatch".to_owned(),
                format!("summaries={} engine.len={actual_count}", summaries.len()),
            ));
        }
        let mut seen_triggers = BTreeSet::new();
        for s in &summaries {
            if !seen_triggers.insert(s.trigger.clone()) {
                return Err((
                    "duplicate-active-trigger".to_owned(),
                    format!("engine allowed duplicate active trigger {}", s.trigger),
                ));
            }
        }
        if actual_count != self.bindings.len() {
            return Err((
                "binding-count-drift".to_owned(),
                format!(
                    "compositor has {actual_count} hotkeys ({summaries:?}), model expects {} ({:?})",
                    self.bindings.len(),
                    self.bindings
                ),
            ));
        }
        for (trig, mb) in &self.bindings {
            let expected_src = match mb.owner {
                Owner::Xx { .. } => AppHotkeySource::XxHotkey,
                Owner::Portal { .. } => AppHotkeySource::Portal,
            };
            let found = summaries.iter().find(|s| s.trigger == trig.as_portal_str());
            let Some(summary) = found else {
                return Err((
                    "missing-model-hotkey".to_owned(),
                    format!("expected {mb:?} in compositor summaries={summaries:?}"),
                ));
            };
            if summary.source != expected_src {
                return Err((
                    "source-mismatch".to_owned(),
                    format!(
                        "trigger {}: expected {expected_src:?}, got {:?}",
                        trig.as_portal_str(),
                        summary.source
                    ),
                ));
            }
        }
        let expected_portal_sess = self.portal_sessions.len();
        let actual_portal_sess = self.server.state.portal_bridge.hotkey_session_count();
        if actual_portal_sess != expected_portal_sess {
            return Err((
                "portal-session-count-drift".to_owned(),
                format!(
                    "compositor portal_sessions={actual_portal_sess}, model={expected_portal_sess}"
                ),
            ));
        }
        if self.backend.active_session_count() != expected_portal_sess {
            return Err((
                "backend-session-count-drift".to_owned(),
                format!(
                    "backend active_session_count={}, model={expected_portal_sess}",
                    self.backend.active_session_count()
                ),
            ));
        }
        if self.server.state.is_session_locked() != self.locked {
            return Err((
                "lock-state-drift".to_owned(),
                format!(
                    "compositor locked={}, model={}",
                    self.server.state.is_session_locked(),
                    self.locked
                ),
            ));
        }
        let cfg = self.store.load();
        for s in &summaries {
            if s.source == AppHotkeySource::Portal
                && cfg
                    .get(&s.app_id, &s.shortcut_id)
                    .is_some_and(|e| !e.enabled)
            {
                return Err((
                    "revoked-portal-active".to_owned(),
                    format!(
                        "disabled/revoked portal shortcut {}::{} ({}) is active in compositor!",
                        s.app_id, s.shortcut_id, s.trigger
                    ),
                ));
            }
        }
        Ok(())
    }

    fn run_action(&mut self, action: GlobalShortcutsAction) -> Result<(), (String, String)> {
        match action {
            GlobalShortcutsAction::XxConnect { client } => self.act_xx_connect(client),
            GlobalShortcutsAction::XxDisconnect { client } => self.act_xx_disconnect(client),
            GlobalShortcutsAction::XxBind {
                client,
                slot,
                trigger,
            } => self.act_xx_bind(client, slot, trigger),
            GlobalShortcutsAction::XxDestroy { client, slot } => self.act_xx_destroy(client, slot),
            GlobalShortcutsAction::PortalCreateSession { sess, app } => {
                self.act_portal_create_session(sess, app)
            }
            GlobalShortcutsAction::PortalBindShortcut {
                sess,
                sc,
                trigger,
                prompt,
            } => self.act_portal_bind(sess, sc, trigger, prompt),
            GlobalShortcutsAction::PortalListShortcuts { sess } => self.act_portal_list(sess),
            GlobalShortcutsAction::PortalConfigureShortcuts {
                sess,
                sc,
                trigger,
                prompt,
            } => self.act_portal_configure(sess, sc, trigger, prompt),
            GlobalShortcutsAction::PortalCloseSession { sess } => self.act_portal_close(sess),
            GlobalShortcutsAction::PortalWrongCallerProbe { sess } => {
                self.act_portal_wrong_caller(sess)
            }
            GlobalShortcutsAction::ExternalStoreEdit {
                app,
                sc,
                trigger,
                enabled,
            } => self.act_external_store_edit(app, sc, trigger, enabled),
            GlobalShortcutsAction::SettingsRevoke { trigger } => self.act_settings_revoke(trigger),
            GlobalShortcutsAction::PressKey { key } => self.act_press_key(key),
            GlobalShortcutsAction::ReleaseKey { key } => self.act_release_key(key),
            GlobalShortcutsAction::PressButton { btn } => self.act_press_button(btn),
            GlobalShortcutsAction::ReleaseButton { btn } => self.act_release_button(btn),
            GlobalShortcutsAction::PointerAxisScroll => self.act_pointer_axis(),
            GlobalShortcutsAction::ToggleInhibit => self.act_toggle_inhibit(),
            GlobalShortcutsAction::LockSession => self.act_lock(),
            GlobalShortcutsAction::UnlockSession => self.act_unlock(),
            GlobalShortcutsAction::ToggleOverview => self.act_toggle_overview(),
            GlobalShortcutsAction::ToggleCompositorOverrideF9 { enabled } => {
                self.act_toggle_override_f9(enabled)
            }
            GlobalShortcutsAction::RestartCompositor => self.act_restart_compositor(),
            GlobalShortcutsAction::ProbeSecurityContextGating => {
                probe_security_context_gating(&mut self.server)
            }
            GlobalShortcutsAction::ProbeTriggerPolicyMatrix => {
                probe_trigger_policy_matrix(&mut self.server)
            }
            GlobalShortcutsAction::ProbeRevokeSurvivesRestart => {
                self.act_probe_revoke_survives_restart()
            }
            GlobalShortcutsAction::ProbeBridgeLimitsAndCleanup => {
                probe_bridge_limits_and_cleanup(&mut self.server)
            }
            GlobalShortcutsAction::ProbeStoreAndLifecycleHardening => {
                self.act_probe_store_and_lifecycle_hardening()
            }
        }
    }

    fn act_xx_connect(&mut self, client: u8) -> Result<(), (String, String)> {
        let idx = usize::from(client);
        if self.xx_clients[idx].is_some() {
            return Ok(());
        }
        let app_id = format!("org.xx.Client{idx}");
        let peer =
            XxPeer::connect(&mut self.server, &app_id).map_err(|e| ("xx-connect".to_owned(), e))?;
        self.xx_clients[idx] = Some(peer);
        Ok(())
    }

    fn act_xx_disconnect(&mut self, client: u8) -> Result<(), (String, String)> {
        let idx = usize::from(client);
        if self.xx_clients[idx].take().is_none() {
            return Ok(());
        }
        self.bindings
            .retain(|_, mb| !matches!(mb.owner, Owner::Xx { client: c, .. } if c == client));
        if let Some((_, trig, _)) = self.pending_lone_mod
            && !self.bindings.contains_key(&trig)
        {
            self.pending_lone_mod = None;
        }
        self.pump_all(12)
    }

    fn release_owner_model(&mut self, owner: Owner) -> Option<CanonicalTrigger> {
        let prev = self
            .bindings
            .iter()
            .find(|(_, mb)| mb.owner == owner)
            .map(|(t, _)| *t)?;
        self.bindings.remove(&prev);
        if let Some((_, ltrig, _)) = self.pending_lone_mod
            && ltrig == prev
        {
            self.pending_lone_mod = None;
        }
        Some(prev)
    }

    fn act_xx_bind(
        &mut self,
        client: u8,
        slot: u8,
        spec: TriggerSpec,
    ) -> Result<(), (String, String)> {
        let idx = usize::from(client);
        if self.xx_clients[idx].is_none() {
            self.act_xx_connect(client)?;
        }
        self.clear_all_observed();
        let owner = Owner::Xx { client, slot };
        let prev_held = self
            .bindings
            .values()
            .find(|mb| mb.owner == owner)
            .is_some_and(|mb| mb.held_by_keycode.is_some() || mb.held_by_button.is_some());

        {
            let peer = self.xx_clients[idx].as_mut().expect("connected");
            let mgr = peer.data.xx_mgr.clone().ok_or_else(|| {
                (
                    "xx-no-mgr".to_owned(),
                    "missing xx_hotkey_manager_v1".to_owned(),
                )
            })?;
            let hk = peer
                .slots
                .entry(slot)
                .or_insert_with(|| mgr.create_hotkey(&peer.qh, slot));
            hk.set_description(format!("Slot {slot}"));
            match spec {
                TriggerSpec::CtrlAltM => {
                    hk.set_key_trigger(b'm' as u32, Modifier::Ctrl as u32 | Modifier::Alt as u32);
                }
                TriggerSpec::CtrlAltUpperM => {
                    hk.set_key_trigger(b'M' as u32, Modifier::Ctrl as u32 | Modifier::Alt as u32);
                }
                TriggerSpec::CtrlAltV => {
                    hk.set_key_trigger(b'v' as u32, Modifier::Ctrl as u32 | Modifier::Alt as u32);
                }
                TriggerSpec::LoneShiftL => {
                    hk.set_key_trigger(xkb::keysyms::KEY_Shift_L, 0);
                }
                TriggerSpec::FnF9 => {
                    hk.set_key_trigger(xkb::keysyms::KEY_F9, 0);
                }
                TriggerSpec::BtnSide => {
                    hk.set_button_trigger(kylver_compositor::hotkeys::BTN_SIDE, 0);
                }
                TriggerSpec::BtnExtra => {
                    hk.set_button_trigger(kylver_compositor::hotkeys::BTN_EXTRA, 0);
                }
                TriggerSpec::CompOverview => {
                    hk.set_key_trigger(b'o' as u32, Modifier::Super as u32);
                }
                TriggerSpec::UnsafePrimaryBtn => {
                    hk.set_button_trigger(kylver_compositor::hotkeys::BTN_LEFT, 0);
                }
                TriggerSpec::UnsafeTypingKey => {
                    hk.set_key_trigger(b'a' as u32, 0);
                }
                TriggerSpec::UnsafeDeadKey => {
                    hk.set_key_trigger(0xfe51, 0);
                }
                TriggerSpec::UnknownModBits => {
                    hk.set_key_trigger(b'm' as u32, 0x10 | Modifier::Ctrl as u32);
                }
            }
        }
        self.pump_all(12)?;
        let ev = self.xx_clients[idx]
            .as_mut()
            .expect("connected")
            .drain_slot(slot);

        let expected_err = match spec {
            TriggerSpec::UnsafePrimaryBtn
            | TriggerSpec::UnsafeTypingKey
            | TriggerSpec::UnsafeDeadKey => Some(XxDenyReason::NotPermitted),
            TriggerSpec::UnknownModBits => Some(XxDenyReason::Unknown),
            TriggerSpec::CompOverview => Some(XxDenyReason::AlreadyBound),
            TriggerSpec::FnF9 if self.override_f9 => Some(XxDenyReason::AlreadyBound),
            _ => match spec.canonical() {
                Some(trig) if self.bindings.get(&trig).is_some_and(|mb| mb.owner != owner) => {
                    Some(XxDenyReason::AlreadyBound)
                }
                _ => None,
            },
        };

        let _ = self.release_owner_model(owner);
        if let Some(reason) = expected_err {
            if !ev.revoked.iter().any(|(c, _)| *c == reason as u32) {
                return Err((
                    "xx-bind-expected-deny".to_owned(),
                    format!("xx bind {spec:?} expected {reason:?}, got {:?}", ev.revoked),
                ));
            }
            if prev_held && ev.released.len() != 1 {
                return Err((
                    "xx-replace-missing-release".to_owned(),
                    format!(
                        "replacing held trigger must emit 1 released, got {:?}",
                        ev.released
                    ),
                ));
            }
        } else {
            let trig = spec.canonical().expect("canonical trigger");
            if !ev.revoked.is_empty() {
                return Err((
                    "xx-bind-unexpected-revoke".to_owned(),
                    format!("xx bind {spec:?} unexpectedly revoked: {:?}", ev.revoked),
                ));
            }
            if prev_held && ev.released.len() != 1 {
                return Err((
                    "xx-replace-missing-release".to_owned(),
                    format!(
                        "replacing held trigger must emit 1 released, got {:?}",
                        ev.released
                    ),
                ));
            }
            self.bindings.insert(
                trig,
                ModelBinding {
                    owner,
                    trigger: trig,
                    held_by_keycode: None,
                    held_by_button: None,
                },
            );
        }
        Ok(())
    }

    fn act_xx_destroy(&mut self, client: u8, slot: u8) -> Result<(), (String, String)> {
        let idx = usize::from(client);
        let Some(peer) = self.xx_clients[idx].as_mut() else {
            return Ok(());
        };
        let Some(hk) = peer.slots.remove(&slot) else {
            return Ok(());
        };
        hk.destroy();
        let _ = self.release_owner_model(Owner::Xx { client, slot });
        self.pump_all(12)
    }

    fn act_portal_create_session(
        &mut self,
        sess: u8,
        app: PortalApp,
    ) -> Result<(), (String, String)> {
        if self.portal_sessions.contains_key(&sess) {
            return Ok(());
        }
        let seq = self.next_id();
        let req_path = validate_object_path(&format!(
            "/org/freedesktop/portal/desktop/request/1/cs_{seq}"
        ))
        .expect("req path");
        let sess_path = validate_object_path(&format!(
            "/org/freedesktop/portal/desktop/session/1/s_{sess}_{seq}"
        ))
        .expect("sess path");
        let conn_idx = usize::from(sess) % self.caller_conns.len();
        let conn = self.caller_conns[conn_idx].clone();
        let bus_name = conn.unique_name().map(|s| s.to_string()).ok_or_else(|| {
            (
                "dbus-no-name".to_owned(),
                "caller missing unique name".to_owned(),
            )
        })?;
        let app_id = app.app_id().to_owned();
        let sp = sess_path.clone();
        let code = self
            .rt
            .block_on(async move {
                let proxy =
                    DbusProxy::new(&conn, PORTAL_BUS_NAME, PORTAL_OBJECT_PATH, GS_INTERFACE)
                        .await?;
                let (code, _): (u32, HashMap<String, OwnedValue>) = proxy
                    .call(
                        "CreateSession",
                        &(req_path, sp, app_id, HashMap::<String, OwnedValue>::new()),
                    )
                    .await?;
                Ok::<u32, zbus::Error>(code)
            })
            .map_err(|e| ("portal-create-session".to_owned(), e.to_string()))?;
        if code != PORTAL_RESPONSE_SUCCESS {
            return Err((
                "portal-create-failed".to_owned(),
                format!("CreateSession returned {code}"),
            ));
        }
        self.portal_sessions.insert(
            sess,
            ModelPortalSession {
                app,
                session_path: sess_path,
                owner_conn_idx: conn_idx,
                owner_bus_name: bus_name,
                bindings: BTreeMap::new(),
            },
        );
        self.pump_until_pred(SYNC_TIMEOUT, |app_state| {
            app_state.server.state.portal_bridge.hotkey_session_count()
                == app_state.portal_sessions.len()
        })
    }

    fn act_portal_bind(
        &mut self,
        sess: u8,
        sc: PortalShortcutSlot,
        spec: TriggerSpec,
        prompt: PromptMode,
    ) -> Result<(), (String, String)> {
        let Some(ms) = self.portal_sessions.get(&sess).cloned() else {
            return Ok(());
        };
        self.clear_all_observed();
        self.prompt.set(prompt);
        let cfg_before = self.store.load();
        let saved_entry = cfg_before.get(ms.app.app_id(), sc.id()).cloned();
        let will_prompt = saved_entry.is_none();

        let seq = self.next_id();
        let req_path = validate_object_path(&format!(
            "/org/freedesktop/portal/desktop/request/1/bs_{seq}"
        ))
        .expect("req path");
        let mut opts = HashMap::new();
        opts.insert(
            "description".to_owned(),
            OwnedValue::from(Str::from(format!("{} {}", ms.app.app_id(), sc.id()))),
        );
        opts.insert(
            "preferred_trigger".to_owned(),
            OwnedValue::from(Str::from(spec.portal_str().to_owned())),
        );
        let conn = self.caller_conns[ms.owner_conn_idx].clone();
        let sp = ms.session_path.clone();
        let sc_id = sc.id().to_owned();
        let (code, _results) = self
            .rt
            .block_on(async move {
                let proxy =
                    DbusProxy::new(&conn, PORTAL_BUS_NAME, PORTAL_OBJECT_PATH, GS_INTERFACE)
                        .await?;
                proxy
                    .call::<_, _, (u32, HashMap<String, OwnedValue>)>(
                        "BindShortcuts",
                        &(
                            req_path,
                            sp,
                            vec![(sc_id, opts)],
                            String::new(),
                            HashMap::<String, OwnedValue>::new(),
                        ),
                    )
                    .await
            })
            .map_err(|e| ("portal-bind-dbus".to_owned(), e.to_string()))?;

        if will_prompt && matches!(prompt, PromptMode::Cancel | PromptMode::Unavailable) {
            if code != PORTAL_RESPONSE_CANCELLED {
                return Err((
                    "prompt-not-fail-closed".to_owned(),
                    format!("expected CANCELLED for prompt={prompt:?}, got {code}"),
                ));
            }
            return Ok(());
        }
        if code != PORTAL_RESPONSE_SUCCESS {
            return Err((
                "portal-bind-failed".to_owned(),
                format!("BindShortcuts returned unexpected code {code}"),
            ));
        }

        let effective_canon = if will_prompt {
            match prompt {
                PromptMode::Disable => None,
                PromptMode::RebindToV => Some(CanonicalTrigger::CtrlAltV),
                _ => spec.canonical(),
            }
        } else {
            let saved = saved_entry.expect("saved");
            if !saved.enabled {
                None
            } else {
                CanonicalTrigger::ALL
                    .iter()
                    .copied()
                    .find(|t| t.as_portal_str().eq_ignore_ascii_case(saved.trigger.trim()))
            }
        };

        if let Some(m) = self.portal_sessions.get_mut(&sess) {
            m.bindings.clear();
            if let Some(trig) = effective_canon {
                m.bindings.insert(sc, trig);
            }
        }
        self.sync_app_sessions_from_backend(Some(ms.app), Some(sess))?;
        Ok(())
    }

    fn sync_portal_model_with_actual(&mut self, sess: u8) {
        let Some(app_id) = self.portal_sessions.get(&sess).map(|ms| ms.app.app_id()) else {
            return;
        };
        let active_keys: BTreeSet<(String, String, String)> = self
            .server
            .state
            .hotkeys
            .summaries()
            .into_iter()
            .filter(|s| s.source == AppHotkeySource::Portal)
            .map(|s| (s.app_id, s.shortcut_id, s.trigger))
            .collect();
        self.bindings.retain(|trig, mb| match mb.owner {
            Owner::Portal { sess: s, sc } if s == sess => active_keys.contains(&(
                app_id.to_owned(),
                sc.id().to_owned(),
                trig.as_portal_str().to_owned(),
            )),
            _ => true,
        });
    }

    fn act_portal_list(&mut self, sess: u8) -> Result<(), (String, String)> {
        let Some(ms) = self.portal_sessions.get(&sess).cloned() else {
            return Ok(());
        };
        let seq = self.next_id();
        let req_path = validate_object_path(&format!(
            "/org/freedesktop/portal/desktop/request/1/ls_{seq}"
        ))
        .expect("req path");
        let conn = self.caller_conns[ms.owner_conn_idx].clone();
        let sp = ms.session_path.clone();
        let (code, results) = self
            .rt
            .block_on(async move {
                let proxy =
                    DbusProxy::new(&conn, PORTAL_BUS_NAME, PORTAL_OBJECT_PATH, GS_INTERFACE)
                        .await?;
                proxy
                    .call::<_, _, (u32, HashMap<String, OwnedValue>)>(
                        "ListShortcuts",
                        &(req_path, sp),
                    )
                    .await
            })
            .map_err(|e| ("portal-list-dbus".to_owned(), e.to_string()))?;
        if code != PORTAL_RESPONSE_SUCCESS {
            return Err((
                "portal-list-failed".to_owned(),
                format!("ListShortcuts returned {code}"),
            ));
        }
        let listed = decode_list_response(&results);
        let backend_listed: BTreeMap<String, String> = self
            .backend
            .shortcuts_for_session(ms.session_path.as_str())
            .unwrap_or_default()
            .into_iter()
            .map(|sc| (sc.id, sc.trigger_description))
            .collect();
        if listed != backend_listed {
            return Err((
                "portal-list-mismatch".to_owned(),
                format!("D-Bus ListShortcuts={listed:?}, backend={backend_listed:?}"),
            ));
        }
        Ok(())
    }

    fn act_portal_configure(
        &mut self,
        sess: u8,
        _sc: PortalShortcutSlot,
        _trigger: TriggerSpec,
        prompt: PromptMode,
    ) -> Result<(), (String, String)> {
        let Some(ms) = self.portal_sessions.get(&sess).cloned() else {
            return Ok(());
        };
        self.clear_all_observed();
        self.prompt.set(prompt);
        let ctx_conn = self._service_conn.clone();
        let backend = self.backend.clone();
        let bus = ms.owner_bus_name.clone();
        let sp = ms.session_path.clone();
        let ok = self.rt.block_on(async move {
            let ctx = PortalCallContext {
                connection: Some(&ctx_conn),
                caller_bus_name: Some(bus.as_str()),
            };
            backend
                .configure_shortcuts_and_wait(ctx, sp, String::new(), HashMap::new())
                .await
        });
        let expected_ok = matches!(
            prompt,
            PromptMode::Approve | PromptMode::RebindToV | PromptMode::Disable
        );
        if ok != expected_ok {
            return Err((
                "configure-outcome-mismatch".to_owned(),
                format!("ConfigureShortcuts prompt={prompt:?}: expected {expected_ok}, got {ok}"),
            ));
        }
        if ok {
            self.sync_app_sessions_from_backend(Some(ms.app), Some(sess))?;
            if !self
                .signals
                .changed
                .iter()
                .any(|(s, _)| s == ms.session_path.as_str())
            {
                return Err((
                    "missing-shortcuts-changed".to_owned(),
                    "ConfigureShortcuts success did not emit ShortcutsChanged".to_owned(),
                ));
            }
        }
        Ok(())
    }

    fn act_portal_close(&mut self, sess: u8) -> Result<(), (String, String)> {
        let Some(ms) = self.portal_sessions.remove(&sess) else {
            return Ok(());
        };
        let conn = self.caller_conns[ms.owner_conn_idx].clone();
        let sp = ms.session_path.clone();
        self.rt
            .block_on(async move {
                let proxy = DbusProxy::new(&conn, PORTAL_BUS_NAME, sp, SESSION_INTERFACE).await?;
                proxy.call::<_, _, ()>("Close", &()).await
            })
            .map_err(|e| ("portal-close-dbus".to_owned(), e.to_string()))?;
        self.bindings
            .retain(|_, mb| !matches!(mb.owner, Owner::Portal { sess: s, .. } if s == sess));
        self.pump_until_pred(SYNC_TIMEOUT, |app_state| {
            app_state.server.state.portal_bridge.hotkey_session_count()
                == app_state.portal_sessions.len()
        })
    }

    fn act_portal_wrong_caller(&mut self, sess: u8) -> Result<(), (String, String)> {
        let Some(ms) = self.portal_sessions.get(&sess).cloned() else {
            return Ok(());
        };
        let other_idx = (ms.owner_conn_idx + 1) % self.caller_conns.len();
        let conn = self.caller_conns[other_idx].clone();
        let sp = ms.session_path.clone();
        let seq = self.next_id();
        let req_path = validate_object_path(&format!(
            "/org/freedesktop/portal/desktop/request/1/wc_{seq}"
        ))
        .expect("req path");
        let code = self
            .rt
            .block_on(async move {
                let proxy =
                    DbusProxy::new(&conn, PORTAL_BUS_NAME, PORTAL_OBJECT_PATH, GS_INTERFACE)
                        .await?;
                let (code, _): (u32, HashMap<String, OwnedValue>) =
                    proxy.call("ListShortcuts", &(req_path, sp)).await?;
                Ok::<u32, zbus::Error>(code)
            })
            .map_err(|e| ("wrong-caller-dbus".to_owned(), e.to_string()))?;
        if code != PORTAL_RESPONSE_OTHER {
            return Err((
                "wrong-caller-allowed".to_owned(),
                format!("wrong caller ListShortcuts expected OTHER (2), got {code}"),
            ));
        }
        Ok(())
    }

    fn act_external_store_edit(
        &mut self,
        app: PortalApp,
        sc: PortalShortcutSlot,
        trigger: CanonicalTrigger,
        enabled: bool,
    ) -> Result<(), (String, String)> {
        self.clear_all_observed();
        let cfg = self
            .store
            .update(|c| {
                c.upsert_shortcut(
                    app.app_id(),
                    sc.id(),
                    format!("Edited {}", sc.id()),
                    trigger.as_portal_str().to_owned(),
                    enabled,
                );
            })
            .map_err(|e| ("store-update".to_owned(), e.to_string()))?;
        let reloaded = self.store.reload_if_changed();
        if reloaded.is_some() {
            return Err((
                "store-fingerprint-stale".to_owned(),
                "store.update should have refreshed last_fingerprint".to_owned(),
            ));
        }
        let svc_conn = self._service_conn.clone();
        self.rt.block_on(async {
            self.backend
                .reconcile_sessions_from_config(Some(&svc_conn), &cfg)
                .await;
        });
        self.sync_app_sessions_from_backend(None, None)
    }

    fn sync_app_sessions_from_backend(
        &mut self,
        app: Option<PortalApp>,
        cleared_sess: Option<u8>,
    ) -> Result<(), (String, String)> {
        let affected: Vec<u8> = self
            .portal_sessions
            .iter()
            .filter(|(_, ms)| app.is_none_or(|target| ms.app == target))
            .map(|(k, _)| *k)
            .collect();
        for sess in &affected {
            let actual = self
                .backend
                .shortcuts_for_session(self.portal_sessions[sess].session_path.as_str())
                .unwrap_or_default();
            let mut next_b = BTreeMap::new();
            for entry in &actual {
                let slot = if entry.id == "ptt" {
                    PortalShortcutSlot::Ptt
                } else {
                    PortalShortcutSlot::Overlay
                };
                if let Some(t) = CanonicalTrigger::ALL.iter().copied().find(|t| {
                    t.as_portal_str()
                        .eq_ignore_ascii_case(entry.trigger_description.trim())
                }) {
                    next_b.insert(slot, t);
                }
            }
            if let Some(m) = self.portal_sessions.get_mut(sess) {
                m.bindings = next_b;
            }
        }
        // Keep existing first-come owners whose binding stayed unchanged before letting siblings claim freed triggers.
        let sessions_ref = &self.portal_sessions;
        self.bindings.retain(|trig, mb| match mb.owner {
            Owner::Portal { sess, sc } if affected.contains(&sess) => sessions_ref
                .get(&sess)
                .and_then(|ms| ms.bindings.get(&sc))
                .is_some_and(|t| t == trig),
            _ => true,
        });
        if let Some(cs) = cleared_sess {
            for mb in self.bindings.values_mut() {
                if matches!(mb.owner, Owner::Portal { sess, .. } if sess == cs) {
                    mb.held_by_keycode = None;
                    mb.held_by_button = None;
                }
            }
        }
        self.pump_all(30)?;
        let active_keys: BTreeSet<(String, String, String)> = self
            .server
            .state
            .hotkeys
            .summaries()
            .into_iter()
            .filter(|s| s.source == AppHotkeySource::Portal)
            .map(|s| (s.app_id, s.shortcut_id, s.trigger))
            .collect();
        for sess in affected {
            let app_id = self.portal_sessions[&sess].app.app_id();
            let desired = self.portal_sessions[&sess].bindings.clone();
            for (sc, trig) in desired {
                let blocked_by_comp = trig == CanonicalTrigger::FnF9 && self.override_f9;
                let key = (
                    app_id.to_owned(),
                    sc.id().to_owned(),
                    trig.as_portal_str().to_owned(),
                );
                if blocked_by_comp
                    || self.bindings.contains_key(&trig)
                    || !active_keys.contains(&key)
                {
                    continue;
                }
                self.bindings.insert(
                    trig,
                    ModelBinding {
                        owner: Owner::Portal { sess, sc },
                        trigger: trig,
                        held_by_keycode: None,
                        held_by_button: None,
                    },
                );
            }
        }
        for sess in self.portal_sessions.keys().copied().collect::<Vec<_>>() {
            self.sync_portal_model_with_actual(sess);
        }
        Ok(())
    }

    fn act_settings_revoke(&mut self, trigger: CanonicalTrigger) -> Result<(), (String, String)> {
        let target_id = self
            .server
            .state
            .hotkeys
            .summaries()
            .into_iter()
            .find(|s| s.trigger == trigger.as_portal_str())
            .map(|s| s.id);
        let Some(raw_id) = target_id else {
            return Ok(());
        };
        let mb = self.bindings.get(&trigger).cloned();
        self.clear_all_observed();
        let response = self
            .server
            .send_ipc(&ControlRequest::Input {
                command: InputCommand::AppShortcutRevoke { id: raw_id },
            })
            .map_err(|e| ("ipc-revoke-send".to_owned(), e))?;
        if self.locked {
            if !matches!(response, ControlResponse::Err { .. }) {
                return Err((
                    "ipc-revoke-allowed-while-locked".to_owned(),
                    format!("AppShortcutRevoke must fail while locked, got {response:?}"),
                ));
            }
            return Ok(());
        }
        if !matches!(response, ControlResponse::Ok { .. }) {
            return Err((
                "ipc-revoke-failed".to_owned(),
                format!("AppShortcutRevoke({raw_id}) failed: {response:?}"),
            ));
        }
        if let Some(Owner::Portal { sess, .. }) = mb.as_ref().map(|m| m.owner)
            && let Some(ms) = self.portal_sessions.get(&sess)
        {
            let target_path = ms.session_path.to_string();
            let _ = self.pump_until_pred(SYNC_TIMEOUT, |app| {
                app.signals.changed.iter().any(|(s, _)| s == &target_path)
            });
        } else {
            self.pump_all(30)?;
        }
        if let Some(mb) = mb {
            match mb.owner {
                Owner::Xx { client, slot } => {
                    let ev = self.xx_clients[usize::from(client)]
                        .as_mut()
                        .expect("client alive")
                        .drain_slot(slot);
                    if !ev
                        .revoked
                        .iter()
                        .any(|(c, _)| *c == XxDenyReason::Revoked as u32)
                    {
                        return Err((
                            "missing-xx-revoke-event".to_owned(),
                            format!("expected xx revoked(2), got {:?}", ev.revoked),
                        ));
                    }
                    if (mb.held_by_keycode.is_some() || mb.held_by_button.is_some())
                        && ev.released.len() != 1
                    {
                        return Err((
                            "missing-revoke-release".to_owned(),
                            format!(
                                "revoking held hotkey must emit released, got {:?}",
                                ev.released
                            ),
                        ));
                    }
                }
                Owner::Portal { sess, sc } => {
                    let ms = self.portal_sessions[&sess].clone();
                    let saved = self.store.load();
                    if let Some(entry) = saved.get(ms.app.app_id(), sc.id())
                        && entry.enabled
                    {
                        return Err((
                            "portal-revoke-not-persisted".to_owned(),
                            "Settings revocation must persist enabled = false in app-shortcuts.toml".to_owned(),
                        ));
                    }
                    if !self
                        .signals
                        .changed
                        .iter()
                        .any(|(s, _)| s == ms.session_path.as_str())
                    {
                        return Err((
                            "portal-revoke-missing-changed".to_owned(),
                            "Settings revocation must emit ShortcutsChanged".to_owned(),
                        ));
                    }
                    if let Some(m) = self.portal_sessions.get_mut(&sess) {
                        m.bindings.remove(&sc);
                    }
                }
            }
            self.bindings.remove(&trigger);
            if let Some((_, lt, _)) = self.pending_lone_mod
                && lt == trigger
            {
                self.pending_lone_mod = None;
            }
        }
        Ok(())
    }

    fn send_key(&mut self, evdev: u32, pressed: bool) {
        let st = if pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        let t = self.next_time();
        self.server
            .state
            .handle_key_event(Keycode::new(evdev + 8), st, t);
    }

    fn act_press_key(&mut self, key: InputKey) -> Result<(), (String, String)> {
        let code = key.evdev_code();
        if self.held_keys.contains(&code) {
            return Ok(());
        }
        self.clear_all_observed();

        let shift_held = self.held_keys.contains(&EV_LEFTSHIFT);
        let needs_ctrl = matches!(key, InputKey::CtrlAltM | InputKey::CtrlAltV);
        let needs_alt = matches!(key, InputKey::CtrlAltM | InputKey::CtrlAltV);
        let needs_meta = matches!(key, InputKey::CompOverview);
        if needs_ctrl {
            if self.ctrl_ref == 0 {
                self.send_key(EV_LEFTCTRL, true);
            }
            self.ctrl_ref += 1;
        }
        if needs_alt {
            if self.alt_ref == 0 {
                self.send_key(EV_LEFTALT, true);
            }
            self.alt_ref += 1;
        }
        if needs_meta {
            if self.meta_ref == 0 {
                self.send_key(EV_LEFTMETA, true);
            }
            self.meta_ref += 1;
        }
        let mods_match = match key {
            InputKey::CtrlAltM | InputKey::CtrlAltV => !shift_held && self.meta_ref == 0,
            InputKey::LoneShiftL => self.ctrl_ref == 0 && self.alt_ref == 0 && self.meta_ref == 0,
            InputKey::FnF9 => {
                !shift_held && self.ctrl_ref == 0 && self.alt_ref == 0 && self.meta_ref == 0
            }
            InputKey::PlainA | InputKey::CompOverview => false,
        };
        let extra_mods_taint =
            needs_ctrl && self.ctrl_ref == 1 || needs_alt && self.alt_ref == 1 || needs_meta;
        if extra_mods_taint && let Some((_, _, ref mut tainted)) = self.pending_lone_mod {
            *tainted = true;
        }
        self.send_key(code, true);
        self.held_keys.insert(code);
        self.pump_all(20)?;

        let active_owner = if mods_match && !self.locked && !self.overview && !self.inhibited {
            key.canonical_trigger()
                .and_then(|t| self.bindings.get(&t).cloned())
        } else {
            None
        };

        if let Some(mb) = active_owner {
            if mb.trigger.is_lone_modifier() {
                self.pending_lone_mod = Some((code, mb.trigger, false));
                if !self
                    .surface
                    .data
                    .key_events
                    .iter()
                    .any(|(k, p)| *k == code && *p)
                {
                    return Err((
                        "lone-mod-consumed".to_owned(),
                        format!(
                            "lone modifier press must be forwarded to focused surface; got {:?}",
                            self.surface.data.key_events
                        ),
                    ));
                }
            } else {
                self.pending_lone_mod = None;
                if let Some(entry) = self.bindings.get_mut(&mb.trigger) {
                    entry.held_by_keycode = Some(code);
                }
                if self
                    .surface
                    .data
                    .key_events
                    .iter()
                    .any(|(k, p)| *k == code && *p)
                {
                    return Err((
                        "hotkey-press-leaked".to_owned(),
                        format!("matched hotkey {key:?} leaked press to focused surface"),
                    ));
                }
                self.assert_owner_triggered(&mb.owner, true)?;
            }
        } else {
            if let Some((_, _, ref mut tainted)) = self.pending_lone_mod {
                *tainted = true;
            }
            if matches!(key, InputKey::CompOverview) && !self.locked {
                self.overview = self.server.state.core.is_overview_active();
                if self.overview {
                    self.inhibited = false;
                } else {
                    self.inhibited = self.surface.data.inhibitor_active;
                }
            } else if matches!(key, InputKey::FnF9) && self.override_f9 && !self.locked {
                self.inhibited = self.surface.data.inhibitor_active;
            }
        }
        Ok(())
    }

    fn act_release_key(&mut self, key: InputKey) -> Result<(), (String, String)> {
        let code = key.evdev_code();
        if !self.held_keys.remove(&code) {
            return Ok(());
        }
        self.clear_all_observed();
        let was_held_hotkey = self
            .bindings
            .values()
            .find(|mb| mb.held_by_keycode == Some(code))
            .cloned();
        let was_lone_mod = self
            .pending_lone_mod
            .filter(|(c, _, _)| *c == code)
            .map(|(_, t, tainted)| (t, tainted));
        if was_lone_mod.is_some() {
            self.pending_lone_mod = None;
        }
        self.send_key(code, false);
        let needs_ctrl = matches!(key, InputKey::CtrlAltM | InputKey::CtrlAltV);
        let needs_alt = matches!(key, InputKey::CtrlAltM | InputKey::CtrlAltV);
        let needs_meta = matches!(key, InputKey::CompOverview);
        if needs_alt {
            self.alt_ref = self.alt_ref.saturating_sub(1);
            if self.alt_ref == 0 {
                self.send_key(EV_LEFTALT, false);
            }
        }
        if needs_ctrl {
            self.ctrl_ref = self.ctrl_ref.saturating_sub(1);
            if self.ctrl_ref == 0 {
                self.send_key(EV_LEFTCTRL, false);
            }
        }
        if needs_meta {
            self.meta_ref = self.meta_ref.saturating_sub(1);
            if self.meta_ref == 0 {
                self.send_key(EV_LEFTMETA, false);
            }
        }
        self.pump_all(20)?;

        if let Some(mb) = was_held_hotkey {
            if let Some(entry) = self.bindings.get_mut(&mb.trigger) {
                entry.held_by_keycode = None;
            }
            if self
                .surface
                .data
                .key_events
                .iter()
                .any(|(k, p)| *k == code && !*p)
            {
                return Err((
                    "hotkey-release-leaked".to_owned(),
                    format!("matched hotkey {key:?} leaked release to focused surface"),
                ));
            }
            self.assert_owner_released(&mb.owner)?;
        } else if let Some((trig, tainted)) = was_lone_mod {
            let should_fire = !tainted
                && !self.locked
                && !self.overview
                && !self.inhibited
                && self.bindings.contains_key(&trig);
            if should_fire {
                let owner = self.bindings[&trig].owner;
                self.assert_owner_triggered(&owner, true)?;
                self.assert_owner_released(&owner)?;
            } else if let Some(mb) = self.bindings.get(&trig) {
                self.assert_owner_no_trigger(&mb.owner)?;
            }
        }
        Ok(())
    }

    fn act_press_button(&mut self, btn: InputButton) -> Result<(), (String, String)> {
        let code = btn.evdev_code();
        if self.held_buttons.contains(&code) {
            return Ok(());
        }
        self.clear_all_observed();
        if let Some((_, _, ref mut tainted)) = self.pending_lone_mod {
            *tainted = true;
        }
        let t = self.next_time();
        self.server
            .state
            .apply_pointer_button(code, ButtonState::Pressed, t);
        self.held_buttons.insert(code);
        self.pump_all(20)?;

        // Button hotkeys ignore keyboard-shortcuts-inhibit-v1 (#881), respect lock, overview (#911 L1), and exact modifiers.
        let no_mods = !self.held_keys.contains(&EV_LEFTSHIFT)
            && self.ctrl_ref == 0
            && self.alt_ref == 0
            && self.meta_ref == 0;
        let active_owner = if !self.locked && !self.overview && no_mods {
            btn.canonical_trigger()
                .and_then(|tr| self.bindings.get(&tr).cloned())
        } else {
            None
        };
        if let Some(mb) = active_owner {
            self.suppressed_held_buttons.insert(code);
            if let Some(entry) = self.bindings.get_mut(&mb.trigger) {
                entry.held_by_button = Some(code);
            }
            if self
                .surface
                .data
                .button_events
                .iter()
                .any(|(b, p)| *b == code && *p)
            {
                return Err((
                    "button-hotkey-leaked".to_owned(),
                    format!("button hotkey {btn:?} leaked press to focused surface"),
                ));
            }
            self.assert_owner_triggered(&mb.owner, true)?;
        }
        Ok(())
    }

    fn act_release_button(&mut self, btn: InputButton) -> Result<(), (String, String)> {
        let code = btn.evdev_code();
        if !self.held_buttons.remove(&code) {
            return Ok(());
        }
        self.clear_all_observed();
        let was_suppressed = self.suppressed_held_buttons.remove(&code);
        let was_held_hotkey = self
            .bindings
            .values()
            .find(|mb| mb.held_by_button == Some(code))
            .cloned();
        let t = self.next_time();
        self.server
            .state
            .apply_pointer_button(code, ButtonState::Released, t);
        self.pump_all(20)?;

        if let Some(mb) = was_held_hotkey {
            if let Some(entry) = self.bindings.get_mut(&mb.trigger) {
                entry.held_by_button = None;
            }
            if self
                .surface
                .data
                .button_events
                .iter()
                .any(|(b, p)| *b == code && !*p)
            {
                return Err((
                    "button-release-leaked".to_owned(),
                    format!("button hotkey {btn:?} leaked release to focused surface"),
                ));
            }
            self.assert_owner_released(&mb.owner)?;
        } else if was_suppressed
            && self
                .surface
                .data
                .button_events
                .iter()
                .any(|(b, p)| *b == code && !*p)
        {
            return Err((
                "orphan-button-release-leaked".to_owned(),
                format!(
                    "button {btn:?} released after lock/revoke/unbind leaked orphan release to focused surface"
                ),
            ));
        }
        Ok(())
    }

    fn act_pointer_axis(&mut self) -> Result<(), (String, String)> {
        if let Some((_, _, ref mut tainted)) = self.pending_lone_mod {
            *tainted = true;
        }
        let t = self.next_time();
        inject_pointer_axis(&mut self.server.state, t);
        self.pump_all(10)
    }

    fn act_toggle_inhibit(&mut self) -> Result<(), (String, String)> {
        if self.locked || self.overview {
            return Ok(());
        }
        let next = !self.inhibited;
        if next && self.server.state.keyboard.current_focus().is_none() {
            return Ok(());
        }
        self.surface
            .set_inhibit(next)
            .map_err(|e| ("toggle-inhibit".to_owned(), e))?;
        self.pump_all(15)?;
        self.inhibited = self.surface.data.inhibitor_active;
        if self.inhibited != next {
            return Err((
                "inhibit-state-mismatch".to_owned(),
                format!("expected inhibitor_active={next}, got {}", self.inhibited),
            ));
        }
        Ok(())
    }

    fn act_lock(&mut self) -> Result<(), (String, String)> {
        if self.locked {
            return Ok(());
        }
        self.clear_all_observed();
        let held_snapshot: Vec<ModelBinding> = self
            .bindings
            .values()
            .filter(|mb| mb.held_by_keycode.is_some() || mb.held_by_button.is_some())
            .cloned()
            .collect();
        self.server.state.dispatch(Action::LockSession);
        self.locked = true;
        self.inhibited = false;
        self.pending_lone_mod = None;
        for mb in self.bindings.values_mut() {
            mb.held_by_keycode = None;
            mb.held_by_button = None;
        }
        self.pump_all(25)?;
        for mb in &held_snapshot {
            self.assert_owner_released(&mb.owner)?;
        }
        Ok(())
    }

    fn act_unlock(&mut self) -> Result<(), (String, String)> {
        if !self.locked {
            return Ok(());
        }
        self.server.state.dispatch(Action::SessionUnlocked);
        self.locked = false;
        self.pump_all(15)?;
        self.inhibited = self.surface.data.inhibitor_active;
        Ok(())
    }

    fn act_toggle_overview(&mut self) -> Result<(), (String, String)> {
        if self.locked {
            return Ok(());
        }
        self.server.state.dispatch(Action::ToggleOverview);
        self.overview = self.server.state.core.is_overview_active();
        if self.overview {
            self.inhibited = false;
            self.pending_lone_mod = None;
        }
        self.pump_all(12)
    }

    fn act_toggle_override_f9(&mut self, enabled: bool) -> Result<(), (String, String)> {
        if self.locked {
            let reload_res = self
                .server
                .send_ipc(&ControlRequest::WorkflowReload)
                .map_err(|e| ("ipc-reload-send".to_owned(), e))?;
            if !matches!(reload_res, ControlResponse::Err { .. }) {
                return Err((
                    "ipc-reload-allowed-while-locked".to_owned(),
                    format!("WorkflowReload must fail while locked, got {reload_res:?}"),
                ));
            }
            return Ok(());
        }
        let content = if enabled {
            "[bindings]\noverview_toggle = \"Mod+O\"\nwindow_stash_toggle = \"F9\"\n"
        } else {
            "[bindings]\noverview_toggle = \"Mod+O\"\n"
        };
        std::fs::write(&self.keybinds_path, content)
            .map_err(|e| ("write-keybinds".to_owned(), e.to_string()))?;
        self.clear_all_observed();
        let reload_res = self
            .server
            .send_ipc(&ControlRequest::WorkflowReload)
            .map_err(|e| ("ipc-reload-send".to_owned(), e))?;
        if !matches!(reload_res, ControlResponse::Ok { .. }) {
            return Err((
                "ipc-reload-failed".to_owned(),
                format!("WorkflowReload failed: {reload_res:?}"),
            ));
        }
        self.override_f9 = enabled;
        self.pump_all(25)?;
        if enabled && let Some(mb) = self.bindings.remove(&CanonicalTrigger::FnF9) {
            if let Some((_, lt, _)) = self.pending_lone_mod
                && lt == CanonicalTrigger::FnF9
            {
                self.pending_lone_mod = None;
            }
            match mb.owner {
                Owner::Xx { client, slot } => {
                    let ev = self.xx_clients[usize::from(client)]
                        .as_mut()
                        .expect("alive")
                        .drain_slot(slot);
                    if !ev
                        .revoked
                        .iter()
                        .any(|(c, _)| *c == XxDenyReason::AlreadyBound as u32)
                    {
                        return Err((
                            "reload-missing-xx-revoke".to_owned(),
                            format!("expected already_bound on reload, got {:?}", ev.revoked),
                        ));
                    }
                }
                Owner::Portal { sess, .. } => {
                    let ms = &self.portal_sessions[&sess];
                    if !self
                        .signals
                        .changed
                        .iter()
                        .any(|(s, _)| s == ms.session_path.as_str())
                    {
                        return Err((
                            "reload-missing-portal-changed".to_owned(),
                            "compositor bind override did not emit ShortcutsChanged".to_owned(),
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    fn act_restart_compositor(&mut self) -> Result<(), (String, String)> {
        self.xx_clients = (0..XX_CLIENT_COUNT).map(|_| None).collect();
        self.pending_lone_mod = None;
        self.held_keys.clear();
        self.held_buttons.clear();
        self.suppressed_held_buttons.clear();
        self.ctrl_ref = 0;
        self.alt_ref = 0;
        self.meta_ref = 0;
        self.locked = false;
        self.inhibited = false;
        self.overview = false;
        self.bindings.clear();

        self.surface.teardown(&mut self.server);
        let prev_connects = self.wayland.connect_count();
        let seq = self.next_server_id;
        self.next_server_id += 1;
        self.server
            .restart_in_place(
                self.keybinds_path.clone(),
                self.settings_sock_path.clone(),
                &format!("tear-gs-{seq}"),
            )
            .map_err(|e| ("restart-compositor".to_owned(), e))?;
        self.surface = SurfacePeer::connect_and_focus(&mut self.server)
            .map_err(|e| ("restart-surface".to_owned(), e))?;

        let expected_sessions = self.portal_sessions.len();
        self.pump_until_pred(SYNC_TIMEOUT, |app| {
            app.wayland.connect_count() > prev_connects
                && app.wayland.has_bridge_manager()
                && app.server.state.portal_bridge.hotkey_session_count() == expected_sessions
        })?;

        self.pump_all(30)?;
        let summaries = self.server.state.hotkeys.summaries();
        let cfg = self.store.load();
        for s in &summaries {
            if s.source == AppHotkeySource::Portal {
                let saved = cfg.get(&s.app_id, &s.shortcut_id);
                if saved.is_some_and(|e| !e.enabled) {
                    return Err((
                        "revoked-portal-resurrected".to_owned(),
                        format!(
                            "revoked shortcut {}::{} ({}) was resurrected after compositor restart!",
                            s.app_id, s.shortcut_id, s.trigger
                        ),
                    ));
                }
                if let Some((&sess, sc)) = self.portal_sessions.iter().find_map(|(sess, ms)| {
                    if ms.app.app_id() != s.app_id {
                        return None;
                    }
                    let slot = if s.shortcut_id == "ptt" {
                        PortalShortcutSlot::Ptt
                    } else if s.shortcut_id == "overlay" {
                        PortalShortcutSlot::Overlay
                    } else {
                        return None;
                    };
                    let trig = ms.bindings.get(&slot)?;
                    (trig.as_portal_str() == s.trigger).then_some((sess, slot))
                }) && let Some(trig) = self.portal_sessions[&sess].bindings.get(&sc).copied()
                {
                    self.bindings.insert(
                        trig,
                        ModelBinding {
                            owner: Owner::Portal { sess, sc },
                            trigger: trig,
                            held_by_keycode: None,
                            held_by_button: None,
                        },
                    );
                }
            }
        }
        Ok(())
    }

    fn act_probe_revoke_survives_restart(&mut self) -> Result<(), (String, String)> {
        if self.locked
            || self.override_f9
            || self.bindings.contains_key(&CanonicalTrigger::BtnExtra)
            || self.portal_sessions.contains_key(&0)
            || self
                .store
                .load()
                .get(PortalApp::Alpha.app_id(), PortalShortcutSlot::Overlay.id())
                .is_some()
        {
            return Ok(());
        }
        self.act_portal_create_session(0, PortalApp::Alpha)?;
        self.act_portal_bind(
            0,
            PortalShortcutSlot::Overlay,
            TriggerSpec::BtnExtra,
            PromptMode::Approve,
        )?;
        self.act_settings_revoke(CanonicalTrigger::BtnExtra)?;
        self.act_restart_compositor()
    }

    fn assert_owner_triggered(
        &self,
        owner: &Owner,
        expect_token: bool,
    ) -> Result<(), (String, String)> {
        match *owner {
            Owner::Xx { client, slot } => {
                let ev = self.xx_clients[usize::from(client)]
                    .as_ref()
                    .and_then(|p| p.data.slot_events.get(&slot));
                let ok = ev.is_some_and(|e| {
                    e.triggered.len() == 1 && (!expect_token || !e.triggered[0].1.is_empty())
                });
                if !ok {
                    return Err((
                        "missing-xx-trigger".to_owned(),
                        format!(
                            "expected xx trigger on c{client}/s{slot}, got {:?}",
                            ev.map(|e| &e.triggered)
                        ),
                    ));
                }
            }
            Owner::Portal { sess, sc } => {
                let ms = &self.portal_sessions[&sess];
                let matches: Vec<_> = self
                    .signals
                    .activated
                    .iter()
                    .filter(|(s, id, _, _)| s == ms.session_path.as_str() && id == sc.id())
                    .collect();
                if matches.len() != 1 || (expect_token && matches[0].3.is_empty()) {
                    return Err((
                        "missing-portal-activated".to_owned(),
                        format!(
                            "expected D-Bus Activated for {}/{} with token={expect_token}, got {:?}",
                            ms.session_path,
                            sc.id(),
                            self.signals.activated
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    fn assert_owner_released(&self, owner: &Owner) -> Result<(), (String, String)> {
        match *owner {
            Owner::Xx { client, slot } => {
                let ev = self.xx_clients[usize::from(client)]
                    .as_ref()
                    .and_then(|p| p.data.slot_events.get(&slot));
                if !ev.is_some_and(|e| e.released.len() == 1) {
                    return Err((
                        "missing-xx-release".to_owned(),
                        format!(
                            "expected xx released on c{client}/s{slot}, got {:?}",
                            ev.map(|e| &e.released)
                        ),
                    ));
                }
            }
            Owner::Portal { sess, sc } => {
                let ms = &self.portal_sessions[&sess];
                let count = self
                    .signals
                    .deactivated
                    .iter()
                    .filter(|(s, id, _)| s == ms.session_path.as_str() && id == sc.id())
                    .count();
                if count != 1 {
                    return Err((
                        "missing-portal-deactivated".to_owned(),
                        format!(
                            "expected D-Bus Deactivated for {}/{}, got {:?}",
                            ms.session_path,
                            sc.id(),
                            self.signals.deactivated
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    fn assert_owner_no_trigger(&self, owner: &Owner) -> Result<(), (String, String)> {
        match *owner {
            Owner::Xx { client, slot } => {
                let ev = self.xx_clients[usize::from(client)]
                    .as_ref()
                    .and_then(|p| p.data.slot_events.get(&slot));
                if ev.is_some_and(|e| !e.triggered.is_empty() || !e.released.is_empty()) {
                    return Err((
                        "unexpected-xx-trigger".to_owned(),
                        format!(
                            "tainted/suppressed lone mod fired on c{client}/s{slot}: {:?}",
                            ev.map(|e| (&e.triggered, &e.released))
                        ),
                    ));
                }
            }
            Owner::Portal { sess, sc } => {
                let ms = &self.portal_sessions[&sess];
                if self
                    .signals
                    .activated
                    .iter()
                    .any(|(s, id, _, _)| s == ms.session_path.as_str() && id == sc.id())
                {
                    return Err((
                        "unexpected-portal-trigger".to_owned(),
                        format!("unexpected Activated for {}/{}", ms.session_path, sc.id()),
                    ));
                }
            }
        }
        Ok(())
    }

    fn act_probe_store_and_lifecycle_hardening(&mut self) -> Result<(), (String, String)> {
        if self.hardening_probed {
            return Ok(());
        }
        self.hardening_probed = true;
        struct WaitCancelPrompt {
            entered: Arc<tokio::sync::Notify>,
            cancelled: Arc<std::sync::atomic::AtomicBool>,
        }
        impl GlobalShortcutsPromptClient for WaitCancelPrompt {
            fn prompt_shortcuts<'a>(
                &'a self,
                _request_id: &'a str,
                _app_id: &'a str,
                _configure_only: bool,
                _items: &'a [ShortcutApprovalItem],
                cancel_token: &'a RequestCancelToken,
            ) -> PromptFuture<'a, Result<Option<Vec<ShortcutApprovalDecision>>, ShortcutsPromptError>>
            {
                let entered = Arc::clone(&self.entered);
                let cancelled = Arc::clone(&self.cancelled);
                Box::pin(async move {
                    entered.notify_one();
                    cancel_token.cancelled().await;
                    cancelled.store(true, std::sync::atomic::Ordering::Release);
                    Ok(None)
                })
            }
        }

        let dir = TempDir::new().map_err(|e| ("gs-harden-tmp".to_owned(), e.to_string()))?;
        let store_path = dir.path().join("app-shortcuts.toml");
        let store = AppShortcutsStore::at_path(store_path.clone());
        store
            .update(|cfg| {
                cfg.upsert_shortcut(
                    "org.tear.Seed",
                    "ptt",
                    "Seed PTT".to_owned(),
                    "CTRL+ALT+m".to_owned(),
                    true,
                );
            })
            .map_err(|e| ("gs-store-seed".to_owned(), e.to_string()))?;
        let corrupt_bytes = "not valid = [toml\n";
        std::fs::write(&store_path, corrupt_bytes)
            .map_err(|e| ("gs-store-corrupt".to_owned(), e.to_string()))?;
        if store
            .update(|cfg| {
                cfg.upsert_shortcut(
                    "org.tear.Other",
                    "x",
                    "X".to_owned(),
                    "F24".to_owned(),
                    true,
                );
            })
            .is_ok()
        {
            return Err((
                "gs-store-wiped-corrupt".to_owned(),
                "store.update succeeded and risked wiping corrupt app-shortcuts.toml".to_owned(),
            ));
        }
        let after_bytes = std::fs::read_to_string(&store_path)
            .map_err(|e| ("gs-store-reread".to_owned(), e.to_string()))?;
        if after_bytes != corrupt_bytes {
            return Err((
                "gs-store-modified-corrupt".to_owned(),
                format!("corrupt config was overwritten: {after_bytes:?}"),
            ));
        }
        if store.reload_if_changed().is_some() {
            return Err((
                "gs-store-reload-corrupt".to_owned(),
                "reload_if_changed returned Some on corrupt TOML".to_owned(),
            ));
        }

        let clean_path = dir.path().join("clean-shortcuts.toml");
        let clean_store = AppShortcutsStore::at_path(clean_path.clone());
        let entered = Arc::new(tokio::sync::Notify::new());
        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let wait_prompt = Arc::new(WaitCancelPrompt {
            entered: Arc::clone(&entered),
            cancelled: Arc::clone(&cancelled),
        });
        let sessions = SessionRegistry::new();
        let sock_path = dir.path().join("gs-harden.sock");
        let kb_path = dir.path().join("kb.toml");
        let s_sock = dir.path().join("s.sock");
        std::fs::write(&kb_path, "[bindings]\n")
            .map_err(|e| ("gs-harden-kb".to_owned(), e.to_string()))?;
        let mut srv = CompositorServer::start(sock_path.clone(), kb_path, s_sock, "tear-gs-harden")
            .map_err(|e| ("gs-harden-srv".to_owned(), e))?;
        let wl = Arc::new(
            PortalWaylandClient::connect_socket(sock_path)
                .map_err(|e| ("gs-harden-wl".to_owned(), e.to_string()))?,
        );
        wait_server_until(&mut srv, SYNC_TIMEOUT, |_| {
            wl.is_connected() && wl.bridge_manager_version() >= 3
        })
        .map_err(|e| ("gs-harden-wl-wait".to_owned(), e))?;

        let bridge = Arc::new(WaylandGlobalShortcutsBridge::new(Arc::clone(&wl)));
        let iso_backend = GlobalShortcutsBackend::with_deps(
            RequestRegistry::new(),
            sessions.clone(),
            bridge,
            clean_store.clone(),
            wait_prompt,
        );
        let dbus = DbusDaemonGuard::spawn().map_err(|e| ("gs-harden-dbus".to_owned(), e))?;
        let addr = dbus.address.clone();
        let b_bg = iso_backend.clone();
        let s_bg = sessions.clone();
        let rt_mt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| ("gs-harden-rt".to_owned(), e.to_string()))?;
        let res = rt_mt.block_on(async move {
            let conn = zbus::connection::Builder::address(addr.as_str())
                .map_err(|e| e.to_string())?
                .name(PORTAL_BUS_NAME)
                .map_err(|e| e.to_string())?
                .build()
                .await
                .map_err(|e| e.to_string())?;
            b_bg.register(&conn).await.map_err(|e| e.to_string())?;
            let cli = zbus::connection::Builder::address(addr.as_str())
                .map_err(|e| e.to_string())?
                .build()
                .await
                .map_err(|e| e.to_string())?;
            let proxy = zbus::proxy::Builder::<DbusProxy<'static>>::new(&cli)
                .destination(PORTAL_BUS_NAME)
                .map_err(|e| e.to_string())?
                .path(PORTAL_OBJECT_PATH)
                .map_err(|e| e.to_string())?
                .interface(GS_INTERFACE)
                .map_err(|e| e.to_string())?
                .cache_properties(zbus::proxy::CacheProperties::No)
                .build()
                .await
                .map_err(|e| e.to_string())?;
            let _: u32 = proxy
                .get_property("version")
                .await
                .map_err(|e| e.to_string())?;

            let req_c =
                OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/harden_c")
                    .map_err(|e| e.to_string())?;
            let sess_h =
                OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/harden_s")
                    .map_err(|e| e.to_string())?;
            let (code, _) = b_bg
                .create_session(
                    Some(&conn),
                    Some(":1.401".to_owned()),
                    req_c,
                    sess_h.clone(),
                    "org.tear.Harden".to_owned(),
                    HashMap::new(),
                )
                .await;
            if code != PORTAL_RESPONSE_SUCCESS {
                return Err(format!("create_session returned {code}"));
            }

            // Wrong caller BindShortcuts must NOT persist anything.
            let mut sc_opts = HashMap::new();
            sc_opts.insert(
                "preferred_trigger".to_owned(),
                OwnedValue::from(Str::from("CTRL+ALT+m")),
            );
            sc_opts.insert(
                "description".to_owned(),
                OwnedValue::from(Str::from("Hijack")),
            );
            let req_b =
                OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/harden_b")
                    .map_err(|e| e.to_string())?;
            let (wrong_code, _) = b_bg
                .bind_shortcuts(
                    PortalCallContext::local_caller(":1.999"),
                    req_b,
                    sess_h.clone(),
                    vec![("hijack".to_owned(), sc_opts)],
                    String::new(),
                    HashMap::new(),
                )
                .await;
            if wrong_code != PORTAL_RESPONSE_OTHER {
                return Err(format!("wrong caller BindShortcuts returned {wrong_code}"));
            }
            if clean_store
                .load()
                .get("org.tear.Harden", "hijack")
                .is_some()
            {
                return Err("wrong caller BindShortcuts persisted shortcut".to_owned());
            }

            // configure_shortcuts_and_wait cancel token must be linked to session close.
            let b_cfg = b_bg.clone();
            let sess_cfg = sess_h.clone();
            let cfg_task = tokio::spawn(async move {
                b_cfg
                    .configure_shortcuts_and_wait(
                        PortalCallContext::local_caller(":1.401"),
                        sess_cfg,
                        String::new(),
                        HashMap::new(),
                    )
                    .await
            });
            tokio::time::timeout(SYNC_TIMEOUT, entered.notified())
                .await
                .map_err(|_| "configure_shortcuts prompt did not start".to_owned())?;
            s_bg.close_session_for_caller(sess_h.as_str(), Some(":1.401"))
                .await
                .map_err(|e| e.to_string())?;
            let cfg_res = tokio::time::timeout(SYNC_TIMEOUT, cfg_task)
                .await
                .map_err(|_| "configure_shortcuts did not cancel on session close".to_owned())?
                .map_err(|e| e.to_string())?;
            if cfg_res || !cancelled.load(std::sync::atomic::Ordering::Acquire) {
                return Err("configure_shortcuts did not observe linked session cancel".to_owned());
            }

            b_bg.close_all();
            b_bg.clear_connection();
            b_bg.unregister(&conn).await;
            if proxy.get_property::<u32>("version").await.is_ok() {
                return Err("GlobalShortcuts interface remained after unregister()".to_owned());
            }
            Ok(())
        });
        wl.shutdown();
        res.map_err(|e| ("gs-harden-dbus".to_owned(), e))?;

        // Session pause cancels active hotkey presses (#911 M1), and VT switch taints lone mods (#911 L1).
        let mut peer = XxPeer::connect(&mut srv, "org.tear.PauseVt")
            .map_err(|e| ("gs-pause-peer".to_owned(), e))?;
        let mgr = peer.data.xx_mgr.clone().expect("xx_mgr");
        let hk_btn = mgr.create_hotkey(&peer.qh, 1);
        hk_btn.set_button_trigger(kylver_compositor::hotkeys::BTN_SIDE, 0);
        let hk_mod = mgr.create_hotkey(&peer.qh, 2);
        hk_mod.set_key_trigger(xkb::keysyms::KEY_Shift_L, 0);
        for _ in 0..4 {
            peer.flush_out();
            srv.pump_once()
                .map_err(|e| ("gs-pause-pump".to_owned(), e))?;
            peer.read_in();
        }
        srv.state.apply_pointer_button(
            kylver_compositor::hotkeys::BTN_SIDE,
            ButtonState::Pressed,
            50,
        );
        srv.pump_once()
            .map_err(|e| ("gs-pause-press-pump".to_owned(), e))?;
        peer.read_in();
        let ev_down = peer.drain_slot(1);
        if ev_down.triggered.is_empty() {
            return Err((
                "gs-pause-no-press".to_owned(),
                "BTN_SIDE hotkey did not trigger before pause".to_owned(),
            ));
        }
        srv.state.reset_input_state_for_session_pause();
        srv.pump_once()
            .map_err(|e| ("gs-pause-flush".to_owned(), e))?;
        peer.read_in();
        let ev_rel = peer.drain_slot(1);
        if ev_rel.released.is_empty() {
            return Err((
                "gs-pause-no-release".to_owned(),
                "reset_input_state_for_session_pause did not cancel active hotkey press".to_owned(),
            ));
        }

        // Overview must suppress pointer-button hotkeys (#911 L1).
        srv.state.dispatch(Action::ToggleOverview);
        srv.state.apply_pointer_button(
            kylver_compositor::hotkeys::BTN_SIDE,
            ButtonState::Pressed,
            60,
        );
        srv.state.apply_pointer_button(
            kylver_compositor::hotkeys::BTN_SIDE,
            ButtonState::Released,
            70,
        );
        srv.pump_once().map_err(|e| ("gs-ov-pump".to_owned(), e))?;
        peer.read_in();
        let ev_ov = peer.drain_slot(1);
        if !ev_ov.triggered.is_empty() {
            return Err((
                "gs-overview-button-fired".to_owned(),
                format!(
                    "pointer-button hotkey fired in overview: {:?}",
                    ev_ov.triggered
                ),
            ));
        }
        srv.state.dispatch(Action::ToggleOverview);

        // Press lone Shift_L, press VT-switch chord (Ctrl+Alt+F2), release Shift_L: must NOT fire.
        srv.state
            .handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Pressed, 100);
        srv.state
            .handle_key_event(Keycode::new(EV_LEFTCTRL + 8), KeyState::Pressed, 110);
        srv.state
            .handle_key_event(Keycode::new(EV_LEFTALT + 8), KeyState::Pressed, 120);
        srv.state
            .handle_key_event(Keycode::new(60 + 8), KeyState::Pressed, 130);
        srv.state
            .handle_key_event(Keycode::new(60 + 8), KeyState::Released, 140);
        srv.state
            .handle_key_event(Keycode::new(EV_LEFTALT + 8), KeyState::Released, 150);
        srv.state
            .handle_key_event(Keycode::new(EV_LEFTCTRL + 8), KeyState::Released, 160);
        srv.state
            .handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Released, 170);
        srv.state.pending_vt_switch = None;
        srv.pump_once().map_err(|e| ("gs-vt-flush".to_owned(), e))?;
        peer.read_in();
        let ev_mod = peer.drain_slot(2);
        if !ev_mod.triggered.is_empty() {
            return Err((
                "gs-vt-lone-mod-fired".to_owned(),
                format!(
                    "VT switch did not taint lone Shift_L: {:?}",
                    ev_mod.triggered
                ),
            ));
        }
        Ok(())
    }
}

impl Drop for PortalGlobalShortcutsApp {
    fn drop(&mut self) {
        let remaining: Vec<ModelPortalSession> = std::mem::take(&mut self.portal_sessions)
            .into_values()
            .collect();
        for ms in remaining {
            let conn = self.caller_conns[ms.owner_conn_idx].clone();
            let sp = ms.session_path;
            self.rt.block_on(async move {
                if let Ok(proxy) =
                    DbusProxy::new(&conn, PORTAL_BUS_NAME, sp, SESSION_INTERFACE).await
                {
                    let _ = proxy.call::<_, _, ()>("Close", &()).await;
                }
            });
        }
        self.surface.teardown(&mut self.server);
        self.wayland.shutdown();
    }
}

fn wait_server_until(
    server: &mut CompositorServer,
    timeout: Duration,
    mut pred: impl FnMut(&CompositorServer) -> bool,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        server.pump_once()?;
        if pred(server) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("timed out waiting for portal Wayland client".to_owned());
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}
