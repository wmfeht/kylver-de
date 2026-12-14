//! GPU-free Wayland `xdg_toplevel` host backed by `kylver_rune_surface_v1`,
//! [`kylver_shell_core::CpuPanelRuntime`], `calloop`, and `xkbcommon`.
//!
//! Renders 100% CPU-side (`FontSmoothing::Off` + double-buffered `memfd` ring) with zero Vulkan,
//! `wgpu`, `ash`, `smithay`, or `winit` dependencies.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, LoopHandle, LoopSignal, RegistrationToken, channel};
use calloop_wayland_source::WaylandSource;
use kylver_kit::{apply_shell_fonts_to_runtime, register_shell_fonts_on_runtime, shell_fonts};
use kylver_protocol::wayland::client::{
    kylver_rune_surface_manager_v1::{self, KylverRuneSurfaceManagerV1},
    kylver_rune_surface_v1::{self, KylverRuneSurfaceV1},
};
use kylver_services::kylver_config_dir;
use kylver_shell_core::wayland::{
    KeyRepeatInfo, TextInputEvent, TextInputV3State, TouchTracker, apply_text_input_requests,
    translate_linux_button, translate_xkb_key,
};
use kylver_shell_core::{CpuPanelRuntime, PanelImeState};
use rune::{KeyEvent, KeyModifierState, Mods, PointerButton, TouchPhase, Tx};
use wayland_client::backend::ObjectId;
use wayland_client::protocol::{
    wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source,
    wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_surface, wl_touch,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::{self, ZwpTextInputManagerV3},
    zwp_text_input_v3::{self, ZwpTextInputV3},
};
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use xkbcommon::xkb;

use crate::host::{KylverSettingsHost, LiveSettingsHost};
use crate::instance::{FocusRequest, SingleInstanceServer};
use crate::state::{SettingsPage, SettingsState};
use crate::view::view;
use crate::watcher::{ConfigChange, ConfigWatcher};
use crate::{APP_ID, MIN_HEIGHT, MIN_WIDTH, SETTINGS_HEIGHT, SETTINGS_WIDTH};

/// Maximum XKB keymap payload accepted from the compositor FD (16 MiB).
const MAX_KEYMAP_BYTES: usize = 16 * 1024 * 1024;
/// Maximum clipboard paste payload read from a `wl_data_offer` pipe (256 KiB).
const MAX_CLIPBOARD_BYTES: u64 = 256 * 1024;
/// Upper bound waiting for a clipboard owner to stream paste bytes before giving up cleanly.
const CLIPBOARD_READ_TIMEOUT: Duration = Duration::from_millis(250);
/// Maximum logical width or height accepted from compositor configures (matches server cap).
const MAX_SURFACE_DIMENSION: u32 = 8192;
/// Preferred UTF-8 clipboard MIME type.
const MIME_UTF8: &str = "text/plain;charset=utf-8";
/// Fallback legacy UTF-8 clipboard MIME type.
const MIME_UTF8_LEGACY: &str = "UTF8_STRING";
/// Safety cap on tracked unconsumed `wl_data_offer` MIME entries.
const MAX_TRACKED_OFFERS: usize = 64;
/// Active frame/poll pacing interval (~60 Hz while animating or polling async inputs).
const ACTIVE_TICK: Duration = Duration::from_millis(16);
/// Idle poll interval when checking background font discovery / focus blur commits.
const IDLE_POLL_TICK: Duration = Duration::from_millis(120);

/// Error message surfaced when launching `kylver-settings` outside the `kylver` compositor.
pub const MISSING_COMPOSITOR_ERROR: &str =
    "kylver-settings requires the kylver compositor (kylver_rune_surface_v1)";

/// Selects the adaptive hardware-polling cadence for the active Settings page and focus state.
///
/// - When `display_revert_pending` is `true`, returns `Some(100ms)` if focused on
///   [`SettingsPage::Audio`] (keeping the live mic meter responsive while the 15-second revert
///   countdown ticks strictly at 1s granularity), and `Some(1s)` otherwise (including when
///   unfocused) so the safety countdown always auto-reverts at `0s`.
/// - When `!focused` (and no display revert is pending), returns `None` (`0` hardware polls).
/// - On [`SettingsPage::Audio`], returns `Some(100ms)` to drive the live microphone peak meter.
/// - On [`SettingsPage::Bluetooth`], returns `Some(1s)` while actively discovering, else `None`.
/// - On [`SettingsPage::Network`], [`SettingsPage::PowerLock`], and [`SettingsPage::Displays`],
///   returns `Some(1500ms)`.
/// - On all other pages, returns `None` (`0` hardware polls).
#[must_use]
pub(crate) const fn adaptive_poll_interval(
    page: SettingsPage,
    focused: bool,
    bluetooth_discovering: bool,
    display_revert_pending: bool,
) -> Option<Duration> {
    if display_revert_pending {
        if focused && matches!(page, SettingsPage::Audio) {
            return Some(Duration::from_millis(100));
        }
        return Some(Duration::from_secs(1));
    }
    if !focused {
        return None;
    }
    match page {
        SettingsPage::Audio => Some(Duration::from_millis(100)),
        SettingsPage::Bluetooth => {
            if bluetooth_discovering {
                Some(Duration::from_secs(1))
            } else {
                None
            }
        }
        SettingsPage::Network | SettingsPage::PowerLock | SettingsPage::Displays => {
            Some(Duration::from_millis(1500))
        }
        SettingsPage::Appearance
        | SettingsPage::AppSync
        | SettingsPage::Bar
        | SettingsPage::Launcher
        | SettingsPage::Notifications
        | SettingsPage::Keybinds
        | SettingsPage::Extensions
        | SettingsPage::Input
        | SettingsPage::Startup
        | SettingsPage::System
        | SettingsPage::About => None,
    }
}

#[derive(Debug)]
enum WindowEvent {
    Configure {
        width: u32,
        height: u32,
        activated: bool,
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
    PointerScroll {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
    },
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
    ImeFocus {
        entered: bool,
    },
    ImePreedit {
        text: Option<String>,
        cursor_begin: i32,
        cursor_end: i32,
    },
    ImeCommit {
        text: String,
    },
    ImeDeleteSurrounding {
        before_length: u32,
        after_length: u32,
    },
    Touch {
        id: i32,
        phase: TouchPhase,
        x: f32,
        y: f32,
        time_ms: u32,
    },
}

impl From<TextInputEvent> for WindowEvent {
    fn from(event: TextInputEvent) -> Self {
        match event {
            TextInputEvent::Focus { entered, .. } => Self::ImeFocus { entered },
            TextInputEvent::DeleteSurrounding {
                before_length,
                after_length,
                ..
            } => Self::ImeDeleteSurrounding {
                before_length,
                after_length,
            },
            TextInputEvent::Commit { text, .. } => Self::ImeCommit { text },
            TextInputEvent::Preedit {
                text,
                cursor_begin,
                cursor_end,
                ..
            } => Self::ImePreedit {
                text,
                cursor_begin,
                cursor_end,
            },
        }
    }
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

    fn load_keymap_fd(&mut self, fd: OwnedFd, size: u32) {
        let size_usize = size as usize;
        if size_usize == 0 || size_usize > MAX_KEYMAP_BYTES {
            tracing::warn!(size, "ignoring out-of-range XKB keymap payload");
            return;
        }
        let file = File::from(fd);
        let mut buf = vec![0_u8; size_usize];
        if let Err(err) = file.read_exact_at(&mut buf, 0) {
            tracing::warn!(error = %err, "failed to read XKB keymap fd");
            return;
        }
        if let Some(nul) = buf.iter().position(|&b| b == 0) {
            buf.truncate(nul);
        }
        let Ok(keymap_str) = String::from_utf8(buf) else {
            tracing::warn!("compositor XKB keymap is not valid UTF-8");
            return;
        };
        if let Some(keymap) = xkb::Keymap::new_from_string(
            &self.context,
            keymap_str,
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        ) {
            let state = xkb::State::new(&keymap);
            self.keymap = Some(keymap);
            self.state = Some(state);
        }
    }

    fn update_modifiers(&mut self, depressed: u32, latched: u32, locked: u32, group: u32) {
        let Some(state) = &mut self.state else {
            return;
        };
        state.update_mask(depressed, latched, locked, 0, 0, group);
        let eff = xkb::STATE_MODS_EFFECTIVE;
        let shift = state.mod_name_is_active(xkb::MOD_NAME_SHIFT, eff);
        let ctrl = state.mod_name_is_active(xkb::MOD_NAME_CTRL, eff);
        let alt = state.mod_name_is_active(xkb::MOD_NAME_ALT, eff);
        let logo = state.mod_name_is_active(xkb::MOD_NAME_LOGO, eff);
        let caps_lock = state.mod_name_is_active(xkb::MOD_NAME_CAPS, eff);
        let num_lock = state.mod_name_is_active(xkb::MOD_NAME_NUM, eff);
        let alt_graph = state.mod_name_is_active(xkb::MOD_NAME_ISO_LEVEL3_SHIFT, eff);
        let scroll_lock = state.led_name_is_active(xkb::LED_NAME_SCROLL);

        self.mods = Mods {
            shift,
            cmd: ctrl,
            alt,
            ctrl,
            logo,
        };
        self.mod_state = KeyModifierState::default()
            .with_caps_lock(caps_lock)
            .with_num_lock(num_lock)
            .with_scroll_lock(scroll_lock)
            .with_alt_graph(alt_graph);
    }

    fn translate_key(&self, raw_keycode: u32) -> Option<(KeyEvent, bool)> {
        let state = self.state.as_ref()?;
        let xkb_code = xkb::Keycode::new(raw_keycode.saturating_add(8));
        let keysym = state.key_get_one_sym(xkb_code);
        let utf8 = state.key_get_utf8(xkb_code);
        let repeats = self
            .keymap
            .as_ref()
            .is_some_and(|km| km.key_repeats(xkb_code));
        let event = translate_xkb_key(keysym.raw(), &utf8, self.mods)?;
        Some((event, repeats))
    }
}

struct WaylandAppState {
    compositor: Option<wl_compositor::WlCompositor>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    rune_manager: Option<KylverRuneSurfaceManagerV1>,
    decoration_manager: Option<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1>,
    fractional_scale_manager: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    data_device_manager: Option<wl_data_device_manager::WlDataDeviceManager>,
    seat: Option<wl_seat::WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    touch: Option<wl_touch::WlTouch>,
    touch_tracker: TouchTracker,
    text_input_manager: Option<ZwpTextInputManagerV3>,
    text_input_manager_global: Option<u32>,
    text_input: Option<ZwpTextInputV3>,
    text_input_state: TextInputV3State,
    data_device: Option<wl_data_device::WlDataDevice>,
    clipboard_offer: Option<wl_data_offer::WlDataOffer>,
    clipboard_offer_mime: Option<String>,
    dnd_offer: Option<wl_data_offer::WlDataOffer>,
    offer_mimes: HashMap<ObjectId, String>,

    xkb: XkbState,
    pointer_pos: (f32, f32),
    pending_axis_dx: f32,
    pending_axis_dy: f32,
    has_pending_axis: bool,

    pending_width: u32,
    pending_height: u32,
    pending_activated: bool,
    configured: bool,

    events: VecDeque<WindowEvent>,
}

impl Drop for WaylandAppState {
    fn drop(&mut self) {
        if let Some(text_input) = self.text_input.take() {
            text_input.destroy();
        }
        if let Some(manager) = self.text_input_manager.take() {
            manager.destroy();
        }
        if let Some(touch) = self.touch.take()
            && touch.version() >= 3
        {
            touch.release();
        }
    }
}

impl WaylandAppState {
    fn new() -> Self {
        Self {
            compositor: None,
            wm_base: None,
            rune_manager: None,
            decoration_manager: None,
            fractional_scale_manager: None,
            data_device_manager: None,
            seat: None,
            pointer: None,
            keyboard: None,
            touch: None,
            touch_tracker: TouchTracker::new(),
            text_input_manager: None,
            text_input_manager_global: None,
            text_input: None,
            text_input_state: TextInputV3State::new(),
            data_device: None,
            clipboard_offer: None,
            clipboard_offer_mime: None,
            dnd_offer: None,
            offer_mimes: HashMap::new(),
            xkb: XkbState::new(),
            pointer_pos: (0.0, 0.0),
            pending_axis_dx: 0.0,
            pending_axis_dy: 0.0,
            has_pending_axis: false,
            pending_width: SETTINGS_WIDTH as u32,
            pending_height: SETTINGS_HEIGHT as u32,
            pending_activated: true,
            configured: false,
            events: VecDeque::new(),
        }
    }

    fn drain_events(&mut self) -> Vec<WindowEvent> {
        self.events.drain(..).collect()
    }

    fn ensure_text_input(&mut self, qh: &QueueHandle<Self>) {
        if self.text_input.is_none()
            && let (Some(manager), Some(seat)) = (&self.text_input_manager, &self.seat)
        {
            self.text_input = Some(manager.get_text_input(seat, qh, ()));
        }
    }

    fn sync_text_input(&mut self, ime_state: PanelImeState) -> bool {
        let Some(proxy) = self.text_input.as_ref() else {
            return false;
        };
        let requests = self.text_input_state.plan_sync(ime_state);
        if requests.is_empty() {
            return false;
        }
        apply_text_input_requests(proxy, &requests);
        true
    }

    fn read_clipboard_utf8(&self, conn: &Connection) -> Option<String> {
        let mime = self.clipboard_offer_mime.as_deref()?;
        let offer = self.clipboard_offer.as_ref()?;
        let (read_fd, write_fd) = std::io::pipe().ok()?;
        let owned_write: OwnedFd = write_fd.into();
        offer.receive(mime.to_owned(), owned_write.as_fd());
        drop(owned_write);
        let _ = conn.flush();

        let (tx, rx) = mpsc::channel();
        let _ = thread::Builder::new()
            .name("kylver-settings-clipboard".to_owned())
            .spawn(move || {
                let mut buf = Vec::new();
                let _ = read_fd.take(MAX_CLIPBOARD_BYTES).read_to_end(&mut buf);
                let _ = tx.send(buf);
            });

        let buf = rx.recv_timeout(CLIPBOARD_READ_TIMEOUT).ok()?;
        String::from_utf8(buf).ok()
    }
}

struct HeldKey {
    raw_keycode: u32,
    event: KeyEvent,
    next_repeat: Instant,
}

struct LoopData {
    conn: Connection,
    wayland: WaylandAppState,
    wl_surface: wl_surface::WlSurface,
    xdg_surface: xdg_surface::XdgSurface,
    rune_surface: KylverRuneSurfaceV1,
    runtime: CpuPanelRuntime<SettingsState>,
    logical_width: u32,
    logical_height: u32,
    scale: f32,
    repeat_info: KeyRepeatInfo,
    held_key: Option<HeldKey>,
    last_frame_at: Instant,
    last_hardware_poll: Option<Instant>,
    last_polled_page: Option<SettingsPage>,
    hardware_poll_token: Option<RegistrationToken>,
    hardware_poll_cadence: Option<Duration>,
    loop_handle: LoopHandle<'static, Self>,
    loop_signal: LoopSignal,
}

impl LoopData {
    fn process_wayland_events(&mut self) {
        let events = self.wayland.drain_events();
        for ev in events {
            match ev {
                WindowEvent::Configure {
                    width,
                    height,
                    activated,
                } => {
                    if width > 0 && height > 0 {
                        self.logical_width = width.clamp(1, MAX_SURFACE_DIMENSION);
                        self.logical_height = height.clamp(1, MAX_SURFACE_DIMENSION);
                        self.runtime.set_viewport(
                            (self.logical_width as f32, self.logical_height as f32),
                            self.scale,
                        );
                    }
                    let _ = self.runtime.update_state(|state, _| {
                        let prev = state.window_active;
                        state.set_window_active(activated);
                        prev != activated
                    });
                }
                WindowEvent::ScaleChanged(scale) => {
                    if (self.scale - scale).abs() > 0.001 {
                        self.scale = scale;
                        self.runtime.set_viewport(
                            (self.logical_width as f32, self.logical_height as f32),
                            self.scale,
                        );
                    }
                }
                WindowEvent::CloseRequested => {
                    self.loop_signal.stop();
                }
                WindowEvent::FrameDone {
                    slot_idx,
                    frame_seq,
                } => {
                    self.runtime.on_frame_done(slot_idx, frame_seq);
                }
                WindowEvent::GpuReset => {
                    // Clear any in-flight frame wait so a dropped `frame_done` during compositor
                    // GPU recovery cannot permanently stall rendering.
                    self.runtime.on_frame_done(0, self.runtime.frame_seq());
                    self.runtime.force_full_atlas_resync();
                }
                WindowEvent::PointerMove { x, y } => {
                    self.runtime.pointer_move(x, y);
                }
                WindowEvent::PointerLeave => {
                    self.runtime.pointer_leave();
                }
                WindowEvent::PointerButton {
                    x,
                    y,
                    button,
                    pressed,
                } => {
                    dispatch_pointer_button(&mut self.runtime, x, y, button, pressed);
                }
                WindowEvent::PointerScroll { x, y, dx, dy } => {
                    self.runtime.pointer_scroll(x, y, dx, dy);
                }
                WindowEvent::KeyboardEnter => {
                    self.runtime.set_keyboard_focus(true);
                }
                WindowEvent::KeyboardLeave => {
                    self.held_key = None;
                    self.runtime.set_keyboard_focus(false);
                }
                WindowEvent::KeyboardKey {
                    raw_keycode,
                    event,
                    pressed,
                    repeats,
                } => {
                    let is_recording = self.runtime.inspect_state(|s| {
                        s.recording_keybind.is_some() && !s.has_focused_text_input()
                    });
                    if is_recording {
                        if pressed {
                            let ev_clone = event.clone();
                            let _ = self
                                .runtime
                                .update_state(|state, tx| state.handle_key(&ev_clone, tx));
                        }
                        self.held_key = None;
                        continue;
                    }

                    if pressed
                        && matches!(event.key, rune::Key::Command('v'))
                        && let Some(pasted) = self.wayland.read_clipboard_utf8(&self.conn)
                        && !pasted.is_empty()
                    {
                        self.runtime.key_event(
                            KeyEvent {
                                key: rune::Key::Text(pasted),
                                mods: Mods::default(),
                            },
                            true,
                            false,
                        );
                        continue;
                    }

                    let _ = self.runtime.key_event(event.clone(), pressed, false);
                    if pressed && repeats && self.repeat_info.rate_hz > 0 {
                        let delay =
                            Duration::from_millis(self.repeat_info.delay_ms.max(100) as u64);
                        self.held_key = Some(HeldKey {
                            raw_keycode,
                            event,
                            next_repeat: Instant::now() + delay,
                        });
                    } else if !pressed
                        && self
                            .held_key
                            .as_ref()
                            .is_some_and(|h| h.raw_keycode == raw_keycode)
                    {
                        self.held_key = None;
                    }
                }
                WindowEvent::KeyboardModifiers { mods, mod_state } => {
                    self.runtime.set_modifiers(mods, mod_state);
                }
                WindowEvent::KeyboardRepeatInfo(info) => {
                    self.repeat_info = info;
                }
                WindowEvent::ImeFocus { entered } => {
                    self.runtime.ime_focus(entered);
                    if entered {
                        let _ = self.wayland.sync_text_input(self.runtime.ime_state());
                    }
                }
                WindowEvent::ImePreedit {
                    text,
                    cursor_begin,
                    cursor_end,
                } => {
                    self.runtime.ime_preedit(text, cursor_begin, cursor_end);
                }
                WindowEvent::ImeCommit { text } => {
                    self.runtime.ime_commit(text);
                }
                WindowEvent::ImeDeleteSurrounding {
                    before_length,
                    after_length,
                } => {
                    self.runtime
                        .ime_delete_surrounding(before_length, after_length);
                }
                WindowEvent::Touch {
                    id,
                    phase,
                    x,
                    y,
                    time_ms,
                } => {
                    self.runtime.touch(id, phase, x, y, time_ms);
                }
            }
        }
        // Flush pending protocol replies (such as `xdg_wm_base.pong`,
        // `xdg_surface.ack_configure`, and `zwp_text_input_v3` syncs) promptly even when no frame
        // is committed this tick.
        let _ = self.conn.flush();
    }

    fn tick_key_repeat(&mut self) {
        let now = Instant::now();
        let Some(held) = self.held_key.as_mut() else {
            return;
        };
        if now < held.next_repeat || self.repeat_info.rate_hz <= 0 {
            return;
        }
        let interval =
            Duration::from_millis((1000 / self.repeat_info.rate_hz.max(1)).max(15) as u64);
        let ev = held.event.clone();
        held.next_repeat = now + interval;
        let _ = self.runtime.key_event(ev, true, true);
    }

    fn poll_and_render(&mut self) {
        let _ = self.runtime.update_state(SettingsState::poll);

        let should_close = self.runtime.inspect_state(|s| s.should_close);
        if should_close {
            self.loop_signal.stop();
            return;
        }

        if !self.wayland.configured {
            return;
        }

        if self.runtime.has_frame_in_flight() || !self.runtime.needs_frame() {
            return;
        }

        let now = Instant::now();
        let dt = now.duration_since(self.last_frame_at).as_secs_f64();
        self.last_frame_at = now;

        let glass = self.runtime.inspect_state(|s| s.glass_spec());
        match self.runtime.step_frame(dt, glass) {
            Ok(Some(meta)) => {
                let _ = reconcile_post_frame_recording(&mut self.runtime);
                let _ = self.wayland.sync_text_input(self.runtime.ime_state());
                if self.runtime.take_ring_reattach() {
                    self.rune_surface
                        .attach_ring(self.runtime.ring_fd(), self.runtime.ring_byte_size());
                }
                let w = self.logical_width.max(1);
                let h = self.logical_height.max(1);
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
            Err(err) => {
                tracing::error!(error = %err, "failed to step kylver-settings frame");
            }
        }
    }

    fn handle_focus_request(&mut self, req: FocusRequest) {
        let target_page = req.page.as_deref().and_then(SettingsPage::parse);
        let _ = self.runtime.update_state(|state, tx| {
            state.refresh_from_host();
            if let Some(page) = target_page {
                state.navigate_to(page);
            }
            if state.pending_font_sync {
                state.pending_font_sync = false;
                state.sync_font_families(tx);
            }
            let _ = state.host.focus_settings_window();
            true
        });
        self.poll_and_render();
        self.sync_hardware_poll_timer();
    }

    fn handle_config_change(&mut self, change: ConfigChange) {
        let _ = self.runtime.update_state(|state, tx| {
            state.reload_for_change(change);
            if state.pending_font_sync {
                state.pending_font_sync = false;
                state.sync_font_families(tx);
            }
            true
        });
        self.poll_and_render();
        self.sync_hardware_poll_timer();
    }

    fn hardware_poll_inputs(&mut self) -> (SettingsPage, bool, bool, bool) {
        self.runtime.inspect_state(|s| {
            let discovering = s.bluetooth.default_adapter().is_some_and(|a| a.discovering);
            (
                s.page,
                s.window_active,
                discovering,
                s.display_revert_pending.is_some(),
            )
        })
    }

    fn disarm_hardware_poll_timer(&mut self) {
        if let Some(token) = self.hardware_poll_token.take() {
            self.loop_handle.remove(token);
        }
        self.hardware_poll_cadence = None;
        self.last_hardware_poll = None;
        self.last_polled_page = None;
    }

    /// Synchronizes the `calloop` hardware-polling timer with the active page, focus state,
    /// Bluetooth discovery flag, and display-revert countdown.
    ///
    /// Removes the timer registration completely whenever [`adaptive_poll_interval`] returns
    /// `None` (zero timer wakeups while idle or unfocused), and immediately re-arms a fresh timer
    /// on page or cadence transitions.
    fn sync_hardware_poll_timer(&mut self) {
        let (page, focused, bt_discovering, revert_pending) = self.hardware_poll_inputs();
        let Some(cadence) = adaptive_poll_interval(page, focused, bt_discovering, revert_pending)
        else {
            self.disarm_hardware_poll_timer();
            return;
        };

        let page_changed = self.last_polled_page != Some(page);
        let cadence_changed = self.hardware_poll_cadence != Some(cadence);
        if self.hardware_poll_token.is_some() && !page_changed && !cadence_changed {
            return;
        }

        if let Some(token) = self.hardware_poll_token.take() {
            self.loop_handle.remove(token);
        }
        if page_changed {
            self.last_hardware_poll = None;
        }
        self.hardware_poll_cadence = Some(cadence);
        self.last_polled_page = Some(page);

        let timer = if page_changed {
            Timer::immediate()
        } else {
            Timer::from_duration(cadence)
        };

        match self
            .loop_handle
            .insert_source(timer, |_, _, data: &mut Self| {
                match data.tick_hardware_poll() {
                    Some(next) => TimeoutAction::ToDuration(next),
                    None => {
                        data.hardware_poll_token = None;
                        data.hardware_poll_cadence = None;
                        data.last_hardware_poll = None;
                        data.last_polled_page = None;
                        TimeoutAction::Drop
                    }
                }
            }) {
            Ok(token) => {
                self.hardware_poll_token = Some(token);
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to arm adaptive hardware poll timer");
                self.hardware_poll_cadence = None;
                self.last_polled_page = None;
            }
        }
    }

    fn tick_hardware_poll(&mut self) -> Option<Duration> {
        let (page, focused, bt_discovering, revert_pending) = self.hardware_poll_inputs();
        let interval = adaptive_poll_interval(page, focused, bt_discovering, revert_pending)?;
        let now = Instant::now();
        if let Some(last) = self.last_hardware_poll {
            let elapsed = now.saturating_duration_since(last);
            if elapsed < interval {
                return Some(interval.saturating_sub(elapsed));
            }
        }
        self.last_hardware_poll = Some(now);
        self.last_polled_page = Some(page);
        let _ = self.runtime.update_state(|state, _| {
            let mut changed = state.tick_display_revert_countdown(now);
            if state.window_active {
                changed |= state.refresh_active_hardware_page();
            }
            changed
        });
        self.poll_and_render();

        let (next_page, next_focused, next_bt, next_revert) = self.hardware_poll_inputs();
        let next_interval = adaptive_poll_interval(next_page, next_focused, next_bt, next_revert)?;
        self.hardware_poll_cadence = Some(next_interval);
        self.last_polled_page = Some(next_page);
        Some(next_interval)
    }
}

fn on_settings_key(state: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    state.handle_key(ev, tx)
}

/// Dispatches a pointer button event to `runtime`, arming post-frame outside-click cancellation
/// on pointer release (so Rune's `on_press_tx` handlers run first during `step_frame`) and
/// cancelling immediately on press if a text input already holds focus.
pub fn dispatch_pointer_button(
    runtime: &mut CpuPanelRuntime<SettingsState>,
    x: f32,
    y: f32,
    button: PointerButton,
    pressed: bool,
) {
    if button == PointerButton::Secondary
        && pressed
        && runtime.inspect_state(|s| s.bar_widget_drag.is_active())
    {
        runtime.runtime_mut().cancel_pointer();
        let _ = runtime.update_state(|state, _| state.cancel_bar_widget_drag());
        return;
    }
    runtime.pointer_button(x, y, button, pressed);
    if pressed {
        let _ = runtime.update_state(|state, _| {
            if state.recording_keybind.is_some() && state.has_focused_text_input() {
                state.cancel_recording_keybind();
                true
            } else {
                false
            }
        });
    } else {
        let _ = runtime.update_state(|state, _| {
            if state.recording_keybind.is_some() {
                state.pending_recording_cancel = Some(state.recording_generation);
            }
            false
        });
    }
}

/// Reconciles keybind recording state immediately after `CpuPanelRuntime::step_frame` drains
/// queued pointer events: cancels recording if a text input gained focus or if a pointer release
/// completed without hitting any keybind capture button.
pub fn reconcile_post_frame_recording(runtime: &mut CpuPanelRuntime<SettingsState>) -> bool {
    runtime.update_state(|state, _| {
        let cancel_for_focus = state.recording_keybind.is_some() && state.has_focused_text_input();
        let cancel_for_outside_click =
            state
                .pending_recording_cancel
                .take()
                .is_some_and(|armed_gen| {
                    state.recording_keybind.is_some() && state.recording_generation == armed_gen
                });
        if cancel_for_focus || cancel_for_outside_click {
            state.cancel_recording_keybind();
            true
        } else {
            false
        }
    })
}

/// Runs the standalone GPU-free Wayland `kylver-settings` application on `calloop`.
///
/// # Errors
/// Returns an actionable error if connecting to Wayland fails or if the running compositor does
/// not advertise `kylver_rune_surface_manager_v1`.
pub fn run_wayland_settings(initial_page: SettingsPage) -> Result<()> {
    let conn = Connection::connect_to_env()
        .context("failed to connect to Wayland display (is WAYLAND_DISPLAY set?)")?;
    let mut event_queue: EventQueue<WaylandAppState> = conn.new_event_queue();
    let qh = event_queue.handle();
    let mut wayland = WaylandAppState::new();

    let display = conn.display();
    let _registry = display.get_registry(&qh, ());

    // Roundtrip 1 discovers globals; roundtrip 2 populates seat capabilities & data device.
    event_queue
        .roundtrip(&mut wayland)
        .context("Wayland registry roundtrip failed")?;
    if wayland.seat.is_some()
        && let (Some(ddm), Some(seat)) = (&wayland.data_device_manager, &wayland.seat)
    {
        wayland.data_device = Some(ddm.get_data_device(seat, &qh, ()));
    }
    event_queue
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
    let Some(rune_manager) = wayland.rune_manager.clone() else {
        bail!("{MISSING_COMPOSITOR_ERROR}");
    };

    let wl_surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&wl_surface, &qh, ());
    let xdg_toplevel = xdg_surface.get_toplevel(&qh, ());
    xdg_toplevel.set_app_id(APP_ID.to_owned());
    xdg_toplevel.set_title("Kylver Settings".to_owned());
    xdg_toplevel.set_min_size(MIN_WIDTH as i32, MIN_HEIGHT as i32);

    let _toplevel_decoration = wayland.decoration_manager.as_ref().map(|mgr| {
        let deco = mgr.get_toplevel_decoration(&xdg_toplevel, &qh, ());
        deco.set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide);
        deco
    });
    let _fractional_scale = wayland
        .fractional_scale_manager
        .as_ref()
        .map(|mgr| mgr.get_fractional_scale(&wl_surface, &qh, ()));

    let rune_surface = rune_manager.attach_surface(&wl_surface, &qh, ());

    // Initial empty commit triggers initial xdg_toplevel + xdg_surface configure.
    wl_surface.commit();
    event_queue
        .roundtrip(&mut wayland)
        .context("initial xdg_surface configure roundtrip failed")?;

    let initial_w = wayland.pending_width.clamp(1, MAX_SURFACE_DIMENSION);
    let initial_h = wayland.pending_height.clamp(1, MAX_SURFACE_DIMENSION);

    // Initialize fonts, live host, SettingsState, and GPU-free CpuPanelRuntime.
    let fonts = shell_fonts();
    let host: Arc<dyn KylverSettingsHost> = Arc::new(LiveSettingsHost::new(Some(fonts)));
    let state = SettingsState::new(host, initial_page);
    let initial_families = state.look.families.clone();

    let mut runtime = CpuPanelRuntime::new(
        APP_ID,
        state,
        view,
        (initial_w as f32, initial_h as f32),
        1.0,
    )
    .context("failed to initialize GPU-free CpuPanelRuntime")?;
    runtime.runtime_mut().on_key = Some(on_settings_key);
    let _ = register_shell_fonts_on_runtime(runtime.runtime_mut(), Some(&initial_families));
    apply_shell_fonts_to_runtime(runtime.runtime_mut(), fonts, Some(&initial_families));

    // Attach initial memfd ring right away.
    rune_surface.attach_ring(runtime.ring_fd(), runtime.ring_byte_size());
    let _ = runtime.take_ring_reattach();

    // Start single-instance Unix socket server and live config watcher.
    let (_instance_guard, instance_rx) = match SingleInstanceServer::bind_default() {
        Ok((srv, rx)) => (Some(srv), Some(rx)),
        Err(err) => {
            tracing::warn!(error = %err, "could not bind single-instance socket; continuing");
            (None, None)
        }
    };
    let (_watcher_guard, watcher_rx) = match kylver_config_dir().map(ConfigWatcher::spawn) {
        Some(Ok((guard, rx))) => (Some(guard), Some(rx)),
        Some(Err(err)) => {
            tracing::warn!(error = %err, "could not start config file watcher; continuing");
            (None, None)
        }
        None => (None, None),
    };

    let mut event_loop: EventLoop<'static, LoopData> =
        EventLoop::try_new().context("failed to create calloop event loop")?;
    let loop_handle = event_loop.handle();
    let loop_signal = event_loop.get_signal();

    // Wayland dispatch source.
    let wayland_source = WaylandSource::new(conn.clone(), event_queue);
    loop_handle
        .insert_source(wayland_source, |_, queue, data: &mut LoopData| {
            let count = queue.dispatch_pending(&mut data.wayland)?;
            data.process_wayland_events();
            data.poll_and_render();
            data.sync_hardware_poll_timer();
            Ok(count)
        })
        .map_err(|err| anyhow::anyhow!("failed to insert WaylandSource into calloop: {err}"))?;

    // Single-instance focus/navigate channel.
    if let Some(rx) = instance_rx {
        loop_handle
            .insert_source(rx, |ev, _, data: &mut LoopData| {
                if let channel::Event::Msg(req) = ev {
                    data.handle_focus_request(req);
                }
            })
            .map_err(|err| anyhow::anyhow!("failed to insert instance channel: {err}"))?;
    }

    // Live config watcher channel.
    if let Some(rx) = watcher_rx {
        loop_handle
            .insert_source(rx, |ev, _, data: &mut LoopData| {
                if let channel::Event::Msg(change) = ev {
                    data.handle_config_change(change);
                }
            })
            .map_err(|err| anyhow::anyhow!("failed to insert config watcher channel: {err}"))?;
    }

    // Periodic tick for animations, key repeat, blur commits, and async font discovery.
    loop_handle
        .insert_source(
            Timer::from_duration(ACTIVE_TICK),
            |_, _, data: &mut LoopData| {
                data.tick_key_repeat();
                data.poll_and_render();
                data.sync_hardware_poll_timer();
                let active = data.runtime.needs_frame() || data.held_key.is_some();
                TimeoutAction::ToDuration(if active { ACTIVE_TICK } else { IDLE_POLL_TICK })
            },
        )
        .map_err(|err| anyhow::anyhow!("failed to insert frame timer: {err}"))?;

    let mut data = LoopData {
        conn,
        wayland,
        wl_surface,
        xdg_surface,
        rune_surface,
        runtime,
        logical_width: initial_w,
        logical_height: initial_h,
        scale: 1.0,
        repeat_info: KeyRepeatInfo::default(),
        held_key: None,
        last_frame_at: Instant::now(),
        last_hardware_poll: None,
        last_polled_page: None,
        hardware_poll_token: None,
        hardware_poll_cadence: None,
        loop_handle,
        loop_signal,
    };

    // Process any events captured during initial roundtrip, render the opening frame, and arm
    // the adaptive hardware-polling timer only if the opening page requires it.
    data.process_wayland_events();
    data.poll_and_render();
    data.sync_hardware_poll_timer();

    event_loop
        .run(None, &mut data, |d| {
            d.process_wayland_events();
            d.poll_and_render();
            d.sync_hardware_poll_timer();
        })
        .context("kylver-settings calloop event loop failed")?;

    // Cleanly tear down protocol proxies in reverse dependency order.
    data.rune_surface.destroy();
    xdg_toplevel.destroy();
    data.xdg_surface.destroy();
    data.wl_surface.destroy();
    let _ = data.conn.flush();
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────────
// wayland-client Dispatch implementations
// ─────────────────────────────────────────────────────────────────────────────

impl Dispatch<wl_registry::WlRegistry, ()> for WaylandAppState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_compositor" if state.compositor.is_none() => {
                    state.compositor = Some(registry.bind::<wl_compositor::WlCompositor, _, _>(
                        name,
                        version.min(6),
                        qh,
                        (),
                    ));
                }
                "xdg_wm_base" if state.wm_base.is_none() => {
                    state.wm_base = Some(registry.bind::<xdg_wm_base::XdgWmBase, _, _>(
                        name,
                        version.min(6),
                        qh,
                        (),
                    ));
                }
                "kylver_rune_surface_manager_v1" if state.rune_manager.is_none() => {
                    state.rune_manager = Some(registry.bind::<KylverRuneSurfaceManagerV1, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat =
                        Some(registry.bind::<wl_seat::WlSeat, _, _>(name, version.min(9), qh, ()));
                    state.ensure_text_input(qh);
                }
                "zxdg_decoration_manager_v1" if state.decoration_manager.is_none() => {
                    state.decoration_manager = Some(
                        registry.bind::<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ),
                    );
                }
                "wp_fractional_scale_manager_v1" if state.fractional_scale_manager.is_none() => {
                    state.fractional_scale_manager = Some(registry.bind::<
                        wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
                        _,
                        _,
                    >(name, version.min(1), qh, ()));
                }
                "wl_data_device_manager" if state.data_device_manager.is_none() => {
                    state.data_device_manager = Some(
                        registry.bind::<wl_data_device_manager::WlDataDeviceManager, _, _>(
                            name,
                            version.min(3),
                            qh,
                            (),
                        ),
                    );
                }
                "zwp_text_input_manager_v3" if state.text_input_manager.is_none() => {
                    let manager =
                        registry.bind::<ZwpTextInputManagerV3, _, _>(name, version.min(1), qh, ());
                    state.text_input_manager = Some(manager);
                    state.text_input_manager_global = Some(name);
                    state.ensure_text_input(qh);
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name }
                if state.text_input_manager_global == Some(name) =>
            {
                state.text_input_manager_global = None;
                if let Some(text_input) = state.text_input.take() {
                    text_input.destroy();
                }
                if let Some(manager) = state.text_input_manager.take() {
                    manager.destroy();
                }
                if let Some(leave_event) = state.text_input_state.on_global_removed() {
                    state.events.push_back(leave_event.into());
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_compositor::WlCompositor, ()> for WaylandAppState {
    fn event(
        _state: &mut Self,
        _proxy: &wl_compositor::WlCompositor,
        _event: wl_compositor::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for WaylandAppState {
    fn event(
        _state: &mut Self,
        _proxy: &wl_surface::WlSurface,
        _event: wl_surface::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for WaylandAppState {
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

impl Dispatch<xdg_surface::XdgSurface, ()> for WaylandAppState {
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
            state.configured = true;
            state.events.push_back(WindowEvent::Configure {
                width: state.pending_width,
                height: state.pending_height,
                activated: state.pending_activated,
            });
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for WaylandAppState {
    fn event(
        state: &mut Self,
        _toplevel: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                if width > 0 {
                    state.pending_width = width as u32;
                }
                if height > 0 {
                    state.pending_height = height as u32;
                }
                let activated_code = xdg_toplevel::State::Activated as u32;
                let activated = states
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|&chunk| u32::from_ne_bytes(chunk) == activated_code);
                state.pending_activated = activated || !state.configured;
            }
            xdg_toplevel::Event::Close => {
                state.events.push_back(WindowEvent::CloseRequested);
            }
            _ => {}
        }
    }
}

impl Dispatch<KylverRuneSurfaceManagerV1, ()> for WaylandAppState {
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

impl Dispatch<KylverRuneSurfaceV1, ()> for WaylandAppState {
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

impl Dispatch<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1, ()> for WaylandAppState {
    fn event(
        _state: &mut Self,
        _proxy: &zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
        _event: zxdg_decoration_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1, ()> for WaylandAppState {
    fn event(
        _state: &mut Self,
        _proxy: &zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
        _event: zxdg_toplevel_decoration_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, ()> for WaylandAppState {
    fn event(
        _state: &mut Self,
        _proxy: &wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
        _event: wp_fractional_scale_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for WaylandAppState {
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

impl Dispatch<wl_seat::WlSeat, ()> for WaylandAppState {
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
            if caps.contains(wl_seat::Capability::Pointer) {
                if state.pointer.is_none() {
                    state.pointer = Some(seat.get_pointer(qh, ()));
                }
            } else if let Some(ptr) = state.pointer.take() {
                if ptr.version() >= 3 {
                    ptr.release();
                }
                state.events.push_back(WindowEvent::PointerLeave);
            }

            if caps.contains(wl_seat::Capability::Keyboard) {
                if state.keyboard.is_none() {
                    state.keyboard = Some(seat.get_keyboard(qh, ()));
                }
            } else if let Some(kbd) = state.keyboard.take() {
                if kbd.version() >= 3 {
                    kbd.release();
                }
                state.events.push_back(WindowEvent::KeyboardLeave);
            }

            if caps.contains(wl_seat::Capability::Touch) {
                if state.touch.is_none() {
                    state.touch = Some(seat.get_touch(qh, ()));
                }
            } else if let Some(touch) = state.touch.take() {
                if touch.version() >= 3 {
                    touch.release();
                }
                for cancelled in state.touch_tracker.on_cancel() {
                    state.events.push_back(WindowEvent::Touch {
                        id: cancelled.id,
                        phase: cancelled.phase,
                        x: cancelled.x,
                        y: cancelled.y,
                        time_ms: cancelled.time_ms,
                    });
                }
            }
        }
    }
}

impl Dispatch<wl_touch::WlTouch, ()> for WaylandAppState {
    fn event(
        state: &mut Self,
        _touch: &wl_touch::WlTouch,
        event: wl_touch::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_touch::Event::Down {
                time,
                surface,
                id,
                x,
                y,
                ..
            } => {
                let ev = state
                    .touch_tracker
                    .on_down(surface.id(), id, x as f32, y as f32, time);
                state.events.push_back(WindowEvent::Touch {
                    id: ev.id,
                    phase: ev.phase,
                    x: ev.x,
                    y: ev.y,
                    time_ms: ev.time_ms,
                });
            }
            wl_touch::Event::Motion { time, id, x, y } => {
                if let Some(ev) = state.touch_tracker.on_motion(id, x as f32, y as f32, time) {
                    state.events.push_back(WindowEvent::Touch {
                        id: ev.id,
                        phase: ev.phase,
                        x: ev.x,
                        y: ev.y,
                        time_ms: ev.time_ms,
                    });
                }
            }
            wl_touch::Event::Up { time, id, .. } => {
                if let Some(ev) = state.touch_tracker.on_up(id, time) {
                    state.events.push_back(WindowEvent::Touch {
                        id: ev.id,
                        phase: ev.phase,
                        x: ev.x,
                        y: ev.y,
                        time_ms: ev.time_ms,
                    });
                }
            }
            wl_touch::Event::Cancel => {
                for ev in state.touch_tracker.on_cancel() {
                    state.events.push_back(WindowEvent::Touch {
                        id: ev.id,
                        phase: ev.phase,
                        x: ev.x,
                        y: ev.y,
                        time_ms: ev.time_ms,
                    });
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpTextInputManagerV3, ()> for WaylandAppState {
    fn event(
        _state: &mut Self,
        _proxy: &ZwpTextInputManagerV3,
        _event: zwp_text_input_manager_v3::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpTextInputV3, ()> for WaylandAppState {
    fn event(
        state: &mut Self,
        _proxy: &ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwp_text_input_v3::Event::Enter { surface } => {
                let ev = state.text_input_state.on_enter(surface.id());
                state.events.push_back(ev.into());
            }
            zwp_text_input_v3::Event::Leave { surface } => {
                let ev = state.text_input_state.on_leave(surface.id());
                state.events.push_back(ev.into());
            }
            zwp_text_input_v3::Event::PreeditString {
                text,
                cursor_begin,
                cursor_end,
            } => {
                state
                    .text_input_state
                    .on_preedit_string(text, cursor_begin, cursor_end);
            }
            zwp_text_input_v3::Event::CommitString { text } => {
                state.text_input_state.on_commit_string(text);
            }
            zwp_text_input_v3::Event::DeleteSurroundingText {
                before_length,
                after_length,
            } => {
                state
                    .text_input_state
                    .on_delete_surrounding_text(before_length, after_length);
            }
            zwp_text_input_v3::Event::Done { serial } => {
                for ev in state.text_input_state.on_done(serial) {
                    state.events.push_back(ev.into());
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for WaylandAppState {
    fn event(
        state: &mut Self,
        pointer: &wl_pointer::WlPointer,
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
                let x = surface_x as f32;
                let y = surface_y as f32;
                state.pointer_pos = (x, y);
                state.events.push_back(WindowEvent::PointerMove { x, y });
            }
            wl_pointer::Event::Leave { .. } => {
                state.has_pending_axis = false;
                state.pending_axis_dx = 0.0;
                state.pending_axis_dy = 0.0;
                state.events.push_back(WindowEvent::PointerLeave);
            }
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(btn_state),
                ..
            } => {
                let (x, y) = state.pointer_pos;
                let pressed = btn_state == wl_pointer::ButtonState::Pressed;
                state.events.push_back(WindowEvent::PointerButton {
                    x,
                    y,
                    button: translate_linux_button(button),
                    pressed,
                });
            }
            wl_pointer::Event::Axis {
                axis: WEnum::Value(axis),
                value,
                ..
            } => {
                match axis {
                    wl_pointer::Axis::VerticalScroll => {
                        state.pending_axis_dy -= value as f32;
                        state.has_pending_axis = true;
                    }
                    wl_pointer::Axis::HorizontalScroll => {
                        state.pending_axis_dx -= value as f32;
                        state.has_pending_axis = true;
                    }
                    _ => {}
                }
                if pointer.version() < 5 && state.has_pending_axis {
                    let dx = state.pending_axis_dx;
                    let dy = state.pending_axis_dy;
                    state.pending_axis_dx = 0.0;
                    state.pending_axis_dy = 0.0;
                    state.has_pending_axis = false;
                    let (x, y) = state.pointer_pos;
                    state
                        .events
                        .push_back(WindowEvent::PointerScroll { x, y, dx, dy });
                }
            }
            wl_pointer::Event::Frame if state.has_pending_axis => {
                let dx = state.pending_axis_dx;
                let dy = state.pending_axis_dy;
                state.pending_axis_dx = 0.0;
                state.pending_axis_dy = 0.0;
                state.has_pending_axis = false;
                let (x, y) = state.pointer_pos;
                state
                    .events
                    .push_back(WindowEvent::PointerScroll { x, y, dx, dy });
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for WaylandAppState {
    fn event(
        state: &mut Self,
        _keyboard: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                state.xkb.load_keymap_fd(fd, size);
            }
            wl_keyboard::Event::Enter { .. } => {
                state.events.push_back(WindowEvent::KeyboardEnter);
            }
            wl_keyboard::Event::Leave { .. } => {
                state.events.push_back(WindowEvent::KeyboardLeave);
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(key_state),
                ..
            } => {
                let pressed = key_state == wl_keyboard::KeyState::Pressed;
                if let Some((ev, repeats)) = state.xkb.translate_key(key) {
                    state.events.push_back(WindowEvent::KeyboardKey {
                        raw_keycode: key,
                        event: ev,
                        pressed,
                        repeats,
                    });
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                state
                    .xkb
                    .update_modifiers(mods_depressed, mods_latched, mods_locked, group);
                state.events.push_back(WindowEvent::KeyboardModifiers {
                    mods: state.xkb.mods,
                    mod_state: state.xkb.mod_state,
                });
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

impl Dispatch<wl_data_device_manager::WlDataDeviceManager, ()> for WaylandAppState {
    fn event(
        _state: &mut Self,
        _proxy: &wl_data_device_manager::WlDataDeviceManager,
        _event: wl_data_device_manager::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for WaylandAppState {
    fn event(
        state: &mut Self,
        _proxy: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::DataOffer { .. } => {
                if state.offer_mimes.len() >= MAX_TRACKED_OFFERS {
                    state.offer_mimes.clear();
                }
            }
            wl_data_device::Event::Enter { id, .. } => {
                if let Some(old) = state.dnd_offer.take() {
                    state.offer_mimes.remove(&old.id());
                    old.destroy();
                }
                if let Some(offer) = &id {
                    state.offer_mimes.remove(&offer.id());
                }
                state.dnd_offer = id;
            }
            wl_data_device::Event::Leave | wl_data_device::Event::Drop => {
                if let Some(old) = state.dnd_offer.take() {
                    state.offer_mimes.remove(&old.id());
                    old.destroy();
                }
            }
            wl_data_device::Event::Selection { id } => {
                if let Some(old) = state.clipboard_offer.take() {
                    state.offer_mimes.remove(&old.id());
                    old.destroy();
                }
                state.clipboard_offer_mime = id
                    .as_ref()
                    .and_then(|offer| state.offer_mimes.remove(&offer.id()));
                state.clipboard_offer = id;
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(WaylandAppState, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
    ]);
}

impl Dispatch<wl_data_offer::WlDataOffer, ()> for WaylandAppState {
    fn event(
        state: &mut Self,
        offer: &wl_data_offer::WlDataOffer,
        event: wl_data_offer::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            if mime_type == MIME_UTF8 {
                // Always prefer `text/plain;charset=utf-8` over legacy `UTF8_STRING`.
                state.offer_mimes.insert(offer.id(), MIME_UTF8.to_owned());
            } else if mime_type == MIME_UTF8_LEGACY {
                state
                    .offer_mimes
                    .entry(offer.id())
                    .or_insert_with(|| MIME_UTF8_LEGACY.to_owned());
            }
        }
    }
}

impl Dispatch<wl_data_source::WlDataSource, ()> for WaylandAppState {
    fn event(
        _state: &mut Self,
        _proxy: &wl_data_source::WlDataSource,
        _event: wl_data_source::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;

    use kylver_protocol::shm_ring::PanelGlassSpec;

    use super::*;
    use crate::host::InMemorySettingsHost;

    #[test]
    fn wayland_app_state_binds_text_input_v3_in_either_order_and_applies_done_semantics() {
        for manager_first in [true, false] {
            let (client_sock, _server_sock) = UnixStream::pair().expect("socketpair");
            let conn = Connection::from_socket(client_sock).expect("wayland connection");
            let queue: EventQueue<WaylandAppState> = conn.new_event_queue();
            let qh = queue.handle();
            let mut state = WaylandAppState::new();
            let registry = conn.display().get_registry(&qh, ());

            let globals = if manager_first {
                [
                    ("wl_compositor", 1_u32, 4_u32),
                    ("zwp_text_input_manager_v3", 2, 1),
                    ("wl_seat", 3, 7),
                ]
            } else {
                [
                    ("wl_compositor", 1, 4),
                    ("wl_seat", 3, 7),
                    ("zwp_text_input_manager_v3", 2, 1),
                ]
            };

            for (iface, name, version) in globals {
                <WaylandAppState as Dispatch<wl_registry::WlRegistry, ()>>::event(
                    &mut state,
                    &registry,
                    wl_registry::Event::Global {
                        name,
                        interface: iface.to_owned(),
                        version,
                    },
                    &(),
                    &conn,
                    &qh,
                );
            }
            assert!(
                state.text_input.is_some(),
                "zwp_text_input_v3 must bind when manager_first={manager_first}"
            );

            let surface = state
                .compositor
                .as_ref()
                .expect("compositor")
                .create_surface(&qh, ());
            let ti = state.text_input.clone().expect("text_input");

            // Unfocused sync is a no-op.
            assert!(!state.sync_text_input(PanelImeState {
                enabled: true,
                secure: false,
                cursor_rect: Some([10, 20, 2, 16]),
            }));

            <WaylandAppState as Dispatch<ZwpTextInputV3, ()>>::event(
                &mut state,
                &ti,
                zwp_text_input_v3::Event::Enter {
                    surface: surface.clone(),
                },
                &(),
                &conn,
                &qh,
            );
            assert!(matches!(
                state.drain_events().as_slice(),
                [WindowEvent::ImeFocus { entered: true }]
            ));

            // First sync enables; duplicate sync deduplicates; password switch re-syncs.
            assert!(state.sync_text_input(PanelImeState {
                enabled: true,
                secure: false,
                cursor_rect: Some([10, 20, 2, 16]),
            }));
            assert!(!state.sync_text_input(PanelImeState {
                enabled: true,
                secure: false,
                cursor_rect: Some([10, 20, 2, 16]),
            }));
            assert!(state.sync_text_input(PanelImeState {
                enabled: true,
                secure: true,
                cursor_rect: None,
            }));

            // Double-buffered events buffer until done, then flush delete -> commit -> preedit.
            <WaylandAppState as Dispatch<ZwpTextInputV3, ()>>::event(
                &mut state,
                &ti,
                zwp_text_input_v3::Event::PreeditString {
                    text: Some("あ".to_owned()),
                    cursor_begin: 0,
                    cursor_end: 3,
                },
                &(),
                &conn,
                &qh,
            );
            <WaylandAppState as Dispatch<ZwpTextInputV3, ()>>::event(
                &mut state,
                &ti,
                zwp_text_input_v3::Event::CommitString {
                    text: Some("設定".to_owned()),
                },
                &(),
                &conn,
                &qh,
            );
            <WaylandAppState as Dispatch<ZwpTextInputV3, ()>>::event(
                &mut state,
                &ti,
                zwp_text_input_v3::Event::DeleteSurroundingText {
                    before_length: 1,
                    after_length: 0,
                },
                &(),
                &conn,
                &qh,
            );
            assert!(state.drain_events().is_empty());

            <WaylandAppState as Dispatch<ZwpTextInputV3, ()>>::event(
                &mut state,
                &ti,
                zwp_text_input_v3::Event::Done { serial: 2 },
                &(),
                &conn,
                &qh,
            );
            let done_events = state.drain_events();
            assert_eq!(done_events.len(), 3);
            assert!(matches!(
                &done_events[0],
                WindowEvent::ImeDeleteSurrounding {
                    before_length: 1,
                    after_length: 0
                }
            ));
            assert!(matches!(
                &done_events[1],
                WindowEvent::ImeCommit { text } if text == "設定"
            ));
            assert!(matches!(
                &done_events[2],
                WindowEvent::ImePreedit {
                    text: Some(t),
                    cursor_begin: 0,
                    cursor_end: 3
                } if t == "あ"
            ));

            // Leave resets sync state so re-entry re-enables cleanly.
            <WaylandAppState as Dispatch<ZwpTextInputV3, ()>>::event(
                &mut state,
                &ti,
                zwp_text_input_v3::Event::Leave { surface },
                &(),
                &conn,
                &qh,
            );
            assert!(matches!(
                state.drain_events().as_slice(),
                [WindowEvent::ImeFocus { entered: false }]
            ));
            assert!(!state.sync_text_input(PanelImeState {
                enabled: true,
                secure: true,
                cursor_rect: None,
            }));
        }
    }

    #[test]
    fn wayland_app_state_tracks_wl_touch_and_cancels_on_capability_drop() {
        let (client_sock, _server_sock) = UnixStream::pair().expect("socketpair");
        let conn = Connection::from_socket(client_sock).expect("wayland connection");
        let queue: EventQueue<WaylandAppState> = conn.new_event_queue();
        let qh = queue.handle();
        let mut state = WaylandAppState::new();
        let registry = conn.display().get_registry(&qh, ());

        for (name, iface, version) in [(1_u32, "wl_compositor", 4_u32), (2, "wl_seat", 7)] {
            <WaylandAppState as Dispatch<wl_registry::WlRegistry, ()>>::event(
                &mut state,
                &registry,
                wl_registry::Event::Global {
                    name,
                    interface: iface.to_owned(),
                    version,
                },
                &(),
                &conn,
                &qh,
            );
        }

        let seat = state.seat.clone().expect("seat");
        <WaylandAppState as Dispatch<wl_seat::WlSeat, ()>>::event(
            &mut state,
            &seat,
            wl_seat::Event::Capabilities {
                capabilities: WEnum::Value(wl_seat::Capability::Touch),
            },
            &(),
            &conn,
            &qh,
        );
        assert!(state.touch.is_some());

        let surface = state
            .compositor
            .as_ref()
            .expect("compositor")
            .create_surface(&qh, ());
        let touch = state.touch.clone().expect("touch");

        <WaylandAppState as Dispatch<wl_touch::WlTouch, ()>>::event(
            &mut state,
            &touch,
            wl_touch::Event::Down {
                serial: 1,
                time: 50,
                surface,
                id: 3,
                x: 42.0,
                y: 64.0,
            },
            &(),
            &conn,
            &qh,
        );
        <WaylandAppState as Dispatch<wl_touch::WlTouch, ()>>::event(
            &mut state,
            &touch,
            wl_touch::Event::Motion {
                time: 70,
                id: 3,
                x: 48.0,
                y: 80.0,
            },
            &(),
            &conn,
            &qh,
        );
        let events = state.drain_events();
        assert_eq!(events.len(), 2);
        assert!(matches!(
            events[0],
            WindowEvent::Touch {
                id: 3,
                phase: TouchPhase::Started,
                time_ms: 50,
                ..
            }
        ));
        assert!(matches!(
            events[1],
            WindowEvent::Touch {
                id: 3,
                phase: TouchPhase::Moved,
                time_ms: 70,
                ..
            }
        ));

        // Dropping Touch capability releases wl_touch and emits TouchPhase::Cancelled.
        <WaylandAppState as Dispatch<wl_seat::WlSeat, ()>>::event(
            &mut state,
            &seat,
            wl_seat::Event::Capabilities {
                capabilities: WEnum::Value(wl_seat::Capability::empty()),
            },
            &(),
            &conn,
            &qh,
        );
        assert!(state.touch.is_none());
        let cancelled = state.drain_events();
        assert_eq!(cancelled.len(), 1);
        assert!(matches!(
            cancelled[0],
            WindowEvent::Touch {
                id: 3,
                phase: TouchPhase::Cancelled,
                ..
            }
        ));
    }

    #[test]
    fn settings_cpu_runtime_handles_ime_preedit_commit_and_touch_forwarding() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Keybinds);
        state.search_query.focused = true;

        let mut rt =
            CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                .expect("create settings runtime");
        rt.set_keyboard_focus(true);
        let _ = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("initial settings layout");

        let ime = rt.ime_state();
        assert!(
            ime.enabled && !ime.secure && ime.cursor_rect.is_some(),
            "focused settings search input must publish enabled IME state with cursor rect; got {ime:?}"
        );

        rt.ime_focus(true);
        rt.ime_preedit(Some("きー".to_owned()), 0, 6);
        let _ = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("preedit step");
        assert!(rt.inspect_state(|s| s.search_query.is_composing()));

        rt.ime_commit("キー".to_owned());
        let _ = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("commit step");
        assert_eq!(rt.inspect_state(|s| s.search_query.text.clone()), "キー");
        assert!(!rt.inspect_state(|s| s.search_query.is_composing()));

        // Forward a touch tap cleanly without panicking.
        rt.touch(0, TouchPhase::Started, 80.0, 80.0, 100);
        let _ = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("touch start");
        rt.touch(0, TouchPhase::Ended, 80.0, 80.0, 130);
        let _ = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("touch end");
    }

    #[test]
    fn adaptive_poll_interval_respects_page_focus_discovery_and_display_revert() {
        // Pending 15s display revert ALWAYS polls at 1s when unfocused (and on non-Audio pages),
        // while keeping focused Audio at 100ms for the live mic peak meter.
        for page in SettingsPage::ALL {
            assert_eq!(
                adaptive_poll_interval(page, false, false, true),
                Some(Duration::from_secs(1)),
                "unfocused page {page:?} with pending display revert must tick at 1s"
            );
            let expected_focused = if page == SettingsPage::Audio {
                Duration::from_millis(100)
            } else {
                Duration::from_secs(1)
            };
            assert_eq!(
                adaptive_poll_interval(page, true, false, true),
                Some(expected_focused),
                "focused page {page:?} with pending display revert must tick at {expected_focused:?}"
            );
        }

        // Unfocused window without display revert performs ZERO hardware polls on every page.
        for page in SettingsPage::ALL {
            assert_eq!(
                adaptive_poll_interval(page, false, true, false),
                None,
                "unfocused page {page:?} must perform 0 hardware polls"
            );
        }

        // Audio focused -> 100ms for live mic peak meter.
        assert_eq!(
            adaptive_poll_interval(SettingsPage::Audio, true, false, false),
            Some(Duration::from_millis(100))
        );

        // Bluetooth focused -> 1s only while discovering, None when idle.
        assert_eq!(
            adaptive_poll_interval(SettingsPage::Bluetooth, true, true, false),
            Some(Duration::from_secs(1))
        );
        assert_eq!(
            adaptive_poll_interval(SettingsPage::Bluetooth, true, false, false),
            None
        );

        // Network, PowerLock, Displays focused -> 1500ms telemetry refresh.
        for page in [
            SettingsPage::Network,
            SettingsPage::PowerLock,
            SettingsPage::Displays,
        ] {
            assert_eq!(
                adaptive_poll_interval(page, true, false, false),
                Some(Duration::from_millis(1500)),
                "focused {page:?} must poll at 1500ms"
            );
        }

        // Non-hardware pages -> 0 hardware polls even when focused.
        for page in [
            SettingsPage::Appearance,
            SettingsPage::Bar,
            SettingsPage::Launcher,
            SettingsPage::Notifications,
            SettingsPage::Keybinds,
            SettingsPage::Extensions,
            SettingsPage::Input,
            SettingsPage::Startup,
            SettingsPage::System,
            SettingsPage::About,
        ] {
            assert_eq!(
                adaptive_poll_interval(page, true, true, false),
                None,
                "non-hardware page {page:?} must perform 0 hardware polls"
            );
        }
    }
}
