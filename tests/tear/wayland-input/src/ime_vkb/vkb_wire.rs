// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;

use kylver_compositor::state::ClientState;
use rustix::fs::{MemfdFlags, memfd_create};
use smithay::input::keyboard::xkb;

use kylver_tear_support::wire::{IsolatedCompositor, RawEvent, drain_raw_events, wl_msg_u32s};

#[derive(Clone, Copy)]
pub struct KeyPressArgs {
    pub time: u32,
    pub key: u32,
    pub down: bool,
}

#[derive(Clone, Copy)]
pub struct VkbModMask {
    pub depressed: u32,
    pub latched: u32,
    pub locked: u32,
    pub group: u32,
}

pub struct VkbWireClient {
    pub stream: UnixStream,
    pub vk_id: u32,
    pub keymap_uploaded: bool,
    pub held_keys: BTreeSet<u32>,
    pub display_errors: Vec<RawEvent>,
}

impl VkbWireClient {
    pub fn connect(comp: &mut IsolatedCompositor) -> Self {
        let (_server_client, mut stream) = comp.insert_client(ClientState::default());
        let globals = comp.raw_registry(&mut stream);
        let mut setup = Vec::new();
        setup.extend_from_slice(&globals["wl_seat"].bind(7, 3));
        setup.extend_from_slice(&globals["zwp_virtual_keyboard_manager_v1"].bind(1, 4));
        setup.extend_from_slice(&wl_msg_u32s(4, 0, &[3, 5]));
        comp.send_raw(&mut stream, &setup);
        let _ = drain_raw_events(&mut stream);
        Self {
            stream,
            vk_id: 5,
            keymap_uploaded: false,
            held_keys: BTreeSet::new(),
            display_errors: Vec::new(),
        }
    }

    pub fn upload_keymap(&mut self, comp: &mut IsolatedCompositor, layout: &str) {
        upload_xkb_keymap(comp, &mut self.stream, self.vk_id, layout);
        self.keymap_uploaded = true;
        self.drain(comp);
    }

    pub fn send_key(&mut self, comp: &mut IsolatedCompositor, args: KeyPressArgs) {
        let msg = wl_msg_u32s(self.vk_id, 1, &[args.time, args.key, u32::from(args.down)]);
        comp.send_raw(&mut self.stream, &msg);
        if self.keymap_uploaded {
            if args.down {
                self.held_keys.insert(args.key);
            } else {
                self.held_keys.remove(&args.key);
            }
        }
        self.drain(comp);
    }

    pub fn send_modifiers(&mut self, comp: &mut IsolatedCompositor, mask: VkbModMask) {
        let msg = wl_msg_u32s(
            self.vk_id,
            2,
            &[mask.depressed, mask.latched, mask.locked, mask.group],
        );
        comp.send_raw(&mut self.stream, &msg);
        self.drain(comp);
    }

    pub fn destroy(&mut self, comp: &mut IsolatedCompositor) {
        let msg = wl_msg_u32s(self.vk_id, 3, &[]);
        comp.send_raw(&mut self.stream, &msg);
        self.held_keys.clear();
        self.drain(comp);
    }

    pub fn drain(&mut self, comp: &mut IsolatedCompositor) {
        comp.dispatch();
        for ev in drain_raw_events(&mut self.stream) {
            if ev.0 == 1 && ev.1 == 0 {
                self.display_errors.push(ev);
            }
        }
    }
}

pub fn upload_xkb_keymap(
    comp: &mut IsolatedCompositor,
    stream: &mut UnixStream,
    vk_id: u32,
    layout: &str,
) {
    let keymap_str = compile_xkb_keymap(layout);
    let mut bytes = keymap_str.into_bytes();
    bytes.push(0);
    let fd = memfd_create(c"tear-vkb-keymap", MemfdFlags::CLOEXEC).expect("memfd");
    let mut file = File::from(fd);
    file.write_all(&bytes).expect("write keymap");
    let msg = wl_msg_u32s(vk_id, 0, &[1, u32::try_from(bytes.len()).expect("len")]);
    comp.send_raw_with_fd(stream, &msg, file.as_fd());
}

fn compile_xkb_keymap(layout: &str) -> String {
    let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let keymap =
        xkb::Keymap::new_from_names(&ctx, "", "", layout, "", None, xkb::KEYMAP_COMPILE_NO_FLAGS)
            .expect("compile xkb keymap");
    keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
}
