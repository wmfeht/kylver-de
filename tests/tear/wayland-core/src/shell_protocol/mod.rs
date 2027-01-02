// SPDX-License-Identifier: MIT

mod actions;
pub mod client;
mod invariants;

use kylver_compositor::state::KylverState;
use kylver_core::{OutputId, Size};
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_server::Display;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use self::client::{ConnectedRuneClient, ConnectedShellClient};
use kylver_tear_support::LocalBox;
use kylver_tear_support::wayland::{
    create_headless_display, pump_client_once, pump_server_only, record_first_error,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RoleChoice {
    Bar,
    Launcher,
    Panel,
    Modal,
    Hud,
    Notification,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LayerChoice {
    Background,
    Bottom,
    Bar,
    Top,
    Overlay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EdgeChoice {
    None,
    Top,
    Bottom,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum KbdChoice {
    None,
    OnDemand,
    Exclusive,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ShellProtoAction {
    ConnectShell,
    DisconnectShell,
    DestroyShellManager,
    ProbeDockSnapshot,
    CreatePanel {
        role: RoleChoice,
        layer: LayerChoice,
        pinned_output: bool,
    },
    SetPanelGeometry {
        idx: usize,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
    },
    SetPanelExclusiveZone {
        idx: usize,
        edge: EdgeChoice,
        size: i32,
    },
    SetPanelVisible {
        idx: usize,
        visible: bool,
    },
    SetPanelKeyboard {
        idx: usize,
        mode: KbdChoice,
    },
    SetPanelBlurRect {
        idx: usize,
        w: u32,
        h: u32,
    },
    SetPanelProtected {
        idx: usize,
        protected: bool,
    },
    AttachPanelRing {
        idx: usize,
    },
    CommitPanelFrame {
        idx: usize,
        wants_next: bool,
    },
    DestroyPanel {
        idx: usize,
    },
    ToggleSecondOutput,
    MapAppWindow,
    DestroyAppWindow,
    ConnectRuneClient,
    DisconnectRuneClient,
    CreateRuneSurface {
        with_toplevel: bool,
    },
    AttachRuneRing {
        idx: usize,
        valid: bool,
    },
    CommitRuneFrame {
        idx: usize,
        w: u32,
        h: u32,
        scale: u32,
    },
    CommitInvalidRuneFrame {
        idx: usize,
    },
    DestroyRuneSurface {
        idx: usize,
    },
    ProbeDuplicateRuneAttach,
}

pub struct ShellProtoApp {
    pub display: Display<KylverState>,
    pub state: KylverState,
    pub shell: Option<ConnectedShellClient>,
    pub rune_client: Option<ConnectedRuneClient>,
    pub second_output: Option<OutputId>,
    pub protocol_error: Option<String>,
    pub recorded_failure: Option<Failure>,
}

impl ShellProtoApp {
    fn open() -> Result<Self, Failure> {
        let (display, state) =
            create_headless_display("tear-shell-protocol", Size::new(1280, 720))?;
        let mut app = Self {
            display,
            state,
            shell: None,
            rune_client: None,
            second_output: None,
            protocol_error: None,
            recorded_failure: None,
        };
        app.shell = Some(ConnectedShellClient::connect(&mut app.display)?);
        app.rune_client = Some(ConnectedRuneClient::connect(&mut app.display)?);
        app.pump_all();
        Ok(app)
    }

    fn flush_clients(&self) {
        if let Some(ref shell) = self.shell {
            let _ = shell.base.conn.flush();
        }
        if let Some(ref rune) = self.rune_client {
            let _ = rune.base.conn.flush();
        }
    }

    fn dispatch_clients_once(&mut self) {
        if let Some(ref mut shell) = self.shell {
            let b = &mut shell.base;
            let err = pump_client_once(&b.conn, &mut b.queue, &mut b.data);
            record_first_error(&mut self.protocol_error, err);
        }
        if let Some(ref mut rune) = self.rune_client {
            let b = &mut rune.base;
            let err = pump_client_once(&b.conn, &mut b.queue, &mut b.data);
            record_first_error(&mut self.protocol_error, err);
        }
    }

    pub fn pump_all(&mut self) {
        for _ in 0..6 {
            self.flush_clients();
            pump_server_only(&mut self.display, &mut self.state);
            self.dispatch_clients_once();
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ShellProtoSnap {
    pub shell_connected: bool,
    pub panel_count: usize,
    pub rune_surface_count: usize,
    pub primary_top_inset: i32,
    pub primary_bottom_inset: i32,
    pub has_exclusive_kbd: bool,
}

pub struct ShellProtoHost;

impl Host for ShellProtoHost {
    type App = LocalBox<ShellProtoApp>;
    type Action = ShellProtoAction;
    type Reply = ();
    type Snap = ShellProtoSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<LocalBox<ShellProtoApp>, Failure> {
        LocalBox::new(ShellProtoApp::open)
    }

    fn act(
        &self,
        app: &mut LocalBox<ShellProtoApp>,
        action: ShellProtoAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| actions::execute_action(inner, action))
    }

    fn observe(&self, app: &LocalBox<ShellProtoApp>, _ctx: &HostCtx) -> Option<ShellProtoSnap> {
        app.exec(|inner| {
            let insets = inner
                .state
                .core
                .outputs()
                .values()
                .next()
                .map(|o| o.insets)
                .unwrap_or_default();
            Some(ShellProtoSnap {
                shell_connected: inner.state.shell.is_connected(),
                panel_count: inner.state.shell.panels().count(),
                rune_surface_count: inner.state.rune_surfaces.len(),
                primary_top_inset: insets.top,
                primary_bottom_inset: insets.bottom,
                has_exclusive_kbd: inner.state.shell.exclusive_keyboard_surface().is_some(),
            })
        })
    }
}

pub struct ShellProtocolTest;

impl Test for ShellProtocolTest {
    type State = ();
    type Action = ShellProtoAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "wayland-shell-protocol".to_owned(),
            description: Some(
                "kylver_shell_manager_v1 panels, exclusive zones, reconnect cleanup, and kylver_rune_surface_manager_v1 memfd lifecycle"
                    .to_owned(),
            ),
            max_steps: Some(32),
            bug: None,
            services: None,
            hosts: vec!["shell".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("shell", ShellProtoHost)
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<ShellProtoAction>> {
        let (has_shell, n_panels, has_rune, n_rune_surfs) =
            w.app::<LocalBox<ShellProtoApp>>("shell").exec(|app| {
                (
                    app.shell.is_some(),
                    app.shell.as_ref().map_or(0, |s| s.panels.len()),
                    app.rune_client.is_some(),
                    app.rune_client.as_ref().map_or(0, |r| r.surfaces.len()),
                )
            });

        let mut out = Vec::new();
        if !has_shell {
            out.push(Choice::exact(ShellProtoAction::ConnectShell).weight(6));
        } else {
            out.push(Choice::exact(ShellProtoAction::DisconnectShell).weight(3));
            out.push(Choice::exact(ShellProtoAction::DestroyShellManager));
            out.push(Choice::exact(ShellProtoAction::ProbeDockSnapshot).weight(3));
            push_panel_creation_choices(&mut out, n_panels);
            push_panel_mutation_choices(&mut out, n_panels);
        }
        if !has_rune {
            out.push(Choice::exact(ShellProtoAction::ConnectRuneClient).weight(4));
        } else {
            out.push(Choice::exact(ShellProtoAction::DisconnectRuneClient).weight(2));
            out.push(Choice::exact(ShellProtoAction::MapAppWindow).weight(3));
            out.push(Choice::exact(ShellProtoAction::DestroyAppWindow));
            push_rune_surface_choices(&mut out, n_rune_surfs);
        }
        out.push(Choice::exact(ShellProtoAction::ToggleSecondOutput).weight(2));
        out.push(Choice::exact(ShellProtoAction::ProbeDuplicateRuneAttach));
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: ShellProtoAction) -> Result<(), Failure> {
        w.send("shell", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        w.app::<LocalBox<ShellProtoApp>>("shell")
            .exec(|app| invariants::check_invariants(app))
    }
}

fn push_panel_creation_choices(out: &mut Vec<Choice<ShellProtoAction>>, n_panels: usize) {
    if n_panels >= 4 {
        return;
    }
    for (role, layer, pinned) in [
        (RoleChoice::Bar, LayerChoice::Bar, true),
        (RoleChoice::Launcher, LayerChoice::Overlay, false),
        (RoleChoice::Panel, LayerChoice::Top, false),
        (RoleChoice::Panel, LayerChoice::Top, true),
        (RoleChoice::Modal, LayerChoice::Overlay, false),
        (RoleChoice::Hud, LayerChoice::Bottom, true),
    ] {
        out.push(
            Choice::exact(ShellProtoAction::CreatePanel {
                role,
                layer,
                pinned_output: pinned,
            })
            .weight(4),
        );
    }
}

fn push_panel_mutation_choices(out: &mut Vec<Choice<ShellProtoAction>>, n_panels: usize) {
    for idx in 0..n_panels.min(2) {
        out.push(Choice::exact(ShellProtoAction::SetPanelGeometry {
            idx,
            x: 0,
            y: 0,
            w: 1280,
            h: 36,
        }));
        out.push(Choice::exact(ShellProtoAction::SetPanelGeometry {
            idx,
            x: 100,
            y: 100,
            w: 420,
            h: 320,
        }));
        for (edge, size) in [
            (EdgeChoice::Top, 36),
            (EdgeChoice::Bottom, 48),
            (EdgeChoice::Left, 64),
            (EdgeChoice::Right, 40),
            (EdgeChoice::None, 0),
        ] {
            out.push(
                Choice::exact(ShellProtoAction::SetPanelExclusiveZone { idx, edge, size })
                    .weight(3),
            );
        }
        out.push(Choice::exact(ShellProtoAction::SetPanelVisible { idx, visible: true }).weight(5));
        out.push(
            Choice::exact(ShellProtoAction::SetPanelVisible {
                idx,
                visible: false,
            })
            .weight(3),
        );
        for mode in [KbdChoice::None, KbdChoice::OnDemand, KbdChoice::Exclusive] {
            out.push(Choice::exact(ShellProtoAction::SetPanelKeyboard { idx, mode }).weight(2));
        }
        out.push(Choice::exact(ShellProtoAction::SetPanelBlurRect {
            idx,
            w: 300,
            h: 32,
        }));
        for protected in [true, false] {
            out.push(Choice::exact(ShellProtoAction::SetPanelProtected {
                idx,
                protected,
            }));
        }
        out.push(Choice::exact(ShellProtoAction::AttachPanelRing { idx }).weight(3));
        for wants_next in [false, true] {
            out.push(
                Choice::exact(ShellProtoAction::CommitPanelFrame { idx, wants_next }).weight(3),
            );
        }
        out.push(Choice::exact(ShellProtoAction::DestroyPanel { idx }).weight(2));
    }
}

fn push_rune_surface_choices(out: &mut Vec<Choice<ShellProtoAction>>, n_rune_surfs: usize) {
    if n_rune_surfs < 3 {
        out.push(
            Choice::exact(ShellProtoAction::CreateRuneSurface {
                with_toplevel: true,
            })
            .weight(4),
        );
        out.push(
            Choice::exact(ShellProtoAction::CreateRuneSurface {
                with_toplevel: false,
            })
            .weight(2),
        );
    }
    for idx in 0..n_rune_surfs.min(2) {
        out.push(Choice::exact(ShellProtoAction::AttachRuneRing { idx, valid: true }).weight(4));
        out.push(Choice::exact(ShellProtoAction::AttachRuneRing {
            idx,
            valid: false,
        }));
        out.push(
            Choice::exact(ShellProtoAction::CommitRuneFrame {
                idx,
                w: 640,
                h: 480,
                scale: 120,
            })
            .weight(4),
        );
        out.push(Choice::exact(ShellProtoAction::CommitRuneFrame {
            idx,
            w: 800,
            h: 600,
            scale: 180,
        }));
        out.push(Choice::exact(ShellProtoAction::CommitInvalidRuneFrame {
            idx,
        }));
        out.push(Choice::exact(ShellProtoAction::DestroyRuneSurface { idx }).weight(2));
    }
}
