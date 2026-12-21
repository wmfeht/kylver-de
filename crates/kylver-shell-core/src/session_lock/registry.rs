// SPDX-License-Identifier: MIT

//! Global negotiation, output hotplug and input seat capabilities.

use wayland_client::protocol::wl_seat::Capability;

use super::*;

struct Global {
    name: u32,
    interface: String,
    version: u32,
}

impl WaylandLockState {
    pub(super) fn registry_event(
        &mut self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => self.bind_global(
                registry,
                Global {
                    name,
                    interface,
                    version,
                },
                qh,
            ),
            wl_registry::Event::GlobalRemove { name } => self.remove_output(name, qh),
            _ => {}
        }
    }

    fn bind_global(&mut self, registry: &WlRegistry, global: Global, qh: &QueueHandle<Self>) {
        let Global {
            name,
            interface,
            version,
        } = global;
        match interface.as_str() {
            "wl_compositor" if self.compositor.is_none() => {
                self.compositor =
                    Some(registry.bind::<WlCompositor, _, _>(name, version.min(6), qh, ()));
            }
            "wl_shm" if self.shm.is_none() => {
                self.shm = Some(registry.bind::<WlShm, _, _>(name, version.min(2), qh, ()));
            }
            "kylver_rune_surface_manager_v1" if self.rune_manager.is_none() => {
                self.rune_manager = Some(registry.bind::<KylverRuneSurfaceManagerV1, _, _>(
                    name,
                    version.min(2),
                    qh,
                    (),
                ));
            }
            "wp_fractional_scale_manager_v1" if self.fractional_scale_manager.is_none() => {
                self.fractional_scale_manager = Some(
                    registry.bind::<WpFractionalScaleManagerV1, _, _>(name, version.min(1), qh, ()),
                );
            }
            "wl_seat" if self.seat.is_none() => {
                self.seat = Some(registry.bind::<WlSeat, _, _>(name, version.min(9), qh, ()));
            }
            "ext_session_lock_manager_v1" if self.lock_manager.is_none() => {
                self.lock_manager = Some(registry.bind::<ExtSessionLockManagerV1, _, _>(
                    name,
                    version.min(1),
                    qh,
                    (),
                ));
            }
            "wl_output" => {
                let wl_output = registry.bind::<WlOutput, _, _>(name, version.min(4), qh, name);
                self.add_output(name, wl_output, qh);
            }
            _ => {}
        }
    }

    fn add_output(&mut self, name: u32, wl_output: WlOutput, qh: &QueueHandle<Self>) {
        let fallback_name = format!("output-{name}");
        self.outputs.insert(
            name,
            OutputSlot {
                global_name: name,
                wl_output,
                name: fallback_name.clone(),
                width: 0,
                height: 0,
                scale: 1,
            },
        );
        self.machine().on_output_added(name, fallback_name, 0, 0);
        if self.session_lock.is_some() {
            self.create_surface_for_output(name, qh);
        }
    }

    fn remove_output(&mut self, name: u32, qh: &QueueHandle<Self>) {
        let Some(out) = self.outputs.remove(&name) else {
            return;
        };
        if out.wl_output.version() >= 3 {
            out.wl_output.release();
        }
        if let Some(slot) = self.surfaces.remove(&name) {
            self.surface_id_to_output.remove(&slot.surface.id());
            slot.destroy();
        }
        if self.pointer_output_id == Some(name) {
            self.pointer_output_id = None;
        }
        let prev_primary = self.machine().primary_output_id();
        let next_primary = {
            let mut sm = self.machine();
            sm.on_output_removed(name);
            sm.primary_output_id()
        };
        if prev_primary != next_primary {
            self.repaint_all_surfaces(qh);
        }
    }

    pub(super) fn update_capabilities(
        &mut self,
        caps: Capability,
        seat: &WlSeat,
        qh: &QueueHandle<Self>,
    ) {
        if caps.contains(Capability::Keyboard) {
            self.keyboard
                .get_or_insert_with(|| seat.get_keyboard(qh, ()));
        } else if let Some(kb) = self.keyboard.take() {
            self.cancel_key_repeat();
            release_keyboard(kb);
        }

        if caps.contains(Capability::Pointer) {
            self.pointer.get_or_insert_with(|| seat.get_pointer(qh, ()));
        } else if let Some(ptr) = self.pointer.take() {
            self.pointer_output_id = None;
            release_pointer(ptr);
        }
    }
}
