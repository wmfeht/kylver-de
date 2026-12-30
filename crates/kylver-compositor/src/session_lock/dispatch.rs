// SPDX-License-Identifier: MIT

use super::*;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;

pub(super) struct SurfaceRequest {
    pub(super) id: New<ExtSessionLockSurfaceV1>,
    pub(super) surface: WlSurface,
    pub(super) output: WlOutput,
}

fn has_attached_buffer(surface: &WlSurface) -> bool {
    compositor::with_states(surface, |states| {
        let mut guard = states.cached_state.get::<SurfaceAttributes>();
        let pending = matches!(guard.pending().buffer, Some(BufferAssignment::NewBuffer(_)));
        let current = matches!(guard.current().buffer, Some(BufferAssignment::NewBuffer(_)));
        pending || current
    })
}

impl SurfaceRequest {
    fn assign_role(
        self,
        lock: &ExtSessionLockV1,
        data_init: &mut DataInit<'_, KylverState>,
    ) -> Option<Self> {
        use ext_session_lock_v1::Error;
        let error = if compositor::give_role(&self.surface, LOCK_SURFACE_ROLE).is_err() {
            (Error::Role, "surface already has a role")
        } else if has_attached_buffer(&self.surface) {
            (
                Error::AlreadyConstructed,
                "surface already has a buffer attached or committed",
            )
        } else {
            return Some(self);
        };
        let _ = data_init.init(
            self.id,
            LockSurfaceUserData::inert(self.surface.downgrade()),
        );
        lock.post_error(error.0, error.1);
        None
    }
}

impl KylverState {
    pub fn request_managed_session_lock(&mut self) -> bool {
        let _ = self.poll_session_lock();
        if !self.session_lock.has_live_lock() && self.locker_command_is_disabled() {
            warn!("ignoring LockSession: builtin_locker = false and no [lock] command configured");
            return false;
        }
        self.dispatch(Action::LockSession);
        true
    }

    pub(super) fn request_session_lock(
        &mut self,
        client: &Client,
        id: New<ExtSessionLockV1>,
        data_init: &mut DataInit<'_, Self>,
    ) {
        // Reconcile any dead previous locker before deciding whether the lock is occupied.
        let _ = self.poll_session_lock();

        if self.session_lock.has_live_lock() {
            debug!(
                client_id = ?client.id(),
                "rejecting competing ext-session-lock-v1 lock request while already locked"
            );
            let lock = data_init.init(id, SessionLockUserData::rejected());
            lock.finished();
            return;
        }

        let client_id = client.id();
        let lock = data_init.init(id, SessionLockUserData::accepted());
        let pending_locked_outputs = self.collect_pending_locked_outputs();
        let pending_count = pending_locked_outputs.len();

        // Install the active session before dispatching `Action::LockSession` so direct
        // external `ext-session-lock-v1` clients are always recognized as a live lock.
        self.session_lock.active = Some(ActiveLockSession {
            lock_resource: lock,
            client_id: client_id.clone(),
            confirmed: false,
            pending_locked_outputs,
            surfaces: HashMap::new(),
        });

        // Ensure pure core state enters `Locking` first when an external locker locks
        // directly from `Unlocked`, so `pre_lock_focus` is preserved and overview/grabs
        // are torn down.
        if self.core.session_lock_phase() == SessionLockPhase::Unlocked {
            self.dispatch(Action::LockSession);
        }
        // Always enforce full compositor lockdown (grabs, popups, DnD, constraints,
        // selection, cursor reset, screencopy/recording) across `Unlocked`, `Locking`,
        // and `LockedCrashed` recovery paths.
        self.enforce_lock_entry_lockdown();

        self.clear_seat_focus_for_lock();
        self.needs_redraw = true;

        // Per `ext-session-lock-v1`, `locked` MUST NOT be sent until every active
        // (enabled, powered-on) output has presented a blank or lock-surface frame.
        // When zero active outputs need presentation (e.g. headless 0-output, all DPMS-off,
        // or inactive VT), confirm immediately.
        if !self.try_confirm_pending_session_lock() {
            info!(
                ?client_id,
                pending_outputs = pending_count,
                phase = self.core.session_lock_phase().as_str(),
                "accepted ext-session-lock-v1 request; deferring locked() until active outputs present"
            );
        }
    }

    pub(super) fn create_lock_surface(
        &mut self,
        lock: &ExtSessionLockV1,
        request: SurfaceRequest,
        data_init: &mut DataInit<'_, Self>,
    ) {
        // Prune before assigning the role and checking output ownership.
        let _ = self.session_lock.prune_dead_surfaces();
        let Some(SurfaceRequest {
            id,
            surface,
            output,
        }) = request.assign_role(lock, data_init)
        else {
            return;
        };

        // Resolve output and enforce per-output uniqueness strictly against live surfaces.
        let Some(managed) = self
            .outputs
            .output_by_resource(&output)
            .filter(|out| out.is_independent())
        else {
            let _ = data_init.init(id, LockSurfaceUserData::inert(surface.downgrade()));
            warn!(
                "ignoring ext_session_lock_surface_v1 for unknown or non-independent wl_output resource"
            );
            return;
        };
        let output_id = managed.id;
        let output_name = managed.info.name.clone();
        let logical_rect = managed.logical_rect;
        let (width, height) = outputs::configure_size(managed);

        if self
            .session_lock
            .active_surface_for_output(output_id)
            .is_some()
        {
            let _ = data_init.init(id, LockSurfaceUserData::inert(surface.downgrade()));
            lock.post_error(
                ext_session_lock_v1::Error::DuplicateOutput,
                "output already has an active ext_session_lock_surface_v1",
            );
            return;
        }

        let lock_surface_res = data_init.init(id, LockSurfaceUserData::active(surface.downgrade()));

        let lock_surface = LockSurface::install(&surface, lock_surface_res);
        self.sync_surface_outputs_for_lock(&surface, logical_rect, output_id);
        lock_surface.send_configure_size(width, height);

        if let Some(active) = self.session_lock.active.as_mut() {
            active.surfaces.insert(
                output_id,
                LockSurfaceEntry {
                    lock_surface,
                    output_id,
                    output_name: output_name.clone(),
                    configured_size: (width, height),
                    committed_frame: false,
                },
            );
        }

        self.focus_new_lock_surface(surface);
        self.needs_redraw = true;
        debug!(
            output = %output_name,
            output_id = output_id.0,
            width,
            height,
            "configured ext_session_lock_surface_v1 for output"
        );
    }

    pub(super) fn unlock_session_resource(
        &mut self,
        lock: &ExtSessionLockV1,
        data: &SessionLockUserData,
    ) {
        // CRITICAL SECURITY INVARIANT: ONLY the exact active, confirmed `ext_session_lock_v1`
        // resource (for which `locked` has already been sent) may unlock the session.
        // Competing, rejected, or not-yet-locked objects MUST receive `Error::InvalidUnlock`
        // and return immediately without touching lock state.
        if !data.locked.load(Ordering::Acquire)
            || !self.session_lock.active_confirmed_lock_matches(lock)
        {
            lock.post_error(
                ext_session_lock_v1::Error::InvalidUnlock,
                "cannot unlock session: lock is not active",
            );
            return;
        }

        data.locked.store(false, Ordering::Release);
        data.active.store(false, Ordering::Release);
        let client_id = self.session_lock.active_client_id();
        self.session_lock.clear();
        self.restore_unlocked_desktop();

        info!(
            ?client_id,
            phase = self.core.session_lock_phase().as_str(),
            "unlocked ext-session-lock-v1 session"
        );
    }

    pub(super) fn destroy_session_resource(
        &mut self,
        lock: &ExtSessionLockV1,
        data: &SessionLockUserData,
    ) {
        if data.locked.load(Ordering::Acquire)
            && self.session_lock.active_confirmed_lock_matches(lock)
        {
            lock.post_error(
                ext_session_lock_v1::Error::InvalidDestroy,
                "cannot destroy active session lock without unlock_and_destroy",
            );
        } else if data.active.swap(false, Ordering::AcqRel)
            && self.session_lock.active_lock_matches(lock)
        {
            // Valid protocol destruction before `locked` was sent: stay safely locked in
            // `LockedCrashed` so a replacement locker can take over and never emit
            // `locked` on the destroyed resource.
            self.handle_active_lock_crash();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_core::Size;
    use kylver_tokens::LockerCommandConfig;
    use smithay::reexports::wayland_server::Display;

    #[test]
    fn managed_lock_refuses_when_disabled_but_direct_ext_session_lock_succeeds() {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-lock-guard-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("state");
        state.locker_command_config = LockerCommandConfig::Disabled;

        assert!(!state.request_managed_session_lock());
        assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);

        let (server_sock, client_sock) =
            std::os::unix::net::UnixStream::pair().expect("unix stream pair");
        let _client = display
            .handle()
            .insert_client(
                server_sock,
                std::sync::Arc::new(crate::state::ClientState::default()),
            )
            .expect("insert client");
        let conn = wayland_client::Connection::from_socket(client_sock).expect("client conn");
        let mut queue = conn.new_event_queue::<LockClient>();
        let qh = queue.handle();
        let mut client_state = LockClient::default();
        let _reg = conn.display().get_registry(&qh, ());
        queue.flush().expect("flush");
        display.dispatch_clients(&mut state).expect("dispatch 1");
        display.flush_clients().expect("flush 1");
        let _ = queue.prepare_read().and_then(|g| g.read().ok());
        queue
            .dispatch_pending(&mut client_state)
            .expect("read globals");
        if let Some(mgr) = client_state.mgr.clone() {
            let _lock = mgr.lock(&qh, ());
            let _ = conn.flush();
            display.dispatch_clients(&mut state).expect("dispatch lock");
            assert!(state.session_lock.has_live_lock());
            assert_ne!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);
        } else {
            panic!("ext_session_lock_manager_v1 global must be advertised");
        }
    }

    #[derive(Default)]
    struct LockClient {
        mgr: Option<
            smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1,
        >,
    }

    impl wayland_client::Dispatch<wayland_client::protocol::wl_registry::WlRegistry, ()>
        for LockClient
    {
        fn event(
            state: &mut Self,
            registry: &wayland_client::protocol::wl_registry::WlRegistry,
            event: wayland_client::protocol::wl_registry::Event,
            (): &(),
            _: &wayland_client::Connection,
            qh: &wayland_client::QueueHandle<Self>,
        ) {
            if let wayland_client::protocol::wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
                && interface == "ext_session_lock_manager_v1"
            {
                state.mgr = Some(registry.bind(name, version.min(1), qh, ()));
            }
        }
    }

    impl
        wayland_client::Dispatch<
            smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1,
            (),
        > for LockClient
    {
        fn event(
            _: &mut Self,
            _: &smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1,
            _: smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::Event,
            (): &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
        }
    }

    impl
        wayland_client::Dispatch<
            smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::ExtSessionLockV1,
            (),
        > for LockClient
    {
        fn event(
            _: &mut Self,
            _: &smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::ExtSessionLockV1,
            _: smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::Event,
            (): &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
        }
    }
}
