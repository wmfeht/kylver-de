// SPDX-License-Identifier: MIT

mod actions;
mod client;
mod invariants;
mod probes;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use kylver_compositor::security_context::SecurityContextHost;
use kylver_compositor::state::KylverState;
use kylver_core::rules::PlacementSource;
use kylver_core::{OutputId, Size, WindowId};
use kylver_protocol::ipc::OutputSummary;
use kylver_protocol::wayland::client::{
    xdg_session_manager_v1::Reason, xdg_session_v1::XdgSessionV1,
    xdg_toplevel_session_v1::XdgToplevelSessionV1,
};
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_server::Display;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

use self::client::{
    APP_FLOAT_RULE, APP_PLAIN, APP_TILED_RULE, ConnectedSessionClient, ToplevelHandle, pump_many,
};
use kylver_tear_support::LocalBox;
use kylver_tear_support::wayland::create_headless_display;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ClientKind {
    RegularA,
    RegularB,
    SandboxA,
    SandboxB,
}

impl ClientKind {
    pub const ALL: [Self; 4] = [
        Self::RegularA,
        Self::RegularB,
        Self::SandboxA,
        Self::SandboxB,
    ];

    pub const fn sandbox_identity(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::RegularA | Self::RegularB => None,
            Self::SandboxA => Some(("flatpak", "org.tear.AppA")),
            Self::SandboxB => Some(("flatpak", "org.tear.AppB")),
        }
    }

    pub const fn namespace_key(self) -> u8 {
        match self {
            Self::RegularA | Self::RegularB => 0,
            Self::SandboxA => 1,
            Self::SandboxB => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SessionSlot {
    A1,
    A2,
    B1,
    SA1,
    SB1,
}

impl SessionSlot {
    pub const ALL: [Self; 5] = [Self::A1, Self::A2, Self::B1, Self::SA1, Self::SB1];

    pub const fn client(self) -> ClientKind {
        match self {
            Self::A1 | Self::A2 => ClientKind::RegularA,
            Self::B1 => ClientKind::RegularB,
            Self::SA1 => ClientKind::SandboxA,
            Self::SB1 => ClientKind::SandboxB,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WindowSlot {
    AWin1,
    AWin2,
    BWin1,
    SAWin1,
    SBWin1,
}

impl WindowSlot {
    pub const ALL: [Self; 5] = [
        Self::AWin1,
        Self::AWin2,
        Self::BWin1,
        Self::SAWin1,
        Self::SBWin1,
    ];

    pub const fn client(self) -> ClientKind {
        match self {
            Self::AWin1 | Self::AWin2 => ClientKind::RegularA,
            Self::BWin1 => ClientKind::RegularB,
            Self::SAWin1 => ClientKind::SandboxA,
            Self::SBWin1 => ClientKind::SandboxB,
        }
    }

    pub const fn app_id(self) -> &'static str {
        match self {
            Self::AWin1 => APP_PLAIN,
            Self::AWin2 => APP_TILED_RULE,
            Self::BWin1 => APP_FLOAT_RULE,
            Self::SAWin1 | Self::SBWin1 => APP_PLAIN,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NamePreset {
    Main,
    Editor,
    Tool,
}

impl NamePreset {
    pub const ALL: [Self; 3] = [Self::Main, Self::Editor, Self::Tool];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Editor => "editor",
            Self::Tool => "tool",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WireReason {
    Launch,
    Recover,
    SessionRestore,
}

impl WireReason {
    pub const fn to_wire(self) -> Reason {
        match self {
            Self::Launch => Reason::Launch,
            Self::Recover => Reason::Recover,
            Self::SessionRestore => Reason::SessionRestore,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MutationKind {
    ToggleFloating,
    SetFloatingRectA,
    SetFloatingRectB,
    ToggleMaximized,
    ToggleFullscreen,
    MoveWorkspace2,
    MoveOtherOutput,
    SetWeightWide,
    SetTagPip,
}

impl MutationKind {
    pub const ALL: [Self; 9] = [
        Self::ToggleFloating,
        Self::SetFloatingRectA,
        Self::SetFloatingRectB,
        Self::ToggleMaximized,
        Self::ToggleFullscreen,
        Self::MoveWorkspace2,
        Self::MoveOtherOutput,
        Self::SetWeightWide,
        Self::SetTagPip,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SessionProbeKind {
    GlobalVisibilityAndManagerDestroy,
    SessionLifecycleAndOwnerReplacement,
    AllManagerErrors,
    AllSessionErrors,
    RenameDestroyRemoveSemantics,
    RestoreOrderingAndInitialConfigure,
    RestoreReasonsOutputsAndPrecedence,
    MaximizeFullscreenRoundTrip,
    SandboxIsolationAndReplacementRaces,
    StoragePermissionsAtomicEvictionTtl,
    UnmapRemapAndReplaceEdgeCases,
    InjectiveEscapingPast256AndSingleEscape,
    QuotasAndNoActiveEviction,
    ReloadSecurityAndStaleTmpCleanup,
    WriteFailureDirtyRetry,
    PreCommitDragDiscardsSessionRestore,
    MissingClientStateIsolation,
    SurfaceDestroyedBeforeToplevelCleanup,
}

impl SessionProbeKind {
    pub const ALL: [Self; 18] = [
        Self::GlobalVisibilityAndManagerDestroy,
        Self::SessionLifecycleAndOwnerReplacement,
        Self::AllManagerErrors,
        Self::AllSessionErrors,
        Self::RenameDestroyRemoveSemantics,
        Self::RestoreOrderingAndInitialConfigure,
        Self::RestoreReasonsOutputsAndPrecedence,
        Self::MaximizeFullscreenRoundTrip,
        Self::SandboxIsolationAndReplacementRaces,
        Self::StoragePermissionsAtomicEvictionTtl,
        Self::UnmapRemapAndReplaceEdgeCases,
        Self::InjectiveEscapingPast256AndSingleEscape,
        Self::QuotasAndNoActiveEviction,
        Self::ReloadSecurityAndStaleTmpCleanup,
        Self::WriteFailureDirtyRetry,
        Self::PreCommitDragDiscardsSessionRestore,
        Self::MissingClientStateIsolation,
        Self::SurfaceDestroyedBeforeToplevelCleanup,
    ];
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionAction {
    ConnectClient {
        client: ClientKind,
    },
    DisconnectClient {
        client: ClientKind,
    },
    DestroyAndRebindManager {
        client: ClientKind,
    },
    OpenSession {
        slot: SessionSlot,
        reason: WireReason,
        known_from_slot: Option<SessionSlot>,
        unknown_id: bool,
    },
    DestroySession {
        slot: SessionSlot,
    },
    RemoveSession {
        slot: SessionSlot,
    },
    CreateToplevel {
        slot: WindowSlot,
        map_now: bool,
        tag_pip: bool,
    },
    BindToplevel {
        session: SessionSlot,
        window: WindowSlot,
        name: NamePreset,
        restore: bool,
    },
    MapPending {
        window: WindowSlot,
    },
    DestroyToplevelHandle {
        window: WindowSlot,
    },
    RenameToplevel {
        window: WindowSlot,
        name: NamePreset,
    },
    RemoveToplevel {
        session: SessionSlot,
        name: NamePreset,
    },
    DestroyToplevel {
        window: WindowSlot,
    },
    MutateWindow {
        window: WindowSlot,
        kind: MutationKind,
    },
    FlushDue,
    RestartCompositor,
    Probe {
        kind: SessionProbeKind,
    },
}

pub struct SessionEntry {
    pub resource: XdgSessionV1,
    pub tag: u64,
    pub session_id: String,
    pub namespace_key: u8,
    pub alive: bool,
    pub replaced: bool,
}

pub struct BindingEntry {
    pub session_slot: SessionSlot,
    pub name: String,
    pub handle: Option<XdgToplevelSessionV1>,
    pub tl_tag: u64,
    pub was_restore: bool,
    pub expected_restored_event: bool,
}

pub struct WindowEntry {
    pub handle: ToplevelHandle,
    pub win_id: Option<WindowId>,
    pub committed: bool,
    pub binding: Option<BindingEntry>,
    pub expected_source_session_restore: bool,
}

#[derive(Clone, Debug, Default)]
pub struct SavedToplevelModel {
    pub has_saved_state: bool,
}

#[derive(Clone, Debug, Default)]
pub struct SavedSessionModel {
    pub toplevels: BTreeMap<String, SavedToplevelModel>,
}

pub struct SessionManagementApp {
    pub tmp: TempDir,
    pub store_dir: PathBuf,
    pub rules_dir: PathBuf,
    pub display: Display<KylverState>,
    pub state: KylverState,
    pub sec_host: SecurityContextHost,
    pub out_a: OutputId,
    pub out_b: OutputId,
    pub next_listener_seq: u64,
    pub clients: HashMap<ClientKind, ConnectedSessionClient>,
    pub sessions: HashMap<SessionSlot, SessionEntry>,
    pub windows: HashMap<WindowSlot, WindowEntry>,
    pub saved_sessions: HashMap<(u8, String), SavedSessionModel>,
    pub remembered_ids: HashMap<u8, Vec<String>>,
    pub seen_generated_ids: HashSet<String>,
    pub active_protocol_error: Option<String>,
    pub recorded_failure: Option<Failure>,
}

fn repo_rules_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../rules")
}

pub fn write_test_rules(dir: &Path) -> Result<(), Failure> {
    let files = [
        (
            "session-tiled-rule.toml",
            r#"
[rule]
id = "session-tiled-rule"
priority = 0

[match]
app_id = { mode = "exact", value = "org.tear.SessionTiledRule" }

[placement]
floating = false
"#,
        ),
        (
            "session-float-rule.toml",
            r#"
[rule]
id = "session-float-rule"
priority = 0

[match]
app_id = { mode = "exact", value = "org.tear.SessionFloatRule" }

[placement]
floating = true
centered = true
initial_size = [500, 340]
"#,
        ),
        (
            "session-tag-pip.toml",
            r#"
[rule]
id = "session-tag-pip"
priority = 10

[match]
tag = { mode = "exact", value = "pip" }

[placement]
floating = true
centered = false
initial_size = [420, 260]
"#,
        ),
        (
            "session-tag-tiled.toml",
            r#"
[rule]
id = "session-tag-tiled"
priority = 10

[match]
tag = { mode = "exact", value = "tiled" }

[placement]
floating = false
"#,
        ),
    ];
    for (name, body) in files {
        fs::write(dir.join(name), body.trim_start())
            .map_err(|e| Failure::assert("write-rule", format!("write {name}: {e}")))?;
    }
    Ok(())
}

pub fn create_compositor(
    name: &str,
    store_dir: &Path,
    rules_dir: &Path,
) -> Result<(Display<KylverState>, KylverState, OutputId, OutputId), Failure> {
    let (display, mut state) = create_headless_display(name, Size::new(1280, 720))?;
    state.reload_rules_from_dirs(
        vec![repo_rules_dir(), rules_dir.to_path_buf()],
        Some(rules_dir.to_path_buf()),
    );
    state.set_session_store_dir(store_dir.to_path_buf());
    let out_a = state
        .primary_output()
        .ok_or_else(|| Failure::assert("primary-out", "missing primary output"))?
        .id;
    let base = state
        .primary_output_info()
        .ok_or_else(|| Failure::assert("primary-out-info", "missing primary output info"))?
        .clone();
    let out_b = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        serial: "SERIAL-B".to_owned(),
        x: 1280,
        width: 800,
        height: 600,
        ..base
    });
    Ok((display, state, out_a, out_b))
}

impl SessionManagementApp {
    fn open() -> Result<Self, Failure> {
        let tmp =
            TempDir::new().map_err(|e| Failure::assert("tempdir", format!("TempDir::new: {e}")))?;
        let store_dir = tmp.path().join("sessions");
        let rules_dir = tmp.path().join("rules");
        fs::create_dir_all(&rules_dir)
            .map_err(|e| Failure::assert("rules-mkdir", format!("{e}")))?;
        write_test_rules(&rules_dir)?;

        let (mut display, state, out_a, out_b) =
            create_compositor("tear-session-mgmt", &store_dir, &rules_dir)?;
        let sec_host = SecurityContextHost::new()
            .map_err(|e| Failure::assert("sec-host", format!("SecurityContextHost::new: {e}")))?;
        let reg_a = ConnectedSessionClient::connect_pair(&mut display)?;
        let mut clients = HashMap::new();
        clients.insert(ClientKind::RegularA, reg_a);

        let mut app = Self {
            tmp,
            store_dir,
            rules_dir,
            display,
            state,
            sec_host,
            out_a,
            out_b,
            next_listener_seq: 0,
            clients,
            sessions: HashMap::new(),
            windows: HashMap::new(),
            saved_sessions: HashMap::new(),
            remembered_ids: HashMap::new(),
            seen_generated_ids: HashSet::new(),
            active_protocol_error: None,
            recorded_failure: None,
        };
        app.pump_all();
        Ok(app)
    }

    pub fn pump_all(&mut self) {
        let mut order: Vec<ClientKind> = self.clients.keys().copied().collect();
        order.sort();
        let mut refs: Vec<&mut ConnectedSessionClient> = Vec::with_capacity(order.len());
        let mut extracted: Vec<(ClientKind, ConnectedSessionClient)> = Vec::new();
        for kind in order {
            if let Some(cli) = self.clients.remove(&kind) {
                extracted.push((kind, cli));
            }
        }
        for (_, cli) in &mut extracted {
            refs.push(cli);
        }
        let err = pump_many(
            &mut self.display,
            &mut self.state,
            &mut self.sec_host,
            &mut refs,
        );
        drop(refs);
        for (kind, cli) in extracted {
            self.clients.insert(kind, cli);
        }
        if err.is_some() && self.active_protocol_error.is_none() {
            self.active_protocol_error = err;
        }
    }

    pub fn live_session_count(&self) -> usize {
        self.sessions.values().filter(|s| s.alive).count()
    }

    pub fn live_tracked_window_count(&self) -> usize {
        self.windows
            .values()
            .filter(|w| {
                w.win_id.is_some()
                    && w.binding.as_ref().is_some_and(|b| {
                        self.sessions.get(&b.session_slot).is_some_and(|s| s.alive)
                    })
            })
            .count()
    }

    pub fn record_created_id(&mut self, ns: u8, session_id: String) -> Result<(), Failure> {
        if !self.seen_generated_ids.insert(session_id.clone()) {
            return Err(Failure::assert(
                "duplicate-session-id",
                format!("generated duplicate session_id {session_id}"),
            ));
        }
        let list = self.remembered_ids.entry(ns).or_default();
        if !list.contains(&session_id) {
            list.push(session_id.clone());
        }
        self.saved_sessions.entry((ns, session_id)).or_default();
        Ok(())
    }

    pub fn clear_clients_and_live_handles(&mut self) {
        let win_slots: Vec<WindowSlot> = self.windows.keys().copied().collect();
        for ws in win_slots {
            if let Some(mut entry) = self.windows.remove(&ws) {
                if let Some(binding) = entry.binding.take()
                    && let Some(h) = binding.handle
                {
                    h.destroy();
                }
                if let Some(cli) = self.clients.get_mut(&ws.client()) {
                    entry.handle.destroy_all(&mut cli.data);
                }
            }
        }
        let sess_slots: Vec<SessionSlot> = self.sessions.keys().copied().collect();
        for ss in sess_slots {
            if let Some(entry) = self.sessions.remove(&ss) {
                entry.resource.destroy();
            }
        }
        self.pump_all();
        self.clients.clear();
    }

    pub fn check_expected_source(&self, ws: WindowSlot) -> Result<(), Failure> {
        let Some(entry) = self.windows.get(&ws) else {
            return Ok(());
        };
        if entry.expected_source_session_restore
            && let Some(win_id) = entry.win_id
            && self.state.window_placement_source(win_id) != PlacementSource::SessionRestore
        {
            return Err(Failure::assert(
                "session-restore-source-lost",
                format!(
                    "{ws:?} expected SessionRestore source, got {:?}",
                    self.state.window_placement_source(win_id)
                ),
            ));
        }
        Ok(())
    }
}

impl Drop for SessionManagementApp {
    fn drop(&mut self) {
        self.clear_clients_and_live_handles();
        self.state.shutdown_session_state();
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionManagementSnap {
    pub active_sessions: usize,
    pub tracked_windows: usize,
    pub window_count: usize,
    pub connected_clients: usize,
    pub stored_sessions: usize,
}

struct SessionManagementHost;

impl Host for SessionManagementHost {
    type App = LocalBox<SessionManagementApp>;
    type Action = SessionAction;
    type Reply = ();
    type Snap = SessionManagementSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<Self::App, Failure> {
        LocalBox::new(SessionManagementApp::open)
    }

    fn act(
        &self,
        app: &mut Self::App,
        action: SessionAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| actions::apply_action(inner, action))
    }

    fn observe(
        &self,
        app: &LocalBox<SessionManagementApp>,
        _ctx: &HostCtx,
    ) -> Option<SessionManagementSnap> {
        app.exec(|inner| {
            Some(SessionManagementSnap {
                active_sessions: inner.state.session_management.active_session_count(),
                tracked_windows: inner.state.session_management.tracked_window_count(),
                window_count: inner.state.core.window_order().len(),
                connected_clients: inner.clients.len(),
                stored_sessions: inner.state.session_management.store().session_count(),
            })
        })
    }
}

pub struct SessionManagementTest;

impl Test for SessionManagementTest {
    type State = ();
    type Action = SessionAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "wayland-session-management".to_owned(),
            description: Some(
                "xdg-session-management-v1 global visibility, lifecycle, owner replacement, protocol errors, rename/destroy/remove semantics, restore ordering & precedence, maximize/fullscreen round-trip, sandbox isolation, persistence & eviction, and wire probes"
                    .to_owned(),
            ),
            max_steps: Some(60),
            bug: None,
            services: None,
            hosts: vec!["session_mgmt".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("session_mgmt", SessionManagementHost)
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<SessionAction>> {
        let snap = w
            .app::<LocalBox<SessionManagementApp>>("session_mgmt")
            .exec(|app| {
                let connected: Vec<ClientKind> = app.clients.keys().copied().collect();
                let sessions: Vec<(SessionSlot, bool, u8, String)> = app
                    .sessions
                    .iter()
                    .map(|(&s, e)| (s, e.alive, e.namespace_key, e.session_id.clone()))
                    .collect();
                type WindowSnap = (WindowSlot, bool, Option<(SessionSlot, String)>, bool);
                let windows: Vec<WindowSnap> = app
                    .windows
                    .iter()
                    .map(|(&ws, e)| {
                        (
                            ws,
                            e.committed,
                            e.binding.as_ref().map(|b| (b.session_slot, b.name.clone())),
                            e.binding.as_ref().is_some_and(|b| b.handle.is_some()),
                        )
                    })
                    .collect();
                let saved_names: HashMap<(u8, String), HashSet<String>> = app
                    .saved_sessions
                    .iter()
                    .map(|(k, v)| (k.clone(), v.toplevels.keys().cloned().collect()))
                    .collect();
                (connected, sessions, windows, saved_names)
            });
        let (connected, sessions, windows, saved_names) = snap;
        let is_conn = |c: ClientKind| connected.contains(&c);
        let sess_alive = |s: SessionSlot| {
            sessions
                .iter()
                .find(|(slot, _, _, _)| *slot == s)
                .is_some_and(|(_, alive, _, _)| *alive)
        };
        let sess_info = |s: SessionSlot| sessions.iter().find(|(slot, _, _, _)| *slot == s);
        let win_info = |ws: WindowSlot| windows.iter().find(|(slot, _, _, _)| *slot == ws);

        let mut out = Vec::new();
        for c in ClientKind::ALL {
            if !is_conn(c) {
                if c.sandbox_identity().is_none() || is_conn(ClientKind::RegularA) {
                    out.push(Choice::exact(SessionAction::ConnectClient { client: c }).weight(4));
                }
            } else {
                if c != ClientKind::RegularA {
                    out.push(
                        Choice::exact(SessionAction::DisconnectClient { client: c }).weight(1),
                    );
                }
                out.push(
                    Choice::exact(SessionAction::DestroyAndRebindManager { client: c }).weight(1),
                );
            }
        }

        for s in SessionSlot::ALL {
            if !is_conn(s.client()) {
                continue;
            }
            if sess_alive(s) {
                out.push(Choice::exact(SessionAction::DestroySession { slot: s }).weight(2));
                out.push(Choice::exact(SessionAction::RemoveSession { slot: s }).weight(1));
                for name in NamePreset::ALL {
                    out.push(
                        Choice::exact(SessionAction::RemoveToplevel { session: s, name }).weight(1),
                    );
                }
            } else {
                out.push(
                    Choice::exact(SessionAction::OpenSession {
                        slot: s,
                        reason: WireReason::Launch,
                        known_from_slot: None,
                        unknown_id: false,
                    })
                    .weight(4),
                );
                out.push(
                    Choice::exact(SessionAction::OpenSession {
                        slot: s,
                        reason: WireReason::Recover,
                        known_from_slot: None,
                        unknown_id: true,
                    })
                    .weight(1),
                );
                for other in SessionSlot::ALL {
                    if other == s {
                        continue;
                    }
                    if let Some((_, other_alive, other_ns, other_sid)) = sess_info(other)
                        && !other_sid.is_empty()
                    {
                        let same_client = other.client() == s.client();
                        let same_ns = *other_ns == s.client().namespace_key();
                        if same_client && same_ns && *other_alive {
                            continue;
                        }
                        out.push(
                            Choice::exact(SessionAction::OpenSession {
                                slot: s,
                                reason: WireReason::SessionRestore,
                                known_from_slot: Some(other),
                                unknown_id: false,
                            })
                            .weight(2),
                        );
                    }
                }
            }
        }

        for ws in WindowSlot::ALL {
            if !is_conn(ws.client()) {
                continue;
            }
            if let Some((_, committed, binding_info, has_handle)) = win_info(ws) {
                if !*committed {
                    out.push(Choice::exact(SessionAction::MapPending { window: ws }).weight(5));
                } else {
                    for kind in MutationKind::ALL {
                        out.push(
                            Choice::exact(SessionAction::MutateWindow { window: ws, kind })
                                .weight(1),
                        );
                    }
                }
                if let Some((bs, current_name)) = binding_info {
                    if *has_handle && sess_alive(*bs) {
                        out.push(
                            Choice::exact(SessionAction::DestroyToplevelHandle { window: ws })
                                .weight(1),
                        );
                        let (ns, sid) = sess_info(*bs)
                            .map(|(_, _, ns, sid)| (*ns, sid.clone()))
                            .unwrap_or((0, String::new()));
                        for name in NamePreset::ALL {
                            let target = name.as_str();
                            let taken_saved = target != current_name
                                && saved_names
                                    .get(&(ns, sid.clone()))
                                    .is_some_and(|set| set.contains(target));
                            let taken_live = target != current_name
                                && windows.iter().any(|(_, _, bi, _)| {
                                    bi.as_ref().is_some_and(|(s, n)| *s == *bs && n == target)
                                });
                            if !taken_saved && !taken_live {
                                out.push(
                                    Choice::exact(SessionAction::RenameToplevel {
                                        window: ws,
                                        name,
                                    })
                                    .weight(1),
                                );
                            }
                        }
                    }
                } else {
                    for s in SessionSlot::ALL {
                        if s.client() != ws.client() || !sess_alive(s) {
                            continue;
                        }
                        let Some((_, _, ns, sid)) = sess_info(s) else {
                            continue;
                        };
                        let saved_set = saved_names.get(&(*ns, sid.clone()));
                        for name in NamePreset::ALL {
                            let target = name.as_str();
                            let live_taken = windows.iter().any(|(_, _, bi, _)| {
                                bi.as_ref().is_some_and(|(bs, n)| *bs == s && n == target)
                            });
                            if live_taken {
                                continue;
                            }
                            let already_saved = saved_set.is_some_and(|set| set.contains(target));
                            if !already_saved {
                                out.push(
                                    Choice::exact(SessionAction::BindToplevel {
                                        session: s,
                                        window: ws,
                                        name,
                                        restore: false,
                                    })
                                    .weight(3),
                                );
                            }
                            if !*committed {
                                out.push(
                                    Choice::exact(SessionAction::BindToplevel {
                                        session: s,
                                        window: ws,
                                        name,
                                        restore: true,
                                    })
                                    .weight(3),
                                );
                            }
                        }
                    }
                }
                out.push(Choice::exact(SessionAction::DestroyToplevel { window: ws }).weight(1));
            } else {
                out.push(
                    Choice::exact(SessionAction::CreateToplevel {
                        slot: ws,
                        map_now: false,
                        tag_pip: false,
                    })
                    .weight(4),
                );
                out.push(
                    Choice::exact(SessionAction::CreateToplevel {
                        slot: ws,
                        map_now: true,
                        tag_pip: true,
                    })
                    .weight(2),
                );
            }
        }

        out.push(Choice::exact(SessionAction::FlushDue).weight(2));
        out.push(Choice::exact(SessionAction::RestartCompositor).weight(1));
        for kind in SessionProbeKind::ALL {
            out.push(Choice::exact(SessionAction::Probe { kind }).weight(1));
        }
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: SessionAction) -> Result<(), Failure> {
        w.send("session_mgmt", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        w.app::<LocalBox<SessionManagementApp>>("session_mgmt")
            .exec(invariants::check_invariants)
    }
}
