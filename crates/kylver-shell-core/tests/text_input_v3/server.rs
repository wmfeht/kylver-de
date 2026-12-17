// SPDX-License-Identifier: MIT

//! In-process compositor for the text-input and touch wire tests.

use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RecordedTextInputRequest {
    Destroy,
    Enable,
    Disable,
    SetContentType {
        hint: u32,
        purpose: u32,
    },
    SetCursorRectangle {
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    },
    Commit,
}

pub(super) struct TouchSample {
    pub(super) slot: i32,
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) time_ms: u32,
}

/// Object IDs on the mock connection are distinct from registry names and serials.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct WireId(u32);

const DISPLAY: WireId = WireId(1);

struct WireRequest {
    object_id: WireId,
    opcode: u16,
    payload: Vec<u8>,
}

impl WireRequest {
    fn matches(&self, target: Option<WireId>, opcode: u16, min_bytes: usize) -> bool {
        Some(self.object_id) == target && self.opcode == opcode && self.payload.len() >= min_bytes
    }

    fn new_id(&self) -> WireId {
        WireId(Self::decode_u32(&self.payload, 0))
    }

    fn text_input_request(&self) -> Option<RecordedTextInputRequest> {
        use RecordedTextInputRequest as Request;
        let payload = &self.payload;
        match self.opcode {
            0 => Some(Request::Destroy),
            1 => Some(Request::Enable),
            2 => Some(Request::Disable),
            5 if payload.len() >= 8 => Some(Request::SetContentType {
                hint: Self::decode_u32(payload, 0),
                purpose: Self::decode_u32(payload, 4),
            }),
            6 if payload.len() >= 16 => Some(Request::SetCursorRectangle {
                x: Self::decode_i32(payload, 0),
                y: Self::decode_i32(payload, 4),
                width: Self::decode_i32(payload, 8),
                height: Self::decode_i32(payload, 12),
            }),
            7 => Some(Request::Commit),
            _ => None,
        }
    }

    fn decode_u32(payload: &[u8], off: usize) -> u32 {
        u32::from_ne_bytes([
            payload[off],
            payload[off + 1],
            payload[off + 2],
            payload[off + 3],
        ])
    }

    fn decode_i32(payload: &[u8], off: usize) -> i32 {
        Self::decode_u32(payload, off).cast_signed()
    }

    fn decode_string(payload: &[u8], off: usize) -> Option<(String, usize)> {
        if off + 4 > payload.len() {
            return None;
        }
        let len = Self::decode_u32(payload, off) as usize;
        if len == 0 {
            return Some((String::new(), off + 4));
        }
        let padded = len.div_ceil(4) * 4;
        if off + 4 + padded > payload.len() {
            return None;
        }
        let s = String::from_utf8_lossy(&payload[off + 4..off + 4 + len - 1]).into_owned();
        Some((s, off + 4 + padded))
    }
}

pub(super) struct MockWaylandServer {
    stream: UnixStream,
    rx_buf: Vec<u8>,
    registry_id: Option<WireId>,
    compositor_id: Option<WireId>,
    seat_id: Option<WireId>,
    touch_id: Option<WireId>,
    ti_mgr_id: Option<WireId>,
    text_input_id: Option<WireId>,
    pub(super) surfaces: Vec<WireId>,
    pub(super) text_input_requests: Vec<RecordedTextInputRequest>,
    next_serial: u32,
}

impl MockWaylandServer {
    pub(super) fn new(stream: UnixStream) -> Self {
        stream
            .set_nonblocking(true)
            .expect("set mock Wayland server socket non-blocking");
        Self {
            stream,
            rx_buf: Vec::new(),
            registry_id: None,
            compositor_id: None,
            seat_id: None,
            touch_id: None,
            ti_mgr_id: None,
            text_input_id: None,
            surfaces: Vec::new(),
            text_input_requests: Vec::new(),
            next_serial: 1,
        }
    }

    fn next_serial(&mut self) -> u32 {
        let s = self.next_serial;
        self.next_serial = self.next_serial.wrapping_add(1);
        s
    }

    fn write_msg(&mut self, obj_id: WireId, opcode: u16, words: &[u32]) {
        let byte_len = u16::try_from(8 + words.len() * 4).expect("wire message fits u16");
        let mut buf = Vec::with_capacity(usize::from(byte_len));
        buf.extend_from_slice(&obj_id.0.to_ne_bytes());
        buf.extend_from_slice(&((u32::from(byte_len) << 16) | u32::from(opcode)).to_ne_bytes());
        for &w in words {
            buf.extend_from_slice(&w.to_ne_bytes());
        }
        self.stream
            .set_nonblocking(false)
            .expect("blocking server write");
        self.stream.write_all(&buf).expect("write wire event");
        self.stream.flush().expect("flush wire event");
        self.stream
            .set_nonblocking(true)
            .expect("restore non-blocking server socket");
    }

    fn push_nullable_string(out: &mut Vec<u32>, text: Option<&str>) {
        let Some(s) = text else {
            out.push(0);
            return;
        };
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

    fn wl_fixed(val: f64) -> u32 {
        let fixed = (val * 256.0).round() as i32;
        fixed.cast_unsigned()
    }

    fn advertise_globals(&mut self, registry_id: WireId) {
        let globals: &[(u32, &str, u32)] = &[
            (1, "wl_compositor", 6),
            (2, "wl_seat", 7),
            (3, "zwp_text_input_manager_v3", 1),
            (4, "kylver_shell_manager_v1", 5),
        ];
        for &(name, iface, version) in globals {
            let mut words = vec![name];
            Self::push_nullable_string(&mut words, Some(iface));
            words.push(version);
            self.write_msg(registry_id, 0, &words); // wl_registry::global
        }
    }

    pub(super) fn dispatch_incoming(&mut self) -> bool {
        let alive = self.read_available();
        // Drain complete requests even on EOF, keeping partial messages for the next read.
        for request in self.take_requests() {
            self.dispatch_request(request);
        }
        alive
    }

    fn read_available(&mut self) -> bool {
        let mut chunk = [0_u8; 4096];
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => return false,
                Ok(n) => self.rx_buf.extend_from_slice(&chunk[..n]),
                Err(err) => return err.kind() == std::io::ErrorKind::WouldBlock,
            }
        }
    }

    fn take_requests(&mut self) -> Vec<WireRequest> {
        let mut messages = Vec::new();
        let mut off = 0;
        while off + 8 <= self.rx_buf.len() {
            let obj_id = WireRequest::decode_u32(&self.rx_buf, off);
            let size_op = WireRequest::decode_u32(&self.rx_buf, off + 4);
            let size = (size_op >> 16) as usize;
            let opcode = (size_op & 0xffff) as u16;
            if size < 8 || off + size > self.rx_buf.len() {
                break;
            }
            messages.push(WireRequest {
                object_id: WireId(obj_id),
                opcode,
                payload: self.rx_buf[off + 8..off + size].to_vec(),
            });
            off += size;
        }
        if off > 0 {
            self.rx_buf.drain(..off);
        }
        messages
    }

    fn dispatch_request(&mut self, request: WireRequest) {
        if request.object_id == DISPLAY {
            self.display_request(&request);
        } else if request.matches(self.registry_id, 0, 12) {
            self.bind_global(&request.payload);
        } else if request.matches(self.compositor_id, 0, 4) {
            // wl_compositor::create_surface(new_id)
            self.surfaces.push(request.new_id());
        } else if request.matches(self.seat_id, 2, 4) {
            // wl_seat::get_touch(new_id)
            self.touch_id = Some(request.new_id());
        } else if request.matches(self.ti_mgr_id, 1, 8) {
            // zwp_text_input_manager_v3::get_text_input(new_id, seat)
            self.text_input_id = Some(request.new_id());
        } else if Some(request.object_id) == self.text_input_id
            && let Some(recorded) = request.text_input_request()
        {
            self.text_input_requests.push(recorded);
        }
    }

    fn display_request(&mut self, request: &WireRequest) {
        let payload = &request.payload;
        match request.opcode {
            0 if payload.len() >= 4 => {
                // wl_display::sync(callback_id)
                let cb_id = WireId(WireRequest::decode_u32(payload, 0));
                self.write_msg(cb_id, 0, &[0]); // wl_callback::done(0)
                self.write_msg(DISPLAY, 1, &[cb_id.0]); // wl_display::delete_id(cb_id)
            }
            1 if payload.len() >= 4 => {
                // wl_display::get_registry(registry_id)
                let reg_id = WireId(WireRequest::decode_u32(payload, 0));
                self.registry_id = Some(reg_id);
                self.advertise_globals(reg_id);
            }
            _ => {}
        }
    }

    fn bind_global(&mut self, payload: &[u8]) {
        let _name = WireRequest::decode_u32(payload, 0);
        if let Some((iface, next_off)) = WireRequest::decode_string(payload, 4)
            && next_off + 8 <= payload.len()
        {
            let _version = WireRequest::decode_u32(payload, next_off);
            let new_id = WireId(WireRequest::decode_u32(payload, next_off + 4));
            match iface.as_str() {
                "wl_compositor" => self.compositor_id = Some(new_id),
                "wl_seat" => {
                    self.seat_id = Some(new_id);
                    // Advertise Pointer (1) | Keyboard (2) | Touch (4) = 7.
                    self.write_msg(new_id, 0, &[7]);
                }
                "zwp_text_input_manager_v3" => self.ti_mgr_id = Some(new_id),
                _ => {}
            }
        }
    }

    pub(super) fn send_ti_enter(&mut self, surface_id: WireId) {
        let ti = self.text_input_id.expect("zwp_text_input_v3 bound");
        self.write_msg(ti, 0, &[surface_id.0]);
    }

    pub(super) fn send_ti_leave(&mut self, surface_id: WireId) {
        let ti = self.text_input_id.expect("zwp_text_input_v3 bound");
        self.write_msg(ti, 1, &[surface_id.0]);
    }

    pub(super) fn send_ti_preedit(
        &mut self,
        text: Option<&str>,
        cursor_begin: i32,
        cursor_end: i32,
    ) {
        let ti = self.text_input_id.expect("zwp_text_input_v3 bound");
        let mut words = Vec::new();
        Self::push_nullable_string(&mut words, text);
        words.push(cursor_begin.cast_unsigned());
        words.push(cursor_end.cast_unsigned());
        self.write_msg(ti, 2, &words);
    }

    pub(super) fn send_ti_commit(&mut self, text: Option<&str>) {
        let ti = self.text_input_id.expect("zwp_text_input_v3 bound");
        let mut words = Vec::new();
        Self::push_nullable_string(&mut words, text);
        self.write_msg(ti, 3, &words);
    }

    pub(super) fn send_ti_delete_surrounding(&mut self, before_length: u32, after_length: u32) {
        let ti = self.text_input_id.expect("zwp_text_input_v3 bound");
        self.write_msg(ti, 4, &[before_length, after_length]);
    }

    pub(super) fn send_ti_done(&mut self, serial: u32) {
        let ti = self.text_input_id.expect("zwp_text_input_v3 bound");
        self.write_msg(ti, 5, &[serial]);
    }

    pub(super) fn send_touch_down(&mut self, surface_id: WireId, sample: TouchSample) {
        let TouchSample {
            slot,
            x,
            y,
            time_ms,
        } = sample;
        let touch = self.touch_id.expect("wl_touch bound");
        let serial = self.next_serial();
        self.write_msg(
            touch,
            0,
            &[
                serial,
                time_ms,
                surface_id.0,
                slot.cast_unsigned(),
                Self::wl_fixed(x),
                Self::wl_fixed(y),
            ],
        );
    }

    pub(super) fn send_touch_up(&mut self, slot: i32, time_ms: u32) {
        let touch = self.touch_id.expect("wl_touch bound");
        let serial = self.next_serial();
        self.write_msg(touch, 1, &[serial, time_ms, slot.cast_unsigned()]);
    }

    pub(super) fn send_touch_motion(&mut self, sample: TouchSample) {
        let TouchSample {
            slot,
            x,
            y,
            time_ms,
        } = sample;
        let touch = self.touch_id.expect("wl_touch bound");
        self.write_msg(
            touch,
            2,
            &[
                time_ms,
                slot.cast_unsigned(),
                Self::wl_fixed(x),
                Self::wl_fixed(y),
            ],
        );
    }

    pub(super) fn send_touch_frame(&mut self) {
        let touch = self.touch_id.expect("wl_touch bound");
        self.write_msg(touch, 3, &[]);
    }

    pub(super) fn send_touch_cancel(&mut self) {
        let touch = self.touch_id.expect("wl_touch bound");
        self.write_msg(touch, 4, &[]);
    }
}
