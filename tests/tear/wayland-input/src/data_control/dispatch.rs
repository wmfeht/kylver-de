// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::sync::Arc;

use wayland_client::backend::{ObjectData, ObjectId};
use wayland_client::{Connection, EventQueue, Proxy, QueueHandle};

use kylver_tear_support::wire::IsolatedCompositor;

pub struct DcDispatch;

pub trait OnDcEvent<I: Proxy>: Sized {
    fn on_event(&mut self, proxy: &I, event: I::Event, qh: &QueueHandle<Self>);

    fn on_child(_opcode: u16, _qh: &QueueHandle<Self>) -> Arc<dyn ObjectData> {
        panic!("unexpected child object for {}", I::interface().name);
    }
}

kylver_tear_support::impl_client_dispatch!(DcDispatch, OnDcEvent);

pub struct OfferBook<O> {
    mimes: HashMap<ObjectId, Vec<String>>,
    pub current: Option<O>,
    pub events: usize,
}

impl<O> Default for OfferBook<O> {
    fn default() -> Self {
        Self {
            mimes: HashMap::new(),
            current: None,
            events: 0,
        }
    }
}

impl<O: Proxy> OfferBook<O> {
    pub fn announce(&mut self, offer: &O) {
        self.mimes.insert(offer.id(), Vec::new());
    }

    pub fn advertise(&mut self, offer: &O, mime: String) {
        self.mimes.entry(offer.id()).or_default().push(mime);
    }

    pub fn select(&mut self, offer: Option<O>) {
        self.events += 1;
        self.current = offer;
    }

    pub fn current_mimes(&self) -> Vec<String> {
        self.current
            .as_ref()
            .and_then(|o| self.mimes.get(&o.id()).cloned())
            .unwrap_or_default()
    }
}

#[derive(Default)]
pub struct SourcePayloadMap {
    entries: HashMap<ObjectId, HashMap<String, Vec<u8>>>,
}

impl SourcePayloadMap {
    pub fn insert(&mut self, id: ObjectId, payloads: Vec<(String, Vec<u8>)>) {
        let map: HashMap<String, Vec<u8>> = payloads.into_iter().collect();
        self.entries.insert(id, map);
    }

    pub fn serve(&self, id: &ObjectId, mime: &str, fd: OwnedFd) {
        let mut file = File::from(fd);
        if let Some(bytes) = self.entries.get(id).and_then(|m| m.get(mime)) {
            let _ = file.write_all(bytes);
        }
    }

    pub fn get(&self, id: &ObjectId, mime: &str) -> Option<&Vec<u8>> {
        self.entries.get(id).and_then(|m| m.get(mime))
    }
}

pub fn pump_event_queue<S: 'static>(
    conn: &Connection,
    queue: &mut EventQueue<S>,
    state: &mut S,
    comp: &mut IsolatedCompositor,
) {
    for _ in 0..4 {
        let _ = conn.flush();
        comp.dispatch();
        if let Some(guard) = queue.prepare_read() {
            let _ = guard.read();
        }
        let _ = queue.dispatch_pending(state);
    }
}
