// SPDX-License-Identifier: MIT

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use xkbcommon::xkb;

use crate::portal_wayland::{VirtualInputCommand, VirtualPointerAxis, VirtualPointerAxisSource};

pub const DEVICE_TYPE_KEYBOARD: u32 = 1;
pub const DEVICE_TYPE_POINTER: u32 = 2;
pub const DEVICE_TYPE_TOUCHSCREEN: u32 = 4;
pub const AVAILABLE_DEVICE_TYPES: u32 =
    DEVICE_TYPE_KEYBOARD | DEVICE_TYPE_POINTER | DEVICE_TYPE_TOUCHSCREEN;

const EVDEV_BTN_LEFT: u32 = 0x110;
const EVDEV_KEY_LEFTSHIFT: u32 = 42;
const EVDEV_KEY_RIGHTSHIFT: u32 = 54;
const XK_SHIFT_L: u32 = 0xffe1;
const XK_SHIFT_R: u32 = 0xffe2;
const XKB_EVDEV_OFFSET: u32 = 8;
const DEFAULT_DESKTOP_EXTENT: (u32, u32) = (1920, 1080);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamRegion {
    pub node_id: u32,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub mapping_id: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum NormalizedInputEvent {
    PointerMotion {
        time_ms: u32,
        dx: f64,
        dy: f64,
    },
    PointerMotionAbsolute {
        time_ms: u32,
        stream_id: u32,
        x: f64,
        y: f64,
    },
    PointerButton {
        time_ms: u32,
        button: u32,
        pressed: bool,
    },
    PointerAxis {
        time_ms: u32,
        dx: f64,
        dy: f64,
        source: VirtualPointerAxisSource,
        finish: bool,
    },
    PointerAxisDiscrete {
        time_ms: u32,
        axis: VirtualPointerAxis,
        steps: i32,
    },
    PointerAxisStop {
        time_ms: u32,
        stop_x: bool,
        stop_y: bool,
    },
    PointerFrame,
    KeyboardKeycode {
        time_ms: u32,
        evdev_keycode: u32,
        pressed: bool,
    },
    KeyboardKeysym {
        time_ms: u32,
        keysym: u32,
        pressed: bool,
    },
    TouchDown {
        time_ms: u32,
        stream_id: u32,
        slot: u32,
        x: f64,
        y: f64,
    },
    TouchMotion {
        time_ms: u32,
        stream_id: u32,
        slot: u32,
        x: f64,
        y: f64,
    },
    TouchUp {
        time_ms: u32,
        slot: u32,
    },
    TouchCancel {
        time_ms: u32,
        slot: u32,
    },
}

#[derive(Clone)]
pub struct KeysymMapper {
    keymap_bytes: Arc<[u8]>,
    map: HashMap<u32, (u32, bool)>,
}

impl std::fmt::Debug for KeysymMapper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeysymMapper")
            .field("keymap_len", &self.keymap_bytes.len())
            .field("keysym_entries", &self.map.len())
            .finish()
    }
}

impl KeysymMapper {
    #[must_use]
    pub fn default_us() -> Self {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_names(
            &context,
            "evdev",
            "pc105",
            "us",
            "",
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        );
        let Some(keymap) = keymap else {
            return Self {
                keymap_bytes: Arc::from([]),
                map: HashMap::new(),
            };
        };
        let mut text = keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
        if !text.ends_with('\0') {
            text.push('\0');
        }
        let mut map = HashMap::new();
        let min_kc = keymap.min_keycode().raw();
        let max_kc = keymap.max_keycode().raw();
        for level in 0..=1_u32 {
            let needs_shift = level == 1;
            for raw_kc in min_kc..=max_kc {
                let Some(evdev_kc) = raw_kc.checked_sub(XKB_EVDEV_OFFSET) else {
                    continue;
                };
                for &sym in keymap.key_get_syms_by_level(xkb::Keycode::new(raw_kc), 0, level) {
                    let raw_sym = sym.raw();
                    if raw_sym != 0 {
                        map.entry(raw_sym).or_insert((evdev_kc, needs_shift));
                    }
                }
            }
        }
        Self {
            keymap_bytes: Arc::from(text.into_bytes()),
            map,
        }
    }

    #[must_use]
    pub fn keymap_bytes(&self) -> Arc<[u8]> {
        Arc::clone(&self.keymap_bytes)
    }

    #[must_use]
    pub fn lookup(&self, keysym: u32) -> Option<(u32, bool)> {
        self.map.get(&keysym).copied()
    }
}

pub struct RemoteInputTranslator {
    granted_devices: u32,
    streams: Vec<StreamRegion>,
    desktop_origin: (i32, i32),
    desktop_extent: (u32, u32),
    keysym_mapper: KeysymMapper,
    pressed_buttons: HashSet<u32>,
    pressed_keys: HashSet<u32>,
    auto_shifted_keysyms: HashSet<u32>,
    explicit_shift_left: bool,
    explicit_shift_right: bool,
    shift_synthesized: bool,
    primary_touch: Option<u32>,
    pointer_left_held: bool,
    touch_left_held: bool,
}

impl RemoteInputTranslator {
    #[must_use]
    pub fn new(
        granted_devices: u32,
        streams: Vec<StreamRegion>,
        fallback_extent: (u32, u32),
        keysym_mapper: KeysymMapper,
    ) -> Self {
        let (desktop_origin, desktop_extent) = compute_desktop_bounds(&streams, fallback_extent);
        Self {
            granted_devices,
            streams,
            desktop_origin,
            desktop_extent,
            keysym_mapper,
            pressed_buttons: HashSet::new(),
            pressed_keys: HashSet::new(),
            auto_shifted_keysyms: HashSet::new(),
            explicit_shift_left: false,
            explicit_shift_right: false,
            shift_synthesized: false,
            primary_touch: None,
            pointer_left_held: false,
            touch_left_held: false,
        }
    }

    #[must_use]
    pub const fn granted_devices(&self) -> u32 {
        self.granted_devices
    }

    #[must_use]
    pub fn streams(&self) -> &[StreamRegion] {
        &self.streams
    }

    #[must_use]
    pub const fn desktop_extent(&self) -> (u32, u32) {
        self.desktop_extent
    }

    #[must_use]
    pub fn keymap_bytes(&self) -> Arc<[u8]> {
        self.keysym_mapper.keymap_bytes()
    }

    pub fn translate(&mut self, event: NormalizedInputEvent) -> Vec<VirtualInputCommand> {
        let mut out = Vec::new();
        match event {
            NormalizedInputEvent::PointerMotion { time_ms, dx, dy } => {
                if self.allows_pointer() && dx.is_finite() && dy.is_finite() {
                    out.push(VirtualInputCommand::PointerMotion { time_ms, dx, dy });
                }
            }
            NormalizedInputEvent::PointerMotionAbsolute {
                time_ms,
                stream_id,
                x,
                y,
            } => {
                if self.allows_pointer()
                    && let Some((abs_x, abs_y, x_ext, y_ext)) = self.map_absolute(stream_id, x, y)
                {
                    out.push(VirtualInputCommand::PointerMotionAbsolute {
                        time_ms,
                        x: abs_x,
                        y: abs_y,
                        x_extent: x_ext,
                        y_extent: y_ext,
                    });
                }
            }
            NormalizedInputEvent::PointerButton {
                time_ms,
                button,
                pressed,
            } => {
                if self.allows_pointer() {
                    self.push_button(&mut out, time_ms, button, pressed);
                }
            }
            NormalizedInputEvent::PointerAxis {
                time_ms,
                dx,
                dy,
                source,
                finish,
            } => {
                self.push_axis(&mut out, time_ms, dx, dy, source, finish);
            }
            NormalizedInputEvent::PointerAxisDiscrete {
                time_ms,
                axis,
                steps,
            } => {
                if self.allows_pointer() && steps != 0 {
                    out.push(VirtualInputCommand::PointerAxisSource {
                        source: VirtualPointerAxisSource::Wheel,
                    });
                    out.push(VirtualInputCommand::PointerAxisDiscrete {
                        time_ms,
                        axis,
                        value: f64::from(steps) * 15.0,
                        discrete: steps,
                    });
                }
            }
            NormalizedInputEvent::PointerAxisStop {
                time_ms,
                stop_x,
                stop_y,
            } => {
                if self.allows_pointer() {
                    if stop_x {
                        out.push(VirtualInputCommand::PointerAxisStop {
                            time_ms,
                            axis: VirtualPointerAxis::Horizontal,
                        });
                    }
                    if stop_y {
                        out.push(VirtualInputCommand::PointerAxisStop {
                            time_ms,
                            axis: VirtualPointerAxis::Vertical,
                        });
                    }
                }
            }
            NormalizedInputEvent::PointerFrame => {
                if self.allows_pointer() || self.allows_touch() {
                    out.push(VirtualInputCommand::PointerFrame);
                }
            }
            NormalizedInputEvent::KeyboardKeycode {
                time_ms,
                evdev_keycode,
                pressed,
            } => {
                if self.allows_keyboard() {
                    if evdev_keycode == EVDEV_KEY_LEFTSHIFT || evdev_keycode == EVDEV_KEY_RIGHTSHIFT
                    {
                        self.push_explicit_shift(&mut out, time_ms, evdev_keycode, pressed);
                    } else {
                        self.push_key(&mut out, time_ms, evdev_keycode, pressed);
                        if !pressed {
                            self.clear_auto_shifted_for_keycode(&mut out, time_ms, evdev_keycode);
                        }
                    }
                }
            }
            NormalizedInputEvent::KeyboardKeysym {
                time_ms,
                keysym,
                pressed,
            } => {
                if self.allows_keyboard() {
                    self.push_keysym(&mut out, time_ms, keysym, pressed);
                }
            }
            NormalizedInputEvent::TouchDown {
                time_ms,
                stream_id,
                slot,
                x,
                y,
            } => {
                self.push_touch_down(&mut out, time_ms, stream_id, slot, x, y);
            }
            NormalizedInputEvent::TouchMotion {
                time_ms,
                stream_id,
                slot,
                x,
                y,
            } => {
                if self.allows_touch()
                    && self.primary_touch == Some(slot)
                    && let Some((abs_x, abs_y, x_ext, y_ext)) = self.map_absolute(stream_id, x, y)
                {
                    out.push(VirtualInputCommand::PointerMotionAbsolute {
                        time_ms,
                        x: abs_x,
                        y: abs_y,
                        x_extent: x_ext,
                        y_extent: y_ext,
                    });
                }
            }
            NormalizedInputEvent::TouchUp { time_ms, slot }
            | NormalizedInputEvent::TouchCancel { time_ms, slot } => {
                if self.allows_touch() && self.primary_touch == Some(slot) {
                    self.primary_touch = None;
                    self.set_touch_left(&mut out, time_ms, false);
                }
            }
        }
        out
    }

    pub fn release_all(&mut self, time_ms: u32) -> Vec<VirtualInputCommand> {
        let mut out = Vec::new();
        let mut had_pointer = false;
        if self.primary_touch.take().is_some() || self.touch_left_held {
            self.touch_left_held = false;
            if !self.pointer_left_held {
                self.pressed_buttons.remove(&EVDEV_BTN_LEFT);
                out.push(VirtualInputCommand::PointerButton {
                    time_ms,
                    button: EVDEV_BTN_LEFT,
                    pressed: false,
                });
                had_pointer = true;
            }
        }
        self.pointer_left_held = false;
        let buttons: Vec<u32> = self.pressed_buttons.drain().collect();
        for button in buttons {
            out.push(VirtualInputCommand::PointerButton {
                time_ms,
                button,
                pressed: false,
            });
            had_pointer = true;
        }
        if had_pointer {
            out.push(VirtualInputCommand::PointerFrame);
        }
        let keys: Vec<u32> = self.pressed_keys.drain().collect();
        for evdev_keycode in keys {
            out.push(VirtualInputCommand::KeyboardKey {
                time_ms,
                evdev_keycode,
                pressed: false,
            });
        }
        self.auto_shifted_keysyms.clear();
        self.explicit_shift_left = false;
        self.explicit_shift_right = false;
        self.shift_synthesized = false;
        out
    }

    const fn allows_pointer(&self) -> bool {
        (self.granted_devices & DEVICE_TYPE_POINTER) != 0
    }

    const fn allows_keyboard(&self) -> bool {
        (self.granted_devices & DEVICE_TYPE_KEYBOARD) != 0
    }

    const fn allows_touch(&self) -> bool {
        (self.granted_devices & DEVICE_TYPE_TOUCHSCREEN) != 0
    }

    fn set_touch_left(&mut self, out: &mut Vec<VirtualInputCommand>, time_ms: u32, pressed: bool) {
        if self.touch_left_held == pressed {
            return;
        }
        self.touch_left_held = pressed;
        if !self.pointer_left_held {
            if pressed {
                self.pressed_buttons.insert(EVDEV_BTN_LEFT);
            } else {
                self.pressed_buttons.remove(&EVDEV_BTN_LEFT);
            }
            out.push(VirtualInputCommand::PointerButton {
                time_ms,
                button: EVDEV_BTN_LEFT,
                pressed,
            });
        }
    }

    fn push_button(
        &mut self,
        out: &mut Vec<VirtualInputCommand>,
        time_ms: u32,
        button: u32,
        pressed: bool,
    ) {
        if button == EVDEV_BTN_LEFT {
            if self.pointer_left_held == pressed {
                return;
            }
            self.pointer_left_held = pressed;
            if self.touch_left_held {
                return;
            }
        }
        if pressed {
            self.pressed_buttons.insert(button);
        } else {
            self.pressed_buttons.remove(&button);
        }
        out.push(VirtualInputCommand::PointerButton {
            time_ms,
            button,
            pressed,
        });
    }

    fn push_axis(
        &self,
        out: &mut Vec<VirtualInputCommand>,
        time_ms: u32,
        dx: f64,
        dy: f64,
        source: VirtualPointerAxisSource,
        finish: bool,
    ) {
        if !self.allows_pointer() || !dx.is_finite() || !dy.is_finite() {
            return;
        }
        if dx != 0.0 || dy != 0.0 || finish {
            out.push(VirtualInputCommand::PointerAxisSource { source });
        }
        if dx != 0.0 {
            out.push(VirtualInputCommand::PointerAxis {
                time_ms,
                axis: VirtualPointerAxis::Horizontal,
                value: dx,
            });
        }
        if dy != 0.0 {
            out.push(VirtualInputCommand::PointerAxis {
                time_ms,
                axis: VirtualPointerAxis::Vertical,
                value: dy,
            });
        }
        if finish {
            out.push(VirtualInputCommand::PointerAxisStop {
                time_ms,
                axis: VirtualPointerAxis::Horizontal,
            });
            out.push(VirtualInputCommand::PointerAxisStop {
                time_ms,
                axis: VirtualPointerAxis::Vertical,
            });
        }
    }

    fn push_key(
        &mut self,
        out: &mut Vec<VirtualInputCommand>,
        time_ms: u32,
        evdev_keycode: u32,
        pressed: bool,
    ) {
        if pressed {
            self.pressed_keys.insert(evdev_keycode);
        } else {
            self.pressed_keys.remove(&evdev_keycode);
        }
        out.push(VirtualInputCommand::KeyboardKey {
            time_ms,
            evdev_keycode,
            pressed,
        });
    }

    const fn explicit_shift_held(&self) -> bool {
        self.explicit_shift_left || self.explicit_shift_right
    }

    fn clear_auto_shifted_for_keycode(
        &mut self,
        out: &mut Vec<VirtualInputCommand>,
        time_ms: u32,
        evdev_keycode: u32,
    ) {
        let mapper = &self.keysym_mapper;
        let prev_len = self.auto_shifted_keysyms.len();
        self.auto_shifted_keysyms
            .retain(|&sym| mapper.lookup(sym).is_none_or(|(kc, _)| kc != evdev_keycode));
        if self.auto_shifted_keysyms.len() < prev_len
            && self.auto_shifted_keysyms.is_empty()
            && self.shift_synthesized
        {
            self.shift_synthesized = false;
            if !self.explicit_shift_held() {
                self.push_key(out, time_ms, EVDEV_KEY_LEFTSHIFT, false);
            }
        }
    }

    fn push_explicit_shift(
        &mut self,
        out: &mut Vec<VirtualInputCommand>,
        time_ms: u32,
        evdev_keycode: u32,
        pressed: bool,
    ) {
        let is_left = evdev_keycode == EVDEV_KEY_LEFTSHIFT;
        if pressed {
            if is_left {
                self.explicit_shift_left = true;
                if self.shift_synthesized {
                    self.shift_synthesized = false;
                    return;
                }
            } else {
                self.explicit_shift_right = true;
            }
            self.push_key(out, time_ms, evdev_keycode, true);
        } else {
            if is_left {
                self.explicit_shift_left = false;
                if self.auto_shifted_keysyms.is_empty() || self.explicit_shift_right {
                    self.shift_synthesized = false;
                    self.push_key(out, time_ms, EVDEV_KEY_LEFTSHIFT, false);
                } else {
                    self.shift_synthesized = true;
                }
            } else {
                self.explicit_shift_right = false;
                self.push_key(out, time_ms, EVDEV_KEY_RIGHTSHIFT, false);
            }
        }
    }

    fn push_keysym(
        &mut self,
        out: &mut Vec<VirtualInputCommand>,
        time_ms: u32,
        keysym: u32,
        pressed: bool,
    ) {
        if keysym == XK_SHIFT_L {
            self.push_explicit_shift(out, time_ms, EVDEV_KEY_LEFTSHIFT, pressed);
            return;
        }
        if keysym == XK_SHIFT_R {
            self.push_explicit_shift(out, time_ms, EVDEV_KEY_RIGHTSHIFT, pressed);
            return;
        }
        let Some((evdev_keycode, needs_shift)) = self.keysym_mapper.lookup(keysym) else {
            return;
        };
        if pressed {
            if needs_shift && !self.explicit_shift_held() && !self.shift_synthesized {
                self.push_key(out, time_ms, EVDEV_KEY_LEFTSHIFT, true);
                self.shift_synthesized = true;
            }
            if needs_shift {
                self.auto_shifted_keysyms.insert(keysym);
            }
            self.push_key(out, time_ms, evdev_keycode, true);
        } else {
            self.push_key(out, time_ms, evdev_keycode, false);
            if self.auto_shifted_keysyms.remove(&keysym)
                && self.auto_shifted_keysyms.is_empty()
                && self.shift_synthesized
            {
                self.shift_synthesized = false;
                if !self.explicit_shift_held() {
                    self.push_key(out, time_ms, EVDEV_KEY_LEFTSHIFT, false);
                }
            }
        }
    }

    fn push_touch_down(
        &mut self,
        out: &mut Vec<VirtualInputCommand>,
        time_ms: u32,
        stream_id: u32,
        slot: u32,
        x: f64,
        y: f64,
    ) {
        if !self.allows_touch() || self.primary_touch.is_some() {
            return;
        }
        let Some((abs_x, abs_y, x_ext, y_ext)) = self.map_absolute(stream_id, x, y) else {
            return;
        };
        self.primary_touch = Some(slot);
        out.push(VirtualInputCommand::PointerMotionAbsolute {
            time_ms,
            x: abs_x,
            y: abs_y,
            x_extent: x_ext,
            y_extent: y_ext,
        });
        self.set_touch_left(out, time_ms, true);
    }

    fn map_absolute(&self, stream_id: u32, x: f64, y: f64) -> Option<(u32, u32, u32, u32)> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let (x_ext, y_ext) = (self.desktop_extent.0.max(1), self.desktop_extent.1.max(1));
        let (desk_x, desk_y) = if stream_id != 0 {
            let region = self.streams.iter().find(|s| s.node_id == stream_id)?;
            let rx = x.clamp(0.0, f64::from(region.width.max(1)));
            let ry = y.clamp(0.0, f64::from(region.height.max(1)));
            (
                f64::from(region.x - self.desktop_origin.0) + rx,
                f64::from(region.y - self.desktop_origin.1) + ry,
            )
        } else {
            (x, y)
        };
        let clamped_x = desk_x.clamp(0.0, f64::from(x_ext));
        let clamped_y = desk_y.clamp(0.0, f64::from(y_ext));
        Some((
            clamped_x.round() as u32,
            clamped_y.round() as u32,
            x_ext,
            y_ext,
        ))
    }
}

fn compute_desktop_bounds(
    streams: &[StreamRegion],
    fallback: (u32, u32),
) -> ((i32, i32), (u32, u32)) {
    let Some(first) = streams.first() else {
        let ext = (
            fallback
                .0
                .max(1)
                .min(DEFAULT_DESKTOP_EXTENT.0.max(fallback.0)),
            fallback
                .1
                .max(1)
                .min(DEFAULT_DESKTOP_EXTENT.1.max(fallback.1)),
        );
        return ((0, 0), ext);
    };
    let mut min_x = first.x;
    let mut min_y = first.y;
    let mut max_x = first
        .x
        .saturating_add(i32::try_from(first.width.max(1)).unwrap_or(1));
    let mut max_y = first
        .y
        .saturating_add(i32::try_from(first.height.max(1)).unwrap_or(1));
    for region in &streams[1..] {
        min_x = min_x.min(region.x);
        min_y = min_y.min(region.y);
        max_x = max_x.max(
            region
                .x
                .saturating_add(i32::try_from(region.width.max(1)).unwrap_or(1)),
        );
        max_y = max_y.max(
            region
                .y
                .saturating_add(i32::try_from(region.height.max(1)).unwrap_or(1)),
        );
    }
    let w = u32::try_from(max_x.saturating_sub(min_x).max(1)).unwrap_or(DEFAULT_DESKTOP_EXTENT.0);
    let h = u32::try_from(max_y.saturating_sub(min_y).max(1)).unwrap_or(DEFAULT_DESKTOP_EXTENT.1);
    ((min_x, min_y), (w, h))
}
