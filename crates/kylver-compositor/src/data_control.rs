//! Data-control Wayland protocols (`ext-data-control-v1` and `zwlr_data_control_v1`),
//! bounded compositor-side clipboard persistence with strict `x-kde-passwordManagerHint`
//! zero-secret-leakage enforcement, and direct compositor clipboard publication.
//!
//! ## Architecture
//! - Registers both Smithay `0.7.0` data-control globals (`ext_data_control_manager_v1` and
//!   `zwlr_data_control_manager_v1`) with primary-selection support and the fail-closed sandbox
//!   visibility filter `!client_is_sandboxed(client)`.
//! - Wraps `ExtDataControlDeviceV1` and `ZwlrDataControlDeviceV1` `Dispatch` requests to:
//!   1. Intercept and cancel `set_selection` / `set_primary_selection` while `core.is_locked()`
//!      so zero `data_offer` or `selection` events are ever emitted to watchers during lock.
//!   2. Record exact owning client liveness (`ClientState::disconnect_flag()` + source `IsAlive`)
//!      for O(1), syscall-free disconnect detection with zero spurious `send()` probes.
//! - Maintains a bounded in-memory [`ClipboardPersistenceStore`] (`<= 16 MiB` total, `<= 8 MiB`
//!   per MIME, `<= 8` prioritized MIMEs, `250 ms` snapshot deadline) that eagerly snapshots
//!   non-sensitive client selections on a single bounded background worker thread using
//!   non-blocking `FD_CLOEXEC` pipes, strictly capping concurrent in-flight buffered memory at
//!   [`MAX_PERSISTED_CLIPBOARD_BYTES`].
//! - Whenever a selection advertises [`PASSWORD_MANAGER_HINT_MIME`] (`x-kde-passwordManagerHint`,
//!   matched case-insensitively), the store immediately bumps its generation, cancels any
//!   in-flight snapshot, zeroes and clears all cached bytes, marks `active_source_sensitive = true`,
//!   never reads from the source, and never persists or re-publishes on disconnect or unlock.
//! - Distinguishes **owning-client disconnect** (seamlessly promotes the cached snapshot via
//!   `set_data_device_selection(..., SelectionOrigin::CompositorPersisted(generation))` and
//!   bridges to `X11Wm` if active) from **explicit `set_selection(None)`** by a live client
//!   (never resurrects an explicitly cleared clipboard).
//! - Serves `SelectionHandler::send_selection` (and XWayland `send_selection`) for
//!   [`SelectionOrigin::CompositorPersisted`] via O(1) `Arc` handoff to a bounded non-blocking
//!   writer pool with fail-closed `O_NONBLOCK` and strict write deadline so a stalled or trickle
//!   paste consumer can never block the compositor render loop.

use std::{
    collections::HashMap,
    ops::Deref,
    os::fd::OwnedFd,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, compiler_fence},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use smithay::{
    reexports::{
        rustix::pipe::{PipeFlags, pipe_with},
        wayland_protocols::{
            ext::data_control::v1::server::{
                ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
                ext_data_control_manager_v1::ExtDataControlManagerV1,
                ext_data_control_source_v1::ExtDataControlSourceV1,
            },
            wp::primary_selection::zv1::server::{
                zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1,
                zwp_primary_selection_device_v1::{self, ZwpPrimarySelectionDeviceV1},
                zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1,
            },
        },
        wayland_protocols_wlr::data_control::v1::server::{
            zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
            zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
            zwlr_data_control_source_v1::ZwlrDataControlSourceV1,
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, Resource,
            backend::{ClientId, ObjectId},
            delegate_dispatch, delegate_global_dispatch,
            protocol::{
                wl_data_device::{self, WlDataDevice},
                wl_data_device_manager::WlDataDeviceManager,
                wl_data_source::WlDataSource,
            },
        },
    },
    utils::IsAlive,
    wayland::{
        seat::WaylandFocus,
        selection::{
            SelectionSource, SelectionTarget,
            data_device::{
                DataDeviceState, DataDeviceUserData, DataSourceUserData, SelectionRequestError,
                clear_data_device_selection, current_data_device_selection_userdata,
                request_data_device_client_selection, set_data_device_selection,
            },
            ext_data_control::{
                DataControlHandler as ExtDataControlHandler,
                DataControlState as ExtDataControlState, ExtDataControlDeviceUserData,
                ExtDataControlManagerGlobalData, ExtDataControlManagerUserData,
                ExtDataControlSourceUserData,
            },
            primary_selection::{
                PrimaryDeviceManagerGlobalData, PrimaryDeviceUserData, PrimarySelectionState,
                PrimarySourceUserData, clear_primary_selection, current_primary_selection_userdata,
            },
            wlr_data_control::{
                DataControlDeviceUserData, DataControlHandler as WlrDataControlHandler,
                DataControlManagerGlobalData, DataControlManagerUserData,
                DataControlSourceUserData, DataControlState as WlrDataControlState,
            },
        },
    },
};
use tracing::{debug, warn};

use crate::state::{ClientState, KylverState, SelectionOrigin};

mod bounded_io;
mod payloads;
mod persistence;
mod selection;

pub use bounded_io::{ClipboardWriteOutcome, write_fd_nonblocking_bounded};
pub(crate) use payloads::zero_bytes;
pub use payloads::{ZeroingBytes, offers_sensitive_mime, prioritize_clipboard_mimes};
use payloads::{enforce_snapshot_bounds, publication_size, zero_payload_vec};
pub use persistence::ClipboardPersistenceStore;
use persistence::transfers::SnapshotWorkerJob;
pub(crate) use selection::ClipboardOwnerLiveness;
use selection::{SelectionDispatch, TrackedSelectionSource};

/// Freedesktop / KDE password-manager hint MIME type that strictly suppresses compositor
/// clipboard snapshotting, caching, and disconnect persistence.
pub const PASSWORD_MANAGER_HINT_MIME: &str = "x-kde-passwordManagerHint";

/// Maximum total byte budget across all MIME variants retained in [`ClipboardPersistenceStore`]
/// (`16 MiB`).
pub const MAX_PERSISTED_CLIPBOARD_BYTES: usize = 16 * 1024 * 1024;

/// Maximum byte budget for any single snapshotted or published MIME variant (`8 MiB`).
pub const MAX_PERSISTED_MIME_BYTES: usize = 8 * 1024 * 1024;

/// Maximum number of MIME variants snapshotted or published per clipboard selection (`8`).
pub const MAX_PERSISTED_MIMES: usize = 8;

/// Maximum duration allowed for an eager clipboard snapshot job before timing out stalled
/// clipboard owners (`250 ms`).
pub const CLIPBOARD_SNAPSHOT_TIMEOUT: Duration = Duration::from_millis(250);

/// Maximum duration allowed for a non-blocking paste writer thread to drain into a consumer pipe
/// before timing out (`1000 ms`).
pub const CLIPBOARD_WRITE_TIMEOUT: Duration = Duration::from_millis(1000);

impl ExtDataControlHandler for KylverState {
    fn data_control_state(&self) -> &ExtDataControlState {
        &self.ext_data_control_state
    }
}

impl WlrDataControlHandler for KylverState {
    fn data_control_state(&self) -> &WlrDataControlState {
        &self.wlr_data_control_state
    }
}

// Delegate `wl_data_device_manager` directly to Smithay's `DataDeviceState`, while wrapping
// `WlDataSource` and `WlDataDevice` below so every `set_selection` records exact owning client
// and `WlDataSource` liveness (fixing Smithay 0.7.0 leaving dead clipboard offers on source
// destroy or client exit) and exact `(ClientId, ObjectId)` ownership for stash freeze exemption.
delegate_global_dispatch!(KylverState: [
    WlDataDeviceManager: ()
] => DataDeviceState);
delegate_dispatch!(KylverState: [
    WlDataDeviceManager: ()
] => DataDeviceState);

impl Dispatch<WlDataSource, DataSourceUserData> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &WlDataSource,
        request: smithay::reexports::wayland_server::protocol::wl_data_source::Request,
        data: &DataSourceUserData,
        dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let is_destroy = matches!(
            request,
            smithay::reexports::wayland_server::protocol::wl_data_source::Request::Destroy
        );
        <DataDeviceState as Dispatch<WlDataSource, DataSourceUserData, Self>>::request(
            state, client, resource, request, data, dh, data_init,
        );
        if is_destroy {
            state.clear_selection_owner_for_source(&resource.id());
        }
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        resource: &WlDataSource,
        data: &DataSourceUserData,
    ) {
        <DataDeviceState as Dispatch<WlDataSource, DataSourceUserData, Self>>::destroyed(
            state, client, resource, data,
        );
        state.clear_selection_owner_for_source(&resource.id());
    }
}

impl Dispatch<WlDataDevice, DataDeviceUserData> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &WlDataDevice,
        request: wl_data_device::Request,
        data: &DataDeviceUserData,
        dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let pending = if let wl_data_device::Request::SetSelection { source, .. } = &request {
            SelectionDispatch { state, client, dh }.record(
                SelectionTarget::Clipboard,
                source.as_ref(),
                TrackedSelectionSource::DataDevice,
            );
            true
        } else {
            false
        };
        <DataDeviceState as Dispatch<WlDataDevice, DataDeviceUserData, Self>>::request(
            state, client, resource, request, data, dh, data_init,
        );

        if pending {
            state.clear_pending_owner(SelectionTarget::Clipboard);
        }
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        resource: &WlDataDevice,
        data: &DataDeviceUserData,
    ) {
        <DataDeviceState as Dispatch<WlDataDevice, DataDeviceUserData, Self>>::destroyed(
            state,
            client.clone(),
            resource,
            data,
        );
        state.clear_selection_owners_for_disconnected_client(&client);
    }
}

// Delegate `zwp_primary_selection_device_manager_v1` directly to Smithay's
// `PrimarySelectionState`, while wrapping `ZwpPrimarySelectionSourceV1` and
// `ZwpPrimarySelectionDeviceV1` below so every `set_selection` records exact owning client,
// primary source liveness, and `(ClientId, ObjectId)` ownership for stash freeze exemption.
delegate_global_dispatch!(KylverState: [
    ZwpPrimarySelectionDeviceManagerV1: PrimaryDeviceManagerGlobalData
] => PrimarySelectionState);
delegate_dispatch!(KylverState: [
    ZwpPrimarySelectionDeviceManagerV1: ()
] => PrimarySelectionState);

impl Dispatch<ZwpPrimarySelectionSourceV1, PrimarySourceUserData> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwpPrimarySelectionSourceV1,
        request: smithay::reexports::wayland_protocols::wp::primary_selection::zv1::server::zwp_primary_selection_source_v1::Request,
        data: &PrimarySourceUserData,
        dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let is_destroy = matches!(
            request,
            smithay::reexports::wayland_protocols::wp::primary_selection::zv1::server::zwp_primary_selection_source_v1::Request::Destroy
        );
        <PrimarySelectionState as Dispatch<
            ZwpPrimarySelectionSourceV1,
            PrimarySourceUserData,
            Self,
        >>::request(state, client, resource, request, data, dh, data_init);
        if is_destroy {
            state.clear_selection_owner_for_source(&resource.id());
        }
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        resource: &ZwpPrimarySelectionSourceV1,
        data: &PrimarySourceUserData,
    ) {
        <PrimarySelectionState as Dispatch<
            ZwpPrimarySelectionSourceV1,
            PrimarySourceUserData,
            Self,
        >>::destroyed(state, client, resource, data);
        state.clear_selection_owner_for_source(&resource.id());
    }
}

impl Dispatch<ZwpPrimarySelectionDeviceV1, PrimaryDeviceUserData> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwpPrimarySelectionDeviceV1,
        request: zwp_primary_selection_device_v1::Request,
        data: &PrimaryDeviceUserData,
        dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let pending =
            if let zwp_primary_selection_device_v1::Request::SetSelection { source, .. } = &request
            {
                SelectionDispatch { state, client, dh }.record(
                    SelectionTarget::Primary,
                    source.as_ref(),
                    TrackedSelectionSource::Primary,
                );
                true
            } else {
                false
            };
        <PrimarySelectionState as Dispatch<
            ZwpPrimarySelectionDeviceV1,
            PrimaryDeviceUserData,
            Self,
        >>::request(state, client, resource, request, data, dh, data_init);

        if pending {
            state.clear_pending_owner(SelectionTarget::Primary);
        }
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        resource: &ZwpPrimarySelectionDeviceV1,
        data: &PrimaryDeviceUserData,
    ) {
        <PrimarySelectionState as Dispatch<
            ZwpPrimarySelectionDeviceV1,
            PrimaryDeviceUserData,
            Self,
        >>::destroyed(state, client.clone(), resource, data);
        state.clear_selection_owners_for_disconnected_client(&client);
    }
}

// Delegate `ext-data-control-v1` manager and source directly to Smithay's `ExtDataControlState`,
// while wrapping `ExtDataControlDeviceV1` below to enforce lock-screen isolation BEFORE Smithay
// emits any `data_offer`/`selection` events and to capture exact owning client & source liveness.
delegate_global_dispatch!(KylverState: [
    ExtDataControlManagerV1: ExtDataControlManagerGlobalData
] => ExtDataControlState);
delegate_dispatch!(KylverState: [
    ExtDataControlManagerV1: ExtDataControlManagerUserData
] => ExtDataControlState);
delegate_dispatch!(KylverState: [
    ExtDataControlSourceV1: ExtDataControlSourceUserData
] => ExtDataControlState);

impl Dispatch<ExtDataControlDeviceV1, ExtDataControlDeviceUserData> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ExtDataControlDeviceV1,
        request: ext_data_control_device_v1::Request,
        data: &ExtDataControlDeviceUserData,
        dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if state.core.is_locked() {
            match request {
                ext_data_control_device_v1::Request::SetSelection { source } => {
                    if let Some(src) = source {
                        src.cancelled();
                    }
                    debug!(
                        client_id = ?client.id(),
                        "blocked ext_data_control_device_v1.set_selection while session is locked"
                    );
                    return;
                }
                ext_data_control_device_v1::Request::SetPrimarySelection { source } => {
                    if let Some(src) = source {
                        src.cancelled();
                    }
                    debug!(
                        client_id = ?client.id(),
                        "blocked ext_data_control_device_v1.set_primary_selection while session is locked"
                    );
                    return;
                }
                ext_data_control_device_v1::Request::Destroy => {}
                _ => {}
            }
        }

        let pending = match &request {
            ext_data_control_device_v1::Request::SetSelection { source } => {
                Some((SelectionTarget::Clipboard, source))
            }
            ext_data_control_device_v1::Request::SetPrimarySelection { source } => {
                Some((SelectionTarget::Primary, source))
            }
            _ => None,
        }
        .map(|(target, source)| {
            SelectionDispatch { state, client, dh }.record(
                target,
                source.as_ref(),
                TrackedSelectionSource::Ext,
            );
            target
        });
        <ExtDataControlState as Dispatch<
            ExtDataControlDeviceV1,
            ExtDataControlDeviceUserData,
            Self,
        >>::request(state, client, resource, request, data, dh, data_init);

        if let Some(target) = pending {
            state.clear_pending_owner(target);
        }
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        resource: &ExtDataControlDeviceV1,
        data: &ExtDataControlDeviceUserData,
    ) {
        <ExtDataControlState as Dispatch<
            ExtDataControlDeviceV1,
            ExtDataControlDeviceUserData,
            Self,
        >>::destroyed(state, client.clone(), resource, data);
        state.clear_selection_owners_for_disconnected_client(&client);
    }
}

// Delegate `zwlr_data_control_v1` manager and source directly to Smithay's `WlrDataControlState`,
// while wrapping `ZwlrDataControlDeviceV1` below for lock-screen isolation and exact owner & source
// liveness tracking.
delegate_global_dispatch!(KylverState: [
    ZwlrDataControlManagerV1: DataControlManagerGlobalData
] => WlrDataControlState);
delegate_dispatch!(KylverState: [
    ZwlrDataControlManagerV1: DataControlManagerUserData
] => WlrDataControlState);
delegate_dispatch!(KylverState: [
    ZwlrDataControlSourceV1: DataControlSourceUserData
] => WlrDataControlState);

impl Dispatch<ZwlrDataControlDeviceV1, DataControlDeviceUserData> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwlrDataControlDeviceV1,
        request: zwlr_data_control_device_v1::Request,
        data: &DataControlDeviceUserData,
        dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if state.core.is_locked() {
            match request {
                zwlr_data_control_device_v1::Request::SetSelection { source } => {
                    if let Some(src) = source {
                        src.cancelled();
                    }
                    debug!(
                        client_id = ?client.id(),
                        "blocked zwlr_data_control_device_v1.set_selection while session is locked"
                    );
                    return;
                }
                zwlr_data_control_device_v1::Request::SetPrimarySelection { source } => {
                    if let Some(src) = source {
                        src.cancelled();
                    }
                    debug!(
                        client_id = ?client.id(),
                        "blocked zwlr_data_control_device_v1.set_primary_selection while session is locked"
                    );
                    return;
                }
                zwlr_data_control_device_v1::Request::Destroy => {}
                _ => {}
            }
        }

        let pending = match &request {
            zwlr_data_control_device_v1::Request::SetSelection { source } => {
                Some((SelectionTarget::Clipboard, source))
            }
            zwlr_data_control_device_v1::Request::SetPrimarySelection { source } => {
                Some((SelectionTarget::Primary, source))
            }
            _ => None,
        }
        .map(|(target, source)| {
            SelectionDispatch { state, client, dh }.record(
                target,
                source.as_ref(),
                TrackedSelectionSource::Wlr,
            );
            target
        });
        <WlrDataControlState as Dispatch<
            ZwlrDataControlDeviceV1,
            DataControlDeviceUserData,
            Self,
        >>::request(state, client, resource, request, data, dh, data_init);

        if let Some(target) = pending {
            state.clear_pending_owner(target);
        }
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        resource: &ZwlrDataControlDeviceV1,
        data: &DataControlDeviceUserData,
    ) {
        <WlrDataControlState as Dispatch<
            ZwlrDataControlDeviceV1,
            DataControlDeviceUserData,
            Self,
        >>::destroyed(state, client.clone(), resource, data);
        state.clear_selection_owners_for_disconnected_client(&client);
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        os::{
            fd::{AsFd, AsRawFd},
            unix::net::UnixStream,
        },
        sync::{Arc, Mutex},
        time::Instant,
    };

    use kylver_core::{Action, Size};
    use kylver_tokens::{SemanticTokens, ThemeStore};
    use smithay::{
        reexports::{
            rustix::pipe::{PipeFlags, pipe_with},
            wayland_protocols_wlr::data_control::v1::server::{
                zwlr_data_control_device_v1::ZwlrDataControlDeviceV1 as ServerWlrDevice,
                zwlr_data_control_manager_v1::ZwlrDataControlManagerV1 as ServerWlrManager,
                zwlr_data_control_source_v1::ZwlrDataControlSourceV1 as ServerWlrSource,
            },
            wayland_server::{
                Display, Resource,
                backend::{ClientData, ClientId},
            },
        },
        wayland::security_context::SecurityContext,
    };
    use wayland_client::{
        Connection, Dispatch, EventQueue, Proxy, QueueHandle,
        backend::{
            Backend, ObjectData, ObjectId as ClientObjectId,
            protocol::{Argument, Message},
        },
        protocol::{
            wl_registry::{self, WlRegistry},
            wl_seat::WlSeat,
        },
    };
    use wayland_protocols::ext::data_control::v1::client::{
        ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
        ext_data_control_manager_v1::ExtDataControlManagerV1,
        ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
        ext_data_control_source_v1::{self, ExtDataControlSourceV1},
    };

    use super::*;
    use crate::state::ClientState;

    mod cache;
    mod ext;
    mod wlr;

    fn new_test_compositor() -> (Display<KylverState>, KylverState) {
        let display: Display<KylverState> = Display::new().expect("create Display");
        let state = KylverState::new_with_theme_store(
            display.handle(),
            "wayland-test-data-control".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
            ThemeStore::new(SemanticTokens::default()),
        )
        .expect("create KylverState");
        (display, state)
    }

    fn pump_server(display: &mut Display<KylverState>, state: &mut KylverState) {
        display.dispatch_clients(state).expect("dispatch_clients");
        let _ = state.poll_clipboard_persistence();
        display.flush_clients().expect("flush_clients");
    }

    // Client-side Dispatch callbacks use the fixed wayland-client signatures.
    #[derive(Default)]
    struct ExtClientState {
        globals: Vec<String>,
        seat: Option<WlSeat>,
        manager: Option<ExtDataControlManagerV1>,
        device: Option<ExtDataControlDeviceV1>,
        offers: Vec<(ExtDataControlOfferV1, Vec<String>)>,
        data_offer_events: usize,
        current_selection: Option<ExtDataControlOfferV1>,
        selection_events: usize,
        cleared_events: usize,
        current_primary_selection: Option<ExtDataControlOfferV1>,
        primary_selection_events: usize,
        primary_cleared_events: usize,
        source_payloads: HashMap<String, Vec<u8>>,
        send_requests: usize,
        defer_send_fds: bool,
        deferred_sends: Vec<(String, OwnedFd)>,
        cancelled_sources: usize,
    }

    fn bind_seat<D: Dispatch<WlSeat, ()> + 'static>(
        registry: &WlRegistry,
        name: u32,
        version: u32,
        qh: &QueueHandle<D>,
    ) -> WlSeat {
        registry.bind(name, version.min(7), qh, ())
    }

    impl Dispatch<WlRegistry, ()> for ExtClientState {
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
            {
                state.globals.push(interface.clone());
                match interface.as_str() {
                    "wl_seat" => {
                        state.seat = Some(bind_seat(registry, name, version, qh));
                    }
                    "ext_data_control_manager_v1" => {
                        state.manager = Some(registry.bind::<ExtDataControlManagerV1, _, _>(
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
    }

    wayland_client::delegate_noop!(ExtClientState: ignore WlSeat);
    wayland_client::delegate_noop!(ExtClientState: ignore ExtDataControlManagerV1);

    impl Dispatch<ExtDataControlDeviceV1, ()> for ExtClientState {
        fn event(
            state: &mut Self,
            _: &ExtDataControlDeviceV1,
            event: ext_data_control_device_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                ext_data_control_device_v1::Event::DataOffer { id } => {
                    state.data_offer_events += 1;
                    state.offers.push((id, Vec::new()));
                }
                ext_data_control_device_v1::Event::Selection { id } => {
                    state.selection_events += 1;
                    if id.is_none() {
                        state.cleared_events += 1;
                    }
                    state.current_selection = id;
                }
                ext_data_control_device_v1::Event::PrimarySelection { id } => {
                    state.primary_selection_events += 1;
                    if id.is_none() {
                        state.primary_cleared_events += 1;
                    }
                    state.current_primary_selection = id;
                }
                _ => {}
            }
        }

        wayland_client::event_created_child!(ExtClientState, ExtDataControlDeviceV1, [
            ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
        ]);
    }

    impl Dispatch<ExtDataControlOfferV1, ()> for ExtClientState {
        fn event(
            state: &mut Self,
            offer: &ExtDataControlOfferV1,
            event: ext_data_control_offer_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let ext_data_control_offer_v1::Event::Offer { mime_type } = event
                && let Some((_, mimes)) = state.offers.iter_mut().find(|(o, _)| o == offer)
            {
                mimes.push(mime_type);
            }
        }
    }

    impl Dispatch<ExtDataControlSourceV1, ()> for ExtClientState {
        fn event(
            state: &mut Self,
            _: &ExtDataControlSourceV1,
            event: ext_data_control_source_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                ext_data_control_source_v1::Event::Send { mime_type, fd } => {
                    state.send_requests += 1;
                    if state.defer_send_fds {
                        state.deferred_sends.push((mime_type, fd));
                    } else if let Some(payload) = state.source_payloads.get(&mime_type) {
                        let mut file = std::fs::File::from(fd);
                        let _ = file.write_all(payload);
                    }
                }
                ext_data_control_source_v1::Event::Cancelled => {
                    state.cancelled_sources += 1;
                }
                _ => {}
            }
        }
    }

    #[derive(Default)]
    struct WlrWireClient {
        seat: Option<WlSeat>,
        wlr_mgr_global: Option<(u32, u32)>,
    }

    impl Dispatch<WlRegistry, ()> for WlrWireClient {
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
            {
                match interface.as_str() {
                    "wl_seat" => {
                        state.seat = Some(bind_seat(registry, name, version, qh));
                    }
                    "zwlr_data_control_manager_v1" => {
                        state.wlr_mgr_global = Some((name, version.min(2)));
                    }
                    _ => {}
                }
            }
        }
    }

    wayland_client::delegate_noop!(WlrWireClient: ignore WlSeat);
}
