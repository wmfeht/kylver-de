// SPDX-License-Identifier: MIT

mod actions;
mod client;
mod invariants;

use kylver_compositor::state::KylverState;
use kylver_core::Size;
use kylver_gpu::PanelId;
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_server::Display;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use self::client::ConnectedDesktopClient;
use crate::local_box::LocalBox;
use crate::wl_pump::{
    create_headless_display, pump_client_once, pump_server_only, record_first_error,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LayerChoice {
    Background,
    Bottom,
    Bar,
    Top,
    Overlay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputRegionMode {
    Null,
    Empty,
    SubRect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RingKind {
    V1Compat,
    V2Compat,
    V3Desktop,
    V3WithImages,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MalformedKind {
    HeaderMismatch,
    TruncatedPayload,
    OutOfBoundsPayload,
    BadCrossWidgetRef,
    InvalidMeshFolded,
    WrongRole,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DesktopAction {
    ConnectShell {
        version: u32,
    },
    DisconnectShell,
    CreateDesktopPanel {
        layer: LayerChoice,
    },
    CreateNonDesktopPanel,
    SetInputRegion {
        mode: InputRegionMode,
    },
    AttachRing {
        kind: RingKind,
    },
    CommitValidScene {
        private: bool,
        track_buffers: bool,
    },
    CommitMalformed {
        kind: MalformedKind,
    },
    SetFrameSubscription {
        enabled: bool,
        max_hz: u32,
    },
    EmitVisibility {
        visible_mask: u64,
        fully_occluded: bool,
    },
    SampleTracks {
        dt_ms: u64,
        suppressed: bool,
        reduced_motion: bool,
    },
    LockSession,
    UnlockSession,
    ProbeGpuReset,
    ProbeRingHeaderValidation,
}

pub struct DesktopWidgetsApp {
    pub display: Display<KylverState>,
    pub state: KylverState,
    pub shell: Option<ConnectedDesktopClient>,
    pub bind_version: u32,
    pub last_panel_id: Option<PanelId>,
    pub now_ms: u64,
    pub protocol_error: Option<String>,
    pub recorded_failure: Option<Failure>,
    pub expect_no_redraw_after_locked_commit: bool,
    pub expected_presented_unchanged: Option<(u32, usize)>,
    pub expect_cleared_dedup_keys: bool,
    pub skip_needs_render_check_locked: bool,
}

impl DesktopWidgetsApp {
    fn open() -> Result<Self, Failure> {
        let (display, state) =
            create_headless_display("tear-desktop-widgets", Size::new(1280, 720))?;
        let mut app = Self {
            display,
            state,
            shell: None,
            bind_version: 22,
            last_panel_id: None,
            now_ms: 0,
            protocol_error: None,
            recorded_failure: None,
            expect_no_redraw_after_locked_commit: false,
            expected_presented_unchanged: None,
            expect_cleared_dedup_keys: false,
            skip_needs_render_check_locked: false,
        };
        app.shell = Some(ConnectedDesktopClient::connect(&mut app.display, 22)?);
        app.pump_all();
        Ok(app)
    }

    pub fn pump_all(&mut self) {
        for _ in 0..6 {
            if let Some(ref shell) = self.shell {
                let _ = shell.conn.flush();
            }
            pump_server_only(&mut self.display, &mut self.state);
            if let Some(ref mut shell) = self.shell {
                let err = pump_client_once(&shell.conn, &mut shell.queue, &mut shell.data);
                record_first_error(&mut self.protocol_error, err);
            }
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct DesktopSnap {
    pub shell_connected: bool,
    pub bind_version: u32,
    pub panel_count: usize,
    pub locked: bool,
}

pub struct DesktopWidgetsHost;

impl Host for DesktopWidgetsHost {
    type App = LocalBox<DesktopWidgetsApp>;
    type Action = DesktopAction;
    type Reply = ();
    type Snap = DesktopSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<LocalBox<DesktopWidgetsApp>, Failure> {
        LocalBox::new(DesktopWidgetsApp::open)
    }

    fn act(
        &self,
        app: &mut LocalBox<DesktopWidgetsApp>,
        action: DesktopAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| actions::execute_action(inner, action))
    }

    fn observe(&self, app: &LocalBox<DesktopWidgetsApp>, _ctx: &HostCtx) -> Option<DesktopSnap> {
        app.exec(|inner| {
            Some(DesktopSnap {
                shell_connected: inner.shell.is_some(),
                bind_version: inner.bind_version,
                panel_count: inner.state.shell.panels().count(),
                locked: inner.state.core.is_locked(),
            })
        })
    }
}

pub struct DesktopWidgetsTest;

impl Test for DesktopWidgetsTest {
    type State = ();
    type Action = DesktopAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "wayland-desktop-widgets".to_owned(),
            description: Some(
                "kylver_shell_v1 v22/v9 desktop widget role, v3 shm ring, slot lifetime, rejection, pacing, and lock scrubbing"
                    .to_owned(),
            ),
            max_steps: Some(36),
            bug: None,
            services: None,
            hosts: vec!["desktop".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("desktop", DesktopWidgetsHost)
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<DesktopAction>> {
        let (has_shell, bind_v, has_desktop, has_regular, locked) =
            w.app::<LocalBox<DesktopWidgetsApp>>("desktop").exec(|app| {
                let Some(s) = app.shell.as_ref() else {
                    return (
                        false,
                        app.bind_version,
                        false,
                        false,
                        app.state.core.is_locked(),
                    );
                };
                (
                    true,
                    s.data.bind_version,
                    s.panels.iter().any(|p| p.is_desktop_role),
                    s.panels.iter().any(|p| !p.is_desktop_role),
                    app.state.core.is_locked(),
                )
            });

        let mut out = vec![Choice::exact(DesktopAction::ProbeRingHeaderValidation)];
        if !has_shell {
            out.push(Choice::exact(DesktopAction::ConnectShell { version: 21 }).weight(2));
            out.push(Choice::exact(DesktopAction::ConnectShell { version: 22 }).weight(6));
            return out;
        }
        out.push(Choice::exact(DesktopAction::DisconnectShell).weight(2));
        if bind_v < 22 {
            out.push(Choice::exact(DesktopAction::ConnectShell { version: 22 }).weight(6));
            return out;
        }
        if !has_desktop {
            push_create_choices(&mut out);
        } else {
            push_desktop_choices(&mut out, has_regular, locked);
        }
        if !has_regular {
            out.push(Choice::exact(DesktopAction::CreateNonDesktopPanel));
        }
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: DesktopAction) -> Result<(), Failure> {
        w.send("desktop", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        w.app::<LocalBox<DesktopWidgetsApp>>("desktop")
            .exec(|app| invariants::check_invariants(app))
    }
}

fn push_create_choices(out: &mut Vec<Choice<DesktopAction>>) {
    for layer in [
        LayerChoice::Background,
        LayerChoice::Bottom,
        LayerChoice::Bar,
        LayerChoice::Top,
        LayerChoice::Overlay,
    ] {
        out.push(Choice::exact(DesktopAction::CreateDesktopPanel { layer }).weight(4));
    }
}

fn push_desktop_choices(out: &mut Vec<Choice<DesktopAction>>, has_regular: bool, locked: bool) {
    for mode in [
        InputRegionMode::Null,
        InputRegionMode::Empty,
        InputRegionMode::SubRect,
    ] {
        out.push(Choice::exact(DesktopAction::SetInputRegion { mode }).weight(2));
    }
    for kind in [RingKind::V3Desktop, RingKind::V3WithImages] {
        out.push(Choice::exact(DesktopAction::AttachRing { kind }).weight(2));
    }
    for (private, track_buffers) in [(false, false), (true, false), (false, true), (true, true)] {
        out.push(
            Choice::exact(DesktopAction::CommitValidScene {
                private,
                track_buffers,
            })
            .weight(4),
        );
    }
    push_malformed_choices(out, has_regular);
    push_pacing_and_lock_choices(out, locked);
}

fn push_malformed_choices(out: &mut Vec<Choice<DesktopAction>>, has_regular: bool) {
    for kind in [
        MalformedKind::HeaderMismatch,
        MalformedKind::TruncatedPayload,
        MalformedKind::OutOfBoundsPayload,
        MalformedKind::BadCrossWidgetRef,
        MalformedKind::InvalidMeshFolded,
    ] {
        out.push(Choice::exact(DesktopAction::CommitMalformed { kind }).weight(2));
    }
    if has_regular {
        out.push(Choice::exact(DesktopAction::CommitMalformed {
            kind: MalformedKind::WrongRole,
        }));
    }
}

fn push_pacing_and_lock_choices(out: &mut Vec<Choice<DesktopAction>>, locked: bool) {
    out.push(
        Choice::exact(DesktopAction::SetFrameSubscription {
            enabled: true,
            max_hz: 60,
        })
        .weight(2),
    );
    out.push(Choice::exact(DesktopAction::SetFrameSubscription {
        enabled: false,
        max_hz: 30,
    }));
    out.push(
        Choice::exact(DesktopAction::EmitVisibility {
            visible_mask: 0b1,
            fully_occluded: false,
        })
        .weight(2),
    );
    out.push(Choice::exact(DesktopAction::EmitVisibility {
        visible_mask: 0,
        fully_occluded: true,
    }));
    for (dt_ms, suppressed, weight) in [(400, false, 3), (900, false, 3), (100, true, 1)] {
        out.push(
            Choice::exact(DesktopAction::SampleTracks {
                dt_ms,
                suppressed,
                reduced_motion: false,
            })
            .weight(weight),
        );
    }
    out.push(Choice::exact(DesktopAction::ProbeGpuReset));
    let lock_action = if locked {
        Choice::exact(DesktopAction::UnlockSession).weight(3)
    } else {
        Choice::exact(DesktopAction::LockSession).weight(2)
    };
    out.push(lock_action);
}
