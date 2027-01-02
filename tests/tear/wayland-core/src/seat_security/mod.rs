// SPDX-License-Identifier: MIT

mod actions;
mod client;
mod invariants;

use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use kylver_compositor::security_context::SecurityContextHost;
use kylver_compositor::state::KylverState;
use kylver_core::Size;
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_server::Display;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

use self::client::{ClientRole, ConnectedSeatClient};
use kylver_tear_support::LocalBox;
use kylver_tear_support::wayland::{
    create_headless_display, pump_client_once, pump_server_only, record_first_error,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ActivationTokenKind {
    ValidFresh,
    UntrustedNoSerial,
    ReplayUsed,
    BogusUnknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SeatSecAction {
    ConnectNormal,
    ConnectTrustedShell,
    DisconnectClient(usize),
    CreateSecurityListener,
    ConnectSandboxed,
    CloseSecurityListener,
    MapWindow(usize),
    UnmapWindow(usize),
    DestroyWindow(usize),
    DestroySurfaceKeepingConstraint(usize),
    ClickWindow(usize),
    SwitchWorkspace(u32),
    MintActivationToken {
        client_idx: usize,
        with_serial: bool,
        with_surface: bool,
    },
    ActivateTarget {
        caller_idx: usize,
        target_idx: usize,
        kind: ActivationTokenKind,
    },
    LockPointer {
        client_idx: usize,
        persistent: bool,
    },
    ConfinePointer {
        client_idx: usize,
        persistent: bool,
    },
    SetCursorHint {
        client_idx: usize,
        x: i32,
        y: i32,
    },
    DestroyConstraint(usize),
    MovePointer {
        x: i32,
        y: i32,
    },
    DuplicateConstraintProbe,
}

pub struct ListenerHandle {
    pub path: PathBuf,
    pub close_write: UnixStream,
}

pub struct SeatSecApp {
    pub tmp: TempDir,
    pub display: Display<KylverState>,
    pub state: KylverState,
    pub sec_host: SecurityContextHost,
    pub clients: Vec<ConnectedSeatClient>,
    pub listeners: Vec<ListenerHandle>,
    pub closed_listener_paths: Vec<PathBuf>,
    pub next_listener_seq: u32,
    pub next_window_seq: u32,
    pub valid_tokens: Vec<String>,
    pub untrusted_tokens: Vec<String>,
    pub used_tokens: Vec<String>,
    pub time_ms: u32,
    pub protocol_error: Option<String>,
    pub recorded_failure: Option<Failure>,
}

impl SeatSecApp {
    fn open() -> Result<Self, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
        let (display, state) = create_headless_display("tear-seat-security", Size::new(1280, 720))?;
        let sec_host = SecurityContextHost::new()
            .map_err(|e| Failure::assert("sec-host", format!("SecurityContextHost::new: {e}")))?;
        let mut app = Self {
            tmp,
            display,
            state,
            sec_host,
            clients: Vec::new(),
            listeners: Vec::new(),
            closed_listener_paths: Vec::new(),
            next_listener_seq: 1,
            next_window_seq: 1,
            valid_tokens: Vec::new(),
            untrusted_tokens: Vec::new(),
            used_tokens: Vec::new(),
            time_ms: 100,
            protocol_error: None,
            recorded_failure: None,
        };
        let normal = ConnectedSeatClient::connect_pair(&mut app.display, ClientRole::Normal)?;
        app.clients.push(normal);
        app.pump_all();
        Ok(app)
    }

    pub fn next_time_ms(&mut self) -> u32 {
        self.time_ms = self.time_ms.saturating_add(16);
        self.time_ms
    }

    fn pump_clients_once(&mut self) {
        for cli in &mut self.clients {
            let err = pump_client_once(&cli.conn, &mut cli.queue, &mut cli.data);
            if !cli.expected_protocol_error {
                record_first_error(&mut self.protocol_error, err);
            }
        }
    }

    pub fn pump_all(&mut self) {
        let dh = self.display.handle();
        for _ in 0..8 {
            for cli in &self.clients {
                let _ = cli.conn.flush();
            }
            self.sec_host.poll(&mut self.state, &dh);
            pump_server_only(&mut self.display, &mut self.state);
            self.sec_host.poll(&mut self.state, &dh);
            self.pump_clients_once();
        }
    }

    pub fn pump_single(&mut self, cli: &mut ConnectedSeatClient) -> Option<String> {
        let mut found = None;
        for _ in 0..6 {
            let _ = cli.conn.flush();
            pump_server_only(&mut self.display, &mut self.state);
            let err = pump_client_once(&cli.conn, &mut cli.queue, &mut cli.data);
            record_first_error(&mut found, err);
        }
        found
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct SeatSecSnap {
    pub client_count: usize,
    pub open_listeners: usize,
    pub window_count: usize,
    pub active_workspace: u32,
    pub pointer_locked: bool,
    pub has_constraint: bool,
}

pub struct SeatSecHost;

impl Host for SeatSecHost {
    type App = LocalBox<SeatSecApp>;
    type Action = SeatSecAction;
    type Reply = ();
    type Snap = SeatSecSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<LocalBox<SeatSecApp>, Failure> {
        LocalBox::new(SeatSecApp::open)
    }

    fn act(
        &self,
        app: &mut LocalBox<SeatSecApp>,
        action: SeatSecAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| actions::execute_action(inner, action))
    }

    fn observe(&self, app: &LocalBox<SeatSecApp>, _ctx: &HostCtx) -> Option<SeatSecSnap> {
        app.exec(|inner| {
            Some(SeatSecSnap {
                client_count: inner.clients.len(),
                open_listeners: inner.listeners.len(),
                window_count: inner.state.windows.len(),
                active_workspace: inner.state.core.active_workspace(),
                pointer_locked: inner.state.is_pointer_locked(),
                has_constraint: inner.state.has_active_pointer_constraint(),
            })
        })
    }
}

pub struct SeatSecurityTest;

struct SeatChoiceSummary {
    n_clients: usize,
    n_listeners: usize,
    has_valid: bool,
    has_untrusted: bool,
    has_used: bool,
}

impl Test for SeatSecurityTest {
    type State = ();
    type Action = SeatSecAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "wayland-seat-security".to_owned(),
            description: Some(
                "Seat focus, xdg_activation_v1, zwp_pointer_constraints_v1, and wp_security_context_manager_v1 isolation"
                    .to_owned(),
            ),
            max_steps: Some(30),
            bug: None,
            services: None,
            hosts: vec!["seat".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("seat", SeatSecHost)
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<SeatSecAction>> {
        let summary = w
            .app::<LocalBox<SeatSecApp>>("seat")
            .exec(|app| SeatChoiceSummary {
                n_clients: app.clients.len(),
                n_listeners: app.listeners.len(),
                has_valid: !app.valid_tokens.is_empty(),
                has_untrusted: !app.untrusted_tokens.is_empty(),
                has_used: !app.used_tokens.is_empty(),
            });

        let mut out = Vec::new();
        push_connection_choices(&mut out, &summary);
        for ci in 0..summary.n_clients.min(4) {
            push_per_client_choices(&mut out, ci);
        }
        push_activation_choices(&mut out, &summary);
        for ws in 1..=2 {
            out.push(Choice::exact(SeatSecAction::SwitchWorkspace(ws)));
        }
        out.push(Choice::exact(SeatSecAction::MovePointer { x: 200, y: 200 }));
        out.push(Choice::exact(SeatSecAction::MovePointer { x: 900, y: 400 }));
        out.push(Choice::exact(SeatSecAction::DuplicateConstraintProbe));
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: SeatSecAction) -> Result<(), Failure> {
        w.send("seat", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        w.app::<LocalBox<SeatSecApp>>("seat")
            .exec(|app| invariants::check_invariants(app))
    }
}

fn push_connection_choices(out: &mut Vec<Choice<SeatSecAction>>, s: &SeatChoiceSummary) {
    if s.n_clients < 5 {
        out.push(Choice::exact(SeatSecAction::ConnectNormal).weight(2));
        out.push(Choice::exact(SeatSecAction::ConnectTrustedShell));
    }
    if s.n_clients > 1 {
        out.push(Choice::exact(SeatSecAction::DisconnectClient(
            s.n_clients - 1,
        )));
    }
    if s.n_listeners < 3 {
        out.push(Choice::exact(SeatSecAction::CreateSecurityListener).weight(4));
    }
    if s.n_listeners > 0 {
        out.push(Choice::exact(SeatSecAction::ConnectSandboxed).weight(5));
        out.push(Choice::exact(SeatSecAction::CloseSecurityListener).weight(2));
    }
}

fn push_per_client_choices(out: &mut Vec<Choice<SeatSecAction>>, ci: usize) {
    out.push(Choice::exact(SeatSecAction::MapWindow(ci)).weight(5));
    out.push(Choice::exact(SeatSecAction::UnmapWindow(ci)).weight(3));
    out.push(Choice::exact(SeatSecAction::DestroyWindow(ci)).weight(2));
    out.push(Choice::exact(SeatSecAction::DestroySurfaceKeepingConstraint(ci)).weight(3));
    out.push(Choice::exact(SeatSecAction::ClickWindow(ci)).weight(6));
    for with_serial in [true, false] {
        out.push(
            Choice::exact(SeatSecAction::MintActivationToken {
                client_idx: ci,
                with_serial,
                with_surface: true,
            })
            .weight(3),
        );
    }
    for persistent in [true, false] {
        out.push(
            Choice::exact(SeatSecAction::LockPointer {
                client_idx: ci,
                persistent,
            })
            .weight(3),
        );
        out.push(
            Choice::exact(SeatSecAction::ConfinePointer {
                client_idx: ci,
                persistent,
            })
            .weight(3),
        );
    }
    out.push(Choice::exact(SeatSecAction::SetCursorHint {
        client_idx: ci,
        x: 64,
        y: 64,
    }));
    out.push(Choice::exact(SeatSecAction::DestroyConstraint(ci)));
}

fn push_activation_choices(out: &mut Vec<Choice<SeatSecAction>>, s: &SeatChoiceSummary) {
    if s.n_clients < 2 {
        return;
    }
    if s.has_valid {
        out.push(
            Choice::exact(SeatSecAction::ActivateTarget {
                caller_idx: 0,
                target_idx: 1,
                kind: ActivationTokenKind::ValidFresh,
            })
            .weight(4),
        );
    }
    if s.has_untrusted {
        out.push(
            Choice::exact(SeatSecAction::ActivateTarget {
                caller_idx: 1,
                target_idx: 1,
                kind: ActivationTokenKind::UntrustedNoSerial,
            })
            .weight(4),
        );
    }
    if s.has_used {
        out.push(Choice::exact(SeatSecAction::ActivateTarget {
            caller_idx: 0,
            target_idx: 1,
            kind: ActivationTokenKind::ReplayUsed,
        }));
    }
    out.push(Choice::exact(SeatSecAction::ActivateTarget {
        caller_idx: 0,
        target_idx: 1,
        kind: ActivationTokenKind::BogusUnknown,
    }));
}
