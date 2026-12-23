// SPDX-License-Identifier: MIT

//! Headless end-to-end Wayland integration tests against the real Smithay compositor.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{Read, Write},
    os::fd::AsFd,
    os::unix::net::UnixStream,
    path::Path,
    time::{Duration, Instant},
};

use kylver_compositor::{
    BackendKind, CompositorConfig, HeadlessHandle, HeadlessWindowPose, spawn_headless,
};
use kylver_core::{DEFAULT_OVERVIEW_LABEL_GAP, KeyChord, OutputId, Size, WindowId};
use kylver_protocol::ipc::OutputSummary;
use kylver_ssd::{DEFAULT_LABEL_HEIGHT, SsdEngine};
use kylver_tokens::SemanticTokens;
use rustix::fs::MemfdFlags;
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    backend::ObjectId,
    protocol::{
        wl_buffer, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
        wl_data_source, wl_keyboard, wl_output, wl_pointer, wl_region, wl_registry, wl_seat,
        wl_shm, wl_shm_pool, wl_subcompositor, wl_subsurface, wl_surface,
    },
};
use wayland_protocols::{
    wp::{
        fractional_scale::v1::client::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1},
        pointer_constraints::zv1::client::{
            zwp_confined_pointer_v1, zwp_locked_pointer_v1, zwp_pointer_constraints_v1,
        },
        primary_selection::zv1::client::{
            zwp_primary_selection_device_manager_v1, zwp_primary_selection_device_v1,
            zwp_primary_selection_offer_v1, zwp_primary_selection_source_v1,
        },
        viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
    },
    xdg::{
        decoration::zv1::client::{zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1},
        dialog::v1::client::{xdg_dialog_v1::XdgDialogV1, xdg_wm_dialog_v1::XdgWmDialogV1},
        foreign::zv2::client::{
            zxdg_exported_v2::{self, ZxdgExportedV2},
            zxdg_exporter_v2::ZxdgExporterV2,
            zxdg_imported_v2::ZxdgImportedV2,
            zxdg_importer_v2::ZxdgImporterV2,
        },
        shell::client::{xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base},
    },
};

// Wayland fixes the signature of Dispatch::event. Forward only the arguments each
// handler uses; none of these clients need the connection itself.
macro_rules! dispatch {
    ($client:ty, $proxy:ty, $data:ty => $handler:ident $(($($extra:ident),+))? $(; $child:item)?) => {
        impl Dispatch<$proxy, $data> for $client {
            fn event(
                state: &mut Self,
                _proxy: &$proxy,
                event: <$proxy as Proxy>::Event,
                _data: &$data,
                _: &Connection,
                _queue: &QueueHandle<Self>,
            ) {
                $handler(state, event $($(, dispatch!(@arg $extra _proxy _data _queue))+)?);
            }
            $($child)?
        }
    };
    (@arg proxy $p:ident $d:ident $q:ident) => { $p };
    (@arg tag $p:ident $d:ident $q:ident) => { *$d };
    (@arg queue $p:ident $d:ident $q:ident) => { $q };
}

fn pong<C>(_: &mut C, event: xdg_wm_base::Event, wm_base: &xdg_wm_base::XdgWmBase) {
    if let xdg_wm_base::Event::Ping { serial } = event {
        wm_base.pong(serial);
    }
}

#[path = "headless_wayland/activation.rs"]
mod activation;
#[path = "headless_wayland/client.rs"]
mod client;
#[path = "headless_wayland/cursor_scale.rs"]
mod cursor_scale;
#[path = "headless_wayland/drag_and_drop.rs"]
mod drag_and_drop;
#[path = "headless_wayland/fractional_scale.rs"]
mod fractional_scale;
#[path = "headless_wayland/harness.rs"]
mod harness;
#[path = "headless_wayland/keyboard.rs"]
mod keyboard;
#[path = "headless_wayland/outputs.rs"]
mod outputs;
#[path = "headless_wayland/overview.rs"]
mod overview;
#[path = "headless_wayland/pointer_constraints.rs"]
mod pointer_constraints;
#[path = "headless_wayland/pointer_focus.rs"]
mod pointer_focus;
#[path = "headless_wayland/protocols.rs"]
mod protocols;
#[path = "headless_wayland/relocate.rs"]
mod relocate;
#[path = "headless_wayland/scene.rs"]
mod scene;
#[path = "headless_wayland/scroll_layout.rs"]
mod scroll_layout;
#[path = "headless_wayland/security_context.rs"]
mod security_context;
#[path = "headless_wayland/selection.rs"]
mod selection;
#[path = "headless_wayland/targeted_pointer.rs"]
mod targeted_pointer;
#[path = "headless_wayland/tiling.rs"]
mod tiling;

use harness::{ManagedTestWindow, Session, TestHarness, visual_rect_of};

#[derive(Debug, Default, Clone)]
struct WindowEvents {
    last_size: Option<(i32, i32)>,
    size_changes: usize,
    activated: bool,
    fullscreen: bool,
    closed: bool,
    decoration_mode: Option<zxdg_toplevel_decoration_v1::Mode>,
    configured_count: usize,
}

#[derive(Debug, Default, Clone)]
struct PopupEvents {
    last_geometry: Option<(i32, i32, i32, i32)>,
    repositioned_tokens: Vec<u32>,
    dismissed: bool,
}

#[derive(Default)]
struct TestClient {
    globals: HashSet<String>,
    compositor: Option<wl_compositor::WlCompositor>,
    subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    shm: Option<wl_shm::WlShm>,
    viewporter: Option<WpViewporter>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    dialog_manager: Option<XdgWmDialogV1>,
    exporter: Option<ZxdgExporterV2>,
    importer: Option<ZxdgImporterV2>,
    exported_handle: Option<String>,
    decoration_manager: Option<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1>,
    seat: Option<wl_seat::WlSeat>,
    data_device_manager: Option<wl_data_device_manager::WlDataDeviceManager>,
    pointer_constraints: Option<zwp_pointer_constraints_v1::ZwpPointerConstraintsV1>,
    pointer: Option<wl_pointer::WlPointer>,
    pointer_buttons: Vec<(u32, wl_pointer::ButtonState)>,
    pointer_press_local: Option<(f64, f64)>,
    pointer_steps: Vec<(wl_pointer::Axis, i32)>,
    pointer_axis_events: Vec<(wl_pointer::Axis, f64)>,
    last_pointer_enter_serial: Option<u32>,
    lock: ConstraintEvents,
    confinement: ConstraintEvents,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    keyboard_entered: bool,
    last_keyboard_enter_serial: Option<u32>,
    keyboard_enter_keys: Vec<Vec<u32>>,
    keyboard_events: Vec<(u32, wl_keyboard::KeyState)>,
    keyboard_modifiers: Vec<(u32, u32, u32, u32)>,
    data_device: Option<wl_data_device::WlDataDevice>,
    clipboard_selection_events: Vec<bool>,
    clipboard_selection_offer: Option<wl_data_offer::WlDataOffer>,
    primary_selection_manager:
        Option<zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1>,
    primary_selection_device: Option<zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1>,
    primary_selection_events: Vec<bool>,
    primary_selection_offer: Option<zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1>,
    primary_selection_mimes: Vec<String>,
    last_button_press_serial: Option<u32>,
    pointer_motion_count: usize,
    pointer_entered_surface: Option<ObjectId>,
    pointer_enter_count: usize,
    pointer_leave_count: usize,
    last_pointer_local: Option<(f64, f64)>,
    dnd_offers: Vec<String>,
    active_offer: Option<wl_data_offer::WlDataOffer>,
    dnd_entered: bool,
    dnd_motion_count: usize,
    dnd_dropped: bool,
    dnd_payload_to_send: Option<String>,
    dnd_drop_performed: bool,
    dnd_finished: bool,
    dnd_cancelled: bool,
    windows: HashMap<u32, WindowEvents>,
    popups: HashMap<u32, PopupEvents>,
    pending_serials: HashMap<u32, u32>,
}

#[derive(Default)]
struct ConstraintEvents {
    active: bool,
    releases: usize,
}

impl ConstraintEvents {
    fn release(&mut self) {
        self.active = false;
        self.releases += 1;
    }
}
