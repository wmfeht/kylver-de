// SPDX-License-Identifier: MIT

use super::*;

pub(super) struct Peer<T> {
    pub(super) state: T,
    _registry: wl_registry::WlRegistry,
    pub(super) qh: QueueHandle<T>,
    pub(super) queue: EventQueue<T>,
    pub(super) conn: Connection,
}

impl<T: Default + Dispatch<wl_registry::WlRegistry, ()> + 'static> Peer<T> {
    fn connect(conn: Connection, label: &str) -> Self {
        let mut queue = conn.new_event_queue::<T>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut state = T::default();
        queue.roundtrip(&mut state).expect(label);
        Self {
            state,
            _registry: registry,
            qh,
            queue,
            conn,
        }
    }

    #[track_caller]
    pub(super) fn wait(&mut self, pred: impl FnMut(&T) -> bool) {
        pump_until(
            &mut self.queue,
            &mut self.state,
            Duration::from_secs(2),
            pred,
        );
    }

    pub(super) fn roundtrip(&mut self) -> Result<usize, wayland_client::DispatchError> {
        self.queue.roundtrip(&mut self.state)
    }
}

pub(super) type App = Peer<UntrustedClient>;
pub(super) type Shell = Peer<TrustedShellClient>;

impl App {
    pub(super) fn untrusted(harness: &Harness, label: &str) -> Self {
        let untrusted_stream =
            UnixStream::connect(harness.handle.socket_path()).expect("connect untrusted");
        let untrusted_conn = Connection::from_socket(untrusted_stream).expect("untrusted conn");
        Self::connect(untrusted_conn, label)
    }

    pub(super) fn bind_pointer(&mut self) {
        self.state.pointer = Some(self.state.bindings.seat().get_pointer(&self.qh, ()));
    }

    pub(super) fn bind_keyboard(&mut self) {
        self.state.keyboard = Some(self.state.bindings.seat().get_keyboard(&self.qh, ()));
    }

    pub(super) fn open_window(&self) -> Window {
        let win_surface = self
            .state
            .bindings
            .compositor
            .as_ref()
            .expect("compositor")
            .create_surface(&self.qh, ());
        let win_xdg = self
            .state
            .wm_base
            .as_ref()
            .expect("wm_base")
            .get_xdg_surface(&win_surface, &self.qh, ());
        let win_toplevel = win_xdg.get_toplevel(&self.qh, ());
        win_surface.commit();
        Window {
            surface: win_surface,
            xdg: win_xdg,
            toplevel: win_toplevel,
        }
    }
}

pub(super) struct Window {
    pub(super) surface: wl_surface::WlSurface,
    pub(super) xdg: xdg_surface::XdgSurface,
    toplevel: xdg_toplevel::XdgToplevel,
}

impl Window {
    pub(super) fn destroy(&self) {
        self.toplevel.destroy();
        self.xdg.destroy();
        self.surface.destroy();
    }
}

impl Shell {
    pub(super) fn trusted(harness: &Harness, label: &str) -> Self {
        let trusted_stream = harness
            .handle
            .connect_trusted_shell()
            .expect("connect trusted shell");
        let trusted_conn = Connection::from_socket(trusted_stream).expect("trusted conn");
        Self::connect(trusted_conn, label)
    }

    pub(super) fn bind_pointer(&mut self) {
        self.state.pointer = Some(self.state.bindings.seat().get_pointer(&self.qh, ()));
    }

    pub(super) fn bind_keyboard(&mut self) {
        self.state.keyboard = Some(self.state.bindings.seat().get_keyboard(&self.qh, ()));
    }

    pub(super) fn manager(&self) -> KylverShellManagerV1 {
        self.state
            .manager
            .as_ref()
            .expect("kylver_shell_manager_v1")
            .clone()
    }

    pub(super) fn compositor(&self) -> wl_compositor::WlCompositor {
        self.state
            .bindings
            .compositor
            .as_ref()
            .expect("wl_compositor")
            .clone()
    }
}
