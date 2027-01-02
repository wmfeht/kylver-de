// SPDX-License-Identifier: MIT

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use kylver_compositor::portal_bridge::MAX_PORTAL_INHIBIT_TEXT_BYTES;
use kylver_core::Action;
use kylver_portal::{
    InhibitBackend, PortalWaylandClient, SessionRegistry,
    inhibit::{
        INHIBIT_FLAG_IDLE, INHIBIT_FLAG_LOGOUT, INHIBIT_FLAG_SUSPEND, INHIBIT_FLAG_USER_SWITCH,
    },
    request::{PORTAL_RESPONSE_OTHER, PORTAL_RESPONSE_SUCCESS, PortalCallContext},
};
use kylver_protocol::wayland::{
    client::{
        kylver_portal_bridge_manager_v1::KylverPortalBridgeManagerV1,
        kylver_portal_inhibit_v1::KylverPortalInhibitV1,
        kylver_portal_session_monitor_v1::KylverPortalSessionMonitorV1,
    },
    server::kylver_portal_session_monitor_v1::SessionState as ServerSessionState,
};
use serde::Serialize;
use tear_host::Failure;
use tempfile::TempDir;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::{
    ext::idle_notify::v1::client::ext_idle_notification_v1::ExtIdleNotificationV1,
    wp::idle_inhibit::zv1::client::zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Str};

use kylver_tear_support::portal::{BridgePeer, CompositorServer};

use super::{
    actions::{FlagsCase, InhibitAction, TextCase, TransitionKind},
    probes::{
        probe_bridge_caps, probe_dbus_wire, probe_monitor_create_close_race, probe_protocol_errors,
        probe_sandbox_gating, probe_stale_inhibit_and_monitor,
    },
};

const SYNC_TIMEOUT: Duration = Duration::from_secs(10);
const IDLE_TIMEOUT_MS: u32 = 10_000;

#[derive(Clone, Debug, Serialize)]
pub struct PortalInhibitSnap {
    pub compositor_online: bool,
    pub backend_inhibits: usize,
    pub backend_monitors: usize,
    pub compositor_inhibits: usize,
    pub compositor_monitors: usize,
    pub portal_flags: u32,
    pub idle_inhibited: bool,
    pub session_state: String,
    pub screensaver_active: bool,
    pub surface_inhibited: bool,
}

#[derive(Clone, Debug)]
struct GhostInhibit {
    owner: u8,
    handle: OwnedObjectPath,
    expected_label: String,
    flags: u32,
}

#[derive(Clone, Debug)]
struct GhostMonitor {
    owner: u8,
    session: OwnedObjectPath,
}

struct SurfaceInhibitorSlot {
    _surface: WlSurface,
    inhibitor: ZwpIdleInhibitorV1,
}

impl Drop for SurfaceInhibitorSlot {
    fn drop(&mut self) {
        self.inhibitor.destroy();
    }
}

struct IdlePeerState {
    peer: BridgePeer,
    _respect_notif: ExtIdleNotificationV1,
    _raw_notif: ExtIdleNotificationV1,
    surface_inhibitor: Option<SurfaceInhibitorSlot>,
}

pub struct PortalInhibitApp {
    _tmp: TempDir,
    sock_path: PathBuf,
    rt: tokio::runtime::Runtime,
    server: Option<CompositorServer>,
    idle_peer: Option<IdlePeerState>,
    wayland: Arc<PortalWaylandClient>,
    sessions: SessionRegistry,
    backend: InhibitBackend,
    ghost_inhibits: BTreeMap<u8, GhostInhibit>,
    ghost_monitors: BTreeMap<u8, GhostMonitor>,
    ghost_session_state: ServerSessionState,
    ghost_screensaver_active: bool,
    ghost_query_end_acked: BTreeSet<u8>,
    sim_now: Instant,
    next_server_seq: u64,
    dbus_probed: bool,
    race_probed: bool,
    caps_probed: bool,
    stale_probed: bool,
    pub err: Option<(String, String)>,
}

impl PortalInhibitApp {
    pub fn open() -> Result<Self, Failure> {
        let tmp =
            TempDir::new().map_err(|e| Failure::assert("tempdir", format!("tempdir: {e}")))?;
        let sock_path = tmp.path().join("kylver-portal-bridge.sock");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| Failure::assert("tokio-rt", format!("tokio rt: {e}")))?;
        let mut server = CompositorServer::start(sock_path.clone(), "tear-portal-inhibit-0")
            .map_err(|e| Failure::assert("compositor-init", e))?;
        let idle_peer =
            setup_idle_peer(&mut server).map_err(|e| Failure::assert("idle-peer-init", e))?;
        let wayland = Arc::new(
            PortalWaylandClient::connect_socket(sock_path.clone())
                .map_err(|e| Failure::assert("portal-wl-init", e.to_string()))?,
        );
        server
            .pump_until(SYNC_TIMEOUT, |_| {
                wayland.is_connected() && wayland.has_bridge_manager()
            })
            .map_err(|e| Failure::assert("portal-wl-connect", e))?;
        let sessions = SessionRegistry::new();
        let backend = InhibitBackend::live(Arc::clone(&wayland), sessions.clone());
        Ok(Self {
            _tmp: tmp,
            sock_path,
            rt,
            server: Some(server),
            idle_peer: Some(idle_peer),
            wayland,
            sessions,
            backend,
            ghost_inhibits: BTreeMap::new(),
            ghost_monitors: BTreeMap::new(),
            ghost_session_state: ServerSessionState::Running,
            ghost_screensaver_active: false,
            ghost_query_end_acked: BTreeSet::new(),
            sim_now: Instant::now(),
            next_server_seq: 1,
            dbus_probed: false,
            race_probed: false,
            caps_probed: false,
            stale_probed: false,
            err: None,
        })
    }

    pub fn snapshot(&self) -> PortalInhibitSnap {
        let (comp_inhibits, comp_monitors, portal_flags, idle_inhibited, sess_st, ss) =
            match self.server.as_ref() {
                Some(srv) => (
                    srv.state.idle_tracker.portal_inhibitor_count(),
                    srv.state.portal_bridge.monitor_count(),
                    srv.state.idle_tracker.portal_inhibit_flags(),
                    srv.state.idle_tracker.is_inhibited(),
                    format!("{:?}", srv.state.portal_bridge.session_state()),
                    srv.state.portal_bridge.screensaver_active(),
                ),
                None => (0, 0, 0, false, "Offline".to_owned(), false),
            };
        PortalInhibitSnap {
            compositor_online: self.server.is_some(),
            backend_inhibits: self.backend.active_inhibit_count(),
            backend_monitors: self.backend.active_monitor_count(),
            compositor_inhibits: comp_inhibits,
            compositor_monitors: comp_monitors,
            portal_flags,
            idle_inhibited,
            session_state: sess_st,
            screensaver_active: ss,
            surface_inhibited: self
                .idle_peer
                .as_ref()
                .is_some_and(|ip| ip.surface_inhibitor.is_some()),
        }
    }

    pub fn step(&mut self, action: InhibitAction) {
        self.err = None;
        if let Err(err) = self.run_action(action) {
            self.err = Some(err);
            return;
        }
        if let Err(err) = self.verify_invariants() {
            self.err = Some(err);
        }
    }

    fn owner_name(owner: u8) -> String {
        format!(":1.{}", 200 + usize::from(owner % 2))
    }

    fn inhibit_path(slot: u8) -> OwnedObjectPath {
        OwnedObjectPath::try_from(format!(
            "/org/freedesktop/portal/desktop/request/inh_{slot}"
        ))
        .expect("valid inhibit path")
    }

    fn monitor_req_path(slot: u8) -> OwnedObjectPath {
        OwnedObjectPath::try_from(format!(
            "/org/freedesktop/portal/desktop/request/mon_{slot}"
        ))
        .expect("valid monitor req path")
    }

    fn monitor_sess_path(slot: u8) -> OwnedObjectPath {
        OwnedObjectPath::try_from(format!(
            "/org/freedesktop/portal/desktop/session/mon_{slot}"
        ))
        .expect("valid monitor session path")
    }

    fn build_text(slot: u8, text: TextCase) -> (String, String, String) {
        match text {
            TextCase::Normal => {
                let app = format!("org.kylver.App{slot}");
                (app.clone(), format!("reason-{slot}"), app)
            }
            TextCase::EmptyAppId => (
                String::new(),
                "empty-app".to_owned(),
                "Portal app".to_owned(),
            ),
            TextCase::Utf8Boundary => {
                let prefix = "a".repeat(MAX_PORTAL_INHIBIT_TEXT_BYTES - 2);
                let raw = format!("{prefix}😀");
                let reason = format!("{}é", "r".repeat(MAX_PORTAL_INHIBIT_TEXT_BYTES - 1));
                (raw, reason, prefix)
            }
        }
    }

    fn expected_portal_flags(&self) -> u32 {
        self.ghost_inhibits
            .values()
            .fold(0_u32, |acc, entry| acc | entry.flags)
    }

    fn expected_portal_blocks_idle(&self) -> bool {
        (self.expected_portal_flags() & (INHIBIT_FLAG_IDLE | INHIBIT_FLAG_SUSPEND)) != 0
    }

    fn surface_blocks_idle(&self) -> bool {
        self.idle_peer
            .as_ref()
            .is_some_and(|ip| ip.surface_inhibitor.is_some())
            && !self.ghost_screensaver_active
    }

    fn sync_compositor(&mut self) -> Result<(), (String, String)> {
        let exp_inhibits = self.ghost_inhibits.len();
        let exp_mon = self.ghost_monitors.len();
        let exp_flags = self.expected_portal_flags();
        let want_all_acked = self.ghost_session_state == ServerSessionState::QueryEnd
            && !self.ghost_monitors.is_empty()
            && self
                .ghost_monitors
                .keys()
                .all(|k| self.ghost_query_end_acked.contains(k));
        let Some(server) = self.server.as_mut() else {
            return Ok(());
        };
        server
            .pump_until(SYNC_TIMEOUT, |srv| {
                srv.state.idle_tracker.portal_inhibitor_count() == exp_inhibits
                    && srv.state.portal_bridge.monitor_count() == exp_mon
                    && srv.state.idle_tracker.portal_inhibit_flags() == exp_flags
                    && (!want_all_acked
                        || srv.state.portal_bridge.all_monitors_responded_query_end())
            })
            .map_err(|e| {
                (
                    "sync-compositor".to_owned(),
                    format!(
                        "{e} (got inhibits={} mon={} flags={} acks={}, want inhibits={exp_inhibits} mon={exp_mon} flags={exp_flags} acks={want_all_acked})",
                        server.state.idle_tracker.portal_inhibitor_count(),
                        server.state.portal_bridge.monitor_count(),
                        server.state.idle_tracker.portal_inhibit_flags(),
                        server.state.portal_bridge.all_monitors_responded_query_end(),
                    ),
                )
            })?;
        if let Some(ip) = self.idle_peer.as_mut() {
            ip.peer
                .pump(server)
                .map_err(|e| ("idle-peer-pump".to_owned(), e))?;
        }
        Ok(())
    }

    fn run_action(&mut self, action: InhibitAction) -> Result<(), (String, String)> {
        match action {
            InhibitAction::Inhibit {
                slot,
                owner,
                flags,
                text,
            } => self.act_inhibit(slot, owner, flags, text),
            InhibitAction::CloseInhibit { slot, caller } => self.act_close_inhibit(slot, caller),
            InhibitAction::DisconnectOwner { owner } => self.act_disconnect_owner(owner),
            InhibitAction::CreateMonitor {
                slot,
                owner,
                duplicate,
                invalid_path,
            } => self.act_create_monitor(slot, owner, duplicate, invalid_path),
            InhibitAction::CloseMonitor { slot, caller } => self.act_close_monitor(slot, caller),
            InhibitAction::QueryEndResponse { slot, caller } => {
                self.act_query_end_response(slot, caller)
            }
            InhibitAction::SessionTransition(kind) => self.act_session_transition(kind),
            InhibitAction::AdvanceIdleClock => self.act_advance_idle_clock(),
            InhibitAction::SurfaceInhibitToggle => self.act_surface_inhibit_toggle(),
            InhibitAction::DirectClientStep {
                destroy_manager_first,
            } => self.act_direct_client_step(destroy_manager_first),
            InhibitAction::StopCompositor => self.act_stop_compositor(),
            InhibitAction::StartCompositor => self.act_start_compositor(),
            InhibitAction::RestartCompositor => self.act_restart_compositor(),
            InhibitAction::ProbeProtocolErrors => self.act_probe_protocol_errors(),
            InhibitAction::ProbeSandboxGating => self.act_probe_sandbox_gating(),
            InhibitAction::ProbeBridgeCaps => self.act_probe_bridge_caps(),
            InhibitAction::ProbeDbusWire => self.act_probe_dbus_wire(),
            InhibitAction::ProbeMonitorCreateCloseRace => self.act_probe_race(),
            InhibitAction::ProbeStaleInhibitAndMonitor => {
                self.act_probe_stale_inhibit_and_monitor()
            }
        }
    }

    fn act_inhibit(
        &mut self,
        slot: u8,
        owner: u8,
        flags: FlagsCase,
        text: TextCase,
    ) -> Result<(), (String, String)> {
        let handle = Self::inhibit_path(slot);
        let owner_name = Self::owner_name(owner);
        let (app_id, reason, expected_label) = Self::build_text(slot, text);
        let mut opts = HashMap::new();
        opts.insert("reason".to_owned(), OwnedValue::from(Str::from(reason)));
        let res = self.rt.block_on(self.backend.inhibit(
            PortalCallContext::local_caller(&owner_name),
            handle.clone(),
            app_id,
            String::new(),
            flags.bits(),
            opts,
        ));
        if !flags.is_valid() {
            if res.is_ok() {
                return Err((
                    "invalid-flags-accepted".to_owned(),
                    format!(
                        "Inhibit accepted invalid flags {flags:?} ({:#x})",
                        flags.bits()
                    ),
                ));
            }
            return Ok(());
        }
        if self.ghost_inhibits.contains_key(&slot) {
            if res.is_ok() {
                return Err((
                    "duplicate-inhibit-accepted".to_owned(),
                    format!("duplicate inhibit handle slot {slot} was accepted"),
                ));
            }
            return Ok(());
        }
        res.map_err(|e| ("inhibit-failed".to_owned(), e.to_string()))?;
        self.ghost_inhibits.insert(
            slot,
            GhostInhibit {
                owner: owner % 2,
                handle,
                expected_label,
                flags: flags.bits(),
            },
        );
        self.sync_compositor()
    }

    fn act_close_inhibit(&mut self, slot: u8, caller: u8) -> Result<(), (String, String)> {
        let caller_name = Self::owner_name(caller % 2);
        let path = Self::inhibit_path(slot);
        let res = self.rt.block_on(
            self.backend
                .close_inhibit_for_caller(path.as_str(), Some(&caller_name)),
        );
        match self.ghost_inhibits.get(&slot) {
            None => {
                res.map_err(|e| ("close-missing-inhibit".to_owned(), e.to_string()))?;
            }
            Some(entry) if entry.owner != (caller % 2) => {
                if res.is_ok() {
                    return Err((
                        "inhibit-non-owner-closed".to_owned(),
                        format!(
                            "caller {caller_name} closed inhibit owned by slot {}",
                            entry.owner
                        ),
                    ));
                }
            }
            Some(_) => {
                res.map_err(|e| ("close-owner-inhibit".to_owned(), e.to_string()))?;
                self.ghost_inhibits.remove(&slot);
            }
        }
        self.sync_compositor()
    }

    fn act_disconnect_owner(&mut self, owner: u8) -> Result<(), (String, String)> {
        let target = owner % 2;
        let owner_name = Self::owner_name(target);
        let expected_inhibits = self
            .ghost_inhibits
            .values()
            .filter(|e| e.owner == target)
            .count();
        let expected_mon = self
            .ghost_monitors
            .values()
            .filter(|e| e.owner == target)
            .count();
        let removed_inhibits = self
            .rt
            .block_on(self.backend.release_inhibits_for_owner(&owner_name));
        let removed_mon = self
            .rt
            .block_on(self.sessions.close_sessions_for_owner(&owner_name));
        if removed_inhibits != expected_inhibits || removed_mon != expected_mon {
            return Err((
                "disconnect-owner-count".to_owned(),
                format!(
                    "owner {owner_name}: removed inhibits={removed_inhibits} (want {expected_inhibits}), mon={removed_mon} (want {expected_mon})"
                ),
            ));
        }
        self.ghost_inhibits.retain(|_, e| e.owner != target);
        let removed_slots: Vec<u8> = self
            .ghost_monitors
            .iter()
            .filter(|(_, e)| e.owner == target)
            .map(|(&s, _)| s)
            .collect();
        self.ghost_monitors.retain(|_, e| e.owner != target);
        for s in removed_slots {
            self.ghost_query_end_acked.remove(&s);
        }
        self.sync_compositor()
    }

    fn act_create_monitor(
        &mut self,
        slot: u8,
        owner: u8,
        duplicate: bool,
        invalid_path: bool,
    ) -> Result<(), (String, String)> {
        if invalid_path {
            let oversized = format!(
                "/org/freedesktop/portal/desktop/session/{}",
                "a".repeat(500)
            );
            let bad = OwnedObjectPath::try_from(oversized).expect("valid zvariant path");
            let code = self.rt.block_on(self.backend.create_monitor(
                None,
                Some(Self::owner_name(owner)),
                bad.clone(),
                bad,
                "bad".to_owned(),
                String::new(),
            ));
            if code != PORTAL_RESPONSE_OTHER {
                return Err((
                    "monitor-invalid-path-accepted".to_owned(),
                    format!("expected PORTAL_RESPONSE_OTHER for oversized path, got {code}"),
                ));
            }
            return Ok(());
        }
        let req = Self::monitor_req_path(slot);
        let sess = Self::monitor_sess_path(slot);
        let code = self.rt.block_on(self.backend.create_monitor(
            None,
            Some(Self::owner_name(owner)),
            req,
            sess.clone(),
            format!("org.kylver.Mon{slot}"),
            String::new(),
        ));
        if self.ghost_monitors.contains_key(&slot) {
            if code != PORTAL_RESPONSE_OTHER {
                return Err((
                    "monitor-duplicate-accepted".to_owned(),
                    format!("duplicate monitor slot {slot} returned {code}"),
                ));
            }
            return Ok(());
        }
        if duplicate {
            // Slot was empty, so this creates it once cleanly.
        }
        if code != PORTAL_RESPONSE_SUCCESS {
            return Err((
                "monitor-create-failed".to_owned(),
                format!("create_monitor slot {slot} returned {code}"),
            ));
        }
        self.ghost_monitors.insert(
            slot,
            GhostMonitor {
                owner: owner % 2,
                session: sess,
            },
        );
        self.ghost_query_end_acked.remove(&slot);
        self.sync_compositor()
    }

    fn act_close_monitor(&mut self, slot: u8, caller: u8) -> Result<(), (String, String)> {
        let caller_name = Self::owner_name(caller % 2);
        let sess = Self::monitor_sess_path(slot);
        let res = self.rt.block_on(
            self.sessions
                .close_session_for_caller(sess.as_str(), Some(&caller_name)),
        );
        match self.ghost_monitors.get(&slot) {
            None => {
                res.map_err(|e| ("close-missing-monitor".to_owned(), e.to_string()))?;
            }
            Some(entry) if entry.owner != (caller % 2) => {
                if res.is_ok() {
                    return Err((
                        "monitor-non-owner-closed".to_owned(),
                        format!("non-owner {caller_name} closed monitor slot {slot}"),
                    ));
                }
            }
            Some(_) => {
                res.map_err(|e| ("close-owner-monitor".to_owned(), e.to_string()))?;
                self.ghost_monitors.remove(&slot);
                self.ghost_query_end_acked.remove(&slot);
            }
        }
        self.sync_compositor()
    }

    fn act_query_end_response(&mut self, slot: u8, caller: u8) -> Result<(), (String, String)> {
        let caller_name = Self::owner_name(caller % 2);
        let sess = Self::monitor_sess_path(slot);
        let res = self.backend.query_end_response(&sess, Some(&caller_name));
        match self.ghost_monitors.get(&slot) {
            None => {
                res.map_err(|e| ("query-end-missing".to_owned(), e.to_string()))?;
            }
            Some(entry) if entry.owner != (caller % 2) => {
                if res.is_ok() {
                    return Err((
                        "query-end-non-owner-accepted".to_owned(),
                        format!("non-owner {caller_name} answered QueryEndResponse on slot {slot}"),
                    ));
                }
            }
            Some(_) => {
                res.map_err(|e| ("query-end-owner-failed".to_owned(), e.to_string()))?;
                self.ghost_query_end_acked.insert(slot);
                let expect_all = self.ghost_session_state == ServerSessionState::QueryEnd
                    && !self.ghost_monitors.is_empty()
                    && self
                        .ghost_monitors
                        .keys()
                        .all(|k| self.ghost_query_end_acked.contains(k));
                if let Some(server) = self.server.as_mut() {
                    if expect_all {
                        server
                            .pump_until(SYNC_TIMEOUT, |srv| {
                                srv.state.portal_bridge.all_monitors_responded_query_end()
                            })
                            .map_err(|e| ("query-end-ack-sync".to_owned(), e))?;
                    } else {
                        server
                            .pump_ms(Duration::from_millis(12))
                            .map_err(|e| ("query-end-pump".to_owned(), e))?;
                    }
                }
            }
        }
        Ok(())
    }

    fn act_session_transition(&mut self, kind: TransitionKind) -> Result<(), (String, String)> {
        let Some(server) = self.server.as_mut() else {
            return Ok(());
        };
        match kind {
            TransitionKind::BeginQueryEnd => {
                let changed = server.state.begin_portal_query_end();
                let expect = self.ghost_session_state != ServerSessionState::QueryEnd;
                if changed != expect {
                    return Err((
                        "query-end-transition-mismatch".to_owned(),
                        format!("changed={changed} expected={expect}"),
                    ));
                }
                if changed {
                    self.ghost_session_state = ServerSessionState::QueryEnd;
                    self.ghost_query_end_acked.clear();
                }
            }
            TransitionKind::CancelQueryEnd => {
                let changed = server.state.cancel_portal_query_end();
                let expect = self.ghost_session_state == ServerSessionState::QueryEnd;
                if changed != expect {
                    return Err((
                        "cancel-query-end-mismatch".to_owned(),
                        format!("changed={changed} expected={expect}"),
                    ));
                }
                if changed {
                    self.ghost_session_state = ServerSessionState::Running;
                }
            }
            TransitionKind::Ending => {
                let changed = server.state.notify_portal_session_ending();
                let expect = self.ghost_session_state != ServerSessionState::Ending;
                if changed != expect {
                    return Err((
                        "ending-transition-mismatch".to_owned(),
                        format!("changed={changed} expected={expect}"),
                    ));
                }
                if changed {
                    self.ghost_session_state = ServerSessionState::Ending;
                }
            }
            TransitionKind::Lock => {
                server.state.dispatch(Action::LockSession);
                self.ghost_screensaver_active = true;
            }
            TransitionKind::Unlock => {
                server.state.dispatch(Action::SessionUnlocked);
                self.ghost_screensaver_active = false;
            }
        }
        let now = Instant::now();
        self.sim_now = self.sim_now.max(now);
        server.state.recompute_idle_inhibition(self.sim_now);
        server
            .pump_once()
            .map_err(|e| ("transition-pump".to_owned(), e))?;
        Ok(())
    }

    fn act_advance_idle_clock(&mut self) -> Result<(), (String, String)> {
        if self.server.is_none() || self.idle_peer.is_none() {
            return Ok(());
        }
        let portal_flags = self.expected_portal_flags();
        let surface_blocks = self.surface_blocks_idle();
        let expected_blocked = self.expected_portal_blocks_idle() || surface_blocks;
        let server = self.server.as_mut().expect("checked Some");
        let ip = self.idle_peer.as_mut().expect("checked Some");
        self.sim_now = self.sim_now.max(Instant::now());
        server.state.recompute_idle_inhibition(self.sim_now);
        server.state.notify_user_activity(self.sim_now);
        ip.peer
            .pump(server)
            .map_err(|e| ("idle-reset-pump".to_owned(), e))?;

        self.sim_now += Duration::from_secs(12);
        server.state.poll_idle_notifications(self.sim_now);
        ip.peer
            .pump(server)
            .map_err(|e| ("idle-poll-pump".to_owned(), e))?;

        if !ip.peer.state.raw_is_idle {
            return Err((
                "input-idle-blocked".to_owned(),
                "get_input_idle_notification did not fire after 12s".to_owned(),
            ));
        }
        if ip.peer.state.respect_is_idle == expected_blocked {
            return Err((
                "idle-inhibit-semantics".to_owned(),
                format!(
                    "respect_is_idle={} expected_blocked={expected_blocked} portal_flags={portal_flags:#x} surface_blocks={surface_blocks}",
                    ip.peer.state.respect_is_idle,
                ),
            ));
        }
        Ok(())
    }

    fn act_surface_inhibit_toggle(&mut self) -> Result<(), (String, String)> {
        let Some(server) = self.server.as_mut() else {
            return Ok(());
        };
        let Some(ip) = self.idle_peer.as_mut() else {
            return Ok(());
        };
        if ip.surface_inhibitor.take().is_none() {
            let comp = ip.peer.state.compositor.clone().ok_or_else(|| {
                (
                    "missing-wl-compositor".to_owned(),
                    "no wl_compositor".to_owned(),
                )
            })?;
            let mgr = ip.peer.state.idle_inhibit_mgr.clone().ok_or_else(|| {
                (
                    "missing-idle-inhibit-mgr".to_owned(),
                    "no zwp_idle_inhibit_manager_v1".to_owned(),
                )
            })?;
            let surface = comp.create_surface(&ip.peer.qh, ());
            let inhibitor = mgr.create_inhibitor(&surface, &ip.peer.qh, ());
            ip.surface_inhibitor = Some(SurfaceInhibitorSlot {
                _surface: surface,
                inhibitor,
            });
        }
        ip.peer
            .pump(server)
            .map_err(|e| ("surface-inhibit-pump".to_owned(), e))?;
        Ok(())
    }

    fn act_direct_client_step(
        &mut self,
        destroy_manager_first: bool,
    ) -> Result<(), (String, String)> {
        let base_inhibits = self.ghost_inhibits.len();
        let base_mon = self.ghost_monitors.len();
        let base_flags = self.expected_portal_flags();
        let Some(server) = self.server.as_mut() else {
            return Ok(());
        };
        let mut peer = BridgePeer::connect(server).map_err(|e| ("direct-connect".to_owned(), e))?;
        let mgr: KylverPortalBridgeManagerV1 =
            peer.manager().map_err(|e| ("direct-mgr".to_owned(), e))?;
        let inh: KylverPortalInhibitV1 = mgr.create_inhibit_handle(
            "direct.app".to_owned(),
            "direct".to_owned(),
            INHIBIT_FLAG_SUSPEND,
            &peer.qh,
            (),
        );
        let mon: KylverPortalSessionMonitorV1 = mgr.create_session_monitor(&peer.qh, ());
        if destroy_manager_first {
            mgr.destroy();
        }
        peer.pump(server)
            .map_err(|e| ("direct-create-pump".to_owned(), e))?;
        if server.state.idle_tracker.portal_inhibitor_count() != base_inhibits + 1
            || server.state.portal_bridge.monitor_count() != base_mon + 1
            || !server.state.idle_tracker.has_portal_suspend_inhibitor()
        {
            return Err((
                "direct-child-lost".to_owned(),
                format!(
                    "destroy_mgr={destroy_manager_first}: child handles missing on compositor (inhibits={} mon={} suspend={})",
                    server.state.idle_tracker.portal_inhibitor_count(),
                    server.state.portal_bridge.monitor_count(),
                    server.state.idle_tracker.has_portal_suspend_inhibitor()
                ),
            ));
        }
        drop(inh);
        drop(mon);
        drop(mgr);
        drop(peer);
        server
            .pump_once()
            .map_err(|e| ("direct-disconnect-pump".to_owned(), e))?;
        if server.state.idle_tracker.portal_inhibitor_count() != base_inhibits
            || server.state.portal_bridge.monitor_count() != base_mon
            || server.state.idle_tracker.portal_inhibit_flags() != base_flags
        {
            return Err((
                "direct-disconnect-leak".to_owned(),
                format!(
                    "direct client disconnect leaked state: inhibits={} (want {base_inhibits}) mon={} (want {base_mon}) flags={:#x} (want {base_flags:#x})",
                    server.state.idle_tracker.portal_inhibitor_count(),
                    server.state.portal_bridge.monitor_count(),
                    server.state.idle_tracker.portal_inhibit_flags(),
                ),
            ));
        }
        Ok(())
    }

    fn act_stop_compositor(&mut self) -> Result<(), (String, String)> {
        self.idle_peer = None;
        self.server = None;
        self.ghost_session_state = ServerSessionState::Running;
        self.ghost_screensaver_active = false;
        self.ghost_query_end_acked.clear();
        let deadline = Instant::now() + SYNC_TIMEOUT;
        while self.wayland.is_connected() {
            if Instant::now() >= deadline {
                return Err((
                    "disconnect-timeout".to_owned(),
                    "PortalWaylandClient did not notice compositor stop".to_owned(),
                ));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    fn act_start_compositor(&mut self) -> Result<(), (String, String)> {
        if self.server.is_some() {
            return Ok(());
        }
        let seq = self.next_server_seq;
        self.next_server_seq += 1;
        let label = format!("tear-portal-inhibit-{seq}");
        let before = self.wayland.connect_count();
        let mut server = CompositorServer::start(self.sock_path.clone(), &label)
            .map_err(|e| ("compositor-restart".to_owned(), e))?;
        let idle_peer =
            setup_idle_peer(&mut server).map_err(|e| ("idle-peer-restart".to_owned(), e))?;
        server
            .pump_until(SYNC_TIMEOUT, |_| {
                self.wayland.connect_count() > before && self.wayland.has_bridge_manager()
            })
            .map_err(|e| ("reconnect-timeout".to_owned(), e))?;
        self.server = Some(server);
        self.idle_peer = Some(idle_peer);
        self.ghost_session_state = ServerSessionState::Running;
        self.ghost_screensaver_active = false;
        self.ghost_query_end_acked.clear();
        self.sync_compositor()
    }

    fn act_restart_compositor(&mut self) -> Result<(), (String, String)> {
        if self.server.is_some() {
            self.act_stop_compositor()?;
        }
        self.act_start_compositor()
    }

    fn act_probe_protocol_errors(&mut self) -> Result<(), (String, String)> {
        let base_inhibits = self.ghost_inhibits.len();
        let Some(server) = self.server.as_mut() else {
            return Ok(());
        };
        probe_protocol_errors(server, base_inhibits)
    }

    fn act_probe_sandbox_gating(&mut self) -> Result<(), (String, String)> {
        let Some(server) = self.server.as_mut() else {
            return Ok(());
        };
        probe_sandbox_gating(server)
    }

    fn act_probe_bridge_caps(&mut self) -> Result<(), (String, String)> {
        if self.caps_probed {
            return Ok(());
        }
        let base_inhibits = self.ghost_inhibits.len();
        let base_mon = self.ghost_monitors.len();
        let Some(server) = self.server.as_mut() else {
            return Ok(());
        };
        probe_bridge_caps(server, base_inhibits, base_mon)?;
        self.caps_probed = true;
        Ok(())
    }

    fn act_probe_dbus_wire(&mut self) -> Result<(), (String, String)> {
        if self.dbus_probed {
            return Ok(());
        }
        probe_dbus_wire()?;
        self.dbus_probed = true;
        Ok(())
    }

    fn act_probe_race(&mut self) -> Result<(), (String, String)> {
        if self.race_probed {
            return Ok(());
        }
        probe_monitor_create_close_race()?;
        self.race_probed = true;
        Ok(())
    }

    fn act_probe_stale_inhibit_and_monitor(&mut self) -> Result<(), (String, String)> {
        if self.stale_probed {
            return Ok(());
        }
        probe_stale_inhibit_and_monitor()?;
        self.stale_probed = true;
        Ok(())
    }

    fn verify_invariants(&self) -> Result<(), (String, String)> {
        let want_inhibits = self.ghost_inhibits.len();
        let want_mon = self.ghost_monitors.len();
        if self.backend.active_inhibit_count() != want_inhibits {
            return Err((
                "inv-backend-inhibit-count".to_owned(),
                format!(
                    "backend={} want={want_inhibits}",
                    self.backend.active_inhibit_count()
                ),
            ));
        }
        if self.backend.active_monitor_count() != want_mon
            || self.sessions.active_count() != want_mon
        {
            return Err((
                "inv-backend-monitor-count".to_owned(),
                format!(
                    "backend_mon={} sessions={} want={want_mon}",
                    self.backend.active_monitor_count(),
                    self.sessions.active_count()
                ),
            ));
        }
        let Some(server) = self.server.as_ref() else {
            return Ok(());
        };
        let tracker = &server.state.idle_tracker;
        let expected_flags = self.expected_portal_flags();
        if tracker.portal_inhibitor_count() != want_inhibits
            || tracker.portal_inhibit_flags() != expected_flags
        {
            return Err((
                "inv-compositor-inhibits".to_owned(),
                format!(
                    "count={} (want {want_inhibits}) flags={:#x} (want {expected_flags:#x})",
                    tracker.portal_inhibitor_count(),
                    tracker.portal_inhibit_flags()
                ),
            ));
        }
        let want_idle = (expected_flags & INHIBIT_FLAG_IDLE) != 0;
        let want_suspend = (expected_flags & INHIBIT_FLAG_SUSPEND) != 0;
        let want_logout = (expected_flags & INHIBIT_FLAG_LOGOUT) != 0;
        let want_user_switch = (expected_flags & INHIBIT_FLAG_USER_SWITCH) != 0;
        let want_blocks = want_idle || want_suspend;
        if tracker.has_portal_idle_inhibitor() != want_idle
            || tracker.has_portal_suspend_inhibitor() != want_suspend
            || tracker.has_portal_logout_inhibitor() != want_logout
            || tracker.has_portal_user_switch_inhibitor() != want_user_switch
            || tracker.portal_blocks_idle() != want_blocks
        {
            return Err((
                "inv-flag-predicates".to_owned(),
                format!("flag predicate mismatch for expected_flags={expected_flags:#x}"),
            ));
        }
        let want_inhibited = want_blocks || self.surface_blocks_idle();
        if tracker.is_inhibited() != want_inhibited {
            return Err((
                "inv-is-inhibited".to_owned(),
                format!(
                    "is_inhibited={} want={want_inhibited} (portal_blocks={want_blocks} surface_blocks={})",
                    tracker.is_inhibited(),
                    self.surface_blocks_idle()
                ),
            ));
        }
        let mut want_labels: Vec<String> = self
            .ghost_inhibits
            .values()
            .filter(|e| (e.flags & (INHIBIT_FLAG_IDLE | INHIBIT_FLAG_SUSPEND)) != 0)
            .map(|e| e.expected_label.clone())
            .collect();
        want_labels.sort_unstable();
        want_labels.dedup();
        let got_labels = tracker.portal_inhibitor_labels();
        if got_labels != want_labels {
            return Err((
                "inv-portal-labels".to_owned(),
                format!("got={got_labels:?} want={want_labels:?}"),
            ));
        }
        if got_labels
            .iter()
            .any(|label| label.len() > MAX_PORTAL_INHIBIT_TEXT_BYTES)
        {
            return Err((
                "inv-label-truncation".to_owned(),
                format!("label exceeded {MAX_PORTAL_INHIBIT_TEXT_BYTES} bytes: {got_labels:?}"),
            ));
        }
        let bridge = &server.state.portal_bridge;
        if bridge.monitor_count() != want_mon {
            return Err((
                "inv-compositor-monitors".to_owned(),
                format!("bridge={} want={want_mon}", bridge.monitor_count()),
            ));
        }
        if bridge.session_state() != self.ghost_session_state {
            return Err((
                "inv-session-state".to_owned(),
                format!(
                    "bridge={:?} want={:?}",
                    bridge.session_state(),
                    self.ghost_session_state
                ),
            ));
        }
        if bridge.screensaver_active() != self.ghost_screensaver_active {
            return Err((
                "inv-screensaver-state".to_owned(),
                format!(
                    "bridge={} want={}",
                    bridge.screensaver_active(),
                    self.ghost_screensaver_active
                ),
            ));
        }
        if self.ghost_session_state == ServerSessionState::QueryEnd
            && !self.ghost_monitors.is_empty()
        {
            let want_all_acked = self
                .ghost_monitors
                .keys()
                .all(|k| self.ghost_query_end_acked.contains(k));
            if bridge.all_monitors_responded_query_end() != want_all_acked {
                return Err((
                    "inv-query-end-acks".to_owned(),
                    format!(
                        "all_monitors_responded_query_end={} want={want_all_acked}",
                        bridge.all_monitors_responded_query_end()
                    ),
                ));
            }
        }
        let _ = &self.ghost_inhibits.values().next().map(|e| &e.handle);
        let _ = &self.ghost_monitors.values().next().map(|e| &e.session);
        Ok(())
    }
}

impl Drop for PortalInhibitApp {
    fn drop(&mut self) {
        self.rt.block_on(self.backend.close_all());
        self.rt.block_on(self.sessions.close_all());
        self.wayland.shutdown();
    }
}

fn setup_idle_peer(server: &mut CompositorServer) -> Result<IdlePeerState, String> {
    let mut peer = BridgePeer::connect(server)?;
    let notifier = peer
        .state
        .idle_notifier
        .clone()
        .ok_or_else(|| "missing ext_idle_notifier_v1".to_owned())?;
    let seat = peer
        .state
        .seat
        .clone()
        .ok_or_else(|| "missing wl_seat".to_owned())?;
    let respect_notif = notifier.get_idle_notification(IDLE_TIMEOUT_MS, &seat, &peer.qh, true);
    let raw_notif = notifier.get_input_idle_notification(IDLE_TIMEOUT_MS, &seat, &peer.qh, false);
    peer.pump(server)?;
    Ok(IdlePeerState {
        peer,
        _respect_notif: respect_notif,
        _raw_notif: raw_notif,
        surface_inhibitor: None,
    })
}
