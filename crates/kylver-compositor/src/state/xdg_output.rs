// SPDX-License-Identifier: MIT

//! Compositor-managed `zxdg_output_manager_v1` / `zxdg_output_v1` geometry resolution and
//! Wayland protocol dispatch on [`KylverState`].

use smithay::{
    output::Output,
    reexports::{
        wayland_protocols::xdg::xdg_output::zv1::server::{
            zxdg_output_manager_v1::{self, ZxdgOutputManagerV1},
            zxdg_output_v1::{self, ZxdgOutputV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            backend::ClientId, protocol::wl_output,
        },
    },
    utils::{Logical, Point, Size as SmithaySize},
    wayland::compositor::CompositorHandler,
};

use super::{KylverState, KylverXdgOutputUserData, XdgOutputInstance};

fn emit_xdg_output_done(xdg_output: &ZxdgOutputV1, wl_output: &wl_output::WlOutput) {
    if xdg_output.version() < 3 {
        xdg_output.done();
    }
    if wl_output.version() >= 2 {
        wl_output.done();
    }
}

fn emit_xdg_output_geometry_diff(
    xdg_output: &ZxdgOutputV1,
    wl_output: &wl_output::WlOutput,
    inst: &mut XdgOutputInstance,
    next: (Point<i32, Logical>, Option<SmithaySize<i32, Logical>>),
) {
    let (pos, size) = next;
    let pos_changed = inst.last_logical_pos != Some(pos);
    let size_changed = inst.last_logical_size != size;
    if !pos_changed && !size_changed {
        return;
    }
    if size_changed && let Some(sz) = size {
        xdg_output.logical_size(sz.w, sz.h);
    }
    if pos_changed {
        xdg_output.logical_position(pos.x, pos.y);
    }
    emit_xdg_output_done(xdg_output, wl_output);
    inst.last_logical_pos = Some(pos);
    inst.last_logical_size = size;
}

impl KylverState {
    fn resolve_xwayland_native_xdg_output_geometry(
        &self,
        smithay_output: &Output,
    ) -> (Point<i32, Logical>, Option<SmithaySize<i32, Logical>>) {
        let output_id = self
            .outputs
            .iter()
            .find(|out| out.wl_output == *smithay_output)
            .or_else(|| {
                let name = smithay_output.name();
                self.outputs.iter().find(|out| out.info.name == name)
            })
            .map(|out| out.id);
        if let Some(entry) =
            output_id.and_then(|id| self.xwayland_output_space.entry_for_output(id))
        {
            return (entry.x11_rect.loc, Some(entry.x11_rect.size));
        }
        let size = smithay_output.current_mode().map(|mode| {
            smithay_output
                .current_transform()
                .transform_size(SmithaySize::from((mode.size.w.max(1), mode.size.h.max(1))))
        });
        (smithay_output.current_location(), size)
    }

    fn resolve_xdg_output_geometry(
        &self,
        smithay_output: &Output,
        client: &Client,
        is_xwayland: bool,
    ) -> (Point<i32, Logical>, Option<SmithaySize<i32, Logical>>) {
        if is_xwayland && self.xwayland_uses_per_output_native_space() {
            return self.resolve_xwayland_native_xdg_output_geometry(smithay_output);
        }
        let client_scale = self.client_compositor_state(client).client_scale();
        let loc = smithay_output.current_location();
        let logical_position = Point::<i32, Logical>::from((
            (f64::from(loc.x) * client_scale).round() as i32,
            (f64::from(loc.y) * client_scale).round() as i32,
        ));
        let logical_size = smithay_output.current_mode().map(|mode| {
            let out_scale = smithay_output.current_scale().fractional_scale();
            let scaled = SmithaySize::<i32, Logical>::from((
                ((f64::from(mode.size.w) / out_scale) * client_scale).round() as i32,
                ((f64::from(mode.size.h) / out_scale) * client_scale).round() as i32,
            ));
            smithay_output.current_transform().transform_size(scaled)
        });
        (logical_position, logical_size)
    }

    fn sync_xdg_output_instance(&self, inst: &mut XdgOutputInstance) -> bool {
        let (Ok(xdg_output), Ok(wl_output), Some(smithay_output)) = (
            inst.xdg_output.upgrade(),
            inst.wl_output.upgrade(),
            inst.output.upgrade(),
        ) else {
            return false;
        };
        let still_active = self
            .outputs
            .iter()
            .any(|out| out.global.is_some() && out.wl_output == smithay_output);
        if !still_active {
            return true;
        }
        let Some(client) = xdg_output.client() else {
            return false;
        };
        inst.is_xwayland = inst.is_xwayland || self.is_xwayland_client(&client);
        let next = self.resolve_xdg_output_geometry(&smithay_output, &client, inst.is_xwayland);
        emit_xdg_output_geometry_diff(&xdg_output, &wl_output, inst, next);
        true
    }

    /// Synchronizes all live `zxdg_output_v1` resources with the latest output geometry and
    /// XWayland scale mode, emitting updated `logical_size` / `logical_position` and terminating
    /// `done` events only for instances whose reported geometry actually changed.
    pub fn sync_xdg_outputs(&mut self) {
        let mut instances = std::mem::take(&mut self.xdg_output_manager.instances);
        instances.retain_mut(|inst| self.sync_xdg_output_instance(inst));
        self.xdg_output_manager.instances = instances;
    }
}

impl GlobalDispatch<ZxdgOutputManagerV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZxdgOutputManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZxdgOutputManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &ZxdgOutputManagerV1,
        request: zxdg_output_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let zxdg_output_manager_v1::Request::GetXdgOutput {
            id,
            output: wl_output,
        } = request
        else {
            return;
        };
        let xdg_output = data_init.init(id, KylverXdgOutputUserData);
        let Some(smithay_output) = Output::from_resource(&wl_output) else {
            return;
        };
        let is_xwayland = state.is_xwayland_client(client);
        let (pos, size) = state.resolve_xdg_output_geometry(&smithay_output, client, is_xwayland);
        xdg_output.logical_position(pos.x, pos.y);
        if let Some(sz) = size {
            xdg_output.logical_size(sz.w, sz.h);
        }
        if xdg_output.version() >= 2 {
            xdg_output.name(smithay_output.name());
            xdg_output.description(smithay_output.description());
        }
        emit_xdg_output_done(&xdg_output, &wl_output);
        state.xdg_output_manager.instances.push(XdgOutputInstance {
            xdg_output: xdg_output.downgrade(),
            wl_output: wl_output.downgrade(),
            output: smithay_output.downgrade(),
            is_xwayland,
            last_logical_pos: Some(pos),
            last_logical_size: size,
        });
    }
}

impl Dispatch<ZxdgOutputV1, KylverXdgOutputUserData> for KylverState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZxdgOutputV1,
        _request: zxdg_output_v1::Request,
        _data: &KylverXdgOutputUserData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(
        state: &mut Self,
        _client_id: ClientId,
        resource: &ZxdgOutputV1,
        _data: &KylverXdgOutputUserData,
    ) {
        state
            .xdg_output_manager
            .instances
            .retain(|inst| inst.xdg_output.id() != resource.id());
    }
}
