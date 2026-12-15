//! GPU-free Wayland `xdg_toplevel` host backed by `kylver_rune_surface_v1`,
//! [`kylver_shell_core::CpuPanelRuntime`], `calloop`, and `xkbcommon`.
//!
//! Renders 100% CPU-side (`FontSmoothing::Off` + double-buffered `memfd` ring) with zero Vulkan,
//! `wgpu`, `ash`, `smithay`, or `winit` dependencies.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use calloop::{LoopHandle, LoopSignal, RegistrationToken};
use kylver_protocol::wayland::client::{
    kylver_rune_surface_manager_v1::{self, KylverRuneSurfaceManagerV1},
    kylver_rune_surface_v1::{self, KylverRuneSurfaceV1},
};
use kylver_shell_core::CpuPanelRuntime;
use kylver_shell_core::wayland::{
    KeyRepeatInfo, TextInputV3State, TouchTracker, translate_linux_button,
};
use rune::{KeyEvent, PointerButton};
use wayland_client::backend::ObjectId;
use wayland_client::protocol::{
    wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source,
    wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_surface, wl_touch,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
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

use crate::state::{SettingsPage, SettingsState};
use crate::{SETTINGS_HEIGHT, SETTINGS_WIDTH};

mod events;
mod input;
mod keyboard;
mod polling;
mod startup;
use events::{KeyboardKey, WindowEvent};
use keyboard::{ModifierMask, XkbState};
pub use startup::run_wayland_settings;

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
    match page {
        SettingsPage::Audio if focused => Some(Duration::from_millis(100)),
        _ if display_revert_pending => Some(Duration::from_secs(1)),
        _ if !focused => None,
        SettingsPage::Bluetooth if bluetooth_discovering => Some(Duration::from_secs(1)),
        SettingsPage::Network | SettingsPage::PowerLock | SettingsPage::Displays => {
            Some(Duration::from_millis(1500))
        }
        SettingsPage::Audio
        | SettingsPage::Bluetooth
        | SettingsPage::Appearance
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
    let secondary_press = button == PointerButton::Secondary && pressed;
    if secondary_press && runtime.inspect_state(|s| s.bar_widget_drag.is_active()) {
        runtime.runtime_mut().cancel_pointer();
        let _ = runtime.update_state(|state, _| state.cancel_bar_widget_drag());
        return;
    }
    runtime.pointer_button(x, y, button, pressed);
    if pressed {
        let _ = runtime.update_state(|state, _| {
            if recording_conflicts_with_text_input(state) {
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

fn recording_conflicts_with_text_input(state: &SettingsState) -> bool {
    state.recording_keybind.is_some() && state.has_focused_text_input()
}

/// Reconciles keybind recording state immediately after `CpuPanelRuntime::step_frame` drains
/// queued pointer events: cancels recording if a text input gained focus or if a pointer release
/// completed without hitting any keybind capture button.
pub fn reconcile_post_frame_recording(runtime: &mut CpuPanelRuntime<SettingsState>) -> bool {
    runtime.update_state(|state, _| {
        let cancel_for_focus = recording_conflicts_with_text_input(state);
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
                        .get_or_insert_with(|| registry.bind(name, version.min(1), qh, ()));
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat =
                        Some(registry.bind::<wl_seat::WlSeat, _, _>(name, version.min(9), qh, ()));
                    state.ensure_text_input(qh);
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
                "wl_data_device_manager" => {
                    state
                        .data_device_manager
                        .get_or_insert_with(|| registry.bind(name, version.min(3), qh, ()));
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
                state.remove_text_input_manager();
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
            state.sync_seat(seat, qh, caps);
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
                state.accumulate_axis(axis, value);
                if pointer.version() < 5 {
                    state.flush_axis();
                }
            }
            wl_pointer::Event::Frame => state.flush_axis(),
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
                    state
                        .events
                        .push_back(WindowEvent::KeyboardKey(KeyboardKey {
                            raw_keycode: key,
                            event: ev,
                            pressed,
                            repeats,
                        }));
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                state.xkb.update_modifiers(ModifierMask {
                    depressed: mods_depressed,
                    latched: mods_latched,
                    locked: mods_locked,
                    group,
                });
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
mod tests;
