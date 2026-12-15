//! Server-side `ext_foreign_toplevel_list_v1` toplevel registry and handle lookup helpers.
//!
//! Tracks one Smithay [`ForeignToplevelHandle`] per managed compositor window (both native Wayland
//! `xdg_toplevel` surfaces and XWayland managed windows), attaches the compositor [`WindowId`] into
//! each handle's [`smithay::utils::user_data::UserDataMap`] for downstream protocols such as
//! `ext_foreign_toplevel_image_capture_source_manager_v1`, deduplicates metadata broadcasts, and
//! emits `closed` automatically when windows disappear.

use std::collections::HashMap;

use kylver_core::WindowId;
use smithay::{
    reexports::wayland_protocols::ext::foreign_toplevel_list::v1::server::ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1,
    wayland::foreign_toplevel_list::{
        ForeignToplevelHandle, ForeignToplevelListHandler, ForeignToplevelListState,
    },
};

/// Registry mapping live compositor [`WindowId`]s to their advertised
/// `ext_foreign_toplevel_handle_v1` [`ForeignToplevelHandle`]s.
#[derive(Debug, Default)]
pub struct ForeignToplevelRegistry {
    handles: HashMap<WindowId, ForeignToplevelHandle>,
}

impl ForeignToplevelRegistry {
    /// Creates an empty [`ForeignToplevelRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            handles: HashMap::new(),
        }
    }

    /// Advertises a newly managed window to all bound `ext_foreign_toplevel_list_v1` clients,
    /// stores its [`WindowId`] in the handle's `user_data()`, and tracks the handle until removal.
    ///
    /// If `id` was already registered, its previous handle is closed and removed first.
    pub fn register<D: ForeignToplevelListHandler>(
        &mut self,
        list_state: &mut ForeignToplevelListState,
        id: WindowId,
        title: impl Into<String>,
        app_id: impl Into<String>,
    ) -> &ForeignToplevelHandle {
        if let Some(existing) = self.handles.remove(&id) {
            list_state.remove_toplevel(&existing);
        }
        let handle = list_state.new_toplevel::<D>(title, app_id);
        handle.user_data().insert_if_missing(|| id);
        self.handles.entry(id).or_insert(handle)
    }

    /// Updates the advertised `title` and `app_id` for `id`, emitting `title`, `app_id`, and
    /// `done` events only when at least one field actually changed.
    ///
    /// Returns `true` if an update was broadcast to bound clients.
    pub fn update_metadata(&self, id: WindowId, title: &str, app_id: &str) -> bool {
        let Some(handle) = self.handles.get(&id) else {
            return false;
        };
        let title_changed = handle.title() != title;
        let app_id_changed = handle.app_id() != app_id;
        if !title_changed && !app_id_changed {
            return false;
        }
        if title_changed {
            handle.send_title(title);
        }
        if app_id_changed {
            handle.send_app_id(app_id);
        }
        handle.send_done();
        true
    }

    /// Removes `id` from the registry and calls [`ForeignToplevelListState::remove_toplevel`],
    /// sending `ext_foreign_toplevel_handle_v1::closed` to all bound clients.
    ///
    /// Returns `true` if a tracked handle existed for `id`.
    pub fn remove(&mut self, list_state: &mut ForeignToplevelListState, id: WindowId) -> bool {
        if let Some(handle) = self.handles.remove(&id) {
            list_state.remove_toplevel(&handle);
            true
        } else {
            false
        }
    }

    /// Returns the live [`ForeignToplevelHandle`] tracked for `id`, if any.
    #[must_use]
    pub fn handle(&self, id: WindowId) -> Option<&ForeignToplevelHandle> {
        self.handles.get(&id)
    }

    /// Returns `true` if `id` currently has an active foreign toplevel handle.
    #[must_use]
    pub fn contains(&self, id: WindowId) -> bool {
        self.handles.contains_key(&id)
    }

    /// Returns the number of tracked foreign toplevel handles.
    #[must_use]
    pub fn len(&self) -> usize {
        self.handles.len()
    }

    /// Returns `true` when no foreign toplevel handles are currently registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.handles.is_empty()
    }
}

/// Resolves the compositor [`WindowId`] attached to a client's [`ExtForeignToplevelHandleV1`]
/// resource via its [`ForeignToplevelHandle`] user data.
///
/// Returns `None` if `resource` is not backed by a compositor-tracked [`ForeignToplevelHandle`] or
/// has no [`WindowId`] stored in `user_data()`.
#[must_use]
pub fn resolve_foreign_toplevel_window_id(
    resource: &ExtForeignToplevelHandleV1,
) -> Option<WindowId> {
    ForeignToplevelHandle::from_resource(resource)?
        .user_data()
        .get::<WindowId>()
        .copied()
}

#[cfg(test)]
mod tests {
    use std::{os::unix::net::UnixStream, sync::Arc};

    use kylver_core::Size;
    use smithay::{reexports::wayland_server::Display, wayland::security_context::SecurityContext};
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        protocol::{wl_compositor, wl_registry, wl_surface},
    };
    use wayland_protocols::{
        ext::foreign_toplevel_list::v1::client::{
            ext_foreign_toplevel_handle_v1, ext_foreign_toplevel_list_v1,
        },
        xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
    };

    use super::*;
    use crate::state::{ClientState, KylverState};

    #[derive(Debug, Default)]
    struct RecordedToplevel {
        identifier: Option<String>,
        title: Option<String>,
        app_id: Option<String>,
        done_count: usize,
        closed: bool,
    }

    #[derive(Default)]
    struct ObserverClient {
        saw_foreign_list_global: bool,
        foreign_list: Option<ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1>,
        handles: Vec<(
            ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1,
            RecordedToplevel,
        )>,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for ObserverClient {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            (): &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
                && interface == "ext_foreign_toplevel_list_v1"
            {
                state.saw_foreign_list_global = true;
                state.foreign_list = Some(registry.bind(name, version.min(1), qh, ()));
            }
        }
    }

    impl Dispatch<ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1, ()> for ObserverClient {
        fn event(
            state: &mut Self,
            _: &ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1,
            event: ext_foreign_toplevel_list_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event {
                state.handles.push((toplevel, RecordedToplevel::default()));
            }
        }

        wayland_client::event_created_child!(
            ObserverClient,
            ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1,
            [
                ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (
                    ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1,
                    ()
                ),
            ]
        );
    }

    impl Dispatch<ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1, ()> for ObserverClient {
        fn event(
            state: &mut Self,
            handle: &ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1,
            event: ext_foreign_toplevel_handle_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            let Some((_, rec)) = state.handles.iter_mut().find(|(h, _)| h == handle) else {
                return;
            };
            match event {
                ext_foreign_toplevel_handle_v1::Event::Identifier { identifier } => {
                    rec.identifier = Some(identifier);
                }
                ext_foreign_toplevel_handle_v1::Event::Title { title } => {
                    rec.title = Some(title);
                }
                ext_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
                    rec.app_id = Some(app_id);
                }
                ext_foreign_toplevel_handle_v1::Event::Done => {
                    rec.done_count += 1;
                }
                ext_foreign_toplevel_handle_v1::Event::Closed => {
                    rec.closed = true;
                }
                _ => {}
            }
        }
    }

    #[derive(Default)]
    struct AppClient {
        compositor: Option<wl_compositor::WlCompositor>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for AppClient {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            (): &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                match interface.as_str() {
                    "wl_compositor" => {
                        state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                    }
                    "xdg_wm_base" => {
                        state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                    }
                    _ => {}
                }
            }
        }
    }

    wayland_client::delegate_noop!(AppClient: ignore wl_compositor::WlCompositor);
    wayland_client::delegate_noop!(AppClient: ignore wl_surface::WlSurface);
    wayland_client::delegate_noop!(AppClient: ignore xdg_toplevel::XdgToplevel);

    impl Dispatch<xdg_wm_base::XdgWmBase, ()> for AppClient {
        fn event(
            _: &mut Self,
            wm_base: &xdg_wm_base::XdgWmBase,
            event: xdg_wm_base::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = event {
                wm_base.pong(serial);
            }
        }
    }

    impl Dispatch<xdg_surface::XdgSurface, ()> for AppClient {
        fn event(
            _: &mut Self,
            xdg_surf: &xdg_surface::XdgSurface,
            event: xdg_surface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            let xdg_surface::Event::Configure { serial } = event else {
                return;
            };
            xdg_surf.ack_configure(serial);
        }
    }

    struct ClientEndpoint<T> {
        conn: Connection,
        queue: wayland_client::EventQueue<T>,
        state: T,
    }

    impl<T: Default + 'static> ClientEndpoint<T> {
        fn new(conn: Connection) -> Self {
            let queue = conn.new_event_queue::<T>();
            Self {
                conn,
                queue,
                state: T::default(),
            }
        }

        fn flush(&self) {
            let _ = self.conn.flush();
        }

        fn read_and_dispatch(&mut self) {
            if let Some(g) = self.queue.prepare_read() {
                let _ = g.read();
            }
            self.queue
                .dispatch_pending(&mut self.state)
                .expect("dispatch client");
        }
    }

    struct Clients<'a> {
        display: &'a mut Display<KylverState>,
        app: &'a mut ClientEndpoint<AppClient>,
        obs: &'a mut ClientEndpoint<ObserverClient>,
        sbx: &'a mut ClientEndpoint<ObserverClient>,
    }

    impl Clients<'_> {
        fn pump(&mut self, state: &mut KylverState) {
            for _ in 0..5 {
                self.app.flush();
                self.obs.flush();
                self.sbx.flush();
                self.display
                    .dispatch_clients(state)
                    .expect("dispatch server");
                self.display.flush_clients().expect("flush server");
                self.app.read_and_dispatch();
                self.obs.read_and_dispatch();
                self.sbx.read_and_dispatch();
            }
        }

        fn assert_sandbox_gating(&self) {
            assert!(
                self.obs.state.saw_foreign_list_global && self.obs.state.foreign_list.is_some(),
                "non-sandboxed client must see and bind ext_foreign_toplevel_list_v1"
            );
            assert!(
                !self.sbx.state.saw_foreign_list_global && self.sbx.state.foreign_list.is_none(),
                "sandboxed client must be blocked from viewing ext_foreign_toplevel_list_v1"
            );
        }

        fn assert_terminal_advertised(&self) {
            assert_eq!(self.obs.state.handles.len(), 1);
            let rec = &self.obs.state.handles[0].1;
            assert!(
                rec.identifier.as_deref().is_some_and(|s| !s.is_empty()),
                "ext_foreign_toplevel_handle_v1 must emit a non-empty identifier"
            );
            assert_eq!(rec.title.as_deref(), Some("Kylver Terminal"));
            assert_eq!(rec.app_id.as_deref(), Some("org.kylver.Terminal"));
            assert!(rec.done_count >= 1);
            assert!(!rec.closed);
        }

        fn check_window_lifecycle(
            &mut self,
            state: &mut KylverState,
            app_qh: &QueueHandle<AppClient>,
        ) {
            // App maps a Wayland xdg_toplevel with title and app_id.
            let compositor = self.app.state.compositor.clone().expect("wl_compositor");
            let wm_base = self.app.state.wm_base.clone().expect("xdg_wm_base");
            let surface = compositor.create_surface(app_qh, ());
            let xdg_surface = wm_base.get_xdg_surface(&surface, app_qh, ());
            let toplevel = xdg_surface.get_toplevel(app_qh, ());
            toplevel.set_title("Kylver Terminal".to_owned());
            toplevel.set_app_id("org.kylver.Terminal".to_owned());
            surface.commit();

            self.pump(state);

            let win_id = *state.windows.keys().next().expect("toplevel registered");
            assert!(state.foreign_toplevels.contains(win_id));
            self.assert_terminal_advertised();

            // Server-side `resolve_foreign_toplevel_window_id` resolves the exact compositor WindowId.
            let server_resources = state
                .foreign_toplevels
                .handle(win_id)
                .expect("foreign toplevel handle")
                .resources();
            assert_eq!(server_resources.len(), 1);
            assert_eq!(
                resolve_foreign_toplevel_window_id(&server_resources[0]),
                Some(win_id)
            );

            // Unchanged metadata sync must be deduplicated (no extra `done` spam).
            let done_before = self.obs.state.handles[0].1.done_count;
            assert!(!state.sync_window_metadata(win_id));
            self.pump(state);
            assert_eq!(self.obs.state.handles[0].1.done_count, done_before);

            // Updating title emits new `title` + `done`.
            toplevel.set_title("Kylver Terminal — vim".to_owned());
            surface.commit();
            self.pump(state);
            assert_eq!(
                self.obs.state.handles[0].1.title.as_deref(),
                Some("Kylver Terminal — vim")
            );
            assert_eq!(self.obs.state.handles[0].1.done_count, done_before + 1);

            // Destroying the toplevel emits `closed` and removes the registry entry.
            toplevel.destroy();
            xdg_surface.destroy();
            surface.destroy();
            self.pump(state);
            assert!(!state.foreign_toplevels.contains(win_id));
            assert!(self.obs.state.handles[0].1.closed);

            self.check_x11_handle(state);
        }

        fn check_x11_handle(&mut self, state: &mut KylverState) {
            // Registry also works identically for X11-managed WindowIds (register -> update -> remove).
            let x11_win_id = state.core.allocate_window_id();
            state.foreign_toplevels.register::<KylverState>(
                &mut state.foreign_toplevel_list,
                x11_win_id,
                "Steam",
                "steam",
            );
            self.pump(state);
            assert_eq!(self.obs.state.handles.len(), 2);
            assert_eq!(self.obs.state.handles[1].1.title.as_deref(), Some("Steam"));
            assert_eq!(self.obs.state.handles[1].1.app_id.as_deref(), Some("steam"));
            let x11_resources = state
                .foreign_toplevels
                .handle(x11_win_id)
                .expect("x11 foreign handle")
                .resources();
            assert_eq!(
                resolve_foreign_toplevel_window_id(&x11_resources[0]),
                Some(x11_win_id)
            );
            assert!(
                state
                    .foreign_toplevels
                    .remove(&mut state.foreign_toplevel_list, x11_win_id)
            );
            self.pump(state);
            assert!(self.obs.state.handles[1].1.closed);
        }
    }

    #[test]
    fn foreign_toplevel_list_lifecycle_sandbox_gating_and_window_id_resolution() {
        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-foreign-toplevel-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        // 1. Regular app client.
        let (app_srv, app_cli) = UnixStream::pair().expect("app socket pair");
        let app_client = display
            .handle()
            .insert_client(app_srv, Arc::new(ClientState::default()))
            .expect("insert app client");
        let mut app = ClientEndpoint::<AppClient>::new(
            Connection::from_socket(app_cli).expect("connect app"),
        );
        let app_qh = app.queue.handle();
        let _app_reg = app.conn.display().get_registry(&app_qh, ());

        // 2. Regular observer client (non-sandboxed -> allowed to see ext_foreign_toplevel_list_v1).
        let (obs_srv, obs_cli) = UnixStream::pair().expect("obs socket pair");
        let _obs_client = display
            .handle()
            .insert_client(obs_srv, Arc::new(ClientState::default()))
            .expect("insert observer client");
        let mut obs = ClientEndpoint::<ObserverClient>::new(
            Connection::from_socket(obs_cli).expect("connect observer"),
        );
        let obs_qh = obs.queue.handle();
        let _obs_reg = obs.conn.display().get_registry(&obs_qh, ());

        // 3. Sandboxed client (wp_security_context_v1 -> MUST NOT see ext_foreign_toplevel_list_v1).
        let (sbx_srv, sbx_cli) = UnixStream::pair().expect("sbx socket pair");
        let _sbx_client = display
            .handle()
            .insert_client(
                sbx_srv,
                Arc::new(ClientState::sandboxed(SecurityContext {
                    sandbox_engine: Some("flatpak".to_owned()),
                    app_id: Some("org.example.Sandboxed".to_owned()),
                    instance_id: Some("inst-1".to_owned()),
                    creator_client_id: app_client.id(),
                })),
            )
            .expect("insert sandboxed client");
        let mut sbx = ClientEndpoint::<ObserverClient>::new(
            Connection::from_socket(sbx_cli).expect("connect sandboxed"),
        );
        let sbx_qh = sbx.queue.handle();
        let _sbx_reg = sbx.conn.display().get_registry(&sbx_qh, ());

        let mut clients = Clients {
            display: &mut display,
            app: &mut app,
            obs: &mut obs,
            sbx: &mut sbx,
        };
        clients.pump(&mut state);
        clients.assert_sandbox_gating();
        clients.check_window_lifecycle(&mut state, &app_qh);
    }
}
