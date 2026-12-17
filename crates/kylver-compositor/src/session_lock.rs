// SPDX-License-Identifier: MIT

//! Compositor `ext-session-lock-v1` server runtime, direct protocol dispatch, per-output lock
//! surface tracking, commit-readiness evaluation, dead-man crash detection, and exclusive lock
//! input routing.
//!
//! We implement `ext-session-lock-v1` directly on [`KylverState`] rather than delegating through
//! Smithay 0.7.0's `SessionLockManagerState`, because Smithay 0.7.0's `UnlockAndDestroy` handler
//! omits `return;` after posting `Error::InvalidUnlock` and its `GetLockSurface` handler does not
//! validate active lock ownership or prune dead outputs across crashes.

use std::collections::{HashMap, HashSet};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

use kylver_core::{Action, OutputId, SessionLockPhase};
use smithay::{
    backend::renderer::buffer_dimensions,
    desktop::PopupManager,
    input::pointer::{CursorImageStatus, MotionEvent},
    reexports::{
        wayland_protocols::ext::session_lock::v1::server::{
            ext_session_lock_manager_v1::{self, ExtSessionLockManagerV1},
            ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
            ext_session_lock_v1::{self, ExtSessionLockV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
            backend::{ClientId, ObjectId},
            protocol::wl_surface::WlSurface,
        },
    },
    utils::{IsAlive, Logical, Point, SERIAL_COUNTER, Serial, Size},
    wayland::{
        compositor::{self, BufferAssignment, SurfaceAttributes},
        selection::{data_device::set_data_device_focus, primary_selection::set_primary_focus},
        viewporter::ViewportCachedState,
    },
};
use tracing::{debug, info, warn};

use crate::{focus::FocusTarget, state::KylverState, xwayland::ManagedWindow};

mod commits;
mod dispatch;
mod input;
mod lifecycle;
mod outputs;
mod policy;
mod presentation;
mod runtime;
mod surface;

pub use policy::{LockPolicy, LockedMediaKey, classify_locked_media_key};
pub use runtime::{ActiveLockSession, LockSurfaceEntry, SessionLockRuntime};
pub use surface::{LockSurface, LockSurfaceConfigure, LockSurfaceState};

/// Wayland surface role name assigned to `ext_session_lock_surface_v1` surfaces.
pub const LOCK_SURFACE_ROLE: &str = "ext_session_lock_surface_v1";

/// Protocol version advertised for `ext_session_lock_manager_v1`.
const SESSION_LOCK_MANAGER_VERSION: u32 = 1;

/// Registers the `ext_session_lock_manager_v1` Wayland global on `display_handle`.
pub fn register_session_lock_global(display_handle: &DisplayHandle) {
    display_handle.create_global::<KylverState, ExtSessionLockManagerV1, ()>(
        SESSION_LOCK_MANAGER_VERSION,
        (),
    );
}

/// User data attached to each `ext_session_lock_v1` Wayland resource.
#[derive(Debug)]
pub struct SessionLockUserData {
    /// Whether this lock object was accepted as the active session lock (as opposed to a
    /// competing lock rejected with `finished()` or an unlocked/crashed lock).
    active: AtomicBool,
    /// Whether `ext_session_lock_v1::locked` has been emitted for this resource.
    locked: AtomicBool,
}

impl SessionLockUserData {
    fn accepted() -> Self {
        Self {
            active: AtomicBool::new(true),
            locked: AtomicBool::new(false),
        }
    }

    fn rejected() -> Self {
        Self {
            active: AtomicBool::new(false),
            locked: AtomicBool::new(false),
        }
    }
}

/// User data attached to each `ext_session_lock_surface_v1` Wayland resource.
#[derive(Debug)]
pub struct LockSurfaceUserData {
    surface: Weak<WlSurface>,
    active: bool,
}

impl LockSurfaceUserData {
    fn active(surface: Weak<WlSurface>) -> Self {
        Self {
            surface,
            active: true,
        }
    }

    fn inert(surface: Weak<WlSurface>) -> Self {
        Self {
            surface,
            active: false,
        }
    }
}

impl GlobalDispatch<ExtSessionLockManagerV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _display: &DisplayHandle,
        _client: &Client,
        resource: New<ExtSessionLockManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::security_context::can_view_privileged_desktop(&client)
    }
}

impl Dispatch<ExtSessionLockManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        _manager: &ExtSessionLockManagerV1,
        request: ext_session_lock_manager_v1::Request,
        _data: &(),
        _display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_session_lock_manager_v1::Request::Lock { id } = request {
            state.request_session_lock(client, id, data_init);
        }
    }
}

impl Dispatch<ExtSessionLockV1, SessionLockUserData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        lock: &ExtSessionLockV1,
        request: ext_session_lock_v1::Request,
        data: &SessionLockUserData,
        _display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_session_lock_v1::Request::GetLockSurface {
                id,
                surface,
                output,
            } => {
                // Reject competing or inactive locks immediately without touching active state.
                // Accepted locks may create lock surfaces before `locked` is sent (pipelining).
                if !data.active.load(Ordering::Acquire)
                    || !state.session_lock.active_lock_matches(lock)
                {
                    let _ = data_init.init(id, LockSurfaceUserData::inert(surface.downgrade()));
                    debug!(
                        "ignoring ext_session_lock_v1.get_lock_surface on inactive/competing lock"
                    );
                    return;
                }
                state.create_lock_surface(
                    lock,
                    dispatch::SurfaceRequest {
                        id,
                        surface,
                        output,
                    },
                    data_init,
                );
            }
            ext_session_lock_v1::Request::UnlockAndDestroy => {
                state.unlock_session_resource(lock, data)
            }
            ext_session_lock_v1::Request::Destroy => state.destroy_session_resource(lock, data),
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ExtSessionLockV1,
        data: &SessionLockUserData,
    ) {
        data.locked.store(false, Ordering::Release);
        if data.active.swap(false, Ordering::AcqRel)
            && state
                .session_lock
                .active
                .as_ref()
                .is_some_and(|active| active.lock_resource.id() == resource.id())
        {
            state.handle_active_lock_crash();
        }
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, LockSurfaceUserData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        lock_surface: &ExtSessionLockSurfaceV1,
        request: ext_session_lock_surface_v1::Request,
        data: &LockSurfaceUserData,
        _display: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_session_lock_surface_v1::Request::AckConfigure { serial } => {
                data.ack_configure(lock_surface, serial);
            }
            ext_session_lock_surface_v1::Request::Destroy => {
                state.remove_lock_surface_resource(&lock_surface.id());
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ExtSessionLockSurfaceV1,
        _data: &LockSurfaceUserData,
    ) {
        state.remove_lock_surface_resource(&resource.id());
    }
}

#[cfg(test)]
mod tests;

// Wayland client callbacks share the protocol boundary with the server callbacks above.
#[cfg(test)]
mod test_client {
    use kylver_protocol::wayland::client::{
        kylver_rune_surface_manager_v1::KylverRuneSurfaceManagerV1,
        kylver_rune_surface_v1::{self, KylverRuneSurfaceV1},
    };
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        protocol::{
            wl_buffer::WlBuffer,
            wl_compositor::WlCompositor,
            wl_keyboard::{self, WlKeyboard},
            wl_output::WlOutput as ClientOutput,
            wl_pointer::{self, WlPointer},
            wl_registry::{self, WlRegistry},
            wl_seat::{self, WlSeat},
            wl_shm::WlShm,
            wl_shm_pool::WlShmPool,
            wl_surface::WlSurface as ClientSurface,
        },
    };
    use wayland_protocols::{
        ext::session_lock::v1::client::{
            ext_session_lock_manager_v1::ExtSessionLockManagerV1,
            ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
            ext_session_lock_v1::{self, ExtSessionLockV1},
        },
        xdg::shell::client::{
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::XdgToplevel,
            xdg_wm_base::{self, XdgWmBase},
        },
    };
    #[derive(Default)]
    pub(super) struct TestClient {
        pub(super) locker: bool,
        pub(super) compositor: Option<WlCompositor>,
        pub(super) shm: Option<WlShm>,
        pub(super) wm_base: Option<XdgWmBase>,
        pub(super) seat: Option<WlSeat>,
        pub(super) keyboard: Option<WlKeyboard>,
        pub(super) pointer: Option<WlPointer>,
        pub(super) output: Option<ClientOutput>,
        pub(super) screencopy_global: Option<(u32, u32)>,
        pub(super) xdg_configure_serials: Vec<u32>,
        pub(super) kb_enters: u32,
        pub(super) kb_leaves: u32,
        pub(super) keys_received: Vec<(u32, u32)>,
        pub(super) ptr_enters: u32,
        pub(super) ptr_leaves: u32,
        pub(super) ptr_motions: u32,
        pub(super) ptr_buttons: Vec<(u32, u32)>,
        pub(super) lock_manager: Option<ExtSessionLockManagerV1>,
        pub(super) rune_manager: Option<KylverRuneSurfaceManagerV1>,
        pub(super) locked_events: u32,
        pub(super) finished_events: u32,
        pub(super) configures: Vec<(u32, u32, u32)>,
        pub(super) rune_frame_dones: u32,
    }

    impl Dispatch<WlRegistry, ()> for TestClient {
        fn event(
            state: &mut Self,
            registry: &WlRegistry,
            event: wl_registry::Event,
            _data: &(),
            _conn: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                match interface.as_str() {
                    "wl_compositor" if state.compositor.is_none() => {
                        state.compositor =
                            Some(registry.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
                    }
                    "wl_shm" if state.shm.is_none() => {
                        state.shm =
                            Some(registry.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                    }
                    "wl_seat" if state.seat.is_none() => {
                        state.seat =
                            Some(registry.bind::<WlSeat, _, _>(name, version.min(5), qh, ()));
                    }
                    "wl_output" if state.output.is_none() => {
                        state.output =
                            Some(registry.bind::<ClientOutput, _, _>(name, version.min(4), qh, ()));
                    }
                    _ => {
                        let global = Global {
                            registry,
                            name,
                            version,
                            qh,
                        };
                        if state.locker {
                            state.bind_locker(&interface, global);
                        } else {
                            state.bind_app(&interface, global);
                        }
                    }
                }
            }
        }
    }

    struct Global<'a> {
        registry: &'a WlRegistry,
        name: u32,
        version: u32,
        qh: &'a QueueHandle<TestClient>,
    }

    impl TestClient {
        fn bind_app(&mut self, interface: &str, global: Global<'_>) {
            let Global {
                registry,
                name,
                version,
                qh,
            } = global;
            match interface {
                "xdg_wm_base" if self.wm_base.is_none() => {
                    self.wm_base =
                        Some(registry.bind::<XdgWmBase, _, _>(name, version.min(3), qh, ()));
                }
                "zwlr_screencopy_manager_v1" => {
                    self.screencopy_global = Some((name, version.min(3)));
                }
                _ => {}
            }
        }

        fn bind_locker(&mut self, interface: &str, global: Global<'_>) {
            let Global {
                registry,
                name,
                version,
                qh,
            } = global;
            match interface {
                "ext_session_lock_manager_v1" if self.lock_manager.is_none() => {
                    self.lock_manager = Some(registry.bind::<ExtSessionLockManagerV1, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
                "kylver_rune_surface_manager_v1" if self.rune_manager.is_none() => {
                    self.rune_manager = Some(registry.bind::<KylverRuneSurfaceManagerV1, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
                _ => {}
            }
        }
    }

    wayland_client::delegate_noop!(TestClient: ignore WlCompositor);
    wayland_client::delegate_noop!(TestClient: ignore ClientSurface);
    wayland_client::delegate_noop!(TestClient: ignore WlShm);
    wayland_client::delegate_noop!(TestClient: ignore WlShmPool);
    wayland_client::delegate_noop!(TestClient: ignore WlBuffer);
    wayland_client::delegate_noop!(TestClient: ignore ClientOutput);
    wayland_client::delegate_noop!(TestClient: ignore XdgToplevel);
    wayland_client::delegate_noop!(TestClient: ignore ExtSessionLockManagerV1);
    wayland_client::delegate_noop!(TestClient: ignore KylverRuneSurfaceManagerV1);
    impl Dispatch<XdgWmBase, ()> for TestClient {
        fn event(
            _: &mut Self,
            wm_base: &XdgWmBase,
            event: xdg_wm_base::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = event {
                wm_base.pong(serial);
            }
        }
    }

    impl Dispatch<XdgSurface, ()> for TestClient {
        fn event(
            state: &mut Self,
            xdg_surface: &XdgSurface,
            event: xdg_surface::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = event {
                state.xdg_configure_serials.push(serial);
                xdg_surface.ack_configure(serial);
            }
        }
    }

    impl Dispatch<WlSeat, ()> for TestClient {
        fn event(
            state: &mut Self,
            seat: &WlSeat,
            event: wl_seat::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_seat::Event::Capabilities {
                capabilities: wayland_client::WEnum::Value(caps),
            } = event
            {
                if caps.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
                    state.keyboard = Some(seat.get_keyboard(qh, ()));
                }
                if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                    state.pointer = Some(seat.get_pointer(qh, ()));
                }
            }
        }
    }

    impl Dispatch<WlKeyboard, ()> for TestClient {
        fn event(
            state: &mut Self,
            _: &WlKeyboard,
            event: wl_keyboard::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                wl_keyboard::Event::Enter { .. } => state.kb_enters += 1,
                wl_keyboard::Event::Leave { .. } if !state.locker => state.kb_leaves += 1,
                wl_keyboard::Event::Key {
                    key,
                    state: wayland_client::WEnum::Value(st),
                    ..
                } => {
                    state.keys_received.push((key, st as u32));
                }
                _ => {}
            }
        }
    }

    impl Dispatch<WlPointer, ()> for TestClient {
        fn event(
            state: &mut Self,
            _: &WlPointer,
            event: wl_pointer::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            state.record_pointer(event);
        }
    }

    impl TestClient {
        fn record_pointer(&mut self, event: wl_pointer::Event) {
            match event {
                wl_pointer::Event::Enter { .. } => self.ptr_enters += 1,
                wl_pointer::Event::Leave { .. } if !self.locker => self.ptr_leaves += 1,
                wl_pointer::Event::Motion { .. } => self.ptr_motions += 1,
                wl_pointer::Event::Button {
                    button,
                    state: wayland_client::WEnum::Value(st),
                    ..
                } => {
                    self.ptr_buttons.push((button, st as u32));
                }
                _ => {}
            }
        }
    }

    impl Dispatch<ExtSessionLockV1, ()> for TestClient {
        fn event(
            state: &mut Self,
            _: &ExtSessionLockV1,
            event: ext_session_lock_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                ext_session_lock_v1::Event::Locked => state.locked_events += 1,
                ext_session_lock_v1::Event::Finished => state.finished_events += 1,
                _ => {}
            }
        }
    }

    impl Dispatch<ExtSessionLockSurfaceV1, ()> for TestClient {
        fn event(
            state: &mut Self,
            _: &ExtSessionLockSurfaceV1,
            event: ext_session_lock_surface_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let ext_session_lock_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } = event
            {
                state.configures.push((serial, width, height));
            }
        }
    }

    impl Dispatch<KylverRuneSurfaceV1, ()> for TestClient {
        fn event(
            state: &mut Self,
            _: &KylverRuneSurfaceV1,
            event: kylver_rune_surface_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if matches!(event, kylver_rune_surface_v1::Event::FrameDone { .. }) {
                state.rune_frame_dones += 1;
            }
        }
    }
}
