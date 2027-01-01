// SPDX-License-Identifier: MIT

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

pub const PASSWORD_MANAGER_HINT_MIME: &str = "x-kde-passwordManagerHint";

pub const MAX_PERSISTED_CLIPBOARD_BYTES: usize = 16 * 1024 * 1024;

pub const MAX_PERSISTED_MIME_BYTES: usize = 8 * 1024 * 1024;

pub const MAX_PERSISTED_MIMES: usize = 8;

pub const CLIPBOARD_SNAPSHOT_TIMEOUT: Duration = Duration::from_millis(250);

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
            state.on_toplevel_drag_source_destroyed(&resource.id(), false);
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
        state.on_toplevel_drag_source_destroyed(&resource.id(), true);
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
        match &request {
            wl_data_device::Request::SetSelection {
                source: Some(src), ..
            } => {
                let src_id = src.id();
                if state.toplevel_drag.is_source_registered_for_drag(&src_id) {
                    if let Some(manager) = state.toplevel_drag.drag_source_manager(&src_id) {
                        manager.post_error(
                            smithay::reexports::wayland_protocols::xdg::toplevel_drag::v1::server::xdg_toplevel_drag_manager_v1::Error::InvalidSource,
                            "wl_data_source already used for toplevel drag",
                        );
                    }
                    return;
                }
                state.toplevel_drag.mark_source_used_for_selection(src_id);
            }
            wl_data_device::Request::StartDrag { source, serial, .. } => {
                if !state.dnd_active && state.toplevel_drag.has_pending_finalize() {
                    state.flush_pending_toplevel_drag_finalize();
                }
                if state.dnd_active
                    || state.toplevel_drag.has_active_drag()
                    || !crate::toplevel_drag::ToplevelDragState::can_start_drag(
                        state.input_owner(),
                        state.core.is_overview_active(),
                    )
                {
                    if let Some(src) = source.as_ref() {
                        src.cancelled();
                    }
                    return;
                }
                let dnd_serial = smithay::utils::Serial::from(*serial);
                let input = if state.pointer.has_grab(dnd_serial) {
                    crate::toplevel_drag::DragInput::Pointer
                } else if let Some(slot) = state.touch_slot_for_grab_serial(dnd_serial) {
                    crate::toplevel_drag::DragInput::Touch(slot)
                } else {
                    crate::toplevel_drag::DragInput::None
                };
                state.toplevel_drag.set_pending_input(input);
            }
            _ => {}
        }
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
        let _ = state.toplevel_drag.take_pending_input();
        if state.toplevel_drag.has_pending_finalize() {
            state.flush_pending_toplevel_drag_finalize();
        }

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

trait ControlRequest {
    type Source: Resource;

    const DEVICE: &'static str;
    const CANCEL: fn(&Self::Source);
    const TRACK: fn(Self::Source) -> TrackedSelectionSource;

    fn selection(&self) -> Option<(SelectionTarget, Option<&Self::Source>)>;
}

impl ControlRequest for ext_data_control_device_v1::Request {
    type Source = ExtDataControlSourceV1;

    const DEVICE: &'static str = "ext_data_control_device_v1";
    const CANCEL: fn(&Self::Source) = ExtDataControlSourceV1::cancelled;
    const TRACK: fn(Self::Source) -> TrackedSelectionSource = TrackedSelectionSource::Ext;

    fn selection(&self) -> Option<(SelectionTarget, Option<&Self::Source>)> {
        match self {
            Self::SetSelection { source } => Some((SelectionTarget::Clipboard, source.as_ref())),
            Self::SetPrimarySelection { source } => {
                Some((SelectionTarget::Primary, source.as_ref()))
            }
            _ => None,
        }
    }
}

impl SelectionDispatch<'_> {
    fn dispatch_control<R: ControlRequest>(
        mut self,
        request: R,
        delegate: impl FnOnce(&mut KylverState, R),
    ) {
        let locked = self.state.core.is_locked();
        let Some((target, source)) = request.selection() else {
            return delegate(self.state, request);
        };
        if locked {
            if let Some(source) = source {
                (R::CANCEL)(source);
            }
            drop(request);
            let method = match target {
                SelectionTarget::Clipboard => "set_selection",
                SelectionTarget::Primary => "set_primary_selection",
            };
            debug!(
                client_id = ?self.client.id(),
                "blocked {}.{} while session is locked", R::DEVICE, method
            );
            return;
        }

        self.record(target, source, R::TRACK);
        delegate(self.state, request);
        self.state.clear_pending_owner(target);
    }
}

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
        SelectionDispatch { state, client, dh }.dispatch_control(request, |state, request| {
            <ExtDataControlState as Dispatch<
                ExtDataControlDeviceV1,
                ExtDataControlDeviceUserData,
                Self,
            >>::request(state, client, resource, request, data, dh, data_init);
        });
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

impl ControlRequest for zwlr_data_control_device_v1::Request {
    type Source = ZwlrDataControlSourceV1;

    const DEVICE: &'static str = "zwlr_data_control_device_v1";
    const CANCEL: fn(&Self::Source) = ZwlrDataControlSourceV1::cancelled;
    const TRACK: fn(Self::Source) -> TrackedSelectionSource = TrackedSelectionSource::Wlr;

    fn selection(&self) -> Option<(SelectionTarget, Option<&Self::Source>)> {
        match self {
            Self::SetSelection { source } => Some((SelectionTarget::Clipboard, source.as_ref())),
            Self::SetPrimarySelection { source } => {
                Some((SelectionTarget::Primary, source.as_ref()))
            }
            _ => None,
        }
    }
}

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
        SelectionDispatch { state, client, dh }.dispatch_control(request, |state, request| {
            <WlrDataControlState as Dispatch<
                ZwlrDataControlDeviceV1,
                DataControlDeviceUserData,
                Self,
            >>::request(state, client, resource, request, data, dh, data_init);
        });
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
