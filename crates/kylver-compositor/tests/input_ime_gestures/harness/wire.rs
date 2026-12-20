// SPDX-License-Identifier: MIT

//! Raw Wayland messages for IME and virtual keyboard protocols without client bindings.
use kylver_compositor::state::ClientState;
use rustix::{
    fs::{MemfdFlags, memfd_create},
    io::IoSlice,
    net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg},
};
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Write},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::UnixStream,
    },
    sync::Arc,
};

use super::Server;
use smithay::{backend::input::KeyState, input::keyboard::xkb};

pub(crate) type RawEvent = (u32, u16, Vec<u8>);

pub(crate) fn wl_msg_u32s(obj_id: u32, opcode: u16, words: &[u32]) -> Vec<u8> {
    let byte_len = u16::try_from(8 + words.len() * 4).expect("wire msg length fits u16");
    let mut buf = Vec::with_capacity(usize::from(byte_len));
    buf.extend_from_slice(&obj_id.to_ne_bytes());
    buf.extend_from_slice(&((u32::from(byte_len) << 16) | u32::from(opcode)).to_ne_bytes());
    for &w in words {
        buf.extend_from_slice(&w.to_ne_bytes());
    }
    buf
}

pub(crate) fn wl_encode_string(out: &mut Vec<u32>, s: &str) {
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

pub(crate) struct Global {
    name: u32,
    interface: String,
    _version: u32,
}

impl Global {
    // All raw clients reserve object 2 for wl_registry.
    pub(crate) fn bind(&self, version: u32, new_id: u32) -> Vec<u8> {
        let mut words = vec![self.name];
        wl_encode_string(&mut words, &self.interface);
        words.push(version);
        words.push(new_id);
        wl_msg_u32s(2, 0, &words)
    }
}

pub(crate) fn drain_raw_events(stream: &mut UnixStream) -> Vec<RawEvent> {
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

fn parse_registry_globals(events: &[RawEvent]) -> HashMap<String, Global> {
    events.iter().filter_map(registry_global).collect()
}

fn registry_global(event: &RawEvent) -> Option<(String, Global)> {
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
        Global {
            name,
            interface: iface,
            _version: decode_u32(&payload[ver_off..]),
        },
    ))
}

pub(crate) fn decode_u32(payload: &[u8]) -> u32 {
    u32::from_ne_bytes([payload[0], payload[1], payload[2], payload[3]])
}

impl Server {
    pub(crate) fn send(&mut self, stream: &mut UnixStream, bytes: &[u8]) {
        stream.set_nonblocking(false).expect("blocking write");
        stream.write_all(bytes).expect("write raw wayland bytes");
        stream.flush().expect("flush raw wayland stream");
        self.dispatch_raw();
    }

    pub(crate) fn send_with_fd(
        &mut self,
        stream: &mut UnixStream,
        bytes: &[u8],
        fd: BorrowedFd<'_>,
    ) {
        let fds = [fd];
        let mut cmsg_space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut cmsg = SendAncillaryBuffer::new(&mut cmsg_space);
        assert!(cmsg.push(SendAncillaryMessage::ScmRights(&fds)));
        stream.set_nonblocking(false).expect("blocking sendmsg");
        sendmsg(
            stream.as_fd(),
            &[IoSlice::new(bytes)],
            &mut cmsg,
            SendFlags::empty(),
        )
        .expect("sendmsg with SCM_RIGHTS");
        self.dispatch_raw();
    }

    fn dispatch_raw(&mut self) {
        for _ in 0..3 {
            self.display
                .dispatch_clients(&mut self.state)
                .expect("dispatch server");
            self.display.flush_clients().expect("flush server");
        }
    }

    fn registry(&mut self, stream: &mut UnixStream) -> HashMap<String, Global> {
        self.send(stream, &wl_msg_u32s(1, 1, &[2])); // wl_display::get_registry(2)
        parse_registry_globals(&drain_raw_events(stream))
    }

    pub(crate) fn connect_ime(&mut self) -> (UnixStream, HashMap<String, Global>) {
        let (im_srv, mut im_cli) = UnixStream::pair().expect("ime pair");
        let _im_server_client = self
            .display
            .handle()
            .insert_client(im_srv, Arc::new(ClientState::default()))
            .expect("insert mock IME client");

        let globals = self.registry(&mut im_cli);
        (im_cli, globals)
    }

    pub(crate) fn connect_mock_ime_raw(&mut self) -> (UnixStream, u32) {
        let (mut im_cli, im_globals) = self.connect_ime();
        let seat_g = im_globals.get("wl_seat").expect("wl_seat");
        let im_mgr_g = im_globals
            .get("zwp_input_method_manager_v2")
            .expect("zwp_input_method_manager_v2");

        // Object IDs: 2 = registry, 3 = seat, 4 = zwp_input_method_manager_v2, 5 = zwp_input_method_v2.
        let mut setup = Vec::new();
        setup.extend_from_slice(&seat_g.bind(7, 3));
        setup.extend_from_slice(&im_mgr_g.bind(1, 4));
        setup.extend_from_slice(&wl_msg_u32s(4, 0, &[3, 5])); // get_input_method(seat=3, id=5)
        self.send(&mut im_cli, &setup);
        let _ = drain_raw_events(&mut im_cli);
        assert!(
            self.state.ime.has_input_method(),
            "Mock-IME must be registered as active input method"
        );
        (im_cli, 5)
    }

    pub(crate) fn virtual_keyboard(&mut self, keymap: &VirtualKeymap) -> UnixStream {
        let mut dh = self.display.handle();
        let (srv, mut cli) = UnixStream::pair().expect("vk unix pair");
        let _client = dh
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert privileged vk client");

        // Get registry (2) and enumerate globals.
        let globals = self.registry(&mut cli);
        let seat_name = globals.get("wl_seat").expect("wl_seat global");
        let vk_mgr_name = globals
            .get("zwp_virtual_keyboard_manager_v1")
            .expect("zwp_virtual_keyboard_manager_v1 global");

        // Bind wl_seat (3), zwp_virtual_keyboard_manager_v1 (4), create_virtual_keyboard(seat=3, id=5).
        let mut setup = Vec::new();
        setup.extend_from_slice(&seat_name.bind(7, 3));
        setup.extend_from_slice(&vk_mgr_name.bind(1, 4));
        setup.extend_from_slice(&wl_msg_u32s(4, 0, &[3, 5])); // create_virtual_keyboard(seat=3, id=5)
        self.send(&mut cli, &setup);
        let _ = drain_raw_events(&mut cli);

        let _file = keymap.upload(self, &mut cli, VirtualDevice::Standalone);
        let post_keymap_events = drain_raw_events(&mut cli);
        assert!(
            !post_keymap_events
                .iter()
                .any(|(id, op, _)| *id == 1 && *op == 0),
            "virtual keyboard setup/keymap produced wl_display.error: {post_keymap_events:?}"
        );
        assert!(
            self.state.virtual_keyboards.active_count() > 0,
            "virtual keyboard instance must be registered; post_keymap_events={post_keymap_events:?}, vks={:?}",
            self.state.virtual_keyboards
        );
        cli
    }
}

pub(crate) enum VirtualDevice {
    Standalone,
    ForwardingIme,
    PopupIme,
}

pub(crate) struct VirtualKeymap(String);

impl VirtualKeymap {
    pub(crate) fn new(keymap: &xkb::Keymap) -> Self {
        Self(keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1))
    }

    pub(crate) fn upload(
        &self,
        server: &mut Server,
        cli: &mut UnixStream,
        device: VirtualDevice,
    ) -> File {
        let (id, name, diagnostic) = match device {
            VirtualDevice::Standalone => (5, c"kylver-e2e-vk-keymap", "vk memfd"),
            VirtualDevice::ForwardingIme => (7, c"kylver-e2e-fcitx-vk-keymap", "memfd"),
            VirtualDevice::PopupIme => (9, c"kylver-e2e-vk-keymap", "vk memfd"),
        };
        // Upload keymap via memfd (NUL-terminated, intentionally NOT rewound to offset 0).
        let mut bytes = self.0.as_bytes().to_vec();
        bytes.push(0);
        let fd = memfd_create(name, MemfdFlags::CLOEXEC).expect(diagnostic);
        let mut file = File::from(fd);
        file.write_all(&bytes).expect("write vk keymap");
        let keymap_msg = wl_msg_u32s(
            id,
            0,
            &[
                1, // KeymapFormat::XkbV1
                u32::try_from(bytes.len()).expect("keymap len fits u32"),
            ],
        );

        server.send_with_fd(cli, &keymap_msg, file.as_fd());
        file
    }
}

pub(crate) fn grabbed_key(events: &[RawEvent], grab: u32, key: u32, state: KeyState) -> bool {
    let pressed = u32::from(state == KeyState::Pressed);
    events.iter().any(|(obj, op, payload)| {
        *obj == grab
            && *op == 1
            && payload.len() >= 16
            && decode_u32(&payload[8..]) == key
            && decode_u32(&payload[12..]) == pressed
    })
}
