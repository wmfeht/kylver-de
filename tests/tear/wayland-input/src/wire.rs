// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use kylver_compositor::monitors::MonitorConfigStore;
use kylver_compositor::state::{ClientState, KylverState};
use kylver_core::Size;
use kylver_tokens::{InputConfigStore, SemanticTokens, ThemeStore};
use rustix::io::IoSlice;
use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};
use smithay::reexports::wayland_server::{Client, Display};
use tear_host::Failure;
use tempfile::TempDir;

pub type RawEvent = (u32, u16, Vec<u8>);

#[macro_export]
macro_rules! impl_client_dispatch {
    ($dispatcher:ident, $trait:ident) => {
        impl<I: wayland_client::Proxy, C: wayland_client::Dispatch<I, ()> + $trait<I>>
            wayland_client::Dispatch<I, (), C> for $dispatcher
        {
            fn event(
                c: &mut C,
                p: &I,
                ev: I::Event,
                _: &(),
                _: &wayland_client::Connection,
                qh: &wayland_client::QueueHandle<C>,
            ) {
                c.on_event(p, ev, qh);
            }

            fn event_created_child(
                opcode: u16,
                qh: &wayland_client::QueueHandle<C>,
            ) -> std::sync::Arc<dyn wayland_client::backend::ObjectData> {
                <C as $trait<I>>::on_child(opcode, qh)
            }
        }
    };
}

#[derive(Debug, Clone)]
pub struct WireGlobal {
    pub name: u32,
    pub interface: String,
    pub version: u32,
}

impl WireGlobal {
    pub fn bind(&self, version: u32, new_id: u32) -> Vec<u8> {
        let mut words = vec![self.name];
        wl_encode_string(&mut words, &self.interface);
        words.push(version.min(self.version));
        words.push(new_id);
        wl_msg_u32s(2, 0, &words)
    }
}

pub fn wl_msg_u32s(obj_id: u32, opcode: u16, words: &[u32]) -> Vec<u8> {
    let byte_len = u16::try_from(8 + words.len() * 4).expect("wire msg length fits u16");
    let mut buf = Vec::with_capacity(usize::from(byte_len));
    buf.extend_from_slice(&obj_id.to_ne_bytes());
    buf.extend_from_slice(&((u32::from(byte_len) << 16) | u32::from(opcode)).to_ne_bytes());
    for &w in words {
        buf.extend_from_slice(&w.to_ne_bytes());
    }
    buf
}

pub fn wl_encode_string(out: &mut Vec<u32>, s: &str) {
    let bytes = s.as_bytes();
    let len_with_nul = u32::try_from(bytes.len() + 1).expect("wire string len fits u32");
    out.push(len_with_nul);
    let padded_words = (bytes.len() + 1).div_ceil(4);
    let mut padded = vec![0_u8; padded_words * 4];
    padded[..bytes.len()].copy_from_slice(bytes);
    for &chunk in padded.as_chunks::<4>().0 {
        out.push(u32::from_ne_bytes(chunk));
    }
}

pub fn decode_u32(payload: &[u8]) -> u32 {
    u32::from_ne_bytes([payload[0], payload[1], payload[2], payload[3]])
}

pub fn drain_raw_events(stream: &mut UnixStream) -> Vec<RawEvent> {
    decode_events(&read_available(stream))
}

fn read_available(stream: &mut UnixStream) -> Vec<u8> {
    let _ = stream.set_nonblocking(true);
    let mut raw = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(_) => break,
        }
    }
    raw
}

fn decode_events(raw: &[u8]) -> Vec<RawEvent> {
    let mut events = Vec::new();
    let mut off = 0;
    while off + 8 <= raw.len() {
        let obj_id = decode_u32(&raw[off..]);
        let size_op = decode_u32(&raw[off + 4..]);
        let size = (size_op >> 16) as usize;
        let opcode = (size_op & 0xffff) as u16;
        if size < 8 || off + size > raw.len() {
            break;
        }
        events.push((obj_id, opcode, raw[off + 8..off + size].to_vec()));
        off += size;
    }
    events
}

pub fn parse_registry_globals(events: &[RawEvent]) -> HashMap<String, WireGlobal> {
    events.iter().filter_map(registry_global).collect()
}

fn registry_global(event: &RawEvent) -> Option<(String, WireGlobal)> {
    let (2, 0, payload) = event else {
        return None;
    };
    if payload.len() < 8 {
        return None;
    }
    let name = decode_u32(payload);
    let str_len = decode_u32(&payload[4..]) as usize;
    if str_len == 0 || 8 + str_len > payload.len() {
        return None;
    }
    let iface = String::from_utf8_lossy(&payload[8..8 + str_len - 1]).into_owned();
    let padded_len = str_len.div_ceil(4) * 4;
    let ver_off = 8 + padded_len;
    if ver_off + 4 > payload.len() {
        return None;
    }
    Some((
        iface.clone(),
        WireGlobal {
            name,
            interface: iface,
            version: decode_u32(&payload[ver_off..]),
        },
    ))
}

pub struct IsolatedCompositor {
    pub _tmp: TempDir,
    pub display: Display<KylverState>,
    pub state: KylverState,
}

impl IsolatedCompositor {
    pub fn new(socket_name: &str, size: Size, input_toml: Option<&str>) -> Result<Self, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
        let input_path = tmp.path().join("input.toml");
        if let Some(content) = input_toml {
            fs::write(&input_path, content)
                .map_err(|e| Failure::assert("input-toml", format!("write input.toml: {e}")))?;
        }
        let display: Display<KylverState> = Display::new()
            .map_err(|e| Failure::assert("display-new", format!("Display::new failed: {e}")))?;
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            socket_name.to_owned(),
            size,
            false,
            None,
            None,
            None,
            ThemeStore::new(SemanticTokens::default()),
        )
        .map_err(|e| Failure::assert("state-new", format!("KylverState::new failed: {e}")))?;
        state.headless_mode = true;
        state.track_renderer_buffers = true;
        state.monitor_store = MonitorConfigStore::in_memory();
        state.set_input_store(InputConfigStore::load_from_paths(None, Some(input_path)));
        Ok(Self {
            _tmp: tmp,
            display,
            state,
        })
    }

    pub fn insert_client(&mut self, client_state: ClientState) -> (Client, UnixStream) {
        let (srv, cli) = UnixStream::pair().expect("UnixStream::pair");
        let client = self
            .display
            .handle()
            .insert_client(srv, Arc::new(client_state))
            .expect("insert Wayland client");
        (client, cli)
    }

    pub fn dispatch(&mut self) {
        for _ in 0..4 {
            let _ = self.display.dispatch_clients(&mut self.state);
            let _ = self.state.poll_clipboard_persistence();
            let _ = self.display.flush_clients();
        }
    }

    pub fn send_raw(&mut self, stream: &mut UnixStream, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let _ = stream.set_nonblocking(false);
        let _ = stream.write_all(bytes);
        let _ = stream.flush();
        self.dispatch();
    }

    pub fn send_raw_with_fd(&mut self, stream: &mut UnixStream, bytes: &[u8], fd: BorrowedFd<'_>) {
        let fds = [fd];
        let mut cmsg_space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut cmsg = SendAncillaryBuffer::new(&mut cmsg_space);
        assert!(cmsg.push(SendAncillaryMessage::ScmRights(&fds)));
        let _ = stream.set_nonblocking(false);
        let _ = sendmsg(
            stream.as_fd(),
            &[IoSlice::new(bytes)],
            &mut cmsg,
            SendFlags::empty(),
        );
        self.dispatch();
    }

    pub fn raw_registry(&mut self, stream: &mut UnixStream) -> HashMap<String, WireGlobal> {
        self.send_raw(stream, &wl_msg_u32s(1, 1, &[2]));
        parse_registry_globals(&drain_raw_events(stream))
    }

    pub fn settle_animations(&mut self) {
        for _ in 0..240 {
            if !self
                .state
                .reconciler
                .reconcile(&self.state.core, 1.0 / 60.0)
            {
                break;
            }
        }
    }
}

impl Drop for IsolatedCompositor {
    fn drop(&mut self) {
        self.state.seat.remove_keyboard();
        self.state.seat.remove_pointer();
        self.state.seat.remove_touch();
    }
}
