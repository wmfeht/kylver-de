// SPDX-License-Identifier: MIT

use super::*;

dispatch!(TestClient, wl_registry::WlRegistry, () => on_wl_registry(proxy, queue));

fn on_wl_registry(
    state: &mut TestClient,
    event: wl_registry::Event,
    registry: &wl_registry::WlRegistry,
    qh: &QueueHandle<TestClient>,
) {
    if let wl_registry::Event::Global {
        name,
        interface,
        version,
    } = event
    {
        state.globals.insert(interface.clone());
        match interface.as_str() {
            "wl_compositor" => {
                state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
            }
            "wl_subcompositor" => {
                state.subcompositor = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "wl_shm" => {
                state.shm = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "wp_viewporter" => {
                state.viewporter = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "xdg_wm_base" => {
                state.wm_base = Some(registry.bind(name, version.min(5), qh, ()));
            }
            "zxdg_exporter_v2" => {
                state.exporter = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "zxdg_importer_v2" => {
                state.importer = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "xdg_wm_dialog_v1" => {
                state.dialog_manager = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "zxdg_decoration_manager_v1" => {
                state.decoration_manager = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "wl_seat" => {
                state.seat = Some(registry.bind(name, version.min(7), qh, ()));
            }
            "wl_data_device_manager" => {
                state.data_device_manager = Some(registry.bind(name, version.min(3), qh, ()));
            }
            "wl_output" => {
                let _ = registry.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, ());
            }
            "zwp_pointer_constraints_v1" => {
                state.pointer_constraints = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "zwp_primary_selection_device_manager_v1" => {
                state.primary_selection_manager = Some(registry.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }
}

dispatch!(TestClient, xdg_wm_base::XdgWmBase, () => pong(proxy));

dispatch!(TestClient, xdg_surface::XdgSurface, u32 => on_xdg_surface(tag));

fn on_xdg_surface(state: &mut TestClient, event: xdg_surface::Event, tag: u32) {
    if let xdg_surface::Event::Configure { serial } = event {
        state.pending_serials.insert(tag, serial);
        if let Some(entry) = state.windows.get_mut(&tag) {
            entry.configured_count += 1;
        }
    }
}

dispatch!(TestClient, xdg_toplevel::XdgToplevel, u32 => on_xdg_toplevel(tag));

fn on_xdg_toplevel(state: &mut TestClient, event: xdg_toplevel::Event, tag: u32) {
    match event {
        xdg_toplevel::Event::Configure {
            width,
            height,
            states,
        } => {
            if let Some(entry) = state.windows.get_mut(&tag) {
                if entry.last_size != Some((width, height)) {
                    entry.size_changes += 1;
                }
                entry.last_size = Some((width, height));
                entry.activated = states.as_chunks::<4>().0.iter().any(|&chunk| {
                    u32::from_ne_bytes(chunk) == xdg_toplevel::State::Activated as u32
                });
                entry.fullscreen = states.as_chunks::<4>().0.iter().any(|&chunk| {
                    u32::from_ne_bytes(chunk) == xdg_toplevel::State::Fullscreen as u32
                });
            }
        }
        xdg_toplevel::Event::Close => {
            if let Some(entry) = state.windows.get_mut(&tag) {
                entry.closed = true;
            }
        }
        _ => {}
    }
}

dispatch!(TestClient, zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1, u32 => on_zxdg_toplevel_decoration_v1(tag));

fn on_zxdg_toplevel_decoration_v1(
    state: &mut TestClient,
    event: zxdg_toplevel_decoration_v1::Event,
    tag: u32,
) {
    if let zxdg_toplevel_decoration_v1::Event::Configure { mode } = event
        && let Ok(mode) = mode.into_result()
        && let Some(entry) = state.windows.get_mut(&tag)
    {
        entry.decoration_mode = Some(mode);
    }
}

dispatch!(TestClient, ZxdgExportedV2, () => on_exported);

fn on_exported(state: &mut TestClient, event: zxdg_exported_v2::Event) {
    if let zxdg_exported_v2::Event::Handle { handle } = event {
        state.exported_handle = Some(handle);
    }
}

wayland_client::delegate_noop!(TestClient: ignore ZxdgExporterV2);
wayland_client::delegate_noop!(TestClient: ignore ZxdgImporterV2);
wayland_client::delegate_noop!(TestClient: ignore ZxdgImportedV2);
wayland_client::delegate_noop!(TestClient: ignore XdgWmDialogV1);
wayland_client::delegate_noop!(TestClient: ignore XdgDialogV1);
wayland_client::delegate_noop!(TestClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(TestClient: ignore wl_subcompositor::WlSubcompositor);
wayland_client::delegate_noop!(TestClient: ignore wl_subsurface::WlSubsurface);
wayland_client::delegate_noop!(TestClient: ignore WpViewporter);
wayland_client::delegate_noop!(TestClient: ignore WpViewport);
wayland_client::delegate_noop!(TestClient: ignore wl_region::WlRegion);
wayland_client::delegate_noop!(TestClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(TestClient: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(TestClient: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(TestClient: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(TestClient: ignore wl_seat::WlSeat);
wayland_client::delegate_noop!(TestClient: ignore wl_output::WlOutput);
wayland_client::delegate_noop!(TestClient: ignore wl_data_device_manager::WlDataDeviceManager);
wayland_client::delegate_noop!(TestClient: ignore zxdg_decoration_manager_v1::ZxdgDecorationManagerV1);
wayland_client::delegate_noop!(TestClient: ignore zwp_pointer_constraints_v1::ZwpPointerConstraintsV1);
wayland_client::delegate_noop!(TestClient: ignore zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1);

dispatch!(TestClient, zwp_locked_pointer_v1::ZwpLockedPointerV1, () => on_zwp_locked_pointer_v1);

fn on_zwp_locked_pointer_v1(state: &mut TestClient, event: zwp_locked_pointer_v1::Event) {
    match event {
        zwp_locked_pointer_v1::Event::Locked => state.lock.active = true,
        zwp_locked_pointer_v1::Event::Unlocked => state.lock.release(),
        _ => {}
    }
}

dispatch!(TestClient, zwp_confined_pointer_v1::ZwpConfinedPointerV1, () => on_zwp_confined_pointer_v1);

fn on_zwp_confined_pointer_v1(state: &mut TestClient, event: zwp_confined_pointer_v1::Event) {
    match event {
        zwp_confined_pointer_v1::Event::Confined => state.confinement.active = true,
        zwp_confined_pointer_v1::Event::Unconfined => state.confinement.release(),
        _ => {}
    }
}

dispatch!(TestClient, wl_pointer::WlPointer, () => on_wl_pointer);

fn on_wl_pointer(state: &mut TestClient, event: wl_pointer::Event) {
    match event {
        wl_pointer::Event::Enter {
            serial,
            surface,
            surface_x,
            surface_y,
        } => {
            state.last_pointer_enter_serial = Some(serial);
            state.pointer_entered_surface = Some(surface.id());
            state.pointer_enter_count += 1;
            state.last_pointer_local = Some((surface_x, surface_y));
        }
        wl_pointer::Event::Leave { .. } => {
            state.pointer_entered_surface = None;
            state.pointer_leave_count += 1;
        }
        wl_pointer::Event::Button {
            serial,
            button,
            state: WEnum::Value(btn_state),
            ..
        } => {
            state.pointer_buttons.push((button, btn_state));
            if btn_state == wl_pointer::ButtonState::Pressed {
                state.last_button_press_serial = Some(serial);
                state.pointer_press_local = state.last_pointer_local;
            }
        }
        wl_pointer::Event::Motion {
            surface_x,
            surface_y,
            ..
        } => {
            state.pointer_motion_count += 1;
            state.last_pointer_local = Some((surface_x, surface_y));
        }
        wl_pointer::Event::AxisDiscrete {
            axis: WEnum::Value(axis),
            discrete,
        } => state.pointer_steps.push((axis, discrete)),
        wl_pointer::Event::Axis {
            axis: WEnum::Value(axis),
            value,
            ..
        } => {
            state.pointer_axis_events.push((axis, value));
        }
        _ => {}
    }
}

dispatch!(TestClient, wl_keyboard::WlKeyboard, () => on_wl_keyboard);

fn on_wl_keyboard(state: &mut TestClient, event: wl_keyboard::Event) {
    match event {
        wl_keyboard::Event::Enter { serial, keys, .. } => {
            state.keyboard_entered = true;
            state.last_keyboard_enter_serial = Some(serial);
            let parsed: Vec<u32> = keys
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(u32::from_ne_bytes)
                .collect();
            state.keyboard_enter_keys.push(parsed);
        }
        wl_keyboard::Event::Leave { .. } => {
            state.keyboard_entered = false;
        }
        wl_keyboard::Event::Key {
            key,
            state: WEnum::Value(key_state),
            ..
        } => {
            state.keyboard_events.push((key, key_state));
        }
        wl_keyboard::Event::Modifiers {
            mods_depressed,
            mods_latched,
            mods_locked,
            group,
            ..
        } => {
            state
                .keyboard_modifiers
                .push((mods_depressed, mods_latched, mods_locked, group));
        }
        _ => {}
    }
}

dispatch!(TestClient, wl_data_device::WlDataDevice, () => on_wl_data_device;

    wayland_client::event_created_child!(TestClient, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
    ]);
);

fn on_wl_data_device(state: &mut TestClient, event: wl_data_device::Event) {
    match event {
        wl_data_device::Event::DataOffer { id } => {
            state.active_offer = Some(id);
        }
        wl_data_device::Event::Enter { serial, id, .. } => {
            state.dnd_entered = true;
            if let Some(offer) = id {
                offer.accept(serial, Some("text/uri-list".to_owned()));
                offer.set_actions(
                    wl_data_device_manager::DndAction::Copy
                        | wl_data_device_manager::DndAction::Move,
                    wl_data_device_manager::DndAction::Copy,
                );
                state.active_offer = Some(offer);
            }
        }
        wl_data_device::Event::Motion { .. } => {
            state.dnd_motion_count += 1;
        }
        wl_data_device::Event::Drop => {
            state.dnd_dropped = true;
        }
        wl_data_device::Event::Selection { id } => {
            state.clipboard_selection_events.push(id.is_some());
            state.clipboard_selection_offer = id;
        }
        _ => {}
    }
}

dispatch!(TestClient, wl_data_offer::WlDataOffer, () => on_wl_data_offer);

fn on_wl_data_offer(state: &mut TestClient, event: wl_data_offer::Event) {
    if let wl_data_offer::Event::Offer { mime_type } = event {
        state.dnd_offers.push(mime_type);
    }
}

dispatch!(TestClient, wl_data_source::WlDataSource, () => on_wl_data_source);

fn on_wl_data_source(state: &mut TestClient, event: wl_data_source::Event) {
    match event {
        wl_data_source::Event::Send { fd, .. } => {
            if let Some(ref payload) = state.dnd_payload_to_send {
                let mut file = File::from(fd);
                let _ = file.write_all(payload.as_bytes());
            }
        }
        wl_data_source::Event::DndDropPerformed => {
            state.dnd_drop_performed = true;
        }
        wl_data_source::Event::DndFinished => {
            state.dnd_finished = true;
        }
        wl_data_source::Event::Cancelled => {
            state.dnd_cancelled = true;
        }
        _ => {}
    }
}

dispatch!(TestClient, zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1, () => on_zwp_primary_selection_device_v1;

    wayland_client::event_created_child!(
        TestClient,
        zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1,
        [
            zwp_primary_selection_device_v1::EVT_DATA_OFFER_OPCODE => (
                zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1,
                ()
            ),
        ]
    );
);

fn on_zwp_primary_selection_device_v1(
    state: &mut TestClient,
    event: zwp_primary_selection_device_v1::Event,
) {
    match event {
        zwp_primary_selection_device_v1::Event::DataOffer { .. } => {}
        zwp_primary_selection_device_v1::Event::Selection { id } => {
            state.primary_selection_events.push(id.is_some());
            state.primary_selection_offer = id;
        }
        _ => {}
    }
}

dispatch!(TestClient, zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1, () => on_zwp_primary_selection_offer_v1);

fn on_zwp_primary_selection_offer_v1(
    state: &mut TestClient,
    event: zwp_primary_selection_offer_v1::Event,
) {
    if let zwp_primary_selection_offer_v1::Event::Offer { mime_type } = event {
        state.primary_selection_mimes.push(mime_type);
    }
}

dispatch!(TestClient, zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1, () => on_zwp_primary_selection_source_v1);

fn on_zwp_primary_selection_source_v1(
    state: &mut TestClient,
    event: zwp_primary_selection_source_v1::Event,
) {
    match event {
        zwp_primary_selection_source_v1::Event::Send { fd, .. } => {
            if let Some(ref payload) = state.dnd_payload_to_send {
                let mut file = File::from(fd);
                let _ = file.write_all(payload.as_bytes());
            }
        }
        zwp_primary_selection_source_v1::Event::Cancelled => {
            state.dnd_cancelled = true;
        }
        _ => {}
    }
}

wayland_client::delegate_noop!(TestClient: ignore xdg_positioner::XdgPositioner);

dispatch!(TestClient, xdg_popup::XdgPopup, u32 => on_xdg_popup(tag));

fn on_xdg_popup(state: &mut TestClient, event: xdg_popup::Event, tag: u32) {
    let entry = state.popups.entry(tag).or_default();
    match event {
        xdg_popup::Event::Configure {
            x,
            y,
            width,
            height,
        } => {
            entry.last_geometry = Some((x, y, width, height));
        }
        xdg_popup::Event::Repositioned { token } => {
            entry.repositioned_tokens.push(token);
        }
        xdg_popup::Event::PopupDone => {
            entry.dismissed = true;
        }
        _ => {}
    }
}
