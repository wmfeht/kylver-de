// SPDX-License-Identifier: MIT

//! Isolated compositor and client connections shared by the input scenarios.
use std::fs;

use kylver_compositor::state::KylverState;
use kylver_core::Size;
use kylver_tokens::InputConfigStore;
use smithay::reexports::wayland_server::Display;
use tempfile::TempDir;
use wayland_client::{Connection, EventQueue};

// Adapt Wayland's fixed Dispatch signature to handlers that only need
// the event, or the event and a particular proxy, tag or queue handle.
macro_rules! dispatch {
    ($client:ty, $proxy:ty, $data:ty, |$state:tt, $object:tt, $event:tt, $tag:tt, $queue:tt| $call:expr) => {
        impl wayland_client::Dispatch<$proxy, $data> for $client {
            fn event(
                $state: &mut Self,
                $object: &$proxy,
                $event: <$proxy as wayland_client::Proxy>::Event,
                $tag: &$data,
                _: &wayland_client::Connection,
                $queue: &wayland_client::QueueHandle<Self>,
            ) {
                $call
            }
        }
    };
    ($client:ty, $proxy:ty, $handler:ident) => {
        dispatch!($client, $proxy, (), |client, _, event, _, _| client
            .$handler(event));
    };
}

mod client;
mod keyboard;
mod shell;
mod wire;

pub(crate) use client::{App, FullInputClient, TextApp, TextInputLog, TouchLog};
pub(crate) use keyboard::*;
pub(crate) use shell::{OverlayPanelSpec, Shell};
pub(crate) use wire::*;

#[derive(Default)]
pub(crate) struct InputSetup {
    pub(crate) layout: Option<&'static str>,
    pub(crate) input_toml: Option<&'static str>,
}

pub(crate) struct Server {
    pub(crate) state: KylverState,
    display: Display<KylverState>,
}

impl Server {
    pub(crate) fn new(
        tmp: &TempDir,
        socket_name: &str,
        output_size: Size,
        config: InputSetup,
    ) -> Self {
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let dh = display.handle();

        let input_path = tmp.path().join("input.toml");
        if let Some(content) = config.input_toml {
            fs::write(&input_path, content).expect("write isolated input.toml");
        }

        let cfg = crate::common::TestConfig::in_dir(tmp.path());
        let cfg = match config.layout {
            Some(layout) => cfg.with_layout(layout),
            None => cfg,
        };
        let (mut state, _tmp) = cfg
            .with_renderer_buffers(true)
            .new_state(dh, socket_name.to_owned(), output_size)
            .expect("initialize isolated KylverState");
        // Keep all tests 100% isolated from host D-Bus / systemd / ~/.config/kylver.
        state.headless_mode = true;
        state.set_input_store(InputConfigStore::load_from_paths(None, Some(input_path)));
        Self { state, display }
    }

    pub(crate) fn standard(tmp: &TempDir, socket_name: &str) -> Self {
        Self::new(
            tmp,
            socket_name,
            Size::new(1280, 720),
            InputSetup::default(),
        )
    }

    pub(crate) fn two_layouts(tmp: &TempDir, socket_name: &str) -> Self {
        Self::new(
            tmp,
            socket_name,
            Size::new(1280, 720),
            InputSetup {
                layout: None,
                input_toml: Some("[keyboard]\nlayout = \"us,de\"\n"),
            },
        )
    }

    pub(crate) fn settle_animations(&mut self) {
        let state = &mut self.state;
        for _ in 0..240 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }
    }

    pub(crate) fn dispatch_disconnects(&mut self) {
        for _ in 0..4 {
            let _ = self.display.dispatch_clients(&mut self.state);
            let _ = self.display.flush_clients();
        }
    }
}

pub(crate) struct Client<C> {
    pub(crate) events: C,
    pub(crate) queue: EventQueue<C>,
    conn: Connection,
}

impl<C: 'static> Client<C> {
    pub(crate) fn pump(&mut self, server: &mut Server) {
        let Server { display, state } = server;
        let Self {
            conn,
            queue,
            events,
        } = self;
        for _ in 0..6 {
            let _ = conn.flush();
            display
                .dispatch_clients(state)
                .expect("dispatch server clients");
            display.flush_clients().expect("flush server clients");
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            queue
                .dispatch_pending(events)
                .expect("dispatch client pending");
        }
    }
}
