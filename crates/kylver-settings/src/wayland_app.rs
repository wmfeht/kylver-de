// SPDX-License-Identifier: MIT

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use calloop::{LoopHandle, LoopSignal, RegistrationToken};
use kylver_protocol::wayland::client::{
    kylver_rune_surface_manager_v1::{self, KylverRuneSurfaceManagerV1},
    kylver_rune_surface_v1::{self, KylverRuneSurfaceV1},
};
use kylver_shell_core::CpuPanelRuntime;
use kylver_shell_core::wayland::{KeyRepeatInfo, PointerAxisState, TextInputV3State, TouchTracker};
use rune::KeyEvent;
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
    zwp_text_input_manager_v3::ZwpTextInputManagerV3,
    zwp_text_input_v3::{self, ZwpTextInputV3},
};
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

pub use crate::pointer::{dispatch_pointer_button, reconcile_post_frame_recording};
use crate::state::{SettingsPage, SettingsState};
use crate::{SETTINGS_HEIGHT, SETTINGS_WIDTH};

mod accessibility;
mod events;
mod input;
mod keyboard;
#[cfg(all(feature = "private-qa", debug_assertions))]
mod pixels;
mod polling;
mod startup;
use events::WindowEvent;
use keyboard::XkbState;
#[cfg(test)]
pub(crate) use polling::should_poll_hdr_revert;
pub use startup::run_wayland_settings;

const MAX_SURFACE_DIMENSION: u32 = 8192;
const MIME_UTF8: &str = "text/plain;charset=utf-8";
const MIME_TEXT_PLAIN: &str = "text/plain";
const MIME_UTF8_LEGACY: &str = "UTF8_STRING";
const MAX_TRACKED_OFFERS: usize = 64;
const ACTIVE_TICK: Duration = Duration::from_millis(16);
const IDLE_POLL_TICK: Duration = Duration::from_millis(120);

pub const MISSING_COMPOSITOR_ERROR: &str =
    "kylver-settings requires the kylver compositor (kylver_rune_surface_v1)";

#[must_use]
pub(crate) const fn adaptive_poll_interval(
    page: SettingsPage,
    focused: bool,
    bluetooth_discovering: bool,
    display_revert_pending: bool,
) -> Option<Duration> {
    match page {
        SettingsPage::Audio if focused => Some(Duration::from_millis(50)),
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
        | SettingsPage::WindowStyles
        | SettingsPage::Windows
        | SettingsPage::Keybinds
        | SettingsPage::Extensions
        | SettingsPage::Input
        | SettingsPage::Startup
        | SettingsPage::Updates
        | SettingsPage::System => None,
    }
}

struct WaylandAppState {
    #[cfg(all(feature = "private-qa", debug_assertions))]
    pixels: Option<pixels::Frames>,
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
    clipboard_source: Option<wl_data_source::WlDataSource>,
    clipboard_source_text: Option<String>,
    dnd_offer: Option<wl_data_offer::WlDataOffer>,
    offer_mimes: HashMap<ObjectId, String>,
    last_input_serial: Option<u32>,

    xkb: XkbState,
    pointer_pos: (f32, f32),
    pointer_axis: PointerAxisState,

    pending_width: u32,
    pending_height: u32,
    pending_activated: bool,
    configured: bool,

    events: VecDeque<WindowEvent>,
}

impl Drop for WaylandAppState {
    fn drop(&mut self) {
        if let Some(source) = self.clipboard_source.take() {
            source.destroy();
        }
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
            #[cfg(all(feature = "private-qa", debug_assertions))]
            pixels: None,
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
            clipboard_source: None,
            clipboard_source_text: None,
            dnd_offer: None,
            offer_mimes: HashMap::new(),
            last_input_serial: None,
            xkb: XkbState::new(),
            pointer_pos: (0.0, 0.0),
            pointer_axis: PointerAxisState::new(),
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
    qh: QueueHandle<WaylandAppState>,
    wayland: WaylandAppState,
    wl_surface: wl_surface::WlSurface,
    xdg_surface: xdg_surface::XdgSurface,
    rune_surface: KylverRuneSurfaceV1,
    runtime: CpuPanelRuntime<SettingsState>,
    a11y: accessibility::NativeAccessibility,
    logical_width: u32,
    logical_height: u32,
    scale: f32,
    repeat_info: KeyRepeatInfo,
    held_key: Option<HeldKey>,
    last_frame_at: Instant,
    last_hardware_poll: Option<Instant>,
    last_hdr_revert_poll: Option<Instant>,
    last_polled_page: Option<SettingsPage>,
    hardware_poll_token: Option<RegistrationToken>,
    hardware_poll_cadence: Option<Duration>,
    loop_handle: LoopHandle<'static, Self>,
    loop_signal: LoopSignal,
}

// ─────────────────────────────────────────────────────────────────────────────
// wayland-client Dispatch implementations
// ─────────────────────────────────────────────────────────────────────────────

wayland_client::delegate_noop!(WaylandAppState: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(WaylandAppState: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(WaylandAppState: ignore zxdg_decoration_manager_v1::ZxdgDecorationManagerV1);
wayland_client::delegate_noop!(WaylandAppState: ignore zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1);
wayland_client::delegate_noop!(WaylandAppState: ignore wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);
wayland_client::delegate_noop!(WaylandAppState: ignore ZwpTextInputManagerV3);
wayland_client::delegate_noop!(WaylandAppState: ignore wl_data_device_manager::WlDataDeviceManager);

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
                #[cfg(all(feature = "private-qa", debug_assertions))]
                "wl_shm" if state.pixels.is_none() && pixels::requested() => {
                    state.pixels = Some(pixels::Frames::new(
                        registry.bind(name, 1, qh, ()),
                        qh.clone(),
                    ));
                }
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
                serial,
                time,
                surface,
                id,
                x,
                y,
            } => {
                state.last_input_serial = Some(serial);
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
        state.on_pointer_event(pointer, event);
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
        state.on_keyboard_event(event);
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

impl Dispatch<wl_data_source::WlDataSource, ()> for WaylandAppState {
    fn event(
        state: &mut Self,
        source: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Send { mime_type, fd } => {
                state.send_clipboard_data(source, &mime_type, fd);
            }
            wl_data_source::Event::Cancelled => {
                state.cancel_clipboard_source(source);
            }
            _ => {}
        }
    }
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

#[cfg(test)]
mod tests;
