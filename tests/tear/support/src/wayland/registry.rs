// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};

use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::{Connection, Dispatch, QueueHandle};

#[derive(Default)]
pub struct RegistryOnlyClient {
    pub globals: BTreeSet<String>,
    pub ids: BTreeMap<String, (u32, u32)>,
}

impl Dispatch<WlRegistry, ()> for RegistryOnlyClient {
    fn event(
        state: &mut Self,
        _registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.ids.insert(interface.clone(), (name, version));
            state.globals.insert(interface);
        }
    }
}
