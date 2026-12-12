//! Sandbox isolation (`wp_security_context_v1`) and centralized fail-closed Wayland global
//! visibility gates.
//!
//! Clients accepted over a `wp_security_context_v1` listener socket are tagged with
//! [`ClientState::sandboxed`] and denied access to privileged desktop protocols (including nested
//! `wp_security_context_manager_v1`, `kylver_shell_manager_v1`, screen capture, output
//! management, gamma control, and session lock).

use std::{os::unix::net::UnixStream, sync::Arc, time::Duration};

use anyhow::Context;
use smithay::{
    delegate_security_context,
    reexports::{
        calloop::EventLoop,
        wayland_server::{Client, DisplayHandle},
    },
    wayland::security_context::{
        SecurityContext, SecurityContextHandler, SecurityContextListenerSource,
    },
};
use tracing::{debug, warn};

use crate::state::{ClientState, KylverState, client_is_sandboxed};

/// Returns `true` only when `client` is an authenticated, non-sandboxed `kylver-shell` peer
/// allowed to see and bind `kylver_shell_manager_v1`.
#[must_use]
pub fn can_view_trusted_shell(client: &Client) -> bool {
    client
        .get_data::<ClientState>()
        .is_some_and(|data| data.is_trusted_shell && !data.is_sandboxed())
}

/// Returns `true` only when `client` is a non-sandboxed native Wayland client.
///
/// Fail-closed: clients connected through `wp_security_context_v1` or lacking a [`ClientState`]
/// attachment (such as XWayland clients) are excluded from privileged desktop globals.
#[must_use]
pub fn can_view_privileged_desktop(client: &Client) -> bool {
    !client_is_sandboxed(client)
}

/// Inserts an accepted `wp_security_context_v1` peer socket into `display_handle` tagged with
/// [`ClientState::sandboxed`] and logs its sandbox identity at `debug!` level.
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

/// Lightweight non-blocking `calloop` host driving `wp_security_context_v1` listener sources in
/// backends whose main loop is not `calloop`-based (such as the `winit`-driven nested backend).
pub struct SecurityContextHost {
    event_loop: EventLoop<'static, DisplayHandle>,
}

impl SecurityContextHost {
    /// Creates a new internal `calloop` event loop dedicated to security-context listeners.
    ///
    /// # Errors
    /// Returns an error if creating the underlying `calloop` event loop fails.
    pub fn new() -> anyhow::Result<Self> {
        let event_loop =
            EventLoop::try_new().context("failed to create security-context calloop EventLoop")?;
        Ok(Self { event_loop })
    }

    /// Drains any queued `wp_security_context_v1` listener sources from `state` and registers
    /// them into this host's `calloop` loop.
    pub fn register_pending(&mut self, state: &mut KylverState) {
        for (source, context) in state.take_pending_security_contexts() {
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

    /// Polls all registered `wp_security_context_v1` listeners without blocking, inserting any
    /// newly accepted sandboxed clients into `display_handle`.
    pub fn dispatch(&mut self, display_handle: &mut DisplayHandle) {
        if let Err(err) = self
            .event_loop
            .dispatch(Some(Duration::ZERO), display_handle)
        {
            warn!(error = %err, "security-context calloop dispatch failed");
        }
    }

    /// Registers any newly queued security-context listeners from `state` and immediately polls
    /// all registered listeners without blocking.
    pub fn poll(&mut self, state: &mut KylverState, display_handle: &DisplayHandle) {
        self.register_pending(state);
        let mut dh = display_handle.clone();
        self.dispatch(&mut dh);
    }
}

impl SecurityContextHandler for KylverState {
    fn context_created(&mut self, source: SecurityContextListenerSource, context: SecurityContext) {
        debug!(
            sandbox_engine = ?context.sandbox_engine,
            app_id = ?context.app_id,
            instance_id = ?context.instance_id,
            creator_client_id = ?context.creator_client_id,
            "queued wp_security_context_v1 listener"
        );
        self.queue_security_context(source, context);
    }
}

delegate_security_context!(KylverState);

#[cfg(test)]
mod tests {
    use std::{os::unix::net::UnixStream, sync::Arc};

    use smithay::{
        reexports::wayland_server::{Display, backend::ClientData},
        wayland::security_context::SecurityContext,
    };

    use super::{can_view_privileged_desktop, can_view_trusted_shell};
    use crate::state::{ClientState, KylverState};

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
}
