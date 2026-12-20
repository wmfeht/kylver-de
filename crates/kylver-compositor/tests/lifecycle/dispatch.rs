// SPDX-License-Identifier: MIT

//! Typed event handlers for the lifecycle test clients.

use wayland_client::{Proxy, QueueHandle, protocol::wl_registry};

pub(super) type EventContext<'a, C, D = ()> = (&'a QueueHandle<C>, &'a D);

pub(super) trait HandleEvent<I: Proxy, D = ()>: Sized {
    fn handle(&mut self, proxy: &I, event: I::Event, context: EventContext<'_, Self, D>);
}

pub(super) struct Global {
    pub(super) name: u32,
    pub(super) interface: String,
    pub(super) version: u32,
}

pub(super) trait HandleGlobal: Sized {
    fn global(
        &mut self,
        registry: &wl_registry::WlRegistry,
        global: Global,
        qh: &QueueHandle<Self>,
    );
}

impl<C: HandleGlobal> HandleEvent<wl_registry::WlRegistry> for C {
    fn handle(
        &mut self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (qh, _): EventContext<'_, Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            self.global(
                registry,
                Global {
                    name,
                    interface,
                    version,
                },
                qh,
            );
        }
    }
}
