// SPDX-License-Identifier: MIT

mod actions;
mod client;
mod invariants;
mod probes;

use std::collections::{BTreeMap, HashMap};
use std::os::unix::net::UnixStream;

use kylver_compositor::security_context::SecurityContextHost;
use kylver_compositor::state::KylverState;
use kylver_core::{OutputId, Size, WindowId};
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_server::Display;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

use self::client::{AppWindowHandle, ConnectedApp, ConnectedLocker, ConnectedObserver};
use crate::local_box::LocalBox;
use crate::wl_pump::{
    create_headless_display, pump_client_once, pump_server_only, record_first_error,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ObserverKind {
    ObsV3,
    ObsV1,
    ObsLate,
}

impl ObserverKind {
    pub const ALL: [Self; 3] = [Self::ObsV3, Self::ObsV1, Self::ObsLate];

    pub const fn has_ext_ws(self) -> bool {
        !matches!(self, Self::ObsV1)
    }

    pub const fn ft_version(self) -> u32 {
        match self {
            Self::ObsV3 | Self::ObsLate => 3,
            Self::ObsV1 => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum WindowSlot {
    Alpha,
    Beta,
    Gamma,
    Delta,
}

impl WindowSlot {
    pub const ALL: [Self; 4] = [Self::Alpha, Self::Beta, Self::Gamma, Self::Delta];

    pub const fn base_title(self) -> &'static str {
        match self {
            Self::Alpha => "Alpha Window",
            Self::Beta => "Beta Window",
            Self::Gamma => "Gamma Window",
            Self::Delta => "Delta Window",
        }
    }

    pub const fn base_app_id(self) -> &'static str {
        match self {
            Self::Alpha => "org.tear.Alpha",
            Self::Beta => "org.tear.Beta",
            Self::Gamma => "org.tear.Gamma",
            Self::Delta => "org.tear.Delta",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnsupportedWsOp {
    Deactivate,
    AssignSameManager,
    CreateWorkspace,
    Remove,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FullscreenTarget {
    None,
    FirstOutput,
    SecondOutput,
    MirroredOutput,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReconfigKind {
    Disable,
    Enable,
    MirrorPrimary,
    Unmirror,
    Rename,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProbeKind {
    SandboxGatingEndToEnd,
    ExtWorkspaceInitialSnapshotAndLateBind,
    ExtWorkspaceOutputTopologyAndRename,
    ExtWorkspaceAtomicCommitQueueCapAndIsolation,
    ExtWorkspaceUrgencyAndStop,
    ForeignToplevelVersionGating,
    ForeignToplevelParentLifecycle,
    ForeignToplevelActivateEdgeCases,
    ForeignToplevelFullscreenAndRectErrors,
    ForeignToplevelLockscreenAndStop,
    AllOutputsRemovedAndRestored,
    ExtWorkspaceOutputLeaveAndStopAfterDestroy,
    FullscreenUnfocusedOutputFocusInvariant,
    UnchangedMetadataCommitSkipsDone,
    UnsupportedExtWorkspaceOpsDoNotStarveActivate,
    BatchedExtWorkspaceCommitSyncsOnce,
    ZeroOutputLimboBlocksRestoreStashedFallback,
}

impl ProbeKind {
    pub const ALL: [Self; 17] = [
        Self::SandboxGatingEndToEnd,
        Self::ExtWorkspaceInitialSnapshotAndLateBind,
        Self::ExtWorkspaceOutputTopologyAndRename,
        Self::ExtWorkspaceAtomicCommitQueueCapAndIsolation,
        Self::ExtWorkspaceUrgencyAndStop,
        Self::ForeignToplevelVersionGating,
        Self::ForeignToplevelParentLifecycle,
        Self::ForeignToplevelActivateEdgeCases,
        Self::ForeignToplevelFullscreenAndRectErrors,
        Self::ForeignToplevelLockscreenAndStop,
        Self::AllOutputsRemovedAndRestored,
        Self::ExtWorkspaceOutputLeaveAndStopAfterDestroy,
        Self::FullscreenUnfocusedOutputFocusInvariant,
        Self::UnchangedMetadataCommitSkipsDone,
        Self::UnsupportedExtWorkspaceOpsDoNotStarveActivate,
        Self::BatchedExtWorkspaceCommitSyncsOnce,
        Self::ZeroOutputLimboBlocksRestoreStashedFallback,
    ];
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MgmtAction {
    AddOutput,
    AddMirroredOutput,
    RemoveSecondaryOutput,
    ReconfigureSecondaryOutput {
        kind: ReconfigKind,
    },
    SetWorkspaceCount {
        count: u32,
    },
    SwitchWorkspaceDirect {
        output_idx: usize,
        ws_idx: u32,
    },
    SetUrgent {
        slot: WindowSlot,
        urgent: bool,
    },
    FocusWindowDirect {
        slot: WindowSlot,
    },
    ToggleOverview,
    CreateWindow {
        slot: WindowSlot,
        parent: Option<WindowSlot>,
    },
    UpdateWindowTitle {
        slot: WindowSlot,
        alt: bool,
    },
    UpdateWindowAppId {
        slot: WindowSlot,
        alt: bool,
    },
    ReparentWindow {
        slot: WindowSlot,
        parent: Option<WindowSlot>,
    },
    MoveWindowToOutput {
        slot: WindowSlot,
        output_idx: usize,
    },
    DestroyWindow {
        slot: WindowSlot,
    },
    QueueWorkspaceActivate {
        obs: ObserverKind,
        output_idx: usize,
        ws_idx: u32,
    },
    QueueWorkspaceUnsupported {
        obs: ObserverKind,
        op: UnsupportedWsOp,
    },
    CommitWorkspaceOps {
        obs: ObserverKind,
    },
    DestroyWorkspaceGroupHandle {
        obs: ObserverKind,
        output_idx: usize,
    },
    DestroyWorkspaceHandle {
        obs: ObserverKind,
        output_idx: usize,
        ws_idx: u32,
    },
    StopAndRebindExtWorkspace {
        obs: ObserverKind,
    },
    ToplevelActivate {
        obs: ObserverKind,
        slot: WindowSlot,
    },
    ToplevelClose {
        obs: ObserverKind,
        slot: WindowSlot,
    },
    ToplevelSetMaximized {
        obs: ObserverKind,
        slot: WindowSlot,
        enabled: bool,
    },
    ToplevelSetMinimized {
        obs: ObserverKind,
        slot: WindowSlot,
        enabled: bool,
    },
    ToplevelSetFullscreen {
        obs: ObserverKind,
        slot: WindowSlot,
        target: FullscreenTarget,
    },
    ToplevelSetRect {
        obs: ObserverKind,
        slot: WindowSlot,
        clear: bool,
    },
    DestroyToplevelHandle {
        obs: ObserverKind,
        slot: WindowSlot,
    },
    StopAndRebindForeignToplevel {
        obs: ObserverKind,
    },
    BindLateOutputs {
        obs: ObserverKind,
    },
    ReleaseOutputs {
        obs: ObserverKind,
    },
    ReconnectObserver {
        obs: ObserverKind,
    },
    ToggleLock,
    Probe {
        kind: ProbeKind,
    },
}

pub struct WindowEntry {
    pub handle: AppWindowHandle,
    pub win_id: Option<WindowId>,
    pub title: String,
    pub app_id: String,
    pub parent: Option<WindowSlot>,
}

#[derive(Clone, Debug)]
pub struct PendingWsCheck {
    pub done_before: usize,
    pub active_by_output: BTreeMap<OutputId, u32>,
    pub ws_counts_by_output: BTreeMap<OutputId, usize>,
}

pub struct WorkspaceToplevelMgmtApp {
    pub _tmp: TempDir,
    pub display: Display<KylverState>,
    pub state: KylverState,
    pub sec_host: SecurityContextHost,
    pub next_output_seq: u32,
    pub app_client: Option<ConnectedApp>,
    pub locker: Option<ConnectedLocker>,
    pub obs_v3: Option<ConnectedObserver>,
    pub obs_v1: Option<ConnectedObserver>,
    pub obs_late: Option<ConnectedObserver>,
    pub sandboxed: Option<(ConnectedObserver, UnixStream)>,
    pub windows: BTreeMap<WindowSlot, WindowEntry>,
    pub secondary_outputs: Vec<OutputId>,
    pub mirrored_outputs: Vec<OutputId>,
    pub pending_ws_checks: HashMap<ObserverKind, PendingWsCheck>,
    pub protocol_error: Option<String>,
    pub recorded_failure: Option<Failure>,
}

impl WorkspaceToplevelMgmtApp {
    pub fn new() -> Result<Self, Failure> {
        let tmp =
            TempDir::new().map_err(|e| Failure::assert("tempdir", format!("TempDir::new: {e}")))?;
        let (mut display, state) =
            create_headless_display("kylver-tear-ws-ft", Size::new(1280, 720))?;
        let sec_host = SecurityContextHost::new()
            .map_err(|e| Failure::assert("sec-host", format!("SecurityContextHost::new: {e}")))?;
        let mut app_client = ConnectedApp::connect(&mut display)?;
        let mut locker = ConnectedLocker::connect(&mut display)?;
        let mut obs_v3 = ConnectedObserver::connect_pair(&mut display, true, true, Some(3))?;
        let mut obs_v1 = ConnectedObserver::connect_pair(&mut display, true, false, Some(1))?;
        let mut obs_late = ConnectedObserver::connect_pair(&mut display, false, true, Some(3))?;

        let sock_path = tmp.path().join("init-sbx.sock");
        let mut app = Self {
            _tmp: tmp,
            display,
            state,
            sec_host,
            next_output_seq: 1,
            app_client: None,
            locker: None,
            obs_v3: None,
            obs_v1: None,
            obs_late: None,
            sandboxed: None,
            windows: BTreeMap::new(),
            secondary_outputs: Vec::new(),
            mirrored_outputs: Vec::new(),
            pending_ws_checks: HashMap::new(),
            protocol_error: None,
            recorded_failure: None,
        };
        for _ in 0..8 {
            let _ = app_client.conn.flush();
            let _ = locker.conn.flush();
            let _ = obs_v3.conn.flush();
            let _ = obs_v1.conn.flush();
            let _ = obs_late.conn.flush();
            pump_server_only(&mut app.display, &mut app.state);
            let _ = pump_client_once(
                &app_client.conn,
                &mut app_client.queue,
                &mut app_client.data,
            );
            let _ = pump_client_once(&locker.conn, &mut locker.queue, &mut locker.data);
            let _ = pump_client_once(&obs_v3.conn, &mut obs_v3.queue, &mut obs_v3.data);
            let _ = pump_client_once(&obs_v1.conn, &mut obs_v1.queue, &mut obs_v1.data);
            let _ = pump_client_once(&obs_late.conn, &mut obs_late.queue, &mut obs_late.data);
        }
        let (sbx_stream, close_write) = app_client.create_sandboxed_stream(
            &mut app.display,
            &mut app.state,
            &mut app.sec_host,
            sock_path,
            "org.tear.SandboxedObserver",
            "inst-init",
        )?;
        let sbx = ConnectedObserver::connect_stream(sbx_stream, true, false, None)?;
        app.app_client = Some(app_client);
        app.locker = Some(locker);
        app.obs_v3 = Some(obs_v3);
        app.obs_v1 = Some(obs_v1);
        app.obs_late = Some(obs_late);
        app.sandboxed = Some((sbx, close_write));
        app.pump_all();
        Ok(app)
    }

    pub fn observer(&self, kind: ObserverKind) -> Option<&ConnectedObserver> {
        match kind {
            ObserverKind::ObsV3 => self.obs_v3.as_ref(),
            ObserverKind::ObsV1 => self.obs_v1.as_ref(),
            ObserverKind::ObsLate => self.obs_late.as_ref(),
        }
    }

    pub fn observer_mut(&mut self, kind: ObserverKind) -> Option<&mut ConnectedObserver> {
        match kind {
            ObserverKind::ObsV3 => self.obs_v3.as_mut(),
            ObserverKind::ObsV1 => self.obs_v1.as_mut(),
            ObserverKind::ObsLate => self.obs_late.as_mut(),
        }
    }

    pub fn take_observer(&mut self, kind: ObserverKind) -> Option<ConnectedObserver> {
        match kind {
            ObserverKind::ObsV3 => self.obs_v3.take(),
            ObserverKind::ObsV1 => self.obs_v1.take(),
            ObserverKind::ObsLate => self.obs_late.take(),
        }
    }

    pub fn set_observer(&mut self, kind: ObserverKind, obs: ConnectedObserver) {
        match kind {
            ObserverKind::ObsV3 => self.obs_v3 = Some(obs),
            ObserverKind::ObsV1 => self.obs_v1 = Some(obs),
            ObserverKind::ObsLate => self.obs_late = Some(obs),
        }
    }

    pub fn independent_output_ids(&self) -> Vec<OutputId> {
        self.state
            .outputs
            .iter()
            .filter(|out| out.is_independent() && out.global.is_some())
            .map(|out| out.id)
            .collect()
    }

    pub fn primary_output_name(&self) -> Option<String> {
        self.state
            .outputs
            .iter()
            .find(|out| out.is_independent())
            .map(|out| out.info.name.clone())
    }

    pub fn pump_all(&mut self) {
        let dh = self.display.handle();
        for _ in 0..8 {
            if let Some(ref c) = self.app_client {
                let _ = c.conn.flush();
            }
            if let Some(ref c) = self.locker {
                let _ = c.conn.flush();
            }
            if let Some(ref c) = self.obs_v3 {
                let _ = c.conn.flush();
            }
            if let Some(ref c) = self.obs_v1 {
                let _ = c.conn.flush();
            }
            if let Some(ref c) = self.obs_late {
                let _ = c.conn.flush();
            }
            if let Some((ref c, _)) = self.sandboxed {
                let _ = c.conn.flush();
            }
            self.sec_host.poll(&mut self.state, &dh);
            pump_server_only(&mut self.display, &mut self.state);
            if let Some(ref mut c) = self.app_client {
                let err = pump_client_once(&c.conn, &mut c.queue, &mut c.data);
                record_first_error(&mut self.protocol_error, err);
            }
            if let Some(ref mut c) = self.locker {
                let err = pump_client_once(&c.conn, &mut c.queue, &mut c.data);
                record_first_error(&mut self.protocol_error, err);
            }
            if let Some(ref mut c) = self.obs_v3 {
                let err = pump_client_once(&c.conn, &mut c.queue, &mut c.data);
                record_first_error(&mut self.protocol_error, err);
            }
            if let Some(ref mut c) = self.obs_v1 {
                let err = pump_client_once(&c.conn, &mut c.queue, &mut c.data);
                record_first_error(&mut self.protocol_error, err);
            }
            if let Some(ref mut c) = self.obs_late {
                let err = pump_client_once(&c.conn, &mut c.queue, &mut c.data);
                record_first_error(&mut self.protocol_error, err);
            }
            if let Some((ref mut c, _)) = self.sandboxed {
                let err = pump_client_once(&c.conn, &mut c.queue, &mut c.data);
                record_first_error(&mut self.protocol_error, err);
            }
        }
    }

    pub fn active_ws_manager_count(&self) -> usize {
        ObserverKind::ALL
            .into_iter()
            .filter_map(|k| self.observer(k))
            .flat_map(|obs| obs.data.ws_managers.values())
            .filter(|m| m.handle.is_some() && !m.finished)
            .count()
    }

    pub fn active_ft_manager_count(&self) -> usize {
        ObserverKind::ALL
            .into_iter()
            .filter_map(|k| self.observer(k))
            .filter(|obs| obs.data.ft.handle.is_some() && !obs.data.ft.finished)
            .count()
    }
}

impl Drop for WorkspaceToplevelMgmtApp {
    fn drop(&mut self) {
        if let Some(mut locker) = self.locker.take() {
            locker.unlock();
            let _ = locker.conn.flush();
        }
        for (_, entry) in std::mem::take(&mut self.windows) {
            entry.handle.destroy();
        }
        if let Some(app_client) = self.app_client.take() {
            let _ = app_client.conn.flush();
        }
        if let Some(obs) = self.obs_v3.take() {
            obs.release_resources();
        }
        if let Some(obs) = self.obs_v1.take() {
            obs.release_resources();
        }
        if let Some(obs) = self.obs_late.take() {
            obs.release_resources();
        }
        if let Some((sbx, close_write)) = self.sandboxed.take() {
            sbx.release_resources();
            drop(close_write);
        }
        pump_server_only(&mut self.display, &mut self.state);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceToplevelSnap {
    pub window_count: usize,
    pub independent_outputs: usize,
    pub ws_managers: usize,
    pub ft_managers: usize,
    pub locked: bool,
}

pub struct WorkspaceToplevelMgmtHost;

impl Host for WorkspaceToplevelMgmtHost {
    type App = LocalBox<WorkspaceToplevelMgmtApp>;
    type Action = MgmtAction;
    type Reply = ();
    type Snap = WorkspaceToplevelSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<Self::App, Failure> {
        LocalBox::new(WorkspaceToplevelMgmtApp::new)
    }

    fn act(
        &self,
        app: &mut Self::App,
        action: Self::Action,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |a| actions::apply_action(a, action));
        Ok(())
    }

    fn observe(&self, app: &Self::App, _ctx: &HostCtx) -> Option<Self::Snap> {
        app.exec(|a| {
            Some(WorkspaceToplevelSnap {
                window_count: a.windows.len(),
                independent_outputs: a.independent_output_ids().len(),
                ws_managers: a.active_ws_manager_count(),
                ft_managers: a.active_ft_manager_count(),
                locked: a.state.core.is_locked(),
            })
        })
    }
}

pub struct WorkspaceToplevelMgmtTest;

impl Test for WorkspaceToplevelMgmtTest {
    type State = ();
    type Action = MgmtAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "wayland-workspace-toplevel-mgmt".to_owned(),
            description: Some(
                "ext-workspace-v1 and zwlr-foreign-toplevel-management-v1 wire protocols, atomic commit transactions, version gating, sandbox filtering, lockscreen blocking, and lifecycle invariants".to_owned(),
            ),
            max_steps: Some(60),
            bug: None,
            services: None,
            hosts: vec!["ws_ft".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("ws_ft", WorkspaceToplevelMgmtHost)
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<MgmtAction>> {
        let snap = w
            .app::<LocalBox<WorkspaceToplevelMgmtApp>>("ws_ft")
            .exec(|app| {
                let win_slots: Vec<WindowSlot> = app.windows.keys().copied().collect();
                let indep_count = app.independent_output_ids().len();
                let has_secondary = !app.secondary_outputs.is_empty();
                let has_mirror = !app.mirrored_outputs.is_empty();
                let ws_count = app.state.core.workspace_count();
                let pending: Vec<ObserverKind> = app.pending_ws_checks.keys().copied().collect();
                (
                    win_slots,
                    indep_count,
                    has_secondary,
                    has_mirror,
                    ws_count,
                    pending,
                )
            });
        let (win_slots, indep_count, has_secondary, has_mirror, ws_count, pending) = snap;
        let mut out = Vec::new();

        if indep_count < 3 {
            out.push(Choice::exact(MgmtAction::AddOutput).weight(2));
        }
        if indep_count >= 1 && !has_mirror {
            out.push(Choice::exact(MgmtAction::AddMirroredOutput).weight(1));
        }
        if has_secondary {
            out.push(Choice::exact(MgmtAction::RemoveSecondaryOutput).weight(2));
            for kind in [
                ReconfigKind::Disable,
                ReconfigKind::Enable,
                ReconfigKind::MirrorPrimary,
                ReconfigKind::Unmirror,
                ReconfigKind::Rename,
            ] {
                out.push(Choice::exact(MgmtAction::ReconfigureSecondaryOutput { kind }).weight(1));
            }
        }
        for count in [3_u32, 5, 6] {
            if count != ws_count {
                out.push(Choice::exact(MgmtAction::SetWorkspaceCount { count }).weight(1));
            }
        }
        for out_idx in 0..indep_count.max(1) {
            for ws_idx in 1..=ws_count.min(4) {
                out.push(
                    Choice::exact(MgmtAction::SwitchWorkspaceDirect {
                        output_idx: out_idx,
                        ws_idx,
                    })
                    .weight(1),
                );
            }
        }
        out.push(Choice::exact(MgmtAction::ToggleOverview).weight(1));
        out.push(Choice::exact(MgmtAction::ToggleLock).weight(1));

        for slot in WindowSlot::ALL {
            if win_slots.contains(&slot) {
                out.push(Choice::exact(MgmtAction::SetUrgent { slot, urgent: true }).weight(2));
                out.push(
                    Choice::exact(MgmtAction::SetUrgent {
                        slot,
                        urgent: false,
                    })
                    .weight(1),
                );
                out.push(Choice::exact(MgmtAction::FocusWindowDirect { slot }).weight(2));
                out.push(
                    Choice::exact(MgmtAction::UpdateWindowTitle { slot, alt: true }).weight(1),
                );
                out.push(
                    Choice::exact(MgmtAction::UpdateWindowTitle { slot, alt: false }).weight(1),
                );
                out.push(
                    Choice::exact(MgmtAction::UpdateWindowAppId { slot, alt: true }).weight(1),
                );
                out.push(
                    Choice::exact(MgmtAction::ReparentWindow { slot, parent: None }).weight(1),
                );
                for p in WindowSlot::ALL {
                    if p != slot && win_slots.contains(&p) {
                        out.push(
                            Choice::exact(MgmtAction::ReparentWindow {
                                slot,
                                parent: Some(p),
                            })
                            .weight(1),
                        );
                    }
                }
                if indep_count > 1 {
                    out.push(
                        Choice::exact(MgmtAction::MoveWindowToOutput {
                            slot,
                            output_idx: 1,
                        })
                        .weight(2),
                    );
                }
                out.push(Choice::exact(MgmtAction::DestroyWindow { slot }).weight(2));
                for obs in ObserverKind::ALL {
                    out.push(Choice::exact(MgmtAction::ToplevelActivate { obs, slot }).weight(2));
                    out.push(Choice::exact(MgmtAction::ToplevelClose { obs, slot }).weight(1));
                    out.push(
                        Choice::exact(MgmtAction::ToplevelSetMaximized {
                            obs,
                            slot,
                            enabled: true,
                        })
                        .weight(1),
                    );
                    out.push(
                        Choice::exact(MgmtAction::ToplevelSetMaximized {
                            obs,
                            slot,
                            enabled: false,
                        })
                        .weight(1),
                    );
                    out.push(
                        Choice::exact(MgmtAction::ToplevelSetMinimized {
                            obs,
                            slot,
                            enabled: true,
                        })
                        .weight(1),
                    );
                    out.push(
                        Choice::exact(MgmtAction::ToplevelSetMinimized {
                            obs,
                            slot,
                            enabled: false,
                        })
                        .weight(1),
                    );
                    for target in [
                        FullscreenTarget::None,
                        FullscreenTarget::FirstOutput,
                        FullscreenTarget::SecondOutput,
                        FullscreenTarget::MirroredOutput,
                    ] {
                        out.push(
                            Choice::exact(MgmtAction::ToplevelSetFullscreen { obs, slot, target })
                                .weight(1),
                        );
                    }
                    out.push(
                        Choice::exact(MgmtAction::ToplevelSetRect {
                            obs,
                            slot,
                            clear: false,
                        })
                        .weight(1),
                    );
                    out.push(
                        Choice::exact(MgmtAction::ToplevelSetRect {
                            obs,
                            slot,
                            clear: true,
                        })
                        .weight(1),
                    );
                    out.push(
                        Choice::exact(MgmtAction::DestroyToplevelHandle { obs, slot }).weight(1),
                    );
                }
            } else {
                out.push(Choice::exact(MgmtAction::CreateWindow { slot, parent: None }).weight(4));
                if let Some(&first_live) = win_slots.first() {
                    out.push(
                        Choice::exact(MgmtAction::CreateWindow {
                            slot,
                            parent: Some(first_live),
                        })
                        .weight(2),
                    );
                }
            }
        }

        for obs in [ObserverKind::ObsV3, ObserverKind::ObsLate] {
            for out_idx in 0..indep_count.max(1) {
                for ws_idx in 1..=ws_count.min(4) {
                    out.push(
                        Choice::exact(MgmtAction::QueueWorkspaceActivate {
                            obs,
                            output_idx: out_idx,
                            ws_idx,
                        })
                        .weight(2),
                    );
                }
            }
            for op in [
                UnsupportedWsOp::Deactivate,
                UnsupportedWsOp::AssignSameManager,
                UnsupportedWsOp::CreateWorkspace,
                UnsupportedWsOp::Remove,
            ] {
                out.push(
                    Choice::exact(MgmtAction::QueueWorkspaceUnsupported { obs, op }).weight(1),
                );
            }
            let commit_w = if pending.contains(&obs) { 8 } else { 1 };
            out.push(Choice::exact(MgmtAction::CommitWorkspaceOps { obs }).weight(commit_w));
            out.push(
                Choice::exact(MgmtAction::DestroyWorkspaceGroupHandle { obs, output_idx: 0 })
                    .weight(1),
            );
            out.push(
                Choice::exact(MgmtAction::DestroyWorkspaceHandle {
                    obs,
                    output_idx: 0,
                    ws_idx: 2,
                })
                .weight(1),
            );
            out.push(Choice::exact(MgmtAction::StopAndRebindExtWorkspace { obs }).weight(1));
        }

        for obs in ObserverKind::ALL {
            out.push(Choice::exact(MgmtAction::StopAndRebindForeignToplevel { obs }).weight(1));
            out.push(Choice::exact(MgmtAction::BindLateOutputs { obs }).weight(1));
            out.push(Choice::exact(MgmtAction::ReleaseOutputs { obs }).weight(1));
            out.push(Choice::exact(MgmtAction::ReconnectObserver { obs }).weight(1));
        }

        for kind in ProbeKind::ALL {
            out.push(Choice::exact(MgmtAction::Probe { kind }).weight(2));
        }
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: MgmtAction) -> Result<(), Failure> {
        w.send("ws_ft", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        w.app::<LocalBox<WorkspaceToplevelMgmtApp>>("ws_ft")
            .exec(invariants::check_invariants)
    }
}
