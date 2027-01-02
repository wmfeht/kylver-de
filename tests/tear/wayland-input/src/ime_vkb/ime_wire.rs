// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;

use kylver_compositor::state::ClientState;
use rustix::fs::{MemfdFlags, memfd_create};

use super::vkb_wire::{KeyPressArgs, upload_xkb_keymap};
use kylver_tear_support::wire::{
    IsolatedCompositor, RawEvent, WireGlobal, decode_u32, drain_raw_events, wl_encode_string,
    wl_msg_u32s,
};

pub struct CompositionSpec<'a> {
    pub preedit: Option<&'a str>,
    pub commit: Option<&'a str>,
    pub delete_before: u32,
    pub delete_after: u32,
}

pub struct ImeWireClient {
    pub stream: UnixStream,
    next_id: u32,
    pub im_id: u32,
    pub vk_id: u32,
    pub grab_id: Option<u32>,
    pub popup_id: Option<u32>,
    pub popup_surface_id: Option<u32>,
    pub popup_file: Option<File>,
    pub active: bool,
    pub done_serial: u32,
    pub unavailable: bool,
    pub grabbed_keys: Vec<(u32, bool)>,
    pub display_errors: Vec<RawEvent>,
}

impl ImeWireClient {
    pub fn connect(comp: &mut IsolatedCompositor, with_vk: bool) -> Self {
        let (_server_client, mut stream) = comp.insert_client(ClientState::default());
        let globals = comp.raw_registry(&mut stream);
        let (setup, im_id, vk_id, next_id) = build_ime_setup(&globals, with_vk);
        comp.send_raw(&mut stream, &setup);

        let mut client = Self {
            stream,
            next_id,
            im_id,
            vk_id,
            grab_id: None,
            popup_id: None,
            popup_surface_id: None,
            popup_file: None,
            active: false,
            done_serial: 0,
            unavailable: false,
            grabbed_keys: Vec::new(),
            display_errors: Vec::new(),
        };
        if with_vk {
            upload_xkb_keymap(comp, &mut client.stream, client.vk_id, "us");
        }
        client.drain(comp);
        client
    }

    fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub fn grab_keyboard(&mut self, comp: &mut IsolatedCompositor) {
        if self.grab_id.is_some() {
            return;
        }
        let id = self.alloc_id();
        comp.send_raw(&mut self.stream, &wl_msg_u32s(self.im_id, 5, &[id]));
        self.grab_id = Some(id);
        self.drain(comp);
    }

    pub fn release_keyboard_grab(&mut self, comp: &mut IsolatedCompositor) {
        if let Some(grab_id) = self.grab_id.take() {
            comp.send_raw(&mut self.stream, &wl_msg_u32s(grab_id, 0, &[]));
            self.drain(comp);
        }
    }

    pub fn create_popup(&mut self, comp: &mut IsolatedCompositor, size: (u32, u32)) {
        self.destroy_popup(comp);
        let (width, height) = size;
        let surf_id = self.alloc_id();
        let popup_id = self.alloc_id();
        let pool_id = self.alloc_id();
        let buf_id = self.alloc_id();

        let mut init = Vec::new();
        init.extend_from_slice(&wl_msg_u32s(4, 0, &[surf_id]));
        init.extend_from_slice(&wl_msg_u32s(self.im_id, 4, &[popup_id, surf_id]));
        comp.send_raw(&mut self.stream, &init);

        let stride = width * 4;
        let byte_len = (stride * height) as usize;
        let fd = memfd_create(c"tear-ime-popup", MemfdFlags::CLOEXEC).expect("popup memfd");
        let mut file = File::from(fd);
        file.write_all(&vec![0xaa_u8; byte_len])
            .expect("write popup shm");
        let pool_msg = wl_msg_u32s(5, 0, &[pool_id, byte_len as u32]);
        comp.send_raw_with_fd(&mut self.stream, &pool_msg, file.as_fd());

        let mut commit = Vec::new();
        commit.extend_from_slice(&wl_msg_u32s(
            pool_id,
            0,
            &[buf_id, 0, width, height, stride, 0],
        ));
        commit.extend_from_slice(&wl_msg_u32s(surf_id, 1, &[buf_id, 0, 0]));
        commit.extend_from_slice(&wl_msg_u32s(surf_id, 2, &[0, 0, width, height]));
        commit.extend_from_slice(&wl_msg_u32s(surf_id, 6, &[]));
        comp.send_raw(&mut self.stream, &commit);

        self.popup_surface_id = Some(surf_id);
        self.popup_id = Some(popup_id);
        self.popup_file = Some(file);
        self.drain(comp);
    }

    pub fn destroy_popup(&mut self, comp: &mut IsolatedCompositor) {
        let mut msg = Vec::new();
        if let Some(pid) = self.popup_id.take() {
            msg.extend_from_slice(&wl_msg_u32s(pid, 0, &[]));
        }
        if let Some(sid) = self.popup_surface_id.take() {
            msg.extend_from_slice(&wl_msg_u32s(sid, 0, &[]));
        }
        self.popup_file = None;
        if !msg.is_empty() {
            comp.send_raw(&mut self.stream, &msg);
            self.drain(comp);
        }
    }

    pub fn commit_composition(
        &mut self,
        comp: &mut IsolatedCompositor,
        spec: &CompositionSpec<'_>,
    ) {
        let mut msg = Vec::new();
        if spec.delete_before > 0 || spec.delete_after > 0 {
            msg.extend_from_slice(&wl_msg_u32s(
                self.im_id,
                2,
                &[spec.delete_before, spec.delete_after],
            ));
        }
        if let Some(text) = spec.commit {
            let mut words = Vec::new();
            wl_encode_string(&mut words, text);
            msg.extend_from_slice(&wl_msg_u32s(self.im_id, 0, &words));
        }
        if let Some(text) = spec.preedit {
            let mut words = Vec::new();
            wl_encode_string(&mut words, text);
            let len = i32::try_from(text.len()).unwrap_or(0) as u32;
            words.push(0);
            words.push(len);
            msg.extend_from_slice(&wl_msg_u32s(self.im_id, 1, &words));
        }
        msg.extend_from_slice(&wl_msg_u32s(self.im_id, 3, &[self.done_serial]));
        comp.send_raw(&mut self.stream, &msg);
        self.drain(comp);
    }

    pub fn send_vk_key(&mut self, comp: &mut IsolatedCompositor, args: KeyPressArgs) {
        if self.vk_id == 0 {
            return;
        }
        let msg = wl_msg_u32s(self.vk_id, 1, &[args.time, args.key, u32::from(args.down)]);
        comp.send_raw(&mut self.stream, &msg);
        self.drain(comp);
    }

    pub fn drain(&mut self, comp: &mut IsolatedCompositor) {
        comp.dispatch();
        for ev in drain_raw_events(&mut self.stream) {
            self.handle_event(ev);
        }
    }

    fn handle_event(&mut self, ev: RawEvent) {
        let (obj, op, payload) = ev;
        if obj == 1 && op == 0 {
            self.display_errors.push((obj, op, payload));
            return;
        }
        if obj == self.im_id {
            self.handle_im_event(op);
            return;
        }
        self.handle_grab_event(obj, op, &payload);
    }

    fn handle_im_event(&mut self, op: u16) {
        match op {
            0 => self.active = true,
            1 => self.active = false,
            5 => self.done_serial = self.done_serial.wrapping_add(1),
            6 => self.unavailable = true,
            _ => {}
        }
    }

    fn handle_grab_event(&mut self, obj: u32, op: u16, payload: &[u8]) {
        if self.grab_id != Some(obj) || op != 1 {
            return;
        }
        if payload.len() < 16 {
            return;
        }
        let key = decode_u32(&payload[8..]);
        let pressed = decode_u32(&payload[12..]) == 1;
        self.grabbed_keys.push((key, pressed));
    }
}

fn build_ime_setup(
    globals: &HashMap<String, WireGlobal>,
    with_vk: bool,
) -> (Vec<u8>, u32, u32, u32) {
    let mut setup = Vec::new();
    setup.extend_from_slice(&globals["wl_seat"].bind(7, 3));
    setup.extend_from_slice(&globals["wl_compositor"].bind(6, 4));
    setup.extend_from_slice(&globals["wl_shm"].bind(1, 5));
    setup.extend_from_slice(&globals["zwp_input_method_manager_v2"].bind(1, 6));
    if with_vk {
        setup.extend_from_slice(&globals["zwp_virtual_keyboard_manager_v1"].bind(1, 7));
        setup.extend_from_slice(&wl_msg_u32s(6, 0, &[3, 8]));
        setup.extend_from_slice(&wl_msg_u32s(7, 0, &[3, 9]));
        (setup, 8, 9, 10)
    } else {
        setup.extend_from_slice(&wl_msg_u32s(6, 0, &[3, 7]));
        (setup, 7, 0, 8)
    }
}
