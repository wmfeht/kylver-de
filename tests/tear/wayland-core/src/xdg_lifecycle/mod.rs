// SPDX-License-Identifier: MIT

mod actions;
mod client;
mod invariants;

use kylver_compositor::state::KylverState;
use kylver_core::Size;
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_server::Display;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use self::client::ConnectedXdgClient;
use kylver_tear_support::LocalBox;
use kylver_tear_support::wayland::{
    create_headless_display, pump_client_once, pump_server_only, record_first_error,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ToplevelOp {
    Maximize,
    Unmaximize,
    Fullscreen,
    Unfullscreen,
    SetTitle(u8),
    SetAppId(u8),
    SetSizeHints { min_w: i32, max_w: i32 },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SubsurfaceOp {
    SetPosition(i32, i32),
    ToggleSync,
    PlaceAboveParent,
    PlaceBelowParent,
    Destroy,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ViewportOp {
    SetDestination(i32, i32),
    SetCropAndDest,
    Clear,
    Destroy,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum XdgAction {
    ConnectClient,
    DisconnectClient(usize),
    CreateToplevel(usize),
    MapToplevel {
        client_idx: usize,
        win_idx: usize,
        buf_size: (i32, i32),
    },
    UnmapToplevel {
        client_idx: usize,
        win_idx: usize,
    },
    RemapToplevel {
        client_idx: usize,
        win_idx: usize,
    },
    DestroyToplevel {
        client_idx: usize,
        win_idx: usize,
    },
    ToplevelOp {
        client_idx: usize,
        win_idx: usize,
        op: ToplevelOp,
    },
    CreatePopup {
        client_idx: usize,
        win_idx: usize,
        anchor_kind: u8,
        grab: bool,
    },
    RepositionPopup {
        client_idx: usize,
        popup_idx: usize,
    },
    DestroyTopPopup {
        client_idx: usize,
    },
    AttachModal {
        client_idx: usize,
        child_idx: usize,
        parent_idx: usize,
        modal: bool,
    },
    ToggleModal {
        client_idx: usize,
        win_idx: usize,
        modal: bool,
    },
    CreateSubsurface {
        client_idx: usize,
        win_idx: usize,
        synced: bool,
    },
    SubsurfaceOp {
        client_idx: usize,
        win_idx: usize,
        op: SubsurfaceOp,
    },
    ViewportOp {
        client_idx: usize,
        win_idx: usize,
        op: ViewportOp,
    },
    ExportForeign {
        client_idx: usize,
        win_idx: usize,
    },
    ImportForeign {
        client_idx: usize,
        win_idx: usize,
    },
    ProbeForeignSelfParent,
    DestroyForeignExporter(usize),
    ChangeOutputScale(u32),
    SwitchWorkspace(u32),
    CloseFocusedWindow,
}

pub struct XdgApp {
    pub display: Display<KylverState>,
    pub state: KylverState,
    pub clients: Vec<ConnectedXdgClient>,
    pub next_client_uid: u64,
    pub shared_handles: Vec<(String, u64, u32)>,
    pub expected_scale_120: u32,
    pub protocol_error: Option<String>,
    pub known_bug_hit: Option<Failure>,
}

impl XdgApp {
    fn open() -> Result<Self, Failure> {
        let (display, state) = create_headless_display("tear-xdg-lifecycle", Size::new(1280, 720))?;
        let mut app = Self {
            display,
            state,
            clients: Vec::new(),
            next_client_uid: 1,
            shared_handles: Vec::new(),
            expected_scale_120: 120,
            protocol_error: None,
            known_bug_hit: None,
        };
        let mut first = ConnectedXdgClient::connect(&mut app.display)?;
        first.client_uid = app.alloc_client_uid();
        app.clients.push(first);
        app.pump_all();
        Ok(app)
    }

    pub fn alloc_client_uid(&mut self) -> u64 {
        let id = self.next_client_uid;
        self.next_client_uid = self.next_client_uid.saturating_add(1);
        id
    }

    fn pump_clients_once(&mut self) {
        for cli in &mut self.clients {
            let err = pump_client_once(&cli.conn, &mut cli.queue, &mut cli.data);
            record_first_error(&mut self.protocol_error, err);
        }
    }

    pub fn pump_all(&mut self) {
        for _ in 0..6 {
            for cli in &self.clients {
                let _ = cli.conn.flush();
            }
            pump_server_only(&mut self.display, &mut self.state);
            self.pump_clients_once();
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct XdgSnap {
    pub client_count: usize,
    pub window_count: usize,
    pub modal_count: usize,
    pub active_workspace: u32,
    pub scale_120: u32,
}

pub struct XdgHost;

impl Host for XdgHost {
    type App = LocalBox<XdgApp>;
    type Action = XdgAction;
    type Reply = ();
    type Snap = XdgSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<LocalBox<XdgApp>, Failure> {
        LocalBox::new(XdgApp::open)
    }

    fn act(
        &self,
        app: &mut LocalBox<XdgApp>,
        action: XdgAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| actions::execute_action(inner, action))
    }

    fn observe(&self, app: &LocalBox<XdgApp>, _ctx: &HostCtx) -> Option<XdgSnap> {
        app.exec(|inner| {
            Some(XdgSnap {
                client_count: inner.clients.len(),
                window_count: inner.state.windows.len(),
                modal_count: inner.state.modal_windows.len(),
                active_workspace: inner.state.core.active_workspace(),
                scale_120: inner.expected_scale_120,
            })
        })
    }
}

pub struct XdgLifecycleTest;

struct ClientChoiceSpec {
    ci: usize,
    n_wins: usize,
    n_pops: usize,
    has_handles: bool,
}

impl Test for XdgLifecycleTest {
    type State = ();
    type Action = XdgAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "wayland-xdg-lifecycle".to_owned(),
            description: Some(
                "Real Wayland XDG shell, popups, modals, subsurfaces, viewporter, fractional scale, and foreign toplevel lifecycle"
                    .to_owned(),
            ),
            max_steps: Some(32),
            bug: None,
            services: None,
            hosts: vec!["xdg".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("xdg", XdgHost)
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<XdgAction>> {
        let (n_clients, per_client_wins, per_client_pops, has_handles) =
            w.app::<LocalBox<XdgApp>>("xdg").exec(|app| {
                let wins: Vec<usize> = app.clients.iter().map(|c| c.windows.len()).collect();
                let pops: Vec<usize> = app.clients.iter().map(|c| c.popups.len()).collect();
                (
                    app.clients.len(),
                    wins,
                    pops,
                    !app.shared_handles.is_empty(),
                )
            });

        let mut out = Vec::new();
        if n_clients < 3 {
            out.push(Choice::exact(XdgAction::ConnectClient).weight(3));
        }
        if n_clients > 0 {
            out.push(Choice::exact(XdgAction::DisconnectClient(n_clients - 1)).weight(2));
        }
        for ci in 0..n_clients {
            push_client_choices(
                &mut out,
                ClientChoiceSpec {
                    ci,
                    n_wins: per_client_wins[ci],
                    n_pops: per_client_pops[ci],
                    has_handles,
                },
            );
        }
        for scale in [120_u32, 150, 180, 240] {
            out.push(Choice::exact(XdgAction::ChangeOutputScale(scale)));
        }
        for ws in 1..=3 {
            out.push(Choice::exact(XdgAction::SwitchWorkspace(ws)));
        }
        if has_handles {
            out.push(Choice::exact(XdgAction::ProbeForeignSelfParent));
        }
        out.push(Choice::exact(XdgAction::CloseFocusedWindow));
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: XdgAction) -> Result<(), Failure> {
        w.send("xdg", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        w.app::<LocalBox<XdgApp>>("xdg")
            .exec(|app| invariants::check_invariants(app))
    }
}

fn push_client_choices(out: &mut Vec<Choice<XdgAction>>, spec: ClientChoiceSpec) {
    let ClientChoiceSpec {
        ci,
        n_wins,
        n_pops,
        has_handles,
    } = spec;
    if n_wins < 4 {
        out.push(Choice::exact(XdgAction::CreateToplevel(ci)).weight(5));
    }
    for wi in 0..n_wins.min(2) {
        push_window_lifecycle_choices(out, ci, wi);
        push_window_aux_choices(out, ci, wi, has_handles);
    }
    if n_wins >= 2 {
        for modal in [true, false] {
            out.push(Choice::exact(XdgAction::AttachModal {
                client_idx: ci,
                child_idx: 1,
                parent_idx: 0,
                modal,
            }));
        }
    }
    if n_pops > 0 {
        out.push(Choice::exact(XdgAction::RepositionPopup {
            client_idx: ci,
            popup_idx: 0,
        }));
        out.push(Choice::exact(XdgAction::DestroyTopPopup { client_idx: ci }));
    }
    out.push(Choice::exact(XdgAction::DestroyForeignExporter(ci)));
}

fn push_window_lifecycle_choices(out: &mut Vec<Choice<XdgAction>>, ci: usize, wi: usize) {
    out.push(
        Choice::exact(XdgAction::MapToplevel {
            client_idx: ci,
            win_idx: wi,
            buf_size: (64, 64),
        })
        .weight(6),
    );
    out.push(Choice::exact(XdgAction::MapToplevel {
        client_idx: ci,
        win_idx: wi,
        buf_size: (128, 96),
    }));
    out.push(Choice::exact(XdgAction::UnmapToplevel {
        client_idx: ci,
        win_idx: wi,
    }));
    out.push(Choice::exact(XdgAction::RemapToplevel {
        client_idx: ci,
        win_idx: wi,
    }));
    out.push(Choice::exact(XdgAction::DestroyToplevel {
        client_idx: ci,
        win_idx: wi,
    }));
    for op in [
        ToplevelOp::Maximize,
        ToplevelOp::Unmaximize,
        ToplevelOp::Fullscreen,
        ToplevelOp::Unfullscreen,
        ToplevelOp::SetTitle((ci + wi) as u8),
        ToplevelOp::SetAppId((ci + wi) as u8),
        ToplevelOp::SetSizeHints {
            min_w: 160,
            max_w: 800,
        },
    ] {
        out.push(Choice::exact(XdgAction::ToplevelOp {
            client_idx: ci,
            win_idx: wi,
            op,
        }));
    }
}

fn push_window_aux_choices(
    out: &mut Vec<Choice<XdgAction>>,
    ci: usize,
    wi: usize,
    has_handles: bool,
) {
    for (offset, grab) in [(0_u8, false), (1, true)] {
        out.push(Choice::exact(XdgAction::CreatePopup {
            client_idx: ci,
            win_idx: wi,
            anchor_kind: (ci + wi) as u8 + offset,
            grab,
        }));
    }
    for modal in [true, false] {
        out.push(Choice::exact(XdgAction::ToggleModal {
            client_idx: ci,
            win_idx: wi,
            modal,
        }));
    }
    for synced in [true, false] {
        out.push(Choice::exact(XdgAction::CreateSubsurface {
            client_idx: ci,
            win_idx: wi,
            synced,
        }));
    }
    for op in [
        SubsurfaceOp::SetPosition(16, 12),
        SubsurfaceOp::ToggleSync,
        SubsurfaceOp::PlaceAboveParent,
        SubsurfaceOp::PlaceBelowParent,
        SubsurfaceOp::Destroy,
    ] {
        out.push(Choice::exact(XdgAction::SubsurfaceOp {
            client_idx: ci,
            win_idx: wi,
            op,
        }));
    }
    for op in [
        ViewportOp::SetDestination(96, 72),
        ViewportOp::SetCropAndDest,
        ViewportOp::Clear,
        ViewportOp::Destroy,
    ] {
        out.push(Choice::exact(XdgAction::ViewportOp {
            client_idx: ci,
            win_idx: wi,
            op,
        }));
    }
    out.push(Choice::exact(XdgAction::ExportForeign {
        client_idx: ci,
        win_idx: wi,
    }));
    if has_handles {
        out.push(Choice::exact(XdgAction::ImportForeign {
            client_idx: ci,
            win_idx: wi,
        }));
    }
}
