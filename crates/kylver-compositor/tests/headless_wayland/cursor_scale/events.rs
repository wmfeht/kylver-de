// SPDX-License-Identifier: MIT

use super::*;

dispatch!(CursorScaleTestClient, wl_registry::WlRegistry, () => on_wl_registry(proxy, queue));

fn on_wl_registry(
    state: &mut CursorScaleTestClient,
    event: wl_registry::Event,
    registry: &wl_registry::WlRegistry,
    qh: &QueueHandle<CursorScaleTestClient>,
) {
    if let wl_registry::Event::Global {
        name,
        interface,
        version,
    } = event
    {
        match interface.as_str() {
            "wl_compositor" => {
                state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
            }
            "wl_shm" => {
                state.shm = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "xdg_wm_base" => {
                state.wm_base = Some(registry.bind(name, version.min(5), qh, ()));
            }
            "wl_seat" => {
                state.seat = Some(registry.bind(name, version.min(7), qh, ()));
            }
            "wp_fractional_scale_manager_v1" => {
                state.fractional_scale_manager = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "wl_output" => {
                let out = registry.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, ());
                state.outputs.push(out);
            }
            _ => {}
        }
    }
}

dispatch!(CursorScaleTestClient, wl_seat::WlSeat, () => on_wl_seat(proxy, queue));

fn on_wl_seat(
    state: &mut CursorScaleTestClient,
    event: wl_seat::Event,
    seat: &wl_seat::WlSeat,
    qh: &QueueHandle<CursorScaleTestClient>,
) {
    if let wl_seat::Event::Capabilities {
        capabilities: WEnum::Value(caps),
    } = event
        && caps.contains(wl_seat::Capability::Pointer)
        && state.pointer.is_none()
    {
        state.pointer = Some(seat.get_pointer(qh, ()));
    }
}

dispatch!(CursorScaleTestClient, wl_pointer::WlPointer, () => on_wl_pointer);

fn on_wl_pointer(state: &mut CursorScaleTestClient, event: wl_pointer::Event) {
    match event {
        wl_pointer::Event::Enter {
            serial, surface, ..
        } => {
            state.pointer_enter_serial = Some(serial);
            state.pointer_entered_surface = Some(surface.id());
        }
        wl_pointer::Event::Leave { .. } => {
            state.pointer_entered_surface = None;
        }
        _ => {}
    }
}

dispatch!(CursorScaleTestClient, wl_output::WlOutput, () => on_wl_output(proxy));

fn on_wl_output(
    state: &mut CursorScaleTestClient,
    event: wl_output::Event,
    output: &wl_output::WlOutput,
) {
    match event {
        wl_output::Event::Name { name } => {
            state.output_names.insert(output.id(), name);
        }
        wl_output::Event::Scale { factor } => {
            state.output_scales.insert(output.id(), factor);
        }
        _ => {}
    }
}

dispatch!(CursorScaleTestClient, wl_surface::WlSurface, u32 => on_wl_surface(tag));

fn on_wl_surface(state: &mut CursorScaleTestClient, event: wl_surface::Event, tag: u32) {
    let entry = state.surfaces.entry(tag).or_default();
    entry.record(event, &state.output_names);
}

dispatch!(CursorScaleTestClient, wp_fractional_scale_v1::WpFractionalScaleV1, u32 => on_wp_fractional_scale_v1(tag));

fn on_wp_fractional_scale_v1(
    state: &mut CursorScaleTestClient,
    event: wp_fractional_scale_v1::Event,
    tag: u32,
) {
    if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
        state
            .surfaces
            .entry(tag)
            .or_default()
            .preferred_scales
            .push(scale);
    }
}

dispatch!(CursorScaleTestClient, xdg_wm_base::XdgWmBase, () => pong(proxy));

dispatch!(CursorScaleTestClient, xdg_surface::XdgSurface, () => on_xdg_surface);

fn on_xdg_surface(state: &mut CursorScaleTestClient, event: xdg_surface::Event) {
    if let xdg_surface::Event::Configure { serial } = event {
        state.pending_configure_serial = Some(serial);
    }
}

wayland_client::delegate_noop!(CursorScaleTestClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(CursorScaleTestClient: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(CursorScaleTestClient: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(CursorScaleTestClient: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(CursorScaleTestClient: ignore xdg_toplevel::XdgToplevel);
wayland_client::delegate_noop!(CursorScaleTestClient: ignore wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);
