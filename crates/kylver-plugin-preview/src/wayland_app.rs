// SPDX-License-Identifier: MIT

use std::collections::VecDeque;
use std::fs::File;
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, LoopSignal};
use calloop_wayland_source::WaylandSource;
use kylver_kit::{apply_shell_fonts_to_runtime, register_shell_fonts_on_runtime, shell_fonts};
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_protocol::wayland::client::{
    kylver_rune_surface_manager_v1::{self, KylverRuneSurfaceManagerV1},
    kylver_rune_surface_v1::{self, KylverRuneSurfaceV1},
};
use kylver_shell_core::wayland::{KeyRepeatInfo, PointerAxisState, translate_xkb_key};
use kylver_shell_core::{ComponentHost, CpuPanelRuntime};
use rune::{KeyEvent, KeyModifierState, Mods, PointerButton, WheelEvent};
use wayland_client::protocol::{
    wl_compositor, wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
};
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use xkbcommon::xkb;

use crate::cli::CliConfig;
use crate::host::PreviewApp;
use crate::view::{build_component_host, preview_view};
use crate::watcher::{PreviewWatcher, WatchEvent};

const APP_ID: &str = "org.kylver.plugin-preview";
const MAX_SURFACE_DIMENSION: u32 = 8192;
const MAX_KEYMAP_BYTES: usize = 16 * 1024 * 1024;
const ACTIVE_TICK: Duration = Duration::from_millis(16);
const IDLE_TICK: Duration = Duration::from_millis(80);
const MIN_WINDOW_WIDTH: i32 = 520;
const MIN_WINDOW_HEIGHT: i32 = 340;
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

pub const MISSING_COMPOSITOR_ERROR: &str = "interactive window requires the kylver compositor (kylver_rune_surface_v1); pass --snap <OUT.png> or --tree <OUT.json> for headless preview";

enum WindowEvent {
    Configure {
        width: u32,
        height: u32,
    },
    ScaleChanged(f32),
    CloseRequested,
    FrameDone {
        slot_idx: u32,
        frame_seq: u32,
    },
    GpuReset,
    PointerMove {
        x: f32,
        y: f32,
    },
    PointerLeave,
    PointerButton {
        x: f32,
        y: f32,
        button: PointerButton,
        pressed: bool,
    },
    PointerScroll(WheelEvent),
    KeyboardEnter,
    KeyboardLeave,
    KeyboardKey {
        raw_keycode: u32,
        event: KeyEvent,
        pressed: bool,
        repeats: bool,
    },
    KeyboardModifiers {
        mods: Mods,
        mod_state: KeyModifierState,
    },
    KeyboardRepeatInfo(KeyRepeatInfo),
}

struct XkbState {
    context: xkb::Context,
    keymap: Option<xkb::Keymap>,
    state: Option<xkb::State>,
    mods: Mods,
    mod_state: KeyModifierState,
}

impl XkbState {
    fn new() -> Self {
        Self {
            context: xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            keymap: None,
            state: None,
            mods: Mods::default(),
            mod_state: KeyModifierState::default(),
        }
    }

    fn load_keymap(&mut self, fd: OwnedFd, size: u32) {
        let len = size as usize;
        if len == 0 || len > MAX_KEYMAP_BYTES {
            return;
        }
        let file = File::from(fd);
        let mut buf = vec![0_u8; len];
        if file.read_exact_at(&mut buf, 0).is_err() {
            return;
        }
        if let Some(nul) = buf.iter().position(|&b| b == 0) {
            buf.truncate(nul);
        }
        let Ok(raw) = String::from_utf8(buf) else {
            return;
        };
        if let Some(keymap) = xkb::Keymap::new_from_string(
            &self.context,
            raw,
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        ) {
            self.state = Some(xkb::State::new(&keymap));
            self.keymap = Some(keymap);
        }
    }

    fn update_mods(&mut self, depressed: u32, latched: u32, locked: u32, group: u32) {
        let Some(state) = &mut self.state else {
            return;
        };
        state.update_mask(depressed, latched, locked, 0, 0, group);
        let eff = xkb::STATE_MODS_EFFECTIVE;
        let shift = state.mod_name_is_active(xkb::MOD_NAME_SHIFT, eff);
        let ctrl = state.mod_name_is_active(xkb::MOD_NAME_CTRL, eff);
        let alt = state.mod_name_is_active(xkb::MOD_NAME_ALT, eff);
        let logo = state.mod_name_is_active(xkb::MOD_NAME_LOGO, eff);
        self.mods = Mods {
            shift,
            cmd: ctrl,
            alt,
            ctrl,
            logo,
        };
        self.mod_state = KeyModifierState::default()
            .with_caps_lock(state.mod_name_is_active(xkb::MOD_NAME_CAPS, eff))
            .with_num_lock(state.mod_name_is_active(xkb::MOD_NAME_NUM, eff))
            .with_scroll_lock(state.led_name_is_active(xkb::LED_NAME_SCROLL))
            .with_alt_graph(state.mod_name_is_active(xkb::MOD_NAME_ISO_LEVEL3_SHIFT, eff));
    }

    fn translate_key(&self, raw_keycode: u32) -> Option<(KeyEvent, bool)> {
        let state = self.state.as_ref()?;
        let code = xkb::Keycode::new(raw_keycode.saturating_add(8));
        let keysym = state.key_get_one_sym(code);
        let utf8 = state.key_get_utf8(code);
        let repeats = self.keymap.as_ref().is_some_and(|km| km.key_repeats(code));
        let event = translate_xkb_key(keysym.raw(), &utf8, self.mods)?;
        Some((event, repeats))
    }
}

struct WaylandState {
    compositor: Option<wl_compositor::WlCompositor>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    rune_manager: Option<KylverRuneSurfaceManagerV1>,
    decoration_manager: Option<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1>,
    fractional_scale_manager: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    seat: Option<wl_seat::WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    xkb: XkbState,
    pointer_pos: (f32, f32),
    pointer_axis: PointerAxisState,
    pending_width: u32,
    pending_height: u32,
    events: VecDeque<WindowEvent>,
}

impl WaylandState {
    fn new(width: u32, height: u32) -> Self {
        Self {
            compositor: None,
            wm_base: None,
            rune_manager: None,
            decoration_manager: None,
            fractional_scale_manager: None,
            seat: None,
            pointer: None,
            keyboard: None,
            xkb: XkbState::new(),
            pointer_pos: (0.0, 0.0),
            pointer_axis: PointerAxisState::new(),
            pending_width: width,
            pending_height: height,
            events: VecDeque::new(),
        }
    }

    fn drain_events(&mut self) -> Vec<WindowEvent> {
        self.events.drain(..).collect()
    }
}

wayland_client::delegate_noop!(WaylandState: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(WaylandState: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(WaylandState: ignore zxdg_decoration_manager_v1::ZxdgDecorationManagerV1);
wayland_client::delegate_noop!(WaylandState: ignore zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1);
wayland_client::delegate_noop!(WaylandState: ignore wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);

impl Dispatch<wl_registry::WlRegistry, ()> for WaylandState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state
                        .compositor
                        .get_or_insert_with(|| registry.bind(name, version.min(6), qh, ()));
                }
                "xdg_wm_base" => {
                    state
                        .wm_base
                        .get_or_insert_with(|| registry.bind(name, version.min(6), qh, ()));
                }
                "kylver_rune_surface_manager_v1" => {
                    state
                        .rune_manager
                        .get_or_insert_with(|| registry.bind(name, version.min(2), qh, ()));
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, version.min(9), qh, ()));
                }
                "zxdg_decoration_manager_v1" => {
                    state
                        .decoration_manager
                        .get_or_insert_with(|| registry.bind(name, version.min(1), qh, ()));
                }
                "wp_fractional_scale_manager_v1" => {
                    state
                        .fractional_scale_manager
                        .get_or_insert_with(|| registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        wm_base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for WaylandState {
    fn event(
        state: &mut Self,
        xdg_surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surface.ack_configure(serial);
            state.events.push_back(WindowEvent::Configure {
                width: state.pending_width,
                height: state.pending_height,
            });
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _toplevel: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } => {
                if width > 0 {
                    state.pending_width = width as u32;
                }
                if height > 0 {
                    state.pending_height = height as u32;
                }
            }
            xdg_toplevel::Event::Close => state.events.push_back(WindowEvent::CloseRequested),
            _ => {}
        }
    }
}

impl Dispatch<KylverRuneSurfaceManagerV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _mgr: &KylverRuneSurfaceManagerV1,
        event: kylver_rune_surface_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let kylver_rune_surface_manager_v1::Event::GpuReset = event {
            state.events.push_back(WindowEvent::GpuReset);
        }
    }
}

impl Dispatch<KylverRuneSurfaceV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _surface: &KylverRuneSurfaceV1,
        event: kylver_rune_surface_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let kylver_rune_surface_v1::Event::FrameDone {
            slot_idx,
            frame_seq,
        } = event
        {
            state.events.push_back(WindowEvent::FrameDone {
                slot_idx,
                frame_seq,
            });
        }
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
            && scale > 0
        {
            state
                .events
                .push_back(WindowEvent::ScaleChanged(scale as f32 / 120.0));
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for WaylandState {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                state.pointer = Some(seat.get_pointer(qh, ()));
            }
            if caps.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
                state.keyboard = Some(seat.get_keyboard(qh, ()));
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                surface_x,
                surface_y,
                ..
            }
            | wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                let (x, y) = (surface_x as f32, surface_y as f32);
                state.pointer_pos = (x, y);
                state.events.push_back(WindowEvent::PointerMove { x, y });
            }
            wl_pointer::Event::Leave { .. } => {
                state.pointer_axis.reset();
                state.events.push_back(WindowEvent::PointerLeave);
            }
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(btn_state),
                ..
            } => {
                let mapped = match button {
                    BTN_LEFT => PointerButton::Primary,
                    BTN_RIGHT => PointerButton::Secondary,
                    BTN_MIDDLE => PointerButton::Middle,
                    _ => return,
                };
                let (x, y) = state.pointer_pos;
                state.events.push_back(WindowEvent::PointerButton {
                    x,
                    y,
                    button: mapped,
                    pressed: btn_state == wl_pointer::ButtonState::Pressed,
                });
            }
            wl_pointer::Event::Axis {
                axis: WEnum::Value(axis),
                value,
                ..
            } => state.pointer_axis.on_axis(axis, value),
            wl_pointer::Event::Frame => {
                let (x, y) = state.pointer_pos;
                if let Some(ev) = state.pointer_axis.flush(x, y, state.xkb.mods, true) {
                    state.events.push_back(WindowEvent::PointerScroll(ev));
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _keyboard: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap { fd, size, .. } => state.xkb.load_keymap(fd, size),
            wl_keyboard::Event::Enter { .. } => state.events.push_back(WindowEvent::KeyboardEnter),
            wl_keyboard::Event::Leave { .. } => state.events.push_back(WindowEvent::KeyboardLeave),
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                state
                    .xkb
                    .update_mods(mods_depressed, mods_latched, mods_locked, group);
                state.events.push_back(WindowEvent::KeyboardModifiers {
                    mods: state.xkb.mods,
                    mod_state: state.xkb.mod_state,
                });
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(key_state),
                ..
            } => {
                if let Some((ev, repeats)) = state.xkb.translate_key(key) {
                    state.events.push_back(WindowEvent::KeyboardKey {
                        raw_keycode: key,
                        event: ev,
                        pressed: key_state == wl_keyboard::KeyState::Pressed,
                        repeats,
                    });
                }
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                state
                    .events
                    .push_back(WindowEvent::KeyboardRepeatInfo(KeyRepeatInfo {
                        rate_hz: rate,
                        delay_ms: delay,
                    }));
            }
            _ => {}
        }
    }
}

struct HeldKey {
    raw_keycode: u32,
    event: KeyEvent,
    next_repeat: Instant,
}

struct LoopData {
    conn: Connection,
    wayland: WaylandState,
    wl_surface: wl_surface::WlSurface,
    xdg_surface: xdg_surface::XdgSurface,
    rune_surface: KylverRuneSurfaceV1,
    runtime: CpuPanelRuntime<ComponentHost>,
    watcher: PreviewWatcher,
    plugin_dir: std::path::PathBuf,
    explicit_data_path: Option<std::path::PathBuf>,
    logical_width: u32,
    logical_height: u32,
    scale: f32,
    repeat_info: KeyRepeatInfo,
    held_key: Option<HeldKey>,
    started_at: Instant,
    last_frame_at: Instant,
    loop_signal: LoopSignal,
}

impl LoopData {
    fn dispatch_and_render(&mut self) {
        for event in self.wayland.drain_events() {
            self.apply_event(event);
        }
        let _ = self.conn.flush();
        self.poll_and_render();
    }

    fn apply_event(&mut self, event: WindowEvent) {
        match event {
            WindowEvent::Configure { width, height } => {
                let w = width.clamp(1, MAX_SURFACE_DIMENSION);
                let h = height.clamp(1, MAX_SURFACE_DIMENSION);
                self.logical_width = w;
                self.logical_height = h;
                self.sync_viewport();
            }
            WindowEvent::ScaleChanged(scale) => {
                if scale.is_finite() && scale > 0.0 {
                    self.scale = scale.clamp(0.5, 4.0);
                    self.sync_viewport();
                }
            }
            WindowEvent::CloseRequested => self.loop_signal.stop(),
            WindowEvent::FrameDone {
                slot_idx,
                frame_seq,
            } => self.runtime.on_frame_done(slot_idx, frame_seq),
            WindowEvent::GpuReset => {
                self.runtime.on_frame_done(0, self.runtime.frame_seq());
                self.runtime.force_full_atlas_resync();
            }
            WindowEvent::PointerMove { x, y } => {
                self.runtime.pointer_move(x, y);
                let _ = self.runtime.update_state(|host, _| {
                    host.component
                        .on_command(
                            "pointer_move",
                            &[x.to_string(), y.to_string()],
                            &host.dispatcher,
                        )
                        .ok()
                        .and_then(|v| v.get("changed").and_then(serde_json::Value::as_bool))
                        .unwrap_or(false)
                });
            }
            WindowEvent::PointerLeave => {
                self.runtime.pointer_leave();
                let _ = self.runtime.update_state(|host, _| {
                    host.component
                        .on_command("pointer_leave", &[], &host.dispatcher)
                        .ok()
                        .and_then(|v| v.get("changed").and_then(serde_json::Value::as_bool))
                        .unwrap_or(false)
                });
            }
            WindowEvent::PointerButton {
                x,
                y,
                button,
                pressed,
            } => self.runtime.pointer_button(x, y, button, pressed),
            WindowEvent::PointerScroll(event) => self.runtime.pointer_wheel(event),
            WindowEvent::KeyboardEnter => self.runtime.set_keyboard_focus(true),
            WindowEvent::KeyboardLeave => {
                self.held_key = None;
                self.runtime.set_keyboard_focus(false);
            }
            WindowEvent::KeyboardModifiers { mods, mod_state } => {
                self.runtime.set_modifiers(mods, mod_state);
            }
            WindowEvent::KeyboardRepeatInfo(info) => self.repeat_info = info,
            WindowEvent::KeyboardKey {
                raw_keycode,
                event,
                pressed,
                repeats,
            } => {
                if pressed {
                    let _ = self.runtime.key_event(event.clone(), true, false);
                    if repeats && self.repeat_info.rate_hz > 0 && self.repeat_info.delay_ms > 0 {
                        let delay = Duration::from_millis(self.repeat_info.delay_ms as u64);
                        self.held_key = Some(HeldKey {
                            raw_keycode,
                            event,
                            next_repeat: Instant::now() + delay,
                        });
                    }
                } else {
                    if self
                        .held_key
                        .as_ref()
                        .is_some_and(|held| held.raw_keycode == raw_keycode)
                    {
                        self.held_key = None;
                    }
                    let _ = self.runtime.key_event(event, false, false);
                }
            }
        }
    }

    fn sync_viewport(&mut self) {
        let w = self.logical_width as f32;
        let h = self.logical_height as f32;
        let scale = self.scale;
        self.runtime.set_viewport((w, h), scale);
        let _ = self.runtime.update_state(|host, _| {
            let _ = host.component.on_command(
                "viewport",
                &[w.to_string(), h.to_string(), scale.to_string()],
                &host.dispatcher,
            );
            true
        });
    }

    fn tick_key_repeat(&mut self) {
        let now = Instant::now();
        if self.repeat_info.rate_hz <= 0 {
            return;
        }
        let Some(held) = &mut self.held_key else {
            return;
        };
        let interval = Duration::from_secs_f64(1.0 / f64::from(self.repeat_info.rate_hz));
        if now >= held.next_repeat {
            let ev = held.event.clone();
            held.next_repeat = now + interval;
            let _ = self.runtime.key_event(ev, true, true);
        }
    }

    fn poll_and_render(&mut self) {
        if let Some(WatchEvent::Reload(_)) = self.watcher.poll() {
            let mut next_overlay = self.explicit_data_path.clone();
            let _ = self.runtime.update_state(|host, _| {
                if let Ok(val) = host.component.on_command("reload", &[], &host.dispatcher)
                    && let Some(path_str) =
                        val.get("overlay_path").and_then(serde_json::Value::as_str)
                {
                    next_overlay = Some(std::path::PathBuf::from(path_str));
                }
                true
            });
            self.watcher
                .update_extra_file(&self.plugin_dir, next_overlay);
        }

        let t_secs = self.started_at.elapsed().as_secs_f64();
        let _ = self.runtime.update_state(|host, _| {
            host.component
                .on_command("poll", &[t_secs.to_string()], &host.dispatcher)
                .ok()
                .and_then(|v| v.get("changed").and_then(serde_json::Value::as_bool))
                .unwrap_or(false)
        });

        if self.runtime.has_frame_in_flight() || !self.runtime.needs_frame() {
            return;
        }
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame_at).as_secs_f64();
        self.last_frame_at = now;

        let glass = PanelGlassSpec {
            blur_px: 0,
            opacity_u8: 255,
        };
        match self.runtime.step_frame(dt, glass) {
            Ok(Some(meta)) => {
                self.sync_layout_bounds();
                if self.runtime.take_ring_reattach() {
                    self.rune_surface
                        .attach_ring(self.runtime.ring_fd(), self.runtime.ring_byte_size());
                }
                let w = self.logical_width.max(1);
                let h = self.logical_height.max(1);
                if self.rune_surface.version() >= 2 {
                    self.rune_surface
                        .set_render_scale((self.scale * 120.0).round().max(1.0) as u32);
                }
                self.rune_surface.commit_frame(
                    meta.slot_idx,
                    meta.frame_seq,
                    meta.instance_count,
                    meta.atlas_dirty_y_start,
                    meta.atlas_dirty_y_end,
                    meta.atlas_width,
                    meta.atlas_height,
                    w,
                    h,
                    meta.glass.blur_px,
                    u32::from(meta.glass.opacity_u8),
                    u32::from(meta.wants_next_frame),
                );
                self.xdg_surface
                    .set_window_geometry(0, 0, w as i32, h as i32);
                self.wl_surface.commit();
                let _ = self.conn.flush();
            }
            Ok(None) => {}
            Err(err) => tracing::error!(error = %err, "failed to render plugin preview frame"),
        }
    }

    fn sync_layout_bounds(&mut self) {
        let elements = self.runtime.runtime_mut().elements();
        let find_rect = |key: &str| {
            elements
                .iter()
                .find(|el| el.key.as_deref() == Some(key) && !el.exiting)
                .map(|el| el.rect)
        };
        let mock = find_rect("preview-chrome-window").unwrap_or([0.0, 0.0, 0.0, 0.0]);
        let toolbar_h = find_rect("preview-toolbar").map_or(0.0, |r| r[3]);
        let banner_h = find_rect("preview-diagnostics-banner").map_or(0.0, |r| r[3]);
        let args = [
            mock[0].to_string(),
            mock[1].to_string(),
            mock[2].to_string(),
            mock[3].to_string(),
            toolbar_h.to_string(),
            banner_h.to_string(),
        ];
        let _ = self.runtime.update_state(|host, _| {
            let _ = host
                .component
                .on_command("layout_bounds", &args, &host.dispatcher);
            false
        });
    }
}

pub fn run_wayland_preview(cli: &CliConfig) -> Result<()> {
    let app = PreviewApp::from_cli(cli)?;
    let plugin_dir = app.plugin.dir.clone();
    let extra_watch = app.overlay_path.clone().into_iter().collect::<Vec<_>>();
    let watcher = PreviewWatcher::new(&plugin_dir, extra_watch)?;
    let window_title = format!("Kylver Plugin Preview — {}", app.plugin.name);
    let init_w = cli.viewport_size.0.round().max(MIN_WINDOW_WIDTH as f32) as u32;
    let init_h = cli.viewport_size.1.round().max(MIN_WINDOW_HEIGHT as f32) as u32;

    let conn = Connection::connect_to_env().context(
        "failed to connect to Wayland display (pass --snap/--tree for headless preview)",
    )?;
    let mut queue: EventQueue<WaylandState> = conn.new_event_queue();
    let qh = queue.handle();
    let mut wayland = WaylandState::new(init_w, init_h);
    let _registry = conn.display().get_registry(&qh, ());
    queue
        .roundtrip(&mut wayland)
        .context("Wayland registry roundtrip failed")?;
    queue
        .roundtrip(&mut wayland)
        .context("Wayland seat capabilities roundtrip failed")?;

    let compositor = wayland
        .compositor
        .clone()
        .context("Wayland compositor did not advertise wl_compositor")?;
    let wm_base = wayland
        .wm_base
        .clone()
        .context("Wayland compositor did not advertise xdg_wm_base")?;
    let Some(rune_mgr) = wayland.rune_manager.clone() else {
        bail!("{MISSING_COMPOSITOR_ERROR}");
    };

    let wl_surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&wl_surface, &qh, ());
    let xdg_toplevel = xdg_surface.get_toplevel(&qh, ());
    xdg_toplevel.set_app_id(APP_ID.to_owned());
    xdg_toplevel.set_title(window_title);
    xdg_toplevel.set_min_size(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT);
    let _deco = wayland.decoration_manager.as_ref().map(|mgr| {
        let d = mgr.get_toplevel_decoration(&xdg_toplevel, &qh, ());
        d.set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide);
        d
    });
    let _frac = wayland
        .fractional_scale_manager
        .as_ref()
        .map(|mgr| mgr.get_fractional_scale(&wl_surface, &qh, ()));
    let rune_surface = rune_mgr.attach_surface(&wl_surface, &qh, ());
    wl_surface.commit();
    queue
        .roundtrip(&mut wayland)
        .context("initial xdg_surface configure roundtrip failed")?;

    let w = wayland.pending_width.clamp(1, MAX_SURFACE_DIMENSION);
    let h = wayland.pending_height.clamp(1, MAX_SURFACE_DIMENSION);
    let (host, _telemetry) = build_component_host(app);
    let mut runtime =
        CpuPanelRuntime::new(APP_ID, host, preview_view, (w as f32, h as f32), cli.scale)
            .context("failed to initialize GPU-free CpuPanelRuntime")?;
    if !cli.embedded_fonts {
        let fonts = shell_fonts();
        let _ = register_shell_fonts_on_runtime(runtime.runtime_mut(), None);
        apply_shell_fonts_to_runtime(runtime.runtime_mut(), fonts, None);
    }
    rune_surface.attach_ring(runtime.ring_fd(), runtime.ring_byte_size());
    let _ = runtime.take_ring_reattach();

    let mut event_loop: EventLoop<'static, LoopData> =
        EventLoop::try_new().context("failed to create calloop event loop")?;
    let handle = event_loop.handle();
    let loop_signal = event_loop.get_signal();
    handle
        .insert_source(
            WaylandSource::new(conn.clone(), queue),
            |_, q, data: &mut LoopData| {
                let n = q.dispatch_pending(&mut data.wayland)?;
                data.dispatch_and_render();
                Ok(n)
            },
        )
        .map_err(|e| anyhow::anyhow!("failed to insert WaylandSource: {e}"))?;
    handle
        .insert_source(
            Timer::from_duration(ACTIVE_TICK),
            |_, _, data: &mut LoopData| {
                data.tick_key_repeat();
                data.poll_and_render();
                TimeoutAction::ToDuration(
                    if data.runtime.needs_frame() || data.held_key.is_some() {
                        ACTIVE_TICK
                    } else {
                        IDLE_TICK
                    },
                )
            },
        )
        .map_err(|e| anyhow::anyhow!("failed to insert preview timer: {e}"))?;

    let mut data = LoopData {
        conn,
        wayland,
        wl_surface,
        xdg_surface,
        rune_surface,
        runtime,
        watcher,
        plugin_dir,
        explicit_data_path: cli.data_path.clone(),
        logical_width: w,
        logical_height: h,
        scale: cli.scale,
        repeat_info: KeyRepeatInfo::default(),
        held_key: None,
        started_at: Instant::now(),
        last_frame_at: Instant::now(),
        loop_signal,
    };
    data.dispatch_and_render();
    event_loop
        .run(None, &mut data, LoopData::dispatch_and_render)
        .context("kylver-plugin-preview event loop failed")?;

    data.rune_surface.destroy();
    xdg_toplevel.destroy();
    data.xdg_surface.destroy();
    data.wl_surface.destroy();
    let _ = data.conn.flush();
    Ok(())
}
