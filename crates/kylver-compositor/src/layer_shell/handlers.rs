// SPDX-License-Identifier: MIT

use std::{collections::VecDeque, time::Instant};

use kylver_core::{LayerMargins, LayerSurfaceId, LogicalRectI32, OutputId, Size};
use smithay::{
    desktop::PopupKind,
    reexports::{
        wayland_protocols_wlr::layer_shell::v1::server::{
            zwlr_layer_shell_v1::{self, ZwlrLayerShellV1},
            zwlr_layer_surface_v1::{self, ZwlrLayerSurfaceV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
            backend::ClientId,
            protocol::{wl_output::WlOutput, wl_surface::WlSurface},
        },
    },
    utils::{Rectangle, Serial},
    wayland::{
        compositor::{self, BufferAssignment, SurfaceAttributes, with_states},
        shell::xdg::{PopupSurface, PositionerState, XdgPopupSurfaceData},
    },
};
use tracing::warn;

use crate::{security_context::can_view_privileged_desktop, state::KylverState};

use super::{
    LAYER_SURFACE_ROLE, LayerSurfaceRecord, LayerSurfaceUserData, PendingLayerState,
    anchor_from_bits, anchor_raw_bits, parse_keyboard_interactivity, parse_layer_level,
};

fn has_attached_buffer(surface: &WlSurface) -> bool {
    with_states(surface, |states| {
        let mut guard = states.cached_state.get::<SurfaceAttributes>();
        let pending = matches!(guard.pending().buffer, Some(BufferAssignment::NewBuffer(_)));
        let current = matches!(guard.current().buffer, Some(BufferAssignment::NewBuffer(_)));
        pending || current
    })
}

fn resolve_target_output(state: &KylverState, output: Option<WlOutput>) -> Option<OutputId> {
    if let Some(wl_output) = output {
        return state
            .outputs
            .output_by_resource(&wl_output)
            .filter(|out| out.is_independent())
            .map(|out| out.id);
    }
    state
        .focused_output()
        .or_else(|| state.primary_output())
        .map(|out| out.id)
}

fn post_invalid_layer(shell: &Weak<ZwlrLayerShellV1>, fallback: &ZwlrLayerSurfaceV1) {
    if let Ok(manager) = shell.upgrade()
        && manager.is_alive()
    {
        manager.post_error(
            zwlr_layer_shell_v1::Error::InvalidLayer,
            "invalid layer value",
        );
        return;
    }
    // Fallback only if the manager was already destroyed by the client.
    fallback.post_error(
        zwlr_layer_shell_v1::Error::InvalidLayer,
        "invalid layer value",
    );
}

fn unconstrain_layer_popup(
    state: &KylverState,
    output_id: OutputId,
    layer_geom: LogicalRectI32,
    popup_surface: &PopupSurface,
    positioner: PositionerState,
) {
    let target = if let Some(out_core) = state.core.output(output_id) {
        let bounds = out_core.logical_rect;
        let parent_x = bounds.x.round() as i32 + layer_geom.x;
        let parent_y = bounds.y.round() as i32 + layer_geom.y;
        Rectangle::new(
            (
                bounds.x.round() as i32 - parent_x,
                bounds.y.round() as i32 - parent_y,
            )
                .into(),
            (
                (bounds.width.round() as i32).max(1),
                (bounds.height.round() as i32).max(1),
            )
                .into(),
        )
    } else {
        let out = state.core.output_size();
        Rectangle::new(
            (-layer_geom.x, -layer_geom.y).into(),
            (out.width.max(1), out.height.max(1)).into(),
        )
    };
    let unconstrained = positioner.get_unconstrained_geometry(target);
    popup_surface.with_pending_state(|popup_state| {
        popup_state.geometry = unconstrained;
        popup_state.positioner = positioner;
    });
}

struct GetLayerSurfaceArgs {
    id: New<ZwlrLayerSurfaceV1>,
    surface: WlSurface,
    output: Option<WlOutput>,
    raw_layer: smithay::reexports::wayland_server::WEnum<zwlr_layer_shell_v1::Layer>,
    namespace: String,
}

fn handle_get_layer_surface(
    state: &mut KylverState,
    client: &Client,
    shell: &ZwlrLayerShellV1,
    args: GetLayerSurfaceArgs,
    data_init: &mut DataInit<'_, KylverState>,
) {
    let GetLayerSurfaceArgs {
        id,
        surface,
        output,
        raw_layer,
        namespace,
    } = args;
    let Some(layer_level) = parse_layer_level(raw_layer) else {
        shell.post_error(
            zwlr_layer_shell_v1::Error::InvalidLayer,
            "invalid layer value",
        );
        let _ = data_init.init(id, LayerSurfaceUserData::Inert);
        return;
    };
    if state.layer_shell.contains_root(&surface.id())
        || compositor::give_role(&surface, LAYER_SURFACE_ROLE).is_err()
    {
        shell.post_error(
            zwlr_layer_shell_v1::Error::Role,
            "surface already has a role or active layer surface",
        );
        let _ = data_init.init(id, LayerSurfaceUserData::Inert);
        return;
    }
    if has_attached_buffer(&surface) {
        shell.post_error(
            zwlr_layer_shell_v1::Error::AlreadyConstructed,
            "surface already has a buffer attached or committed",
        );
        let _ = data_init.init(id, LayerSurfaceUserData::Inert);
        return;
    }
    let Some(output_id) = resolve_target_output(state, output) else {
        let resource = data_init.init(id, LayerSurfaceUserData::Inert);
        resource.closed();
        return;
    };

    let layer_id = state.layer_shell.allocate_id();
    let shell_surface = data_init.init(
        id,
        LayerSurfaceUserData::Active {
            id: layer_id,
            wl_surface: surface.clone(),
            shell: shell.downgrade(),
        },
    );
    let pending = PendingLayerState::new(layer_level);
    let record = LayerSurfaceRecord {
        id: layer_id,
        surface_id: surface.id(),
        client_id: client.id(),
        wl_surface: surface.clone(),
        shell_surface,
        output_id,
        namespace,
        pending,
        current: pending,
        exclusive_edge: None,
        geometry: LogicalRectI32::default(),
        committed_size: None,
        last_configured_size: None,
        pending_configures: VecDeque::new(),
        initial_configure_sent: false,
        acked: false,
        mapped: false,
        mapped_order: 0,
        inert: false,
    };
    state.layer_shell.insert(record);
    state.sync_surface_to_output(&surface, output_id);
}

fn handle_get_popup(
    state: &mut KylverState,
    id: LayerSurfaceId,
    popup: smithay::reexports::wayland_protocols::xdg::shell::server::xdg_popup::XdgPopup,
) {
    let Some((parent_wl, output_id, layer_geom)) = state
        .layer_shell
        .record(id)
        .filter(|r| !r.inert)
        .map(|r| (r.wl_surface.clone(), r.output_id, r.geometry))
    else {
        return;
    };
    let Some(popup_surface) = state.xdg_shell_state.get_popup(&popup) else {
        return;
    };
    let positioner = with_states(popup_surface.wl_surface(), |states| {
        let data = states.data_map.get::<XdgPopupSurfaceData>()?;
        let mut attrs = data.lock().ok()?;
        if attrs.parent.is_some() || attrs.committed {
            return None;
        }
        attrs.parent = Some(parent_wl);
        Some(
            attrs
                .server_pending
                .as_ref()
                .map_or(attrs.current.positioner, |p| p.positioner),
        )
    });
    let Some(positioner) = positioner else {
        state.fail_layer_surface(
            id,
            zwlr_layer_surface_v1::Error::InvalidSurfaceState,
            "xdg_popup already has a parent or has been committed",
        );
        return;
    };
    state.sync_surface_to_output(popup_surface.wl_surface(), output_id);
    unconstrain_layer_popup(state, output_id, layer_geom, &popup_surface, positioner);
    if state
        .popups
        .find_popup(popup_surface.wl_surface())
        .is_none()
        && let Err(err) = state
            .popups
            .track_popup(PopupKind::Xdg(popup_surface.clone()))
    {
        warn!(error = %err, "failed to track layer-surface xdg_popup");
    }
    if !popup_surface.is_initial_configure_sent()
        && let Err(err) = popup_surface.send_configure()
    {
        warn!(error = %err, "failed to configure layer-surface xdg_popup");
    }
    state.bump_structure();
    state.recompute_idle_inhibition(Instant::now());
    state.needs_redraw = true;
}

fn handle_ack_configure(state: &mut KylverState, id: LayerSurfaceId, raw_serial: u32) {
    let serial = Serial::from(raw_serial);
    let acked_ok = state.layer_shell.record_mut(id).is_some_and(|record| {
        let Some(idx) = record
            .pending_configures
            .iter()
            .position(|(pending_serial, _)| *pending_serial == serial)
        else {
            return false;
        };
        record.pending_configures.drain(..=idx);
        record.acked = true;
        true
    });
    if !acked_ok {
        state.fail_layer_surface(
            id,
            zwlr_layer_surface_v1::Error::InvalidSurfaceState,
            "unknown or stale configure serial",
        );
    }
}

fn handle_layer_surface_request(
    state: &mut KylverState,
    id: LayerSurfaceId,
    shell: &Weak<ZwlrLayerShellV1>,
    layer_surface: &ZwlrLayerSurfaceV1,
    request: zwlr_layer_surface_v1::Request,
) {
    use zwlr_layer_surface_v1::Error;
    use zwlr_layer_surface_v1::Request;

    match request {
        Request::SetSize { width, height } => {
            if width > i32::MAX as u32 || height > i32::MAX as u32 {
                state.fail_layer_surface(
                    id,
                    Error::InvalidSize,
                    "layer surface size exceeds i32::MAX",
                );
                return;
            }
            if let Some(record) = state.layer_shell.record_mut(id) {
                record.pending.desired_size = Size::new(width as i32, height as i32);
            }
        }
        Request::SetAnchor { anchor } => {
            let raw = anchor_raw_bits(anchor);
            if raw & !0xF != 0 {
                state.fail_layer_surface(id, Error::InvalidAnchor, "invalid anchor bitmask");
                return;
            }
            if let Some(record) = state.layer_shell.record_mut(id) {
                record.pending.anchor = anchor_from_bits(raw);
            }
        }
        Request::SetExclusiveZone { zone } => {
            if let Some(record) = state.layer_shell.record_mut(id) {
                record.pending.exclusive_zone = zone;
            }
        }
        Request::SetMargin {
            top,
            right,
            bottom,
            left,
        } => {
            if let Some(record) = state.layer_shell.record_mut(id) {
                record.pending.margin = LayerMargins {
                    top,
                    right,
                    bottom,
                    left,
                };
            }
        }
        Request::SetKeyboardInteractivity {
            keyboard_interactivity,
        } => {
            let Some(mode) =
                parse_keyboard_interactivity(keyboard_interactivity, layer_surface.version())
            else {
                state.fail_layer_surface(
                    id,
                    Error::InvalidKeyboardInteractivity,
                    "invalid keyboard interactivity value for protocol version",
                );
                return;
            };
            if let Some(record) = state.layer_shell.record_mut(id) {
                record.pending.keyboard_interactivity = mode;
            }
        }
        Request::SetLayer { layer } => {
            let Some(level) = parse_layer_level(layer) else {
                post_invalid_layer(shell, layer_surface);
                state.mark_layer_surface_inert(id);
                return;
            };
            if let Some(record) = state.layer_shell.record_mut(id) {
                record.pending.layer = level;
            }
        }
        Request::SetExclusiveEdge { edge } => {
            // Clients may send set_exclusive_edge before set_anchor within the same commit.
            if let Some(record) = state.layer_shell.record_mut(id) {
                record.pending.raw_exclusive_edge = anchor_raw_bits(edge);
            }
        }
        Request::AckConfigure { serial } => handle_ack_configure(state, id, serial),
        Request::GetPopup { popup } => handle_get_popup(state, id, popup),
        Request::Destroy => {}
        _ => {}
    }
}

impl GlobalDispatch<ZwlrLayerShellV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrLayerShellV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        can_view_privileged_desktop(&client)
    }
}

impl Dispatch<ZwlrLayerShellV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        shell: &ZwlrLayerShellV1,
        request: zwlr_layer_shell_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_layer_shell_v1::Request::GetLayerSurface {
                id,
                surface,
                output,
                layer,
                namespace,
            } => handle_get_layer_surface(
                state,
                client,
                shell,
                GetLayerSurfaceArgs {
                    id,
                    surface,
                    output,
                    raw_layer: layer,
                    namespace,
                },
                data_init,
            ),
            zwlr_layer_shell_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, LayerSurfaceUserData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        layer_surface: &ZwlrLayerSurfaceV1,
        request: zwlr_layer_surface_v1::Request,
        data: &LayerSurfaceUserData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let LayerSurfaceUserData::Active { id, ref shell, .. } = *data else {
            return;
        };
        if state.layer_shell.record(id).is_none_or(|r| r.inert) {
            return;
        }
        handle_layer_surface_request(state, id, shell, layer_surface, request);
    }

    fn destroyed(
        state: &mut Self,
        _client_id: ClientId,
        _layer_surface: &ZwlrLayerSurfaceV1,
        data: &LayerSurfaceUserData,
    ) {
        if let LayerSurfaceUserData::Active { id, .. } = *data {
            state.remove_layer_surface(id);
        }
    }
}
