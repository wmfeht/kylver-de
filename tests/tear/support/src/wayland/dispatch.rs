// SPDX-License-Identifier: MIT

use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::xdg::shell::client::xdg_wm_base;

#[macro_export]
macro_rules! wl_dispatch {
    ($client:ty, $proxy:ty, $data:ty => $handler:ident $(($($extra:ident),+))?) => {
        impl $crate::__wayland_client::Dispatch<$proxy, $data> for $client {
            fn event(
                state: &mut Self,
                _proxy: &$proxy,
                event: <$proxy as $crate::__wayland_client::Proxy>::Event,
                _data: &$data,
                _: &$crate::__wayland_client::Connection,
                _queue: &$crate::__wayland_client::QueueHandle<Self>,
            ) {
                $handler(state, event $($(, $crate::wl_dispatch!(@arg $extra _proxy _data _queue))+)?);
            }
        }
    };
    (@arg proxy $p:ident $d:ident $q:ident) => { $p };
    (@arg data $p:ident $d:ident $q:ident) => { *$d };
    (@arg queue $p:ident $d:ident $q:ident) => { $q };
}

pub fn pong_wm_base<C>(_: &mut C, event: xdg_wm_base::Event, wm: &xdg_wm_base::XdgWmBase) {
    if let xdg_wm_base::Event::Ping { serial } = event {
        wm.pong(serial);
    }
}

#[macro_export]
macro_rules! impl_client_dispatch {
    ($dispatcher:ident, $trait:ident) => {
        impl<
            I: $crate::__wayland_client::Proxy,
            C: $crate::__wayland_client::Dispatch<I, ()> + $trait<I>,
        > $crate::__wayland_client::Dispatch<I, (), C> for $dispatcher
        {
            fn event(
                c: &mut C,
                p: &I,
                ev: I::Event,
                _: &(),
                _: &$crate::__wayland_client::Connection,
                qh: &$crate::__wayland_client::QueueHandle<C>,
            ) {
                c.on_event(p, ev, qh);
            }

            fn event_created_child(
                opcode: u16,
                qh: &$crate::__wayland_client::QueueHandle<C>,
            ) -> std::sync::Arc<dyn $crate::__wayland_client::backend::ObjectData> {
                <C as $trait<I>>::on_child(opcode, qh)
            }
        }
    };
}

pub struct TestDispatch;

pub trait HandleEvent<I: Proxy, Data = ()>: Sized {
    fn handle(&mut self, event: I::Event, data: &Data, source: (&I, &QueueHandle<Self>));
}

impl<I: Proxy, Data, C> Dispatch<I, Data, C> for TestDispatch
where
    C: Dispatch<I, Data> + HandleEvent<I, Data>,
{
    fn event(
        client: &mut C,
        proxy: &I,
        event: I::Event,
        data: &Data,
        _: &Connection,
        qh: &QueueHandle<C>,
    ) {
        client.handle(event, data, (proxy, qh));
    }
}
