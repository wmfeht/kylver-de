// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    convert::Infallible,
    os::unix::net::UnixStream,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::Context;
use smithay::{
    delegate_security_context,
    reexports::{
        calloop::{self, EventLoop, EventSource, Poll, PostAction, Readiness, Token, TokenFactory},
        wayland_server::{Client, DisplayHandle, backend::ClientId},
    },
    wayland::security_context::{
        SecurityContext, SecurityContextHandler, SecurityContextListenerSource,
    },
};
use tracing::{debug, warn};

use crate::state::{ClientState, KylverState, client_is_sandboxed};

pub const MAX_SECURITY_CONTEXT_LISTENERS: usize = 64;

pub const MAX_SECURITY_CONTEXT_LISTENERS_PER_CLIENT: usize = 16;

#[must_use]
pub fn can_view_trusted_shell(client: &Client) -> bool {
    client
        .get_data::<ClientState>()
        .is_some_and(|data| data.is_trusted_shell && !data.is_sandboxed())
}

#[must_use]
pub fn can_view_trusted_portal(client: &Client) -> bool {
    client
        .get_data::<ClientState>()
        .is_some_and(|data| data.is_trusted_portal && !data.is_sandboxed())
}

#[must_use]
pub fn can_view_privileged_desktop(client: &Client) -> bool {
    !client_is_sandboxed(client)
}

#[derive(Debug, Default)]
struct SecurityContextAccounting {
    total: usize,
    per_client: HashMap<ClientId, usize>,
}

#[derive(Debug, Default, Clone)]
pub struct SecurityContextRegistry {
    accounting: Arc<Mutex<SecurityContextAccounting>>,
}

impl SecurityContextRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn try_acquire(
        &self,
        creator_client_id: ClientId,
    ) -> Option<SecurityContextSlotGuard> {
        let mut guard = self
            .accounting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let client_count = guard
            .per_client
            .get(&creator_client_id)
            .copied()
            .unwrap_or(0);
        if guard.total >= MAX_SECURITY_CONTEXT_LISTENERS
            || client_count >= MAX_SECURITY_CONTEXT_LISTENERS_PER_CLIENT
        {
            return None;
        }
        guard.total += 1;
        *guard
            .per_client
            .entry(creator_client_id.clone())
            .or_insert(0) += 1;
        Some(SecurityContextSlotGuard {
            accounting: Arc::clone(&self.accounting),
            creator_client_id,
        })
    }

    #[must_use]
    pub fn active_count(&self) -> usize {
        self.accounting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .total
    }

    #[must_use]
    pub fn client_count(&self, client_id: &ClientId) -> usize {
        self.accounting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .per_client
            .get(client_id)
            .copied()
            .unwrap_or(0)
    }
}

#[derive(Debug)]
pub(crate) struct SecurityContextSlotGuard {
    accounting: Arc<Mutex<SecurityContextAccounting>>,
    creator_client_id: ClientId,
}

impl Drop for SecurityContextSlotGuard {
    fn drop(&mut self) {
        let mut guard = self
            .accounting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.total = guard.total.saturating_sub(1);
        if let Some(count) = guard.per_client.get_mut(&self.creator_client_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                guard.per_client.remove(&self.creator_client_id);
            }
        }
    }
}

#[derive(Debug)]
pub struct GuardedSecurityContextSource {
    inner: SecurityContextListenerSource,
    context: SecurityContext,
    _slot: SecurityContextSlotGuard,
}

impl GuardedSecurityContextSource {
    pub(crate) fn new(
        inner: SecurityContextListenerSource,
        context: SecurityContext,
        slot: SecurityContextSlotGuard,
    ) -> Self {
        Self {
            inner,
            context,
            _slot: slot,
        }
    }

    #[must_use]
    pub const fn context(&self) -> &SecurityContext {
        &self.context
    }
}

impl EventSource for GuardedSecurityContextSource {
    type Event = UnixStream;
    type Metadata = ();
    type Ret = ();
    type Error = Infallible;

    fn process_events<F>(
        &mut self,
        readiness: Readiness,
        token: Token,
        callback: F,
    ) -> Result<PostAction, Self::Error>
    where
        F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        match self.inner.process_events(readiness, token, callback) {
            Ok(action) => Ok(action),
            Err(err) => {
                warn!(
                    sandbox_engine = ?self.context.sandbox_engine,
                    app_id = ?self.context.app_id,
                    instance_id = ?self.context.instance_id,
                    creator_client_id = ?self.context.creator_client_id,
                    error = %err,
                    "removing broken wp_security_context_v1 listener source after I/O error"
                );
                Ok(PostAction::Remove)
            }
        }
    }

    fn register(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> calloop::Result<()> {
        self.inner.register(poll, token_factory)
    }

    fn reregister(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> calloop::Result<()> {
        self.inner.reregister(poll, token_factory)
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.inner.unregister(poll)
    }
}

pub fn accept_sandboxed_client(
    display_handle: &DisplayHandle,
    stream: UnixStream,
    context: &SecurityContext,
) -> Option<Client> {
    debug!(
        sandbox_engine = ?context.sandbox_engine,
        app_id = ?context.app_id,
        instance_id = ?context.instance_id,
        creator_client_id = ?context.creator_client_id,
        "accepted sandboxed Wayland client via wp_security_context_v1"
    );
    match display_handle
        .clone()
        .insert_client(stream, Arc::new(ClientState::sandboxed(context.clone())))
    {
        Ok(client) => Some(client),
        Err(err) => {
            warn!(
                sandbox_engine = ?context.sandbox_engine,
                app_id = ?context.app_id,
                instance_id = ?context.instance_id,
                error = %err,
                "failed to insert sandboxed Wayland client"
            );
            None
        }
    }
}

pub struct SecurityContextHost {
    event_loop: EventLoop<'static, DisplayHandle>,
}

impl SecurityContextHost {
    pub(crate) fn poll_fd(&self) -> std::io::Result<std::os::fd::OwnedFd> {
        use std::os::fd::AsFd;
        self.event_loop.as_fd().try_clone_to_owned()
    }

    pub fn new() -> anyhow::Result<Self> {
        let event_loop =
            EventLoop::try_new().context("failed to create security-context calloop EventLoop")?;
        Ok(Self { event_loop })
    }

    pub fn register_pending(&mut self, state: &mut KylverState) {
        for source in state.take_pending_security_contexts() {
            let context = source.context().clone();
            let cb_context = context.clone();
            if let Err(err) =
                self.event_loop
                    .handle()
                    .insert_source(source, move |stream, &mut (), dh| {
                        let _ = accept_sandboxed_client(dh, stream, &cb_context);
                    })
            {
                warn!(
                    sandbox_engine = ?context.sandbox_engine,
                    app_id = ?context.app_id,
                    instance_id = ?context.instance_id,
                    error = %err,
                    "failed to register wp_security_context_v1 listener source"
                );
            }
        }
    }

    pub fn dispatch(&mut self, display_handle: &mut DisplayHandle) {
        if let Err(err) = self
            .event_loop
            .dispatch(Some(Duration::ZERO), display_handle)
        {
            warn!(error = %err, "security-context calloop dispatch failed");
        }
    }

    pub fn poll(&mut self, state: &mut KylverState, display_handle: &DisplayHandle) {
        self.register_pending(state);
        let mut dh = display_handle.clone();
        self.dispatch(&mut dh);
    }
}

impl SecurityContextHandler for KylverState {
    fn context_created(&mut self, source: SecurityContextListenerSource, context: SecurityContext) {
        self.queue_security_context(source, context);
    }
}

delegate_security_context!(KylverState);

#[cfg(test)]
mod tests {
    use std::{
        io::Write,
        os::{
            fd::AsFd,
            unix::net::{UnixListener, UnixStream},
        },
        path::Path,
        sync::Arc,
        time::Duration,
    };

    use kylver_core::Size;
    use smithay::{
        reexports::{
            calloop::EventLoop,
            wayland_server::{Display, DisplayHandle, backend::ClientData},
        },
        wayland::security_context::SecurityContext,
    };
    use wayland_client::{
        Connection, Dispatch, EventQueue, QueueHandle,
        protocol::wl_registry::{self, WlRegistry},
    };
    use wayland_protocols::wp::security_context::v1::client::{
        wp_security_context_manager_v1::{self, WpSecurityContextManagerV1},
        wp_security_context_v1::{self, WpSecurityContextV1},
    };

    use super::{
        MAX_SECURITY_CONTEXT_LISTENERS, MAX_SECURITY_CONTEXT_LISTENERS_PER_CLIENT,
        SecurityContextHost, can_view_privileged_desktop, can_view_trusted_shell,
    };
    use crate::state::{ClientState, KylverState};

    #[derive(Default)]
    struct SecMgrClient {
        mgr: Option<WpSecurityContextManagerV1>,
    }

    impl Dispatch<WlRegistry, ()> for SecMgrClient {
        fn event(
            state: &mut Self,
            registry: &WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
                && interface == "wp_security_context_manager_v1"
            {
                state.mgr = Some(registry.bind::<WpSecurityContextManagerV1, _, _>(
                    name,
                    version.min(1),
                    qh,
                    (),
                ));
            }
        }
    }
    impl Dispatch<WpSecurityContextManagerV1, ()> for SecMgrClient {
        fn event(
            _: &mut Self,
            _: &WpSecurityContextManagerV1,
            _: wp_security_context_manager_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WpSecurityContextV1, ()> for SecMgrClient {
        fn event(
            _: &mut Self,
            _: &WpSecurityContextV1,
            _: wp_security_context_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl SecMgrClient {
        fn request_listener(&self, sock: &Path, qh: &QueueHandle<Self>) -> UnixStream {
            let listener = UnixListener::bind(sock).expect("bind listener");
            let (close_r, close_w) = UnixStream::pair().expect("close pair");
            let ctx = self.mgr.as_ref().expect("mgr").create_listener(
                listener.as_fd(),
                close_r.as_fd(),
                qh,
                (),
            );
            ctx.commit();
            ctx.destroy();
            close_w
        }
    }

    struct ConnectedSecClient {
        data: SecMgrClient,
        queue: EventQueue<SecMgrClient>,
        conn: Connection,
    }

    impl ConnectedSecClient {
        fn connect(
            dh: &mut DisplayHandle,
            display: &mut Display<KylverState>,
            state: &mut KylverState,
        ) -> Self {
            let (srv, cli) = UnixStream::pair().expect("pair");
            let _ = dh
                .insert_client(srv, Arc::new(ClientState::default()))
                .expect("insert client");
            let conn = Connection::from_socket(cli).expect("conn");
            let queue = conn.new_event_queue::<SecMgrClient>();
            let qh = queue.handle();
            let _reg = conn.display().get_registry(&qh, ());
            let mut client = Self {
                data: SecMgrClient::default(),
                queue,
                conn,
            };
            client.pump(display, state);
            client
        }

        fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
            for _ in 0..4 {
                let _ = self.conn.flush();
                display.dispatch_clients(state).expect("dispatch");
                display.flush_clients().expect("flush");
                if let Some(guard) = self.queue.prepare_read() {
                    let _ = guard.read();
                }
                self.queue
                    .dispatch_pending(&mut self.data)
                    .expect("dispatch pending");
                let _ = self.conn.flush();
            }
        }
    }

    fn poll_until_listener_count(
        host: &mut SecurityContextHost,
        state: &mut KylverState,
        dh: &DisplayHandle,
        expected: usize,
    ) {
        for _ in 0..5 {
            host.poll(state, dh);
            if state.security_context_registry.active_count() == expected {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn global_visibility_predicates_enforce_fail_closed_tiers() {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut dh = display.handle();

        // 1. Trusted shell client -> sees both trusted shell and privileged desktop globals.
        let (srv_shell, _cli_shell) = UnixStream::pair().expect("pair");
        let shell_client = dh
            .insert_client(srv_shell, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted shell");
        assert!(can_view_trusted_shell(&shell_client));
        assert!(can_view_privileged_desktop(&shell_client));

        // 2. Externally authenticated trusted shell -> sees both tiers.
        let (srv_ext, _cli_ext) = UnixStream::pair().expect("pair");
        let ext_shell_client = dh
            .insert_client(srv_ext, Arc::new(ClientState::trusted_external_shell(4242)))
            .expect("insert external trusted shell");
        assert!(can_view_trusted_shell(&ext_shell_client));
        assert!(can_view_privileged_desktop(&ext_shell_client));

        // 3. Regular non-sandboxed client -> sees privileged desktop, NOT trusted shell.
        let (srv_reg, _cli_reg) = UnixStream::pair().expect("pair");
        let reg_client = dh
            .insert_client(srv_reg, Arc::new(ClientState::default()))
            .expect("insert regular client");
        assert!(!can_view_trusted_shell(&reg_client));
        assert!(can_view_privileged_desktop(&reg_client));

        // 4. Sandboxed client -> denied BOTH trusted shell and privileged desktop globals.
        let ctx = SecurityContext {
            sandbox_engine: Some("flatpak".to_owned()),
            app_id: Some("org.example.Sandboxed".to_owned()),
            instance_id: Some("inst-42".to_owned()),
            creator_client_id: reg_client.id(),
        };
        let (srv_sbx, _cli_sbx) = UnixStream::pair().expect("pair");
        let sbx_client = dh
            .insert_client(srv_sbx, Arc::new(ClientState::sandboxed(ctx.clone())))
            .expect("insert sandboxed client");
        assert!(!can_view_trusted_shell(&sbx_client));
        assert!(!can_view_privileged_desktop(&sbx_client));

        // 5. Defense-in-depth: even if `is_trusted_shell` were somehow set alongside a
        //    `security_context`, `can_view_trusted_shell` must still deny access.
        let mut contradictory = ClientState::sandboxed(ctx);
        contradictory.is_trusted_shell = true;
        let (srv_contra, _cli_contra) = UnixStream::pair().expect("pair");
        let contra_client = dh
            .insert_client(srv_contra, Arc::new(contradictory))
            .expect("insert contradictory client");
        assert!(!can_view_trusted_shell(&contra_client));
        assert!(!can_view_privileged_desktop(&contra_client));

        // 6. Client lacking `ClientState` (e.g. XWaylandClientData) -> fail-closed on both tiers.
        struct NonClientStateData;
        impl ClientData for NonClientStateData {}
        let (srv_other, _cli_other) = UnixStream::pair().expect("pair");
        let other_client = dh
            .insert_client(srv_other, Arc::new(NonClientStateData))
            .expect("insert foreign client");
        assert!(!can_view_trusted_shell(&other_client));
        assert!(!can_view_privileged_desktop(&other_client));

        let _ = display.flush_clients();
    }

    fn security_context_state(dh: DisplayHandle, name: &str) -> KylverState {
        KylverState::new(
            dh,
            name.to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init state")
    }

    #[test]
    fn guarded_security_context_source_removes_non_listening_fd_without_crashing_calloop() {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut dh = display.handle();
        let mut state = security_context_state(dh.clone(), "kylver-sec-broken-fd");

        let mut client = ConnectedSecClient::connect(&mut dh, &mut display, &mut state);
        let qh = client.queue.handle();
        let mgr = client
            .data
            .mgr
            .as_ref()
            .expect("wp_security_context_manager_v1");

        // Pass a connected (non-listening) socket as `listen_fd` and make it readable so
        // `accept()` fails with EINVAL inside `process_events`.
        let (bad_listen_fd, mut trigger_peer) = UnixStream::pair().expect("bad listen pair");
        let (close_read, _close_write) = UnixStream::pair().expect("close_fd pair");
        let ctx = mgr.create_listener(bad_listen_fd.as_fd(), close_read.as_fd(), &qh, ());
        ctx.set_sandbox_engine("malicious".to_owned());
        ctx.commit();
        ctx.destroy();
        client.pump(&mut display, &mut state);
        drop(bad_listen_fd);
        drop(close_read);

        assert_eq!(state.security_context_registry.active_count(), 1);
        let mut sources = state.take_pending_security_contexts();
        assert_eq!(sources.len(), 1);
        let guarded = sources.pop().expect("guarded source");

        let mut event_loop: EventLoop<'static, ()> =
            EventLoop::try_new().expect("calloop event loop");
        event_loop
            .handle()
            .insert_source(guarded, |_stream, &mut (), &mut ()| {})
            .expect("insert guarded source");

        // Trigger readability on the non-listening FD so `accept()` errors.
        trigger_peer.write_all(b"x").expect("write trigger byte");
        event_loop
            .dispatch(Some(Duration::from_millis(50)), &mut ())
            .expect("calloop dispatch must NOT fail on broken security-context listen_fd");

        // Source must have been removed and its RAII accounting slot reclaimed.
        assert_eq!(
            state.security_context_registry.active_count(),
            0,
            "broken listener must be unregistered and its accounting slot reclaimed"
        );
    }

    #[test]
    fn host_fd_tracks_later_sandbox_listener_connections() {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};

        let tmp = tempfile::tempdir().expect("tempdir");
        let mut display = Display::new().expect("display");
        let mut dh = display.handle();
        let mut state = security_context_state(dh.clone(), "nested-sandbox");
        let mut host = SecurityContextHost::new().expect("security context host");
        let fd = host.poll_fd().expect("clone before registration");
        let readable = || {
            let mut fds = [PollFd::new(&fd, PollFlags::IN)];
            poll(&mut fds, Some(&Timespec::default())).expect("poll sandbox listeners") != 0
        };
        let mut creator = ConnectedSecClient::connect(&mut dh, &mut display, &mut state);
        let path = tmp.path().join("sandbox.sock");
        let _close = creator
            .data
            .request_listener(&path, &creator.queue.handle());
        creator.pump(&mut display, &mut state);
        host.poll(&mut state, &dh);
        assert!(!readable());
        let _client = UnixStream::connect(path).expect("connect to sandbox listener");
        assert!(readable());
        host.poll(&mut state, &dh);
        assert!(!readable());
    }

    #[test]
    fn security_context_caps_enforce_per_client_and_global_limits_and_reclaim_on_close_fd() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut dh = display.handle();
        let mut state = security_context_state(dh.clone(), "kylver-sec-caps");
        let mut host = SecurityContextHost::new().expect("SecurityContextHost");

        // 1. Single client hits MAX_SECURITY_CONTEXT_LISTENERS_PER_CLIENT (16); 17th is dropped.
        let mut c1 = ConnectedSecClient::connect(&mut dh, &mut display, &mut state);
        let qh1 = c1.queue.handle();
        let mut close_writers_c1 = Vec::new();
        for idx in 0..(MAX_SECURITY_CONTEXT_LISTENERS_PER_CLIENT + 3) {
            let sock = tmp.path().join(format!("c1-{idx}.sock"));
            let close_w = c1.data.request_listener(&sock, &qh1);
            close_writers_c1.push((sock, close_w));
        }
        c1.pump(&mut display, &mut state);
        host.poll(&mut state, &dh);
        assert_eq!(
            state.security_context_registry.active_count(),
            MAX_SECURITY_CONTEXT_LISTENERS_PER_CLIENT
        );

        // 2. Dropping one `close_fd` write end causes HUP -> PostAction::Remove -> slot reclaimed
        //    and subsequent connects to that socket path fail.
        let (closed_sock, closed_writer) = close_writers_c1.remove(0);
        drop(closed_writer);
        poll_until_listener_count(
            &mut host,
            &mut state,
            &dh,
            MAX_SECURITY_CONTEXT_LISTENERS_PER_CLIENT - 1,
        );
        assert_eq!(
            state.security_context_registry.active_count(),
            MAX_SECURITY_CONTEXT_LISTENERS_PER_CLIENT - 1,
            "closing close_fd must unregister listener and reclaim its slot"
        );
        assert!(
            UnixStream::connect(&closed_sock).is_err(),
            "connecting to closed security-context listener socket must fail after close_fd HUP"
        );

        // Clean up client 1's remaining listeners so we can cleanly test global cap across 5 clients.
        drop(close_writers_c1);
        poll_until_listener_count(&mut host, &mut state, &dh, 0);
        assert_eq!(state.security_context_registry.active_count(), 0);

        // 3. Global cap (64) across 5 clients (each requesting 16 = 80 total -> capped at 64).
        let mut all_writers = Vec::new();
        for client_idx in 0..5 {
            let mut client = ConnectedSecClient::connect(&mut dh, &mut display, &mut state);
            let qh = client.queue.handle();
            for j in 0..MAX_SECURITY_CONTEXT_LISTENERS_PER_CLIENT {
                let sock = tmp.path().join(format!("g-{client_idx}-{j}.sock"));
                all_writers.push(client.data.request_listener(&sock, &qh));
            }
            client.pump(&mut display, &mut state);
            host.poll(&mut state, &dh);
        }
        assert_eq!(
            state.security_context_registry.active_count(),
            MAX_SECURITY_CONTEXT_LISTENERS,
            "total active listeners must never exceed MAX_SECURITY_CONTEXT_LISTENERS"
        );

        // Dropping host reclaims all remaining slots via RAII Drop.
        drop(host);
        drop(all_writers);
        assert_eq!(state.security_context_registry.active_count(), 0);
    }

    #[derive(Default)]
    struct GlobalListClient {
        globals: Vec<(String, u32)>,
    }

    impl Dispatch<WlRegistry, ()> for GlobalListClient {
        fn event(
            state: &mut Self,
            _: &WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                interface, version, ..
            } = event
            {
                state.globals.push((interface, version));
            }
        }
    }

    fn collect_globals_from_stream(
        stream: UnixStream,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) -> Vec<(String, u32)> {
        let conn = Connection::from_socket(stream).expect("conn");
        let mut queue = conn.new_event_queue::<GlobalListClient>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut data = GlobalListClient::default();
        for _ in 0..4 {
            let _ = conn.flush();
            display.dispatch_clients(state).expect("dispatch");
            display.flush_clients().expect("flush");
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            queue.dispatch_pending(&mut data).expect("dispatch pending");
            let _ = conn.flush();
        }
        data.globals
    }

    #[test]
    fn sandboxed_client_from_security_context_hides_wlr_layer_shell() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut dh = display.handle();
        let mut state = security_context_state(dh.clone(), "kylver-sec-layer-shell");
        let mut host = SecurityContextHost::new().expect("SecurityContextHost");

        let mut creator = ConnectedSecClient::connect(&mut dh, &mut display, &mut state);
        let sock_path = tmp.path().join("sandbox-layer-shell.sock");
        let _close_w = creator
            .data
            .request_listener(&sock_path, &creator.queue.handle());
        creator.pump(&mut display, &mut state);
        host.poll(&mut state, &dh);

        let (unsbx_srv, unsbx_cli) = UnixStream::pair().expect("unsandboxed pair");
        let _ = dh
            .insert_client(unsbx_srv, Arc::new(ClientState::default()))
            .expect("insert unsandboxed client");
        let unsbx_globals = collect_globals_from_stream(unsbx_cli, &mut display, &mut state);
        assert!(
            unsbx_globals
                .iter()
                .any(|(iface, ver)| iface == "zwlr_layer_shell_v1" && *ver == 5),
            "unsandboxed client must see zwlr_layer_shell_v1 v5; got {unsbx_globals:?}"
        );

        let sbx_cli = UnixStream::connect(&sock_path).expect("connect sandboxed socket");
        host.poll(&mut state, &dh);
        let sbx_globals = collect_globals_from_stream(sbx_cli, &mut display, &mut state);
        assert!(
            sbx_globals
                .iter()
                .any(|(iface, _)| iface == "wl_compositor"),
            "sandboxed client must still see wl_compositor"
        );
        assert!(
            !sbx_globals
                .iter()
                .any(|(iface, _)| iface == "zwlr_layer_shell_v1"),
            "sandboxed client must not see zwlr_layer_shell_v1; got {sbx_globals:?}"
        );
        assert!(
            !sbx_globals
                .iter()
                .any(|(iface, _)| iface == "kylver_shell_manager_v1"),
            "sandboxed client must not see kylver_shell_manager_v1; got {sbx_globals:?}"
        );
    }
}
