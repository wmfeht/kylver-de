// SPDX-License-Identifier: MIT

//! Raw Wayland frames for live input methods and malformed text-input requests.
use super::{ClientState, KylverState};
use crate::ime::has_ime_keyboard_grab;
use smithay::reexports::wayland_server::Display;
use std::{os::unix::net::UnixStream, sync::Arc};

pub(super) fn wl_msg_u32s(obj_id: u32, opcode: u16, words: &[u32]) -> Vec<u8> {
    let byte_len = u16::try_from(8 + words.len() * 4).expect("wire msg length fits u16");
    let mut buf = Vec::with_capacity(usize::from(byte_len));
    buf.extend_from_slice(&obj_id.to_ne_bytes());
    buf.extend_from_slice(&((u32::from(byte_len) << 16) | u32::from(opcode)).to_ne_bytes());
    for &w in words {
        buf.extend_from_slice(&w.to_ne_bytes());
    }
    buf
}

fn wl_encode_string(out: &mut Vec<u32>, s: &str) {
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

pub(super) fn wl_bind_msg(name: u32, interface: &str, version: u32, new_id: u32) -> Vec<u8> {
    let mut words = vec![name];
    wl_encode_string(&mut words, interface);
    words.push(version);
    words.push(new_id);
    wl_msg_u32s(2, 0, &words)
}

pub(super) fn drain_raw_events(stream: &mut UnixStream) -> Vec<(u32, u16, Vec<u8>)> {
    let raw = read_available(stream);
    let mut events = Vec::new();
    let mut off = 0;
    while off + 8 <= raw.len() {
        let obj_id = u32::from_ne_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]);
        let size_op = u32::from_ne_bytes([raw[off + 4], raw[off + 5], raw[off + 6], raw[off + 7]]);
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

fn read_available(stream: &mut UnixStream) -> Vec<u8> {
    use std::io::Read;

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

pub(super) fn parse_registry_globals(
    events: &[(u32, u16, Vec<u8>)],
    registry_id: u32,
) -> std::collections::HashMap<String, (u32, u32)> {
    let mut map = std::collections::HashMap::new();
    for (obj_id, opcode, payload) in events {
        if *obj_id != registry_id || *opcode != 0 {
            continue;
        }
        if payload.len() < 8 {
            continue;
        }
        let name = u32::from_ne_bytes([payload[0], payload[1], payload[2], payload[3]]);
        let str_len = u32::from_ne_bytes([payload[4], payload[5], payload[6], payload[7]]) as usize;
        if str_len == 0 || 8 + str_len > payload.len() {
            continue;
        }
        let iface = String::from_utf8_lossy(&payload[8..8 + str_len - 1]).into_owned();
        let padded_len = str_len.div_ceil(4) * 4;
        let ver_off = 8 + padded_len;
        if ver_off + 4 > payload.len() {
            continue;
        }
        let version = u32::from_ne_bytes([
            payload[ver_off],
            payload[ver_off + 1],
            payload[ver_off + 2],
            payload[ver_off + 3],
        ]);
        map.insert(iface, (name, version));
    }
    map
}

pub(super) fn raw_write_and_dispatch(
    stream: &mut UnixStream,
    bytes: &[u8],
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) {
    use std::io::Write;
    stream.set_nonblocking(false).expect("blocking write");
    stream
        .write_all(bytes)
        .expect("write raw wayland wire bytes");
    display.dispatch_clients(state).expect("dispatch server");
    display.flush_clients().expect("flush server");
}

pub(super) struct ImeGlobals {
    seat_name: u32,
    comp_name: u32,
    im_mgr_name: u32,
    vk_mgr_name: u32,
}

impl ImeGlobals {
    pub(super) fn from_registry(globals: &std::collections::HashMap<String, (u32, u32)>) -> Self {
        let (seat_name, _) = *globals.get("wl_seat").expect("wl_seat global");
        let (comp_name, _) = *globals.get("wl_compositor").expect("wl_compositor global");
        let (im_mgr_name, _) = *globals
            .get("zwp_input_method_manager_v2")
            .expect("zwp_input_method_manager_v2 global");
        let (vk_mgr_name, _) = *globals
            .get("zwp_virtual_keyboard_manager_v1")
            .expect("zwp_virtual_keyboard_manager_v1 global");
        Self {
            seat_name,
            comp_name,
            im_mgr_name,
            vk_mgr_name,
        }
    }

    pub(super) fn duplicate_request(&self) -> Vec<u8> {
        let mut dup = Vec::new();
        dup.extend_from_slice(&wl_msg_u32s(1, 1, &[2]));
        dup.extend_from_slice(&wl_bind_msg(self.seat_name, "wl_seat", 7, 3));
        dup.extend_from_slice(&wl_bind_msg(
            self.im_mgr_name,
            "zwp_input_method_manager_v2",
            1,
            4,
        ));
        dup.extend_from_slice(&wl_msg_u32s(4, 0, &[3, 5])); // duplicate get_input_method(3, 5)
        dup
    }

    pub(super) fn setup_ime_and_vk(&self) -> Vec<u8> {
        let Self {
            seat_name,
            comp_name,
            im_mgr_name,
            vk_mgr_name,
        } = *self;
        // Bind seat (3), compositor (4), im_mgr (5), vk_mgr (6), create surface (7),
        // get_input_method (8), create_virtual_keyboard (9).
        let mut setup = Vec::new();
        setup.extend_from_slice(&wl_bind_msg(seat_name, "wl_seat", 7, 3));
        setup.extend_from_slice(&wl_bind_msg(comp_name, "wl_compositor", 6, 4));
        setup.extend_from_slice(&wl_bind_msg(
            im_mgr_name,
            "zwp_input_method_manager_v2",
            1,
            5,
        ));
        setup.extend_from_slice(&wl_bind_msg(
            vk_mgr_name,
            "zwp_virtual_keyboard_manager_v1",
            1,
            6,
        ));
        setup.extend_from_slice(&wl_msg_u32s(4, 0, &[7])); // wl_compositor.create_surface(7)
        setup.extend_from_slice(&wl_msg_u32s(5, 0, &[3, 8])); // get_input_method(seat=3, id=8)
        setup.extend_from_slice(&wl_msg_u32s(6, 0, &[3, 9])); // create_virtual_keyboard(seat=3, id=9)
        setup
    }
}

pub(super) fn assert_locked_ime(
    cli1: &mut UnixStream,
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) {
    let mut locked_im_reqs = Vec::new();
    let mut commit_str_words = Vec::new();
    wl_encode_string(&mut commit_str_words, "injected-secret");
    locked_im_reqs.extend_from_slice(&wl_msg_u32s(8, 0, &commit_str_words)); // commit_string
    let mut preedit_words = Vec::new();
    wl_encode_string(&mut preedit_words, "pre");
    preedit_words.extend_from_slice(&[0, 3]);
    locked_im_reqs.extend_from_slice(&wl_msg_u32s(8, 1, &preedit_words)); // set_preedit_string
    locked_im_reqs.extend_from_slice(&wl_msg_u32s(8, 3, &[0])); // commit
    locked_im_reqs.extend_from_slice(&wl_msg_u32s(8, 4, &[10, 7])); // get_input_popup_surface(10, 7)
    locked_im_reqs.extend_from_slice(&wl_msg_u32s(8, 5, &[11])); // grab_keyboard(11)
    // Release the inert grab (opcode 0) and destroy the inert popup (opcode 0) to confirm no crash.
    locked_im_reqs.extend_from_slice(&wl_msg_u32s(11, 0, &[]));
    locked_im_reqs.extend_from_slice(&wl_msg_u32s(10, 0, &[]));
    raw_write_and_dispatch(cli1, &locked_im_reqs, display, state);
    let grab_reply = drain_raw_events(cli1);

    assert!(
        !has_ime_keyboard_grab(state),
        "grab_keyboard while locked MUST NOT install InputMethodKeyboardGrab"
    );
    assert!(
        state.ime.popups().is_empty(),
        "get_input_popup_surface while locked MUST NOT register an IME popup"
    );
    assert!(
        !grab_reply.iter().any(|(id, _, _)| *id == 11),
        "inert locked grab_keyboard MUST NOT emit keymap/modifiers/repeat_info events"
    );
}

pub(super) fn assert_locked_virtual_keyboard(
    cli1: &mut UnixStream,
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) {
    use std::os::fd::AsFd;

    use rustix::{
        fs::{MemfdFlags, memfd_create},
        io::IoSlice,
        net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg},
    };

    // Send `zwp_virtual_keyboard_v1.keymap(format=1, fd, size=4)`, `key`, and `modifiers`
    // while locked: all MUST be dropped cleanly without error or panic.
    let keymap_fd = memfd_create(c"vk-lock-test", MemfdFlags::CLOEXEC).expect("memfd");
    let keymap_msg = wl_msg_u32s(9, 0, &[1, 4]); // keymap(format=1, size=4) + fd via SCM_RIGHTS
    let fds = [keymap_fd.as_fd()];
    let mut cmsg_space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut cmsg = SendAncillaryBuffer::new(&mut cmsg_space);
    assert!(cmsg.push(SendAncillaryMessage::ScmRights(&fds)));
    cli1.set_nonblocking(false).expect("blocking");
    sendmsg(
        cli1.as_fd(),
        &[IoSlice::new(&keymap_msg)],
        &mut cmsg,
        SendFlags::empty(),
    )
    .expect("sendmsg keymap with fd");

    let mut vk_reqs = Vec::new();
    vk_reqs.extend_from_slice(&wl_msg_u32s(9, 1, &[100, 30, 1])); // key
    vk_reqs.extend_from_slice(&wl_msg_u32s(9, 2, &[1, 0, 0, 0])); // modifiers
    raw_write_and_dispatch(cli1, &vk_reqs, display, state);
    let vk_events = drain_raw_events(cli1);
    assert!(
        !vk_events.iter().any(|(id, op, _)| *id == 1 && *op == 0),
        "locked virtual keyboard key/modifiers/keymap must be dropped without wl_display.error"
    );
}

pub(super) fn bind_test_ime(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> (UnixStream, smithay::reexports::wayland_server::Client, u32) {
    let mut dh = display.handle();
    // 1. Bind a privileged IME daemon so `TextInputManagerState` actually processes requests.
    let (im_srv, mut im_cli) = UnixStream::pair().expect("im pair");
    let im_server_client = dh
        .insert_client(im_srv, Arc::new(ClientState::default()))
        .expect("insert im client");
    raw_write_and_dispatch(&mut im_cli, &wl_msg_u32s(1, 1, &[2]), display, state);
    let im_globals = parse_registry_globals(&drain_raw_events(&mut im_cli), 2);
    let (seat_name, _) = *im_globals.get("wl_seat").expect("wl_seat");
    let (im_mgr_name, _) = *im_globals
        .get("zwp_input_method_manager_v2")
        .expect("im_mgr");
    let mut im_setup = Vec::new();
    im_setup.extend_from_slice(&wl_bind_msg(seat_name, "wl_seat", 7, 3));
    im_setup.extend_from_slice(&wl_bind_msg(
        im_mgr_name,
        "zwp_input_method_manager_v2",
        1,
        4,
    ));
    im_setup.extend_from_slice(&wl_msg_u32s(4, 0, &[3, 5])); // get_input_method(seat=3, id=5)
    raw_write_and_dispatch(&mut im_cli, &im_setup, display, state);

    (im_cli, im_server_client, seat_name)
}

pub(super) fn create_ime_popup(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> UnixStream {
    let mut dh = display.handle();
    // Connect raw IME daemon, create a popup surface, verify it is tracked, then destroy it.
    let (im_srv, mut im_cli) = UnixStream::pair().expect("im pair");
    let _im = dh
        .insert_client(im_srv, Arc::new(ClientState::default()))
        .expect("insert im");
    raw_write_and_dispatch(&mut im_cli, &wl_msg_u32s(1, 1, &[2]), display, state);
    let globals = parse_registry_globals(&drain_raw_events(&mut im_cli), 2);
    let (seat_name, _) = *globals.get("wl_seat").expect("wl_seat");
    let (comp_name, _) = *globals.get("wl_compositor").expect("wl_compositor");
    let (im_mgr_name, _) = *globals.get("zwp_input_method_manager_v2").expect("im_mgr");

    let mut create_popup = Vec::new();
    create_popup.extend_from_slice(&wl_bind_msg(seat_name, "wl_seat", 7, 3));
    create_popup.extend_from_slice(&wl_bind_msg(comp_name, "wl_compositor", 6, 4));
    create_popup.extend_from_slice(&wl_bind_msg(
        im_mgr_name,
        "zwp_input_method_manager_v2",
        1,
        5,
    ));
    create_popup.extend_from_slice(&wl_msg_u32s(4, 0, &[6])); // create_surface(6)
    create_popup.extend_from_slice(&wl_msg_u32s(5, 0, &[3, 7])); // get_input_method(3, 7)
    create_popup.extend_from_slice(&wl_msg_u32s(7, 4, &[8, 6])); // get_input_popup_surface(8, 6)
    raw_write_and_dispatch(&mut im_cli, &create_popup, display, state);

    im_cli
}

pub(super) fn install_ime_grab(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> UnixStream {
    let mut dh = display.handle();
    // Connect an unsandboxed IME client and install an active `grab_keyboard`.
    let (ime_srv, mut ime_cli) = UnixStream::pair().expect("ime socket pair");
    let _ime_client = dh
        .insert_client(ime_srv, Arc::new(ClientState::default()))
        .expect("insert ime client");
    let get_reg = wl_msg_u32s(1, 1, &[2]);
    raw_write_and_dispatch(&mut ime_cli, &get_reg, display, state);
    let globals = parse_registry_globals(&drain_raw_events(&mut ime_cli), 2);
    let (seat_name, _) = *globals.get("wl_seat").expect("wl_seat");
    let (im_mgr_name, _) = *globals
        .get("zwp_input_method_manager_v2")
        .expect("zwp_input_method_manager_v2");

    let mut setup = Vec::new();
    setup.extend_from_slice(&wl_bind_msg(seat_name, "wl_seat", 7, 3));
    setup.extend_from_slice(&wl_bind_msg(
        im_mgr_name,
        "zwp_input_method_manager_v2",
        1,
        4,
    ));
    setup.extend_from_slice(&wl_msg_u32s(4, 0, &[3, 5])); // get_input_method(seat=3, id=5)
    setup.extend_from_slice(&wl_msg_u32s(5, 5, &[6])); // grab_keyboard(id=6)
    raw_write_and_dispatch(&mut ime_cli, &setup, display, state);
    let _ = drain_raw_events(&mut ime_cli);
    assert!(
        has_ime_keyboard_grab(state),
        "IME keyboard grab must be active before XF86 key injection"
    );

    ime_cli
}
