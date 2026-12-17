// SPDX-License-Identifier: MIT

//! Wayland probes for global visibility, text-input focus and shell commands.
use super::KylverState;
use crate::shell_protocol::test_client::{HandleEvent, TestDispatch};
use kylver_protocol::wayland::client::{
    kylver_shell_manager_v1::{
        Event as ShellManagerEvent, KylverShellManagerV1 as ClientShellManager,
    },
    kylver_shell_panel_v1::KylverShellPanelV1 as ClientShellPanel,
};
use smithay::reexports::wayland_server::Display;
use std::{collections::BTreeSet, os::unix::net::UnixStream};
use wayland_client::{
    Connection, EventQueue, QueueHandle, delegate_dispatch,
    protocol::{
        wl_compositor::WlCompositor,
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
        wl_subcompositor::WlSubcompositor,
        wl_subsurface::WlSubsurface,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3,
    zwp_text_input_v3::{self, ZwpTextInputV3},
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::XdgToplevel,
    xdg_wm_base::{self, XdgWmBase},
};

#[derive(Default)]
pub(super) struct GlobalsProbeClient {
    pub(super) globals: BTreeSet<String>,
    pub(super) compositor: Option<WlCompositor>,
    pub(super) subcompositor: Option<WlSubcompositor>,
    pub(super) wm_base: Option<XdgWmBase>,
    seat: Option<WlSeat>,
    text_input_mgr: Option<ZwpTextInputManagerV3>,
    pub(super) shell_mgr: Option<ClientShellManager>,
    pub(super) text_input_entered: Vec<WlSurface>,
    pub(super) text_input_left: usize,
}

delegate_dispatch!(GlobalsProbeClient: [WlRegistry: ()] => TestDispatch);

impl HandleEvent<WlRegistry> for GlobalsProbeClient {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (registry, qh): (&WlRegistry, &QueueHandle<Self>),
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            self.globals.insert(interface.clone());
            match interface.as_str() {
                "wl_compositor" => {
                    self.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_subcompositor" => {
                    self.subcompositor = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" => {
                    self.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_seat" => {
                    self.seat = Some(registry.bind(name, version.min(7), qh, ()));
                }
                "zwp_text_input_manager_v3" => {
                    self.text_input_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "kylver_shell_manager_v1" => {
                    self.shell_mgr = Some(registry.bind(name, version.min(4), qh, ()));
                }
                _ => {}
            }
        }
    }
}

wayland_client::delegate_noop!(GlobalsProbeClient: ignore WlCompositor);
wayland_client::delegate_noop!(GlobalsProbeClient: ignore WlSubcompositor);
wayland_client::delegate_noop!(GlobalsProbeClient: ignore WlSubsurface);
wayland_client::delegate_noop!(GlobalsProbeClient: ignore ClientShellManager);
wayland_client::delegate_noop!(GlobalsProbeClient: ignore ClientShellPanel);
wayland_client::delegate_noop!(GlobalsProbeClient: ignore WlSurface);
wayland_client::delegate_noop!(GlobalsProbeClient: ignore WlSeat);
wayland_client::delegate_noop!(GlobalsProbeClient: ignore XdgToplevel);
wayland_client::delegate_noop!(GlobalsProbeClient: ignore ZwpTextInputManagerV3);

delegate_dispatch!(GlobalsProbeClient: [XdgWmBase: ()] => TestDispatch);

impl HandleEvent<XdgWmBase> for GlobalsProbeClient {
    fn handle(
        &mut self,
        event: xdg_wm_base::Event,
        (): &(),
        (wm_base, _): (&XdgWmBase, &QueueHandle<Self>),
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

delegate_dispatch!(GlobalsProbeClient: [XdgSurface: ()] => TestDispatch);

impl HandleEvent<XdgSurface> for GlobalsProbeClient {
    fn handle(
        &mut self,
        event: xdg_surface::Event,
        (): &(),
        (xdg_surface, _): (&XdgSurface, &QueueHandle<Self>),
    ) {
        let xdg_surface::Event::Configure { serial } = event else {
            return;
        };
        xdg_surface.ack_configure(serial);
    }
}

delegate_dispatch!(GlobalsProbeClient: [ZwpTextInputV3: ()] => TestDispatch);

impl HandleEvent<ZwpTextInputV3> for GlobalsProbeClient {
    fn handle(
        &mut self,
        event: zwp_text_input_v3::Event,
        (): &(),
        _: (&ZwpTextInputV3, &QueueHandle<Self>),
    ) {
        match event {
            zwp_text_input_v3::Event::Enter { surface } => {
                self.text_input_entered.push(surface);
            }
            zwp_text_input_v3::Event::Leave { .. } => {
                self.text_input_left += 1;
            }
            _ => {}
        }
    }
}

pub(super) struct Probe {
    conn: Connection,
    pub(super) queue: EventQueue<GlobalsProbeClient>,
    pub(super) client: GlobalsProbeClient,
    _registry: WlRegistry,
}

impl Probe {
    pub(super) fn create_toplevel(&self) -> XdgToplevel {
        let qh = self.queue.handle();
        let surface = self
            .client
            .compositor
            .as_ref()
            .expect("comp")
            .create_surface(&qh, ());
        let xdg = self
            .client
            .wm_base
            .as_ref()
            .expect("wm_base")
            .get_xdg_surface(&surface, &qh, ());
        let top = xdg.get_toplevel(&qh, ());
        surface.commit();
        top
    }

    pub(super) fn map_text_input(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) -> (ZwpTextInputV3, XdgToplevel) {
        let qh = self.queue.handle();
        let compositor = self.client.compositor.clone().expect("wl_compositor");
        let wm_base = self.client.wm_base.clone().expect("xdg_wm_base");
        let ti = self.bind_text_input(&qh);

        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        surface.commit();
        self.pump(display, state);
        (ti, toplevel)
    }

    fn bind_text_input(&self, qh: &QueueHandle<GlobalsProbeClient>) -> ZwpTextInputV3 {
        let seat = self.client.seat.as_ref().expect("wl_seat");
        self.client
            .text_input_mgr
            .as_ref()
            .expect("zwp_text_input_manager_v3")
            .get_text_input(seat, qh, ())
    }

    pub(super) fn connect(
        socket: UnixStream,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) -> Self {
        let conn = Connection::from_socket(socket).expect("connect probe");
        let queue = conn.new_event_queue::<GlobalsProbeClient>();
        let registry = conn.display().get_registry(&queue.handle(), ());
        let mut probe = Self {
            conn,
            queue,
            client: GlobalsProbeClient::default(),
            _registry: registry,
        };
        probe.pump(display, state);
        probe
    }

    pub(super) fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
        let Self {
            conn,
            queue,
            client,
            ..
        } = self;
        for _ in 0..4 {
            let _ = conn.flush();
            display.dispatch_clients(state).expect("dispatch server");
            display.flush_clients().expect("flush server");
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            queue.dispatch_pending(client).expect("dispatch client");
            let _ = conn.flush();
        }
    }
}

#[derive(Default)]
pub(super) struct ShellCmdProbe {
    pub(super) manager: Option<ClientShellManager>,
    pub(super) commands: Vec<(u32, String, String, String)>,
}

delegate_dispatch!(ShellCmdProbe: [WlRegistry: ()] => TestDispatch);

impl HandleEvent<WlRegistry> for ShellCmdProbe {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (registry, qh): (&WlRegistry, &QueueHandle<Self>),
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "kylver_shell_manager_v1"
        {
            self.manager =
                Some(registry.bind::<ClientShellManager, _, _>(name, version.min(5), qh, ()));
        }
    }
}

delegate_dispatch!(ShellCmdProbe: [ClientShellManager: ()] => TestDispatch);

impl HandleEvent<ClientShellManager> for ShellCmdProbe {
    fn handle(
        &mut self,
        event: ShellManagerEvent,
        (): &(),
        _: (&ClientShellManager, &QueueHandle<Self>),
    ) {
        if let ShellManagerEvent::ShellCommand {
            seq,
            target,
            action,
            args_json,
        } = event
        {
            self.commands.push((seq, target, action, args_json));
        }
    }
}

pub(super) struct ShellProbe {
    conn: Connection,
    queue: EventQueue<ShellCmdProbe>,
    pub(super) client: ShellCmdProbe,
    _registry: WlRegistry,
}

impl ShellProbe {
    pub(super) fn connect(socket: UnixStream) -> Self {
        let conn = Connection::from_socket(socket).expect("connect shell");
        let queue = conn.new_event_queue::<ShellCmdProbe>();
        let client = ShellCmdProbe::default();
        let registry = conn.display().get_registry(&queue.handle(), ());
        Self {
            conn,
            queue,
            client,
            _registry: registry,
        }
    }

    pub(super) fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
        for _ in 0..4 {
            let _ = self.conn.flush();
            display.dispatch_clients(state).expect("dispatch");
            display.flush_clients().expect("flush");
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            self.queue
                .dispatch_pending(&mut self.client)
                .expect("dispatch shell probe");
        }
    }
}
