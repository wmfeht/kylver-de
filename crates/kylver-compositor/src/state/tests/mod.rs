use super::*;
use crate::{monitors::TearingPolicy, xwayland::ManagedWindow};
use kylver_core::{
    Action, CloseOverviewMode, GesturePhase, KeyModifiers, OutputInsets, OverviewDirection,
    OverviewItemId, Rect, StashSuspendState,
};
use kylver_luau::{FocusPolicy, WorkspaceLayoutConfig};
use kylver_protocol::ipc::{CaptureAction, CaptureAudioMode, CaptureTarget, OutputSummary};
use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Device, Event, InputBackend,
        InputEvent, KeyState, PointerAxisEvent, ProximityState, TabletToolCapabilities,
        TabletToolEvent, TabletToolProximityEvent, TabletToolTipEvent, TabletToolTipState,
        TouchEvent,
    },
    input::{SeatHandler, keyboard::XkbConfig, pointer::MotionEvent},
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{Display, backend::ClientData, protocol::wl_output},
    },
    utils::{SERIAL_COUNTER, Transform},
    wayland::{
        security_context::SecurityContext,
        xdg_activation::{XdgActivationToken, XdgActivationTokenData},
    },
};
use std::{os::unix::net::UnixStream, sync::Arc, time::Duration};

mod activation;
mod commits_and_frames;
mod gestures;
mod keyboard;
mod layout_and_config;
mod modals_and_bell;
mod outputs;
mod overview;
mod pointer_axis;
mod pointer_constraints;
mod pointer_dnd_and_init;
mod pointer_focus;
mod stash;
mod tablet_delivery;
mod tablet_pressure;
mod touch;
mod wayland_toplevel;

#[derive(Default)]
pub(super) struct DesktopProtoClient {
    compositor: Option<wayland_client::protocol::wl_compositor::WlCompositor>,
    wm_base: Option<wayland_protocols::xdg::shell::client::xdg_wm_base::XdgWmBase>,
    wm_dialog: Option<wayland_protocols::xdg::dialog::v1::client::xdg_wm_dialog_v1::XdgWmDialogV1>,
    system_bell: Option<
        wayland_protocols::xdg::system_bell::v1::client::xdg_system_bell_v1::XdgSystemBellV1,
    >,
    configure_count: usize,
    last_size: (i32, i32),
    last_states: Vec<u32>,
}

impl wayland_client::Dispatch<wayland_client::protocol::wl_registry::WlRegistry, ()>
    for DesktopProtoClient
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
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "xdg_wm_dialog_v1" => {
                    state.wm_dialog = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "xdg_system_bell_v1" => {
                    state.system_bell = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}
impl wayland_client::Dispatch<wayland_client::protocol::wl_compositor::WlCompositor, ()>
    for DesktopProtoClient
{
    fn event(
        _: &mut Self,
        _: &wayland_client::protocol::wl_compositor::WlCompositor,
        _: wayland_client::protocol::wl_compositor::Event,
        (): &(),
        _: &wayland_client::Connection,
        _: &wayland_client::QueueHandle<Self>,
    ) {
    }
}
impl wayland_client::Dispatch<wayland_client::protocol::wl_surface::WlSurface, ()>
    for DesktopProtoClient
{
    fn event(
        _: &mut Self,
        _: &wayland_client::protocol::wl_surface::WlSurface,
        _: wayland_client::protocol::wl_surface::Event,
        (): &(),
        _: &wayland_client::Connection,
        _: &wayland_client::QueueHandle<Self>,
    ) {
    }
}
impl wayland_client::Dispatch<wayland_protocols::xdg::shell::client::xdg_wm_base::XdgWmBase, ()>
    for DesktopProtoClient
{
    fn event(
        _: &mut Self,
        wm_base: &wayland_protocols::xdg::shell::client::xdg_wm_base::XdgWmBase,
        event: wayland_protocols::xdg::shell::client::xdg_wm_base::Event,
        (): &(),
        _: &wayland_client::Connection,
        _: &wayland_client::QueueHandle<Self>,
    ) {
        if let wayland_protocols::xdg::shell::client::xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}
impl wayland_client::Dispatch<wayland_protocols::xdg::shell::client::xdg_surface::XdgSurface, ()>
    for DesktopProtoClient
{
    fn event(
        state: &mut Self,
        xdg_surf: &wayland_protocols::xdg::shell::client::xdg_surface::XdgSurface,
        event: wayland_protocols::xdg::shell::client::xdg_surface::Event,
        (): &(),
        _: &wayland_client::Connection,
        _: &wayland_client::QueueHandle<Self>,
    ) {
        if let wayland_protocols::xdg::shell::client::xdg_surface::Event::Configure { serial } =
            event
        {
            xdg_surf.ack_configure(serial);
            state.configure_count += 1;
        }
    }
}
impl wayland_client::Dispatch<wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel, ()>
    for DesktopProtoClient
{
    fn event(
        state: &mut Self,
        _: &wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel,
        event: wayland_protocols::xdg::shell::client::xdg_toplevel::Event,
        (): &(),
        _: &wayland_client::Connection,
        _: &wayland_client::QueueHandle<Self>,
    ) {
        if let wayland_protocols::xdg::shell::client::xdg_toplevel::Event::Configure {
            width,
            height,
            states,
        } = event
        {
            state.last_size = (width, height);
            state.last_states = states
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(u32::from_ne_bytes)
                .collect();
        }
    }
}
impl
    wayland_client::Dispatch<
        wayland_protocols::xdg::dialog::v1::client::xdg_wm_dialog_v1::XdgWmDialogV1,
        (),
    > for DesktopProtoClient
{
    fn event(
        _: &mut Self,
        _: &wayland_protocols::xdg::dialog::v1::client::xdg_wm_dialog_v1::XdgWmDialogV1,
        _: wayland_protocols::xdg::dialog::v1::client::xdg_wm_dialog_v1::Event,
        (): &(),
        _: &wayland_client::Connection,
        _: &wayland_client::QueueHandle<Self>,
    ) {
    }
}
impl
    wayland_client::Dispatch<
        wayland_protocols::xdg::dialog::v1::client::xdg_dialog_v1::XdgDialogV1,
        (),
    > for DesktopProtoClient
{
    fn event(
        _: &mut Self,
        _: &wayland_protocols::xdg::dialog::v1::client::xdg_dialog_v1::XdgDialogV1,
        _: wayland_protocols::xdg::dialog::v1::client::xdg_dialog_v1::Event,
        (): &(),
        _: &wayland_client::Connection,
        _: &wayland_client::QueueHandle<Self>,
    ) {
    }
}
impl
    wayland_client::Dispatch<
        wayland_protocols::xdg::system_bell::v1::client::xdg_system_bell_v1::XdgSystemBellV1,
        (),
    > for DesktopProtoClient
{
    fn event(
        _: &mut Self,
        _: &wayland_protocols::xdg::system_bell::v1::client::xdg_system_bell_v1::XdgSystemBellV1,
        _: wayland_protocols::xdg::system_bell::v1::client::xdg_system_bell_v1::Event,
        (): &(),
        _: &wayland_client::Connection,
        _: &wayland_client::QueueHandle<Self>,
    ) {
    }
}

pub(super) fn pump_desktop_proto(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &wayland_client::Connection,
    queue: &mut wayland_client::EventQueue<DesktopProtoClient>,
    client: &mut DesktopProtoClient,
) {
    for _ in 0..5 {
        let _ = conn.flush();
        display.dispatch_clients(state).expect("dispatch server");
        display.flush_clients().expect("flush server");
        if let Some(guard) = queue.prepare_read() {
            let _ = guard.read();
        }
        queue.dispatch_pending(client).expect("dispatch client");
    }
}
