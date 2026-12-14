//! End-to-end headless Wayland integration test suite for Component 04:
//! Input, IME (`zwp_text_input_v3` / `zwp_input_method_v2` / `zwp_virtual_keyboard_v1`),
//! runtime XKB layout switching over IPC, VT-switch modifier hygiene, touchpad gesture
//! arbitration (`zwp_pointer_gestures_v1`), `wl_touch` surface-local delivery, and dynamic
//! `input.toml` cursor hot-reload.
//!
//! Every test runs 100% hermetically against temporary directories cleaned up via RAII `Drop`
//! guards (`TempDir`) with `headless_mode = true`, never touching host `XDG_RUNTIME_DIR`,
//! `XDG_CONFIG_HOME`, or `DBUS_SESSION_BUS_ADDRESS`.

use std::{
    collections::{BTreeSet, HashMap},
    fs::{self, File},
    io::{Read, Write},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::UnixStream,
    },
    path::Path,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use kylver_compositor::{
    backend::scene::{StageBRenderOptions, StageBSceneHost},
    cursor_theme::CursorThemeCache,
    focus::FocusTarget,
    ime::{IME_POPUP_CARET_GAP_PX, compute_ime_popup_position, has_ime_keyboard_grab},
    ipc::IpcServer,
    state::{ClientState, KylverState},
    xwayland::ManagedWindow,
};
use kylver_core::{Action, Rect, Size};
use kylver_gpu::{
    DirectScanoutDecision, DirectScanoutFallbackReason, MemfdPanelHost, OutputScanoutCaps,
    OutputTransform, OverlayBlockerKind, TearingPolicy, VulkanHostContext, readback_texture_rgba,
};
use kylver_protocol::{
    ipc::{ControlRequest, ControlResponse, InputCommand, send_request},
    shm_ring::{FrameCommitMeta, PanelGlassSpec, RingLayout, ShmRingWriter},
    wayland::client::{
        kylver_shell_manager_v1::{
            self, KeyboardInteractivity, KylverShellManagerV1, PanelLayer, PanelRole,
        },
        kylver_shell_panel_v1::{self, KylverShellPanelV1},
    },
};
use kylver_tokens::{InputConfigStore, ThemeStore};
use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, el};
use rustix::{
    fs::{MemfdFlags, memfd_create},
    io::IoSlice,
    net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg},
};
use smithay::{
    backend::input::{
        AbsolutePositionEvent, ButtonState, Device, DeviceCapability, Event as InputEventTrait,
        GestureBeginEvent, GestureEndEvent, GestureHoldBeginEvent, GestureHoldEndEvent,
        GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
        GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, InputBackend,
        InputEvent, KeyState, Keycode, TouchDownEvent, TouchEvent, TouchFrameEvent,
        TouchMotionEvent, TouchSlot, TouchUpEvent, UnusedEvent,
    },
    desktop::PopupManager,
    input::{keyboard::xkb, pointer::CursorIcon},
    reexports::wayland_server::Display,
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Size as SmithaySize},
    wayland::security_context::SecurityContext,
};
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum,
    protocol::{
        wl_buffer::{self, WlBuffer},
        wl_compositor::{self, WlCompositor},
        wl_keyboard::{self, WlKeyboard},
        wl_pointer::{self, WlPointer},
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
        wl_shm::{self, Format as ShmFormat, WlShm},
        wl_shm_pool::{self, WlShmPool},
        wl_surface::{self, WlSurface},
        wl_touch::{self, WlTouch},
    },
};
use wayland_protocols::{
    wp::{
        pointer_gestures::zv1::client::{
            zwp_pointer_gesture_hold_v1::{self, ZwpPointerGestureHoldV1},
            zwp_pointer_gesture_pinch_v1::{self, ZwpPointerGesturePinchV1},
            zwp_pointer_gesture_swipe_v1::{self, ZwpPointerGestureSwipeV1},
            zwp_pointer_gestures_v1::{self, ZwpPointerGesturesV1},
        },
        text_input::zv3::client::{
            zwp_text_input_manager_v3::{self, ZwpTextInputManagerV3},
            zwp_text_input_v3::{self, ZwpTextInputV3},
        },
    },
    xdg::shell::client::{
        xdg_popup::{self, XdgPopup},
        xdg_positioner::{self, XdgPositioner},
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::{self, XdgToplevel},
        xdg_wm_base::{self, XdgWmBase},
    },
};

// Linux evdev keycodes (before +8 XKB offset).
const EVDEV_KEY_Y: u32 = 21;
const EVDEV_KEY_LEFTCTRL: u32 = 29;
const EVDEV_KEY_A: u32 = 30;
const EVDEV_KEY_LEFTSHIFT: u32 = 42;
const EVDEV_KEY_N: u32 = 49;
const EVDEV_KEY_LEFTALT: u32 = 56;
const EVDEV_KEY_SPACE: u32 = 57;
const EVDEV_KEY_CAPSLOCK: u32 = 58;
const EVDEV_KEY_F2: u32 = 60;
const EVDEV_KEY_LEFTMETA: u32 = 125;

fn xkb_keycode(evdev: u32) -> Keycode {
    Keycode::new(evdev.saturating_add(8))
}

fn create_isolated_state(
    tmp: &TempDir,
    socket_name: &str,
    output_size: Size,
    active_layout: Option<&str>,
    initial_input_toml: Option<&str>,
) -> (Display<KylverState>, KylverState) {
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let dh = display.handle();

    let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    let workflows_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
    let theme_path = tmp.path().join("theme.toml");
    let keybinds_path = tmp.path().join("keybinds.toml");
    let settings_sock = tmp.path().join("kylver-settings.sock");
    let input_path = tmp.path().join("input.toml");

    if let Some(content) = initial_input_toml {
        fs::write(&input_path, content).expect("write isolated input.toml");
    }

    let theme_store = ThemeStore::load_from_paths(None, Some(theme_path));
    let mut state = KylverState::new_with_config_paths(
        dh,
        socket_name.to_owned(),
        output_size,
        true,
        Some(&layouts_dir),
        Some(&workflows_dir),
        active_layout,
        theme_store,
        Some(keybinds_path),
        Some(settings_sock),
    )
    .expect("initialize isolated KylverState");
    // Keep all tests 100% isolated from host D-Bus / systemd / ~/.config/kylver.
    state.headless_mode = true;
    state.set_input_store(InputConfigStore::load_from_paths(None, Some(input_path)));
    (display, state)
}

fn settle_animations(state: &mut KylverState) {
    for _ in 0..240 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }
}

// ---------------------------------------------------------------------------
// Typed Wayland Application Client (xdg_toplevel + wl_keyboard + wl_pointer +
// wl_touch + zwp_text_input_v3 + zwp_pointer_gestures_v1)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct KeyDelivery {
    key: u32,
    pressed: bool,
    keysym_raw: Option<u32>,
    mods_depressed: u32,
    group: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ModifierDelivery {
    depressed: u32,
    latched: u32,
    locked: u32,
    group: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TextInputLog {
    Enter,
    Leave,
    Preedit {
        text: Option<String>,
        cursor_begin: i32,
        cursor_end: i32,
    },
    Commit(Option<String>),
    DeleteSurrounding {
        before: u32,
        after: u32,
    },
    Done(u32),
}

#[derive(Debug, Clone, PartialEq)]
enum TouchLog {
    Down { id: i32, x: f64, y: f64 },
    Motion { id: i32, x: f64, y: f64 },
    Up { id: i32 },
    Frame,
    Cancel,
}

#[derive(Default)]
struct FullInputClient {
    globals: BTreeSet<String>,
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    touch: Option<WlTouch>,
    text_input_mgr: Option<ZwpTextInputManagerV3>,
    text_input: Option<ZwpTextInputV3>,
    gestures: Option<ZwpPointerGesturesV1>,
    swipe: Option<ZwpPointerGestureSwipeV1>,
    pinch: Option<ZwpPointerGesturePinchV1>,
    hold: Option<ZwpPointerGestureHoldV1>,

    pending_configure: Option<u32>,
    xkb_state: Option<xkb::State>,
    last_mods: ModifierDeliveryState,
    keys: Vec<KeyDelivery>,
    modifiers_log: Vec<ModifierDelivery>,
    text_input_log: Vec<TextInputLog>,
    touch_log: Vec<TouchLog>,

    swipe_begins: Vec<u32>,
    swipe_updates: Vec<(f64, f64)>,
    swipe_ends: Vec<i32>,
    pinch_begins: Vec<u32>,
    pinch_updates: Vec<(f64, f64, f64, f64)>,
    pinch_ends: Vec<i32>,
    hold_begins: Vec<u32>,
    hold_ends: Vec<i32>,
    pointer_buttons: Vec<(u32, u32, bool)>,
    popup_done_tags: Vec<u32>,
    popup_configured_tags: Vec<u32>,
}

#[derive(Debug, Default, Clone, Copy)]
struct ModifierDeliveryState {
    depressed: u32,
    group: u32,
}

impl Dispatch<WlRegistry, ()> for FullInputClient {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.globals.insert(interface.clone());
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_seat" => {
                    state.seat = Some(registry.bind(name, version.min(7), qh, ()));
                }
                "zwp_text_input_manager_v3" => {
                    state.text_input_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwp_pointer_gestures_v1" => {
                    state.gestures = Some(registry.bind(name, version.min(3), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlCompositor, ()> for FullInputClient {
    fn event(
        _: &mut Self,
        _: &WlCompositor,
        _: wl_compositor::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSurface, ()> for FullInputClient {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: wl_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlShm, ()> for FullInputClient {
    fn event(
        _: &mut Self,
        _: &WlShm,
        _: wl_shm::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlShmPool, ()> for FullInputClient {
    fn event(
        _: &mut Self,
        _: &WlShmPool,
        _: wl_shm_pool::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlBuffer, ()> for FullInputClient {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        _: wl_buffer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgWmBase, ()> for FullInputClient {
    fn event(
        _: &mut Self,
        wm: &XdgWmBase,
        event: xdg_wm_base::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for FullInputClient {
    fn event(
        state: &mut Self,
        _: &XdgSurface,
        event: xdg_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.pending_configure = Some(serial);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for FullInputClient {
    fn event(
        _: &mut Self,
        _: &XdgToplevel,
        _: xdg_toplevel::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgPositioner, ()> for FullInputClient {
    fn event(
        _: &mut Self,
        _: &XdgPositioner,
        _: xdg_positioner::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgPopup, u32> for FullInputClient {
    fn event(
        state: &mut Self,
        _: &XdgPopup,
        event: xdg_popup::Event,
        tag: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_popup::Event::Configure { .. } => {
                state.popup_configured_tags.push(*tag);
            }
            xdg_popup::Event::PopupDone => {
                state.popup_done_tags.push(*tag);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, ()> for FullInputClient {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
                state.keyboard = Some(seat.get_keyboard(qh, ()));
            }
            if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                state.pointer = Some(seat.get_pointer(qh, ()));
            }
            if caps.contains(wl_seat::Capability::Touch) && state.touch.is_none() {
                state.touch = Some(seat.get_touch(qh, ()));
            }
        }
    }
}

impl Dispatch<WlKeyboard, ()> for FullInputClient {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap { format, fd, size } => {
                if matches!(format, WEnum::Value(wl_keyboard::KeymapFormat::XkbV1)) && size > 0 {
                    let mut file = File::from(fd);
                    let mut buf = vec![0_u8; size as usize];
                    if file.read_exact(&mut buf).is_ok() {
                        while buf.last() == Some(&0) {
                            buf.pop();
                        }
                        if let Ok(keymap_str) = String::from_utf8(buf) {
                            let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
                            if let Some(keymap) = xkb::Keymap::new_from_string(
                                &ctx,
                                keymap_str,
                                xkb::KEYMAP_FORMAT_TEXT_V1,
                                xkb::KEYMAP_COMPILE_NO_FLAGS,
                            ) {
                                state.xkb_state = Some(xkb::State::new(&keymap));
                            }
                        }
                    }
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                state.last_mods = ModifierDeliveryState {
                    depressed: mods_depressed,
                    group,
                };
                if let Some(xkb_state) = state.xkb_state.as_mut() {
                    xkb_state.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                }
                state.modifiers_log.push(ModifierDelivery {
                    depressed: mods_depressed,
                    latched: mods_latched,
                    locked: mods_locked,
                    group,
                });
            }
            wl_keyboard::Event::Key {
                key,
                state: key_state,
                ..
            } => {
                let pressed = matches!(key_state, WEnum::Value(wl_keyboard::KeyState::Pressed));
                let keysym_raw = state
                    .xkb_state
                    .as_ref()
                    .map(|xkb_st| xkb_st.key_get_one_sym(xkb_keycode(key)).raw());
                state.keys.push(KeyDelivery {
                    key,
                    pressed,
                    keysym_raw,
                    mods_depressed: state.last_mods.depressed,
                    group: state.last_mods.group,
                });
            }
            _ => {}
        }
    }
}

impl Dispatch<WlPointer, ()> for FullInputClient {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Button {
            serial,
            button,
            state: btn_state,
            ..
        } = event
        {
            let pressed = matches!(btn_state, WEnum::Value(wl_pointer::ButtonState::Pressed));
            state.pointer_buttons.push((serial, button, pressed));
        }
    }
}

impl Dispatch<WlTouch, ()> for FullInputClient {
    fn event(
        state: &mut Self,
        _: &WlTouch,
        event: wl_touch::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_touch::Event::Down { id, x, y, .. } => {
                state.touch_log.push(TouchLog::Down { id, x, y });
            }
            wl_touch::Event::Motion { id, x, y, .. } => {
                state.touch_log.push(TouchLog::Motion { id, x, y });
            }
            wl_touch::Event::Up { id, .. } => {
                state.touch_log.push(TouchLog::Up { id });
            }
            wl_touch::Event::Frame => {
                state.touch_log.push(TouchLog::Frame);
            }
            wl_touch::Event::Cancel => {
                state.touch_log.push(TouchLog::Cancel);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpTextInputManagerV3, ()> for FullInputClient {
    fn event(
        _: &mut Self,
        _: &ZwpTextInputManagerV3,
        _: zwp_text_input_manager_v3::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpTextInputV3, ()> for FullInputClient {
    fn event(
        state: &mut Self,
        _: &ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_text_input_v3::Event::Enter { .. } => {
                state.text_input_log.push(TextInputLog::Enter);
            }
            zwp_text_input_v3::Event::Leave { .. } => {
                state.text_input_log.push(TextInputLog::Leave);
            }
            zwp_text_input_v3::Event::PreeditString {
                text,
                cursor_begin,
                cursor_end,
            } => {
                state.text_input_log.push(TextInputLog::Preedit {
                    text,
                    cursor_begin,
                    cursor_end,
                });
            }
            zwp_text_input_v3::Event::CommitString { text } => {
                state.text_input_log.push(TextInputLog::Commit(text));
            }
            zwp_text_input_v3::Event::DeleteSurroundingText {
                before_length,
                after_length,
            } => {
                state.text_input_log.push(TextInputLog::DeleteSurrounding {
                    before: before_length,
                    after: after_length,
                });
            }
            zwp_text_input_v3::Event::Done { serial } => {
                state.text_input_log.push(TextInputLog::Done(serial));
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpPointerGesturesV1, ()> for FullInputClient {
    fn event(
        _: &mut Self,
        _: &ZwpPointerGesturesV1,
        _: zwp_pointer_gestures_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpPointerGestureSwipeV1, ()> for FullInputClient {
    fn event(
        state: &mut Self,
        _: &ZwpPointerGestureSwipeV1,
        event: zwp_pointer_gesture_swipe_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_pointer_gesture_swipe_v1::Event::Begin { fingers, .. } => {
                state.swipe_begins.push(fingers);
            }
            zwp_pointer_gesture_swipe_v1::Event::Update { dx, dy, .. } => {
                state.swipe_updates.push((dx, dy));
            }
            zwp_pointer_gesture_swipe_v1::Event::End { cancelled, .. } => {
                state.swipe_ends.push(cancelled);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpPointerGesturePinchV1, ()> for FullInputClient {
    fn event(
        state: &mut Self,
        _: &ZwpPointerGesturePinchV1,
        event: zwp_pointer_gesture_pinch_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_pointer_gesture_pinch_v1::Event::Begin { fingers, .. } => {
                state.pinch_begins.push(fingers);
            }
            zwp_pointer_gesture_pinch_v1::Event::Update {
                dx,
                dy,
                scale,
                rotation,
                ..
            } => {
                state.pinch_updates.push((dx, dy, scale, rotation));
            }
            zwp_pointer_gesture_pinch_v1::Event::End { cancelled, .. } => {
                state.pinch_ends.push(cancelled);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpPointerGestureHoldV1, ()> for FullInputClient {
    fn event(
        state: &mut Self,
        _: &ZwpPointerGestureHoldV1,
        event: zwp_pointer_gesture_hold_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_pointer_gesture_hold_v1::Event::Begin { fingers, .. } => {
                state.hold_begins.push(fingers);
            }
            zwp_pointer_gesture_hold_v1::Event::End { cancelled, .. } => {
                state.hold_ends.push(cancelled);
            }
            _ => {}
        }
    }
}

struct MappedClientWindow {
    _surface: WlSurface,
    xdg_surface: XdgSurface,
    _toplevel: XdgToplevel,
    _pool: WlShmPool,
    _buffer: WlBuffer,
    _memfd: File,
}

fn pump_client<C: 'static>(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    queue: &mut EventQueue<C>,
    client: &mut C,
) {
    for _ in 0..6 {
        let _ = conn.flush();
        display
            .dispatch_clients(state)
            .expect("dispatch server clients");
        display.flush_clients().expect("flush server clients");
        if let Some(guard) = queue.prepare_read() {
            let _ = guard.read();
        }
        queue
            .dispatch_pending(client)
            .expect("dispatch client pending");
    }
}

fn connect_full_client(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    client_state: ClientState,
) -> (Connection, EventQueue<FullInputClient>, FullInputClient) {
    let (srv, cli) = UnixStream::pair().expect("UnixStream::pair");
    let _server_client = display
        .handle()
        .insert_client(srv, Arc::new(client_state))
        .expect("insert Wayland client");
    let conn = Connection::from_socket(cli).expect("Connection::from_socket");
    let mut queue = conn.new_event_queue::<FullInputClient>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut client = FullInputClient::default();
    pump_client(display, state, &conn, &mut queue, &mut client);
    // Second pump ensures seat capabilities & keyboard/pointer/touch child objects settle.
    pump_client(display, state, &conn, &mut queue, &mut client);
    (conn, queue, client)
}

fn map_window(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    queue: &mut EventQueue<FullInputClient>,
    client: &mut FullInputClient,
    width: i32,
    height: i32,
) -> MappedClientWindow {
    let qh = queue.handle();
    let comp = client.compositor.clone().expect("wl_compositor");
    let shm = client.shm.clone().expect("wl_shm");
    let wm = client.wm_base.clone().expect("xdg_wm_base");

    let surface = comp.create_surface(&qh, ());
    let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();
    pump_client(display, state, conn, queue, client);

    let serial = client
        .pending_configure
        .take()
        .expect("initial xdg_surface.configure");

    let fd = memfd_create(c"kylver-e2e-win", MemfdFlags::CLOEXEC).expect("memfd_create");
    let mut memfd = File::from(fd);
    let stride = width * 4;
    let byte_len = (stride * height) as usize;
    memfd
        .write_all(&vec![0xff_u8; byte_len])
        .expect("write shm buffer");

    let pool = shm.create_pool(memfd.as_fd(), stride * height, &qh, ());
    let buffer = pool.create_buffer(0, width, height, stride, ShmFormat::Argb8888, &qh, ());

    xdg_surface.ack_configure(serial);
    surface.attach(Some(&buffer), 0, 0);
    surface.commit();
    pump_client(display, state, conn, queue, client);
    settle_animations(state);

    MappedClientWindow {
        _surface: surface,
        xdg_surface,
        _toplevel: toplevel,
        _pool: pool,
        _buffer: buffer,
        _memfd: memfd,
    }
}

// ---------------------------------------------------------------------------
// Trusted Shell Client (receives `LauncherCommand` and mounts Overlay panels)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct TrustedShellClient {
    compositor: Option<WlCompositor>,
    shell_mgr: Option<KylverShellManagerV1>,
    launcher_commands: Vec<(String, String)>,
}

impl Dispatch<WlRegistry, ()> for TrustedShellClient {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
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
                    state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "kylver_shell_manager_v1" => {
                    state.shell_mgr = Some(registry.bind(name, version.min(5), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlCompositor, ()> for TrustedShellClient {
    fn event(
        _: &mut Self,
        _: &WlCompositor,
        _: wl_compositor::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSurface, ()> for TrustedShellClient {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: wl_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<KylverShellManagerV1, ()> for TrustedShellClient {
    fn event(
        state: &mut Self,
        _: &KylverShellManagerV1,
        event: kylver_shell_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let kylver_shell_manager_v1::Event::LauncherCommand { action, route } = event {
            state.launcher_commands.push((action, route));
        }
    }
}

impl Dispatch<KylverShellPanelV1, ()> for TrustedShellClient {
    fn event(
        _: &mut Self,
        _: &KylverShellPanelV1,
        _: kylver_shell_panel_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

struct MountedOverlayPanel {
    _surface: WlSurface,
    _panel: KylverShellPanelV1,
    _ring: ShmRingWriter,
}

#[derive(Clone)]
struct SolidPanelModel {
    bg: Color,
}

fn solid_panel_view(model: &SolidPanelModel, _cx: &mut Cx<SolidPanelModel>) -> El {
    el().w_full().h_full().fill(model.bg)
}

struct OverlayPanelSpec<'a> {
    panel_key: &'a str,
    geom: (i32, i32, u32, u32),
    bg: Color,
}

fn mount_overlay_panel(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    queue: &mut EventQueue<TrustedShellClient>,
    client: &mut TrustedShellClient,
    spec: OverlayPanelSpec<'_>,
) -> MountedOverlayPanel {
    let qh = queue.handle();
    let comp = client.compositor.clone().expect("shell wl_compositor");
    let mgr = client.shell_mgr.clone().expect("kylver_shell_manager_v1");
    let surface = comp.create_surface(&qh, ());
    let panel = mgr.create_panel(
        &surface,
        None,
        PanelRole::Panel,
        PanelLayer::Overlay,
        spec.panel_key.to_owned(),
        &qh,
        (),
    );
    panel.set_geometry(spec.geom.0, spec.geom.1, spec.geom.2, spec.geom.3);
    panel.set_keyboard_interactivity(KeyboardInteractivity::None);
    panel.set_visible(1);

    let mut rt = Runtime::new(
        SolidPanelModel { bg: spec.bg },
        solid_panel_view,
        (spec.geom.2 as f32, spec.geom.3 as f32),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    rt.set_transparent(true);
    let _ = rt.frame(0.0);

    let atlas_h = u32::try_from(rt.text.atlas.data.len() / (rune::text::ATLAS_SIZE as usize))
        .expect("atlas height fits u32");
    let layout =
        RingLayout::new(1024, rune::text::ATLAS_SIZE, atlas_h.max(256)).expect("ring layout");
    let ring = ShmRingWriter::create("e2e-overlay", layout).expect("shm ring");
    let raw_instances: &[u8] = bytemuck::cast_slice(&rt.instances);
    let inst_count = ring
        .write_slot_instances(0, raw_instances)
        .expect("write slot instances");
    panel.attach_ring(ring.as_fd(), ring.byte_size_u32());
    let meta = FrameCommitMeta {
        slot_idx: 0,
        frame_seq: 1,
        instance_count: inst_count,
        atlas_dirty_y_start: 0,
        atlas_dirty_y_end: 0,
        atlas_width: rune::text::ATLAS_SIZE,
        atlas_height: atlas_h,
        glass: PanelGlassSpec {
            blur_px: 0,
            opacity_u8: 255,
        },
        wants_next_frame: false,
    };
    panel.commit_frame(
        meta.slot_idx,
        meta.frame_seq,
        meta.instance_count,
        meta.atlas_dirty_y_start,
        meta.atlas_dirty_y_end,
        meta.atlas_width,
        meta.atlas_height,
        meta.glass.blur_px,
        u32::from(meta.glass.opacity_u8),
        u32::from(meta.wants_next_frame),
    );
    surface.commit();
    pump_client(display, state, conn, queue, client);

    MountedOverlayPanel {
        _surface: surface,
        _panel: panel,
        _ring: ring,
    }
}

// ---------------------------------------------------------------------------
// Raw Wayland wire helpers for Mock-IME (`zwp_input_method_v2` +
// `zwp_virtual_keyboard_v1`, whose client bindings are not in `wayland-protocols`)
// ---------------------------------------------------------------------------

fn wl_msg_u32s(obj_id: u32, opcode: u16, words: &[u32]) -> Vec<u8> {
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

fn wl_bind_msg(registry_id: u32, name: u32, interface: &str, version: u32, new_id: u32) -> Vec<u8> {
    let mut words = vec![name];
    wl_encode_string(&mut words, interface);
    words.push(version);
    words.push(new_id);
    wl_msg_u32s(registry_id, 0, &words)
}

fn drain_raw_events(stream: &mut UnixStream) -> Vec<(u32, u16, Vec<u8>)> {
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

fn parse_registry_globals(
    events: &[(u32, u16, Vec<u8>)],
    registry_id: u32,
) -> HashMap<String, (u32, u32)> {
    let mut map = HashMap::new();
    for (obj_id, opcode, payload) in events {
        if *obj_id != registry_id || *opcode != 0 || payload.len() < 8 {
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

fn raw_send_and_dispatch(
    stream: &mut UnixStream,
    bytes: &[u8],
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) {
    stream.set_nonblocking(false).expect("blocking write");
    stream.write_all(bytes).expect("write raw wayland bytes");
    stream.flush().expect("flush raw wayland stream");
    for _ in 0..3 {
        display.dispatch_clients(state).expect("dispatch server");
        display.flush_clients().expect("flush server");
    }
}

fn raw_send_with_fd_and_dispatch(
    stream: &mut UnixStream,
    bytes: &[u8],
    fd: BorrowedFd<'_>,
    display: &mut Display<KylverState>,
    state: &mut KylverState,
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
    for _ in 0..3 {
        display.dispatch_clients(state).expect("dispatch server");
        display.flush_clients().expect("flush server");
    }
}

fn decode_u32(payload: &[u8], offset: usize) -> u32 {
    u32::from_ne_bytes([
        payload[offset],
        payload[offset + 1],
        payload[offset + 2],
        payload[offset + 3],
    ])
}

// ---------------------------------------------------------------------------
// Synthetic multi-size Xcursor binary builder (deterministic in headless CI)
// ---------------------------------------------------------------------------

struct SyntheticXcursorFrame {
    nominal: u32,
    w: u32,
    h: u32,
    xhot: u32,
    yhot: u32,
    bgra: [u8; 4],
}

fn build_synthetic_xcursor(frames: &[SyntheticXcursorFrame]) -> Vec<u8> {
    const XCURSOR_IMAGE_TYPE: u32 = 0xfffd_0002;
    let ntoc = u32::try_from(frames.len()).expect("frame count fits u32");
    let header_len = 16_u32;
    let toc_len = ntoc * 12;
    let mut next_pos = header_len + toc_len;

    let mut out = Vec::new();
    out.extend_from_slice(b"Xcur");
    out.extend_from_slice(&header_len.to_le_bytes());
    out.extend_from_slice(&0x0001_0000_u32.to_le_bytes());
    out.extend_from_slice(&ntoc.to_le_bytes());

    let mut offsets = Vec::with_capacity(frames.len());
    for frame in frames {
        offsets.push(next_pos);
        out.extend_from_slice(&XCURSOR_IMAGE_TYPE.to_le_bytes());
        out.extend_from_slice(&frame.nominal.to_le_bytes());
        out.extend_from_slice(&next_pos.to_le_bytes());
        next_pos += 36 + frame.w * frame.h * 4;
    }

    for (idx, frame) in frames.iter().enumerate() {
        assert_eq!(out.len(), offsets[idx] as usize);
        out.extend_from_slice(&36_u32.to_le_bytes());
        out.extend_from_slice(&XCURSOR_IMAGE_TYPE.to_le_bytes());
        out.extend_from_slice(&frame.nominal.to_le_bytes());
        out.extend_from_slice(&1_u32.to_le_bytes());
        out.extend_from_slice(&frame.w.to_le_bytes());
        out.extend_from_slice(&frame.h.to_le_bytes());
        out.extend_from_slice(&frame.xhot.to_le_bytes());
        out.extend_from_slice(&frame.yhot.to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes());
        for _ in 0..(frame.w * frame.h) {
            out.extend_from_slice(&frame.bgra);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Mock InputBackend supporting Touchpad Gestures + Direct Touch events
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct TestInputDevice {
    id: &'static str,
    is_touch: bool,
}

impl Device for TestInputDevice {
    fn id(&self) -> String {
        self.id.to_owned()
    }
    fn name(&self) -> String {
        format!("Test {}", self.id)
    }
    fn has_capability(&self, cap: DeviceCapability) -> bool {
        if self.is_touch {
            cap == DeviceCapability::Touch
        } else {
            cap == DeviceCapability::Gesture
        }
    }
    fn usb_id(&self) -> Option<(u32, u32)> {
        None
    }
    fn syspath(&self) -> Option<std::path::PathBuf> {
        None
    }
}

struct MockGestureBegin {
    fingers: u32,
    time_us: u64,
}
impl InputEventTrait<TestInputBackend> for MockGestureBegin {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> TestInputDevice {
        TestInputDevice {
            id: "touchpad0",
            is_touch: false,
        }
    }
}
impl GestureBeginEvent<TestInputBackend> for MockGestureBegin {
    fn fingers(&self) -> u32 {
        self.fingers
    }
}
impl GestureSwipeBeginEvent<TestInputBackend> for MockGestureBegin {}
impl GesturePinchBeginEvent<TestInputBackend> for MockGestureBegin {}
impl GestureHoldBeginEvent<TestInputBackend> for MockGestureBegin {}

struct MockSwipeUpdate {
    dx: f64,
    dy: f64,
    time_us: u64,
}
impl InputEventTrait<TestInputBackend> for MockSwipeUpdate {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> TestInputDevice {
        TestInputDevice {
            id: "touchpad0",
            is_touch: false,
        }
    }
}
impl GestureSwipeUpdateEvent<TestInputBackend> for MockSwipeUpdate {
    fn delta_x(&self) -> f64 {
        self.dx
    }
    fn delta_y(&self) -> f64 {
        self.dy
    }
}

struct MockPinchUpdate {
    dx: f64,
    dy: f64,
    scale: f64,
    rotation: f64,
    time_us: u64,
}
impl InputEventTrait<TestInputBackend> for MockPinchUpdate {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> TestInputDevice {
        TestInputDevice {
            id: "touchpad0",
            is_touch: false,
        }
    }
}
impl GesturePinchUpdateEvent<TestInputBackend> for MockPinchUpdate {
    fn delta_x(&self) -> f64 {
        self.dx
    }
    fn delta_y(&self) -> f64 {
        self.dy
    }
    fn scale(&self) -> f64 {
        self.scale
    }
    fn rotation(&self) -> f64 {
        self.rotation
    }
}

struct MockGestureEnd {
    cancelled: bool,
    time_us: u64,
}
impl InputEventTrait<TestInputBackend> for MockGestureEnd {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> TestInputDevice {
        TestInputDevice {
            id: "touchpad0",
            is_touch: false,
        }
    }
}
impl GestureEndEvent<TestInputBackend> for MockGestureEnd {
    fn cancelled(&self) -> bool {
        self.cancelled
    }
}
impl GestureSwipeEndEvent<TestInputBackend> for MockGestureEnd {}
impl GesturePinchEndEvent<TestInputBackend> for MockGestureEnd {}
impl GestureHoldEndEvent<TestInputBackend> for MockGestureEnd {}

struct MockTouchPosEvent {
    slot: TouchSlot,
    x_norm: f64,
    y_norm: f64,
    time_us: u64,
}
impl InputEventTrait<TestInputBackend> for MockTouchPosEvent {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> TestInputDevice {
        TestInputDevice {
            id: "touchscreen0",
            is_touch: true,
        }
    }
}
impl TouchEvent<TestInputBackend> for MockTouchPosEvent {
    fn slot(&self) -> TouchSlot {
        self.slot
    }
}
impl AbsolutePositionEvent<TestInputBackend> for MockTouchPosEvent {
    fn x(&self) -> f64 {
        self.x_norm
    }
    fn y(&self) -> f64 {
        self.y_norm
    }
    fn x_transformed(&self, width: i32) -> f64 {
        self.x_norm * f64::from(width)
    }
    fn y_transformed(&self, height: i32) -> f64 {
        self.y_norm * f64::from(height)
    }
}
impl TouchDownEvent<TestInputBackend> for MockTouchPosEvent {}
impl TouchMotionEvent<TestInputBackend> for MockTouchPosEvent {}

struct MockTouchUpEvent {
    slot: TouchSlot,
    time_us: u64,
}
impl InputEventTrait<TestInputBackend> for MockTouchUpEvent {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> TestInputDevice {
        TestInputDevice {
            id: "touchscreen0",
            is_touch: true,
        }
    }
}
impl TouchEvent<TestInputBackend> for MockTouchUpEvent {
    fn slot(&self) -> TouchSlot {
        self.slot
    }
}
impl TouchUpEvent<TestInputBackend> for MockTouchUpEvent {}

struct MockTouchFrameEvent {
    time_us: u64,
}
impl InputEventTrait<TestInputBackend> for MockTouchFrameEvent {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> TestInputDevice {
        TestInputDevice {
            id: "touchscreen0",
            is_touch: true,
        }
    }
}
impl TouchFrameEvent<TestInputBackend> for MockTouchFrameEvent {}

struct TestInputBackend;
impl InputBackend for TestInputBackend {
    type Device = TestInputDevice;
    type KeyboardKeyEvent = UnusedEvent;
    type PointerAxisEvent = UnusedEvent;
    type PointerButtonEvent = UnusedEvent;
    type PointerMotionEvent = UnusedEvent;
    type PointerMotionAbsoluteEvent = UnusedEvent;
    type GestureSwipeBeginEvent = MockGestureBegin;
    type GestureSwipeUpdateEvent = MockSwipeUpdate;
    type GestureSwipeEndEvent = MockGestureEnd;
    type GesturePinchBeginEvent = MockGestureBegin;
    type GesturePinchUpdateEvent = MockPinchUpdate;
    type GesturePinchEndEvent = MockGestureEnd;
    type GestureHoldBeginEvent = MockGestureBegin;
    type GestureHoldEndEvent = MockGestureEnd;
    type TouchDownEvent = MockTouchPosEvent;
    type TouchUpEvent = MockTouchUpEvent;
    type TouchMotionEvent = MockTouchPosEvent;
    type TouchCancelEvent = UnusedEvent;
    type TouchFrameEvent = MockTouchFrameEvent;
    type TabletToolAxisEvent = UnusedEvent;
    type TabletToolProximityEvent = UnusedEvent;
    type TabletToolTipEvent = UnusedEvent;
    type TabletToolButtonEvent = UnusedEvent;
    type SwitchToggleEvent = UnusedEvent;
    type SpecialEvent = UnusedEvent;
}

// ===========================================================================
// Scenario 1: IME Round-Trip, Popup Clamping & Layer 8.5, Hotkey Priority,
//             Virtual Keyboard Non-Recursion, and Sandbox Protocol Gating
// ===========================================================================

#[test]
fn ime_round_trip_popup_layering_hotkey_priority_and_virtual_keyboard() {
    let tmp = TempDir::new().expect("tempdir");
    let out_w = 1280_u32;
    let out_h = 720_u32;
    let (mut display, mut state) = create_isolated_state(
        &tmp,
        "kylver-e2e-ime-roundtrip",
        Size::new(out_w as i32, out_h as i32),
        None,
        None,
    );

    // 1. Connect Trusted Shell Client to observe `Effect::ToggleLauncher` (`Super+Space`) and
    //    mount a fullscreen `PanelLayer::Overlay` panel for Layer 8.5 IME popup compositing.
    let (shell_srv, shell_cli) = UnixStream::pair().expect("shell pair");
    let shell_server_client = display
        .handle()
        .insert_client(shell_srv, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell client");
    let shell_conn = Connection::from_socket(shell_cli).expect("shell conn");
    let mut shell_q = shell_conn.new_event_queue::<TrustedShellClient>();
    let shell_qh = shell_q.handle();
    let _shell_reg = shell_conn.display().get_registry(&shell_qh, ());
    let mut shell_client = TrustedShellClient::default();
    pump_client(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_q,
        &mut shell_client,
    );
    assert!(
        shell_client.shell_mgr.is_some(),
        "trusted shell must bind kylver_shell_manager_v1"
    );

    // 2. Verify sandboxed `wp_security_context_v1` client sees `zwp_text_input_manager_v3`
    //    but is DENIED privileged `zwp_input_method_manager_v2` & `zwp_virtual_keyboard_manager_v1`.
    let sandbox_ctx = SecurityContext {
        sandbox_engine: Some("flatpak".to_owned()),
        app_id: Some("org.example.SandboxedApp".to_owned()),
        instance_id: Some("inst-01".to_owned()),
        creator_client_id: shell_server_client.id(),
    };
    let (_sbx_conn, _sbx_q, sbx_client) = connect_full_client(
        &mut display,
        &mut state,
        ClientState::sandboxed(sandbox_ctx),
    );
    assert!(
        sbx_client.globals.contains("zwp_text_input_manager_v3"),
        "sandboxed client must see zwp_text_input_manager_v3"
    );
    assert!(
        !sbx_client.globals.contains("zwp_input_method_manager_v2"),
        "sandboxed client must NOT see zwp_input_method_manager_v2"
    );
    assert!(
        !sbx_client
            .globals
            .contains("zwp_virtual_keyboard_manager_v1"),
        "sandboxed client must NOT see zwp_virtual_keyboard_manager_v1"
    );

    // 3. Connect Mock-IME (privileged host client) binding `zwp_input_method_manager_v2` +
    //    `zwp_virtual_keyboard_manager_v1` + `wl_shm` + `wl_compositor`.
    let (im_srv, mut im_cli) = UnixStream::pair().expect("ime pair");
    let _im_server_client = display
        .handle()
        .insert_client(im_srv, Arc::new(ClientState::default()))
        .expect("insert mock IME client");
    raw_send_and_dispatch(
        &mut im_cli,
        &wl_msg_u32s(1, 1, &[2]), // wl_display::get_registry(2)
        &mut display,
        &mut state,
    );
    let im_globals = parse_registry_globals(&drain_raw_events(&mut im_cli), 2);
    let (seat_g, _) = *im_globals.get("wl_seat").expect("wl_seat");
    let (comp_g, _) = *im_globals.get("wl_compositor").expect("wl_compositor");
    let (shm_g, _) = *im_globals.get("wl_shm").expect("wl_shm");
    let (im_mgr_g, _) = *im_globals
        .get("zwp_input_method_manager_v2")
        .expect("zwp_input_method_manager_v2");
    let (vk_mgr_g, _) = *im_globals
        .get("zwp_virtual_keyboard_manager_v1")
        .expect("zwp_virtual_keyboard_manager_v1");

    // Object IDs for Mock-IME:
    // 2: wl_registry, 3: wl_seat, 4: wl_compositor, 5: wl_shm,
    // 6: zwp_input_method_manager_v2, 7: zwp_virtual_keyboard_manager_v1,
    // 8: zwp_input_method_v2, 9: zwp_virtual_keyboard_v1,
    // 10: popup wl_surface, 11: zwp_input_method_keyboard_grab_v2,
    // 12: zwp_input_popup_surface_v2, 13: wl_shm_pool, 14: wl_buffer
    let mut im_setup = Vec::new();
    im_setup.extend_from_slice(&wl_bind_msg(2, seat_g, "wl_seat", 7, 3));
    im_setup.extend_from_slice(&wl_bind_msg(2, comp_g, "wl_compositor", 6, 4));
    im_setup.extend_from_slice(&wl_bind_msg(2, shm_g, "wl_shm", 1, 5));
    im_setup.extend_from_slice(&wl_bind_msg(
        2,
        im_mgr_g,
        "zwp_input_method_manager_v2",
        1,
        6,
    ));
    im_setup.extend_from_slice(&wl_bind_msg(
        2,
        vk_mgr_g,
        "zwp_virtual_keyboard_manager_v1",
        1,
        7,
    ));
    im_setup.extend_from_slice(&wl_msg_u32s(6, 0, &[3, 8])); // get_input_method(seat=3, id=8)
    im_setup.extend_from_slice(&wl_msg_u32s(7, 0, &[3, 9])); // create_virtual_keyboard(seat=3, id=9)
    raw_send_and_dispatch(&mut im_cli, &im_setup, &mut display, &mut state);
    let _ = drain_raw_events(&mut im_cli);
    assert!(
        state.ime.has_input_method(),
        "Mock-IME must be registered as active input method"
    );

    // 4. Connect Client A (`zwp_text_input_manager_v3` + `xdg_toplevel` + `wl_keyboard`).
    let (app_conn, mut app_q, mut app_client) =
        connect_full_client(&mut display, &mut state, ClientState::default());
    let app_qh = app_q.handle();
    let app_seat = app_client.seat.clone().expect("app wl_seat");
    let ti_mgr = app_client
        .text_input_mgr
        .clone()
        .expect("app zwp_text_input_manager_v3");
    let text_input = ti_mgr.get_text_input(&app_seat, &app_qh, ());
    app_client.text_input = Some(text_input.clone());
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    let _app_win = map_window(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
        800,
        500,
    );
    let win_id = *state.windows.keys().next().expect("Client A window");
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(40.0, 30.0, 800.0, 500.0),
    });
    settle_animations(&mut state);

    let server_app_surf = state
        .windows
        .get(&win_id)
        .and_then(ManagedWindow::wl_surface)
        .expect("Client A server wl_surface");

    // Focus enters Client A -> Client A receives `zwp_text_input_v3::enter`.
    let kbd = state.keyboard.clone();
    kbd.set_focus(
        &mut state,
        Some(FocusTarget::Wayland(server_app_surf)),
        SERIAL_COUNTER.next_serial(),
    );
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        app_client
            .text_input_log
            .iter()
            .any(|ev| matches!(ev, TextInputLog::Enter)),
        "Client A must receive zwp_text_input_v3::enter when focused"
    );

    // Client A sends `enable()` + `set_cursor_rectangle(100, 200, 2, 18)` + `commit()`.
    let _ = drain_raw_events(&mut im_cli);
    text_input.enable();
    text_input.set_cursor_rectangle(100, 200, 2, 18);
    text_input.commit();
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    // Mock-IME must receive `zwp_input_method_v2::activate` (opcode 0) + `done` (opcode 5).
    let im_activation_events = drain_raw_events(&mut im_cli);
    assert!(
        im_activation_events
            .iter()
            .any(|(obj, op, _)| *obj == 8 && *op == 0),
        "Mock-IME must receive zwp_input_method_v2::activate (opcode 0); got {im_activation_events:?}"
    );
    assert!(
        im_activation_events
            .iter()
            .any(|(obj, op, _)| *obj == 8 && *op == 5),
        "Mock-IME must receive zwp_input_method_v2::done (opcode 5); got {im_activation_events:?}"
    );

    // 5. Mock-IME calls `grab_keyboard(11)` and creates `popup_surface(12)` on `wl_surface(10)`
    //    with a real `120x48` bright magenta `wl_shm` ARGB8888 buffer (BGRA = [255, 0, 255, 255]).
    let pop_w = 120_u32;
    let pop_h = 48_u32;
    let pop_stride = pop_w * 4;
    let pop_bytes = (pop_stride * pop_h) as usize;
    let pop_fd = memfd_create(c"kylver-e2e-ime-popup", MemfdFlags::CLOEXEC).expect("popup memfd");
    let mut pop_file = File::from(pop_fd);
    let mut magenta_pixels = Vec::with_capacity(pop_bytes);
    for _ in 0..(pop_w * pop_h) {
        magenta_pixels.extend_from_slice(&[255_u8, 0, 255, 255]);
    }
    pop_file
        .write_all(&magenta_pixels)
        .expect("write magenta popup shm");

    let mut grab_and_popup = Vec::new();
    grab_and_popup.extend_from_slice(&wl_msg_u32s(4, 0, &[10])); // create_surface(10)
    grab_and_popup.extend_from_slice(&wl_msg_u32s(8, 5, &[11])); // grab_keyboard(11)
    grab_and_popup.extend_from_slice(&wl_msg_u32s(8, 4, &[12, 10])); // get_input_popup_surface(12, 10)
    raw_send_and_dispatch(&mut im_cli, &grab_and_popup, &mut display, &mut state);

    let create_pool = wl_msg_u32s(5, 0, &[13, pop_bytes as u32]); // wl_shm::create_pool(13, fd, size)
    raw_send_with_fd_and_dispatch(
        &mut im_cli,
        &create_pool,
        pop_file.as_fd(),
        &mut display,
        &mut state,
    );
    let mut attach_popup = Vec::new();
    attach_popup.extend_from_slice(&wl_msg_u32s(13, 0, &[14, 0, pop_w, pop_h, pop_stride, 0]));
    attach_popup.extend_from_slice(&wl_msg_u32s(10, 1, &[14, 0, 0])); // attach
    attach_popup.extend_from_slice(&wl_msg_u32s(10, 2, &[0, 0, pop_w, pop_h])); // damage
    attach_popup.extend_from_slice(&wl_msg_u32s(10, 6, &[])); // commit
    raw_send_and_dispatch(&mut im_cli, &attach_popup, &mut display, &mut state);
    let _ = drain_raw_events(&mut im_cli);

    assert!(
        has_ime_keyboard_grab(&state),
        "Mock-IME grab_keyboard must install InputMethodKeyboardGrab"
    );

    // Verify IME popup position is anchored below caret `(100, 200, 2, 18)` and clamped inside output.
    let insets = kylver_compositor::ssd_input::window_content_insets(
        &state,
        win_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    let win_pose = state.visual_pose(win_id).expect("Client A visual pose");
    let content_rect = insets.content_rect(win_pose.rect);
    let expected_x = (content_rect.x.round() as i32) + 100;
    let expected_y = (content_rect.y.round() as i32) + 200 + 18 + IME_POPUP_CARET_GAP_PX;
    let expected_origin = compute_ime_popup_position(
        Rectangle::new(
            (content_rect.x.round() as i32, content_rect.y.round() as i32).into(),
            (
                content_rect.width.round() as i32,
                content_rect.height.round() as i32,
            )
                .into(),
        ),
        Rectangle::new((100, 200).into(), (2, 18).into()),
        SmithaySize::from((pop_w as i32, pop_h as i32)),
        SmithaySize::from((out_w as i32, out_h as i32)),
    );
    assert_eq!(
        (expected_origin.x, expected_origin.y),
        (expected_x, expected_y),
        "non-clamped IME popup origin must equal (content_x + caret_x, content_y + caret_y + caret_h + gap)"
    );
    let visible_popups = state.ime.visible_popups();
    assert_eq!(visible_popups.len(), 1, "one IME popup must be visible");
    assert_eq!(
        (visible_popups[0].origin.x, visible_popups[0].origin.y),
        (expected_x, expected_y),
        "IME popup must anchor directly below caret + {IME_POPUP_CARET_GAP_PX}px gap"
    );
    assert!(
        visible_popups[0].origin.x >= 0
            && visible_popups[0].origin.x + pop_w as i32 <= out_w as i32
            && visible_popups[0].origin.y >= 0
            && visible_popups[0].origin.y + pop_h as i32 <= out_h as i32,
        "IME popup must remain strictly clamped inside output bounds"
    );

    // Verify clamping near bottom edge flips the popup ABOVE the caret within output bounds.
    text_input.set_cursor_rectangle(1180, 660, 2, 18);
    text_input.commit();
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    let clamped_popups = state.ime.visible_popups();
    assert_eq!(clamped_popups.len(), 1);
    assert!(
        clamped_popups[0].origin.x + pop_w as i32 <= out_w as i32
            && clamped_popups[0].origin.y + pop_h as i32 <= out_h as i32
            && clamped_popups[0].origin.y < (content_rect.y.round() as i32) + 660,
        "near-edge IME popup must clamp X and flip above caret Y; got {:?}",
        clamped_popups[0].origin
    );
    // Restore caret `(100, 200, 2, 18)` for Layer 8.5 rendering check.
    text_input.set_cursor_rectangle(100, 200, 2, 18);
    text_input.commit();
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    let _ = drain_raw_events(&mut im_cli);

    // 6. Verify Layer 8.5 IME popup composites ABOVE `PanelLayer::Overlay` (and drops out of
    //    Direct Scanout) using the live Stage B Vulkan/`wgpu` (`llvmpipe`) scene compositor.
    let vk_ctx =
        VulkanHostContext::new_headless_fallback().expect("headless llvmpipe VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(vk_ctx);
    let mut scene_host =
        StageBSceneHost::new(panel_host.context()).expect("create StageBSceneHost");

    // Active IME popup blocks Direct Scanout even before mounting any shell panel.
    let scanout_caps = OutputScanoutCaps {
        output_size: Size::new(out_w as i32, out_h as i32),
        scale: 1.0,
        transform: OutputTransform::Normal,
        primary_plane_formats: Vec::new(),
        supports_explicit_sync: false,
        has_hardware_cursor: true,
        has_ctm_color_override: false,
        supports_async_flip: false,
        tearing_policy: TearingPolicy::Off,
    };
    assert_eq!(
        scene_host.evaluate_output_scanout(&state, &scanout_caps),
        DirectScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::ShellPanel
            )
        },
        "active IME popup must push OverlayBlocker and drop out of Direct Scanout"
    );

    let _overlay = mount_overlay_panel(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_q,
        &mut shell_client,
        OverlayPanelSpec {
            panel_key: "e2e-overlay-cover",
            geom: (0, 0, out_w, out_h),
            bg: Color {
                r: 0.0,
                g: 0.85,
                b: 0.90,
                a: 1.0,
            },
        },
    );

    let target_tex = panel_host
        .context()
        .device()
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("e2e-ime-layer85-target"),
            size: wgpu::Extent3d {
                width: out_w,
                height: out_h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
    let target_view = target_tex.create_view(&wgpu::TextureViewDescriptor::default());
    let mut opts = StageBRenderOptions::display();
    opts.include_cursor = false;
    scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &target_view,
            Some(&target_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            opts,
        )
        .expect("render Stage B frame with Overlay panel + Layer 8.5 IME popup");

    let rgba = readback_texture_rgba(panel_host.context(), &target_tex, out_w, out_h)
        .expect("readback Stage B IME frame");
    let px_at = |x: u32, y: u32| -> [u8; 4] {
        let idx = ((y * out_w + x) * 4) as usize;
        [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
    };
    let inside_x = (expected_x + 20) as u32;
    let inside_y = (expected_y + 12) as u32;
    let px_ime = px_at(inside_x, inside_y);
    assert!(
        px_ime[0] >= 240 && px_ime[1] <= 15 && px_ime[2] >= 240,
        "Layer 8.5 IME popup must composite ABOVE PanelLayer::Overlay at ({inside_x},{inside_y}); got {px_ime:?}"
    );
    let px_overlay = px_at(4, 4);
    assert!(
        px_overlay[0] <= 20 && px_overlay[1] >= 200 && px_overlay[2] >= 210,
        "outside IME popup must show PanelLayer::Overlay cyan; got {px_overlay:?}"
    );

    // 7. Hardware key `'n'` reaches Mock-IME's keyboard grab (NOT Client A's `wl_keyboard`).
    app_client.keys.clear();
    let _ = drain_raw_events(&mut im_cli);
    state.handle_key_event(xkb_keycode(EVDEV_KEY_N), KeyState::Pressed, 1000);
    state.handle_key_event(xkb_keycode(EVDEV_KEY_N), KeyState::Released, 1020);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    let grab_events = drain_raw_events(&mut im_cli);
    let grabbed_n_press = grab_events.iter().any(|(obj, op, payload)| {
        *obj == 11
            && *op == 1
            && payload.len() >= 16
            && decode_u32(payload, 8) == EVDEV_KEY_N
            && decode_u32(payload, 12) == 1
    });
    let grabbed_n_release = grab_events.iter().any(|(obj, op, payload)| {
        *obj == 11
            && *op == 1
            && payload.len() >= 16
            && decode_u32(payload, 8) == EVDEV_KEY_N
            && decode_u32(payload, 12) == 0
    });
    assert!(
        grabbed_n_press && grabbed_n_release,
        "hardware key 'n' must reach Mock-IME keyboard grab; got {grab_events:?}"
    );
    assert!(
        app_client.keys.is_empty(),
        "Client A must NOT receive hardware key 'n' while IME keyboard grab is active; got {:?}",
        app_client.keys
    );

    // 8. Mock-IME sends `set_preedit_string("ん")` + `commit_string("日本")` + `commit(serial)`
    //    -> Client A receives exact preedit and commit strings on `zwp_text_input_v3`.
    app_client.text_input_log.clear();
    let mut ime_reply = Vec::new();
    let mut preedit_words = Vec::new();
    wl_encode_string(&mut preedit_words, "ん");
    preedit_words.push(0); // cursor_begin
    preedit_words.push(3); // cursor_end ("ん" is 3 UTF-8 bytes)
    ime_reply.extend_from_slice(&wl_msg_u32s(8, 1, &preedit_words)); // set_preedit_string
    let mut commit_words = Vec::new();
    wl_encode_string(&mut commit_words, "日本");
    ime_reply.extend_from_slice(&wl_msg_u32s(8, 0, &commit_words)); // commit_string
    ime_reply.extend_from_slice(&wl_msg_u32s(8, 3, &[0])); // commit(serial=0)
    raw_send_and_dispatch(&mut im_cli, &ime_reply, &mut display, &mut state);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    assert!(
        app_client.text_input_log.iter().any(|ev| matches!(
            ev,
            TextInputLog::Preedit {
                text: Some(t),
                cursor_begin: 0,
                cursor_end: 3,
            } if t == "ん"
        )),
        "Client A must receive preedit_string(\"ん\"); got {:?}",
        app_client.text_input_log
    );
    assert!(
        app_client
            .text_input_log
            .iter()
            .any(|ev| matches!(ev, TextInputLog::Commit(Some(t)) if t == "日本")),
        "Client A must receive commit_string(\"日本\"); got {:?}",
        app_client.text_input_log
    );
    assert!(
        app_client
            .text_input_log
            .iter()
            .any(|ev| matches!(ev, TextInputLog::Done(_))),
        "Client A must receive zwp_text_input_v3::done; got {:?}",
        app_client.text_input_log
    );

    // 9. Hardware `Super+Space` STILL fires `Effect::ToggleLauncher` despite active IME grab!
    shell_client.launcher_commands.clear();
    let _ = drain_raw_events(&mut im_cli);
    state.handle_key_event(xkb_keycode(EVDEV_KEY_LEFTMETA), KeyState::Pressed, 1100);
    state.handle_key_event(xkb_keycode(EVDEV_KEY_SPACE), KeyState::Pressed, 1110);
    state.handle_key_event(xkb_keycode(EVDEV_KEY_SPACE), KeyState::Released, 1120);
    state.handle_key_event(xkb_keycode(EVDEV_KEY_LEFTMETA), KeyState::Released, 1130);
    pump_client(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_q,
        &mut shell_client,
    );
    assert!(
        shell_client
            .launcher_commands
            .iter()
            .any(|(action, _)| action == "toggle"),
        "Super+Space must bypass active IME grab and trigger Effect::ToggleLauncher; got {:?}",
        shell_client.launcher_commands
    );
    let im_after_hotkey = drain_raw_events(&mut im_cli);
    let space_leaked_to_ime = im_after_hotkey.iter().any(|(obj, op, payload)| {
        *obj == 11
            && *op == 1
            && payload.len() >= 16
            && decode_u32(payload, 8) == EVDEV_KEY_SPACE
            && decode_u32(payload, 12) == 1
    });
    assert!(
        !space_leaked_to_ime,
        "Super+Space press must be intercepted by compositor and NOT delivered to IME grab"
    );

    // 10. Mock-IME synthesizing a key (`KEY_A`) via `zwp_virtual_keyboard_v1` reaches Client A
    //     WITHOUT recursing back to Mock-IME's keyboard grab!
    app_client.keys.clear();
    let _ = drain_raw_events(&mut im_cli);
    let xkb_ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let vk_keymap = xkb::Keymap::new_from_names(
        &xkb_ctx,
        "",
        "",
        "us",
        "",
        None,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .expect("compile us XKB keymap for virtual keyboard");
    let mut vk_keymap_bytes = vk_keymap
        .get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
        .into_bytes();
    vk_keymap_bytes.push(0); // NUL-terminated XKB keymap text
    let vk_fd = memfd_create(c"kylver-e2e-vk-keymap", MemfdFlags::CLOEXEC).expect("vk memfd");
    let mut vk_file = File::from(vk_fd);
    vk_file
        .write_all(&vk_keymap_bytes)
        .expect("write vk keymap");
    let vk_keymap_msg = wl_msg_u32s(
        9,
        0,
        &[
            1, // KeymapFormat::XkbV1
            u32::try_from(vk_keymap_bytes.len()).expect("keymap len fits u32"),
        ],
    );
    raw_send_with_fd_and_dispatch(
        &mut im_cli,
        &vk_keymap_msg,
        vk_file.as_fd(),
        &mut display,
        &mut state,
    );

    let mut vk_keys = Vec::new();
    vk_keys.extend_from_slice(&wl_msg_u32s(9, 1, &[1200, EVDEV_KEY_A, 1])); // key press
    vk_keys.extend_from_slice(&wl_msg_u32s(9, 1, &[1210, EVDEV_KEY_A, 0])); // key release
    raw_send_and_dispatch(&mut im_cli, &vk_keys, &mut display, &mut state);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    assert!(
        app_client
            .keys
            .iter()
            .any(|k| k.key == EVDEV_KEY_A && k.pressed),
        "Client A must receive synthesized KEY_A press from zwp_virtual_keyboard_v1; got {:?}",
        app_client.keys
    );
    assert!(
        app_client
            .keys
            .iter()
            .any(|k| k.key == EVDEV_KEY_A && !k.pressed),
        "Client A must receive synthesized KEY_A release from zwp_virtual_keyboard_v1; got {:?}",
        app_client.keys
    );
    let im_after_vk = drain_raw_events(&mut im_cli);
    let vk_recursed = im_after_vk.iter().any(|(obj, op, payload)| {
        *obj == 11 && *op == 1 && payload.len() >= 12 && decode_u32(payload, 8) == EVDEV_KEY_A
    });
    assert!(
        !vk_recursed,
        "zwp_virtual_keyboard_v1 synthetic key must NEVER recurse back into Mock-IME keyboard grab"
    );
}

// ===========================================================================
// Scenario 2: Runtime XKB Layout Switching Over Real IPC Socket
// ===========================================================================

#[test]
fn runtime_xkb_switching_over_ipc_socket_updates_snapshot_modifiers_and_keysym() {
    let tmp = TempDir::new().expect("tempdir");
    let (mut display, mut state) = create_isolated_state(
        &tmp,
        "kylver-e2e-xkb-ipc",
        Size::new(1280, 720),
        None,
        Some("[keyboard]\nlayout = \"us,de\"\n"),
    );

    // Bind real Unix control IPC socket inside temp dir.
    let ipc_sock_path = tmp.path().join("kylver-ctl.sock");
    let mut ipc_server = IpcServer::bind(ipc_sock_path.clone()).expect("bind IpcServer");

    // Verify initial CompositorSnapshot starts at ("US", index 0).
    let snap_before = state.compositor_snapshot();
    assert_eq!(snap_before.input.keyboard.active_index, 0);
    assert_eq!(snap_before.input.keyboard.active_short_code, "US");
    assert_eq!(snap_before.input.keyboard.layouts.len(), 2);
    assert_eq!(snap_before.input.keyboard.layouts[1].short_code, "DE");

    // Connect Client A, map window, and focus its surface so it receives keymap & modifiers.
    let (app_conn, mut app_q, mut app_client) =
        connect_full_client(&mut display, &mut state, ClientState::default());
    let _win = map_window(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
        640,
        480,
    );
    let win_id = *state.windows.keys().next().expect("app window");
    let server_surf = state
        .windows
        .get(&win_id)
        .and_then(ManagedWindow::wl_surface)
        .expect("server wl_surface");
    let kbd = state.keyboard.clone();
    kbd.set_focus(
        &mut state,
        Some(FocusTarget::Wayland(server_surf)),
        SERIAL_COUNTER.next_serial(),
    );
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        app_client.xkb_state.is_some(),
        "Client A must receive and compile wl_keyboard::keymap"
    );

    // Sanity check on group 0 (US): KEY_Y resolves to `'y'`.
    app_client.keys.clear();
    state.handle_key_event(xkb_keycode(EVDEV_KEY_Y), KeyState::Pressed, 100);
    state.handle_key_event(xkb_keycode(EVDEV_KEY_Y), KeyState::Released, 110);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    let us_press = app_client
        .keys
        .iter()
        .find(|k| k.key == EVDEV_KEY_Y && k.pressed)
        .expect("US KEY_Y press");
    assert_eq!(us_press.group, 0);
    assert_eq!(
        us_press.keysym_raw,
        Some(xkb::keysyms::KEY_y),
        "US layout group 0 must resolve KEY_Y to 'y'"
    );

    // Send `ControlRequest::Input { command: InputCommand::LayoutNext }` over the REAL IPC socket.
    app_client.modifiers_log.clear();
    let sock_for_thread = ipc_sock_path.clone();
    let ipc_client_thread = thread::spawn(move || {
        send_request(
            &sock_for_thread,
            &ControlRequest::Input {
                command: InputCommand::LayoutNext,
            },
        )
    });

    let deadline = Instant::now() + Duration::from_secs(3);
    while !ipc_client_thread.is_finished() {
        let _ = ipc_server.poll(&mut state);
        pump_client(
            &mut display,
            &mut state,
            &app_conn,
            &mut app_q,
            &mut app_client,
        );
        assert!(
            Instant::now() < deadline,
            "timed out waiting for IPC LayoutNext response"
        );
        thread::sleep(Duration::from_millis(5));
    }
    let resp = ipc_client_thread
        .join()
        .expect("IPC client thread panicked")
        .expect("IPC LayoutNext request failed");
    assert!(
        matches!(resp, ControlResponse::Ok { .. }),
        "expected Ok response from LayoutNext, got {resp:?}"
    );
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    // Assert snapshot switched to ("DE", index 1) and Client A received `wl_keyboard::modifiers(group = 1)`.
    let snap_after = state.compositor_snapshot();
    assert_eq!(snap_after.input.keyboard.active_index, 1);
    assert_eq!(snap_after.input.keyboard.active_short_code, "DE");
    assert!(
        app_client.modifiers_log.iter().any(|m| m.group == 1),
        "Client A must receive wl_keyboard::modifiers(group = 1); got {:?}",
        app_client.modifiers_log
    );

    // Press KEY_Y on German layout (group 1) -> resolves to German `'z'` (`KEY_z`).
    app_client.keys.clear();
    state.handle_key_event(xkb_keycode(EVDEV_KEY_Y), KeyState::Pressed, 200);
    state.handle_key_event(xkb_keycode(EVDEV_KEY_Y), KeyState::Released, 210);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    let de_press = app_client
        .keys
        .iter()
        .find(|k| k.key == EVDEV_KEY_Y && k.pressed)
        .expect("DE KEY_Y press");
    assert_eq!(de_press.group, 1);
    assert_eq!(
        de_press.keysym_raw,
        Some(xkb::keysyms::KEY_z),
        "German layout group 1 must resolve KEY_Y to 'z'"
    );
}

// ===========================================================================
// Scenario 3: VT Switch Modifier Hygiene
// ===========================================================================

#[test]
fn vt_switch_modifier_hygiene_clears_stuck_ctrl_alt_and_delivers_clean_space() {
    let tmp = TempDir::new().expect("tempdir");
    let (mut display, mut state) = create_isolated_state(
        &tmp,
        "kylver-e2e-vt-hygiene",
        Size::new(1280, 720),
        None,
        Some("[keyboard]\nlayout = \"us,de\"\n"),
    );

    let (app_conn, mut app_q, mut app_client) =
        connect_full_client(&mut display, &mut state, ClientState::default());
    let _win = map_window(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
        640,
        480,
    );
    let win_id = *state.windows.keys().next().expect("app window");
    let server_surf = state
        .windows
        .get(&win_id)
        .and_then(ManagedWindow::wl_surface)
        .expect("server surface");
    let kbd = state.keyboard.clone();
    kbd.set_focus(
        &mut state,
        Some(FocusTarget::Wayland(server_surf)),
        SERIAL_COUNTER.next_serial(),
    );
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    // Switch to layout group 1 (DE) and lock CapsLock to verify locked state survives VT pause.
    let _ = state.cycle_keyboard_layout(1);
    state.handle_key_event(xkb_keycode(EVDEV_KEY_CAPSLOCK), KeyState::Pressed, 50);
    state.handle_key_event(xkb_keycode(EVDEV_KEY_CAPSLOCK), KeyState::Released, 60);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        state.modifiers.caps_lock,
        "CapsLock should be locked before VT switch"
    );

    // Hold Ctrl + Alt and press F2 -> triggers VT switch to VT 2 with modifiers held.
    state.handle_key_event(xkb_keycode(EVDEV_KEY_LEFTCTRL), KeyState::Pressed, 100);
    state.handle_key_event(xkb_keycode(EVDEV_KEY_LEFTALT), KeyState::Pressed, 110);
    state.handle_key_event(xkb_keycode(EVDEV_KEY_F2), KeyState::Pressed, 120);
    assert_eq!(
        state.pending_vt_switch,
        Some(2),
        "Ctrl+Alt+F2 must request VT switch to VT 2"
    );
    assert_eq!(state.take_pending_vt_switch(), Some(2));
    assert!(state.modifiers.ctrl && state.modifiers.alt);

    // Simulate `SessionEvent::PauseSession` WITHOUT receiving physical key releases.
    app_client.modifiers_log.clear();
    state.reset_input_state_for_session_pause();
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    assert!(
        !state.modifiers.ctrl && !state.modifiers.alt,
        "session pause reset must clear depressed ctrl & alt modifiers; got {:?}",
        state.modifiers
    );
    assert!(
        state.modifiers.caps_lock,
        "locked CapsLock must be preserved across VT switch pause"
    );
    assert_eq!(
        state.modifiers.serialized.layout_effective, 1,
        "active XKB layout group (1 = DE) must be preserved across VT switch pause"
    );
    assert!(
        app_client
            .modifiers_log
            .last()
            .is_some_and(|m| m.depressed == 0 && m.group == 1),
        "focused client must observe depressed == 0 and preserved group == 1; got {:?}",
        app_client.modifiers_log
    );

    // Press Space after resume -> normal `' '` delivery with zero phantom Ctrl+Alt modifiers!
    app_client.keys.clear();
    state.handle_key_event(xkb_keycode(EVDEV_KEY_SPACE), KeyState::Pressed, 200);
    state.handle_key_event(xkb_keycode(EVDEV_KEY_SPACE), KeyState::Released, 210);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    let space_press = app_client
        .keys
        .iter()
        .find(|k| k.key == EVDEV_KEY_SPACE && k.pressed)
        .expect("KEY_SPACE press must reach focused client");
    assert_eq!(
        space_press.mods_depressed, 0,
        "Space must arrive with zero depressed modifiers (no phantom Ctrl+Alt+Space)"
    );
    assert_eq!(
        space_press.keysym_raw,
        Some(xkb::keysyms::KEY_space),
        "Space must resolve cleanly to KEY_space (' ')"
    );
}

// ===========================================================================
// Scenario 4: Gesture Arbitration (`zwp_pointer_gestures_v1`) & `wl_touch`
// ===========================================================================

#[test]
fn gesture_arbitration_and_wl_touch_surface_local_coordinates() {
    let tmp = TempDir::new().expect("tempdir");
    let out_w = 1280_i32;
    let out_h = 720_i32;
    let (mut display, mut state) = create_isolated_state(
        &tmp,
        "kylver-e2e-gestures-touch",
        Size::new(out_w, out_h),
        Some("kylver.scroll"),
        None,
    );

    let (app_conn, mut app_q, mut app_client) =
        connect_full_client(&mut display, &mut state, ClientState::default());
    let app_qh = app_q.handle();
    let ptr = app_client.pointer.clone().expect("wl_pointer");
    let gest = app_client
        .gestures
        .clone()
        .expect("zwp_pointer_gestures_v1");
    app_client.swipe = Some(gest.get_swipe_gesture(&ptr, &app_qh, ()));
    app_client.pinch = Some(gest.get_pinch_gesture(&ptr, &app_qh, ()));
    app_client.hold = Some(gest.get_hold_gesture(&ptr, &app_qh, ()));
    assert!(app_client.touch.is_some(), "Client A must bind wl_touch");

    // Map two tiled windows in `kylver.scroll` so 3-finger `Action::LayoutGesture` visibly pans
    // the scrollable column strip.
    let _win1 = map_window(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
        640,
        480,
    );
    let _win2 = map_window(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
        640,
        480,
    );
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    settle_animations(&mut state);

    let first_win_id = *state.windows.keys().next().expect("first window");
    let first_pose_before = state.visual_pose(first_win_id).expect("first window pose");
    let insets = kylver_compositor::ssd_input::window_content_insets(
        &state,
        first_win_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    let content_rect = insets.content_rect(first_pose_before.rect);

    // Move pointer into Client A's visible content area so Client A holds pointer focus.
    let ptr_x = f64::from(content_rect.x + 60.0);
    let ptr_y = f64::from(content_rect.y + 60.0);
    state.apply_pointer_motion((ptr_x, ptr_y).into(), 10);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    // 1. 3-finger swipe -> compositor `Action::LayoutGesture` fires and scrolls the `kylver.scroll`
    //    strip; focused client receives ZERO `zwp_pointer_gesture_swipe_v1` events.
    state.handle_input_event(InputEvent::<TestInputBackend>::GestureSwipeBegin {
        event: MockGestureBegin {
            fingers: 3,
            time_us: 100_000,
        },
    });
    state.handle_input_event(InputEvent::<TestInputBackend>::GestureSwipeUpdate {
        event: MockSwipeUpdate {
            dx: -80.0,
            dy: 0.0,
            time_us: 116_000,
        },
    });
    let first_desired_during_swipe = state
        .core
        .window(first_win_id)
        .expect("win1 in core")
        .desired_pose
        .rect
        .x;
    state.handle_input_event(InputEvent::<TestInputBackend>::GestureSwipeEnd {
        event: MockGestureEnd {
            cancelled: false,
            time_us: 132_000,
        },
    });
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        (first_desired_during_swipe - first_pose_before.rect.x).abs() > 1.0,
        "3-finger swipe must fire Action::LayoutGesture and pan kylver.scroll strip (before={}, during={})",
        first_pose_before.rect.x,
        first_desired_during_swipe
    );
    assert!(
        app_client.swipe_begins.is_empty()
            && app_client.swipe_updates.is_empty()
            && app_client.swipe_ends.is_empty(),
        "3-finger compositor swipe must deliver ZERO zwp_pointer_gesture_swipe_v1 events to client"
    );

    // 2. 2-finger pinch -> focused client receives `zwp_pointer_gesture_pinch_v1::{begin, update, end}`
    //    with matching scale and rotation.
    state.handle_input_event(InputEvent::<TestInputBackend>::GesturePinchBegin {
        event: MockGestureBegin {
            fingers: 2,
            time_us: 200_000,
        },
    });
    state.handle_input_event(InputEvent::<TestInputBackend>::GesturePinchUpdate {
        event: MockPinchUpdate {
            dx: 4.5,
            dy: -2.25,
            scale: 1.5,
            rotation: 12.5,
            time_us: 216_000,
        },
    });
    state.handle_input_event(InputEvent::<TestInputBackend>::GesturePinchEnd {
        event: MockGestureEnd {
            cancelled: false,
            time_us: 232_000,
        },
    });
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert_eq!(app_client.pinch_begins, vec![2]);
    assert_eq!(app_client.pinch_updates.len(), 1);
    let (pdx, pdy, pscale, prot) = app_client.pinch_updates[0];
    assert!((pdx - 4.5).abs() < 0.05 && (pdy - (-2.25)).abs() < 0.05);
    assert!((pscale - 1.5).abs() < 0.05 && (prot - 12.5).abs() < 0.05);
    assert_eq!(app_client.pinch_ends, vec![0]);

    // 3. 4-finger swipe up -> opens Overview without leaking swipe events to client.
    assert!(!state.core.is_overview_active());
    state.handle_input_event(InputEvent::<TestInputBackend>::GestureSwipeBegin {
        event: MockGestureBegin {
            fingers: 4,
            time_us: 300_000,
        },
    });
    state.handle_input_event(InputEvent::<TestInputBackend>::GestureSwipeUpdate {
        event: MockSwipeUpdate {
            dx: 0.0,
            dy: -90.0,
            time_us: 320_000,
        },
    });
    state.handle_input_event(InputEvent::<TestInputBackend>::GestureSwipeEnd {
        event: MockGestureEnd {
            cancelled: false,
            time_us: 340_000,
        },
    });
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        state.core.is_overview_active(),
        "4-finger swipe up must open Overview"
    );
    assert!(
        app_client.swipe_begins.is_empty(),
        "4-finger overview swipe must NOT forward swipe events to client"
    );

    // Close overview and place window 1 at an explicit settled rect for exact touch verification.
    state.dispatch(Action::CloseOverview {
        mode: kylver_core::CloseOverviewMode::Cancel,
    });
    state.dispatch(Action::SetFloatingRect {
        id: first_win_id,
        rect: Rect::new(100.0, 80.0, 600.0, 400.0),
    });
    settle_animations(&mut state);
    let touch_pose = state.visual_pose(first_win_id).expect("settled touch pose");
    let touch_insets = kylver_compositor::ssd_input::window_content_insets(
        &state,
        first_win_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    let touch_content = touch_insets.content_rect(touch_pose.rect);

    // 4. TouchDown / TouchMotion / TouchUp / TouchFrame -> focused `wl_touch` client receives
    //    exact surface-local coordinates.
    app_client.touch_log.clear();
    let local_down = (42.5_f64, 31.25_f64);
    let local_move = (88.0_f64, 64.5_f64);
    let global_down = Point::<f64, Logical>::from((
        f64::from(touch_content.x) + local_down.0,
        f64::from(touch_content.y) + local_down.1,
    ));
    let global_move = Point::<f64, Logical>::from((
        f64::from(touch_content.x) + local_move.0,
        f64::from(touch_content.y) + local_move.1,
    ));
    let slot = TouchSlot::from(Some(0));

    state.handle_input_event(InputEvent::<TestInputBackend>::TouchDown {
        event: MockTouchPosEvent {
            slot,
            x_norm: global_down.x / f64::from(out_w),
            y_norm: global_down.y / f64::from(out_h),
            time_us: 400_000,
        },
    });
    state.handle_input_event(InputEvent::<TestInputBackend>::TouchFrame {
        event: MockTouchFrameEvent { time_us: 400_000 },
    });
    state.handle_input_event(InputEvent::<TestInputBackend>::TouchMotion {
        event: MockTouchPosEvent {
            slot,
            x_norm: global_move.x / f64::from(out_w),
            y_norm: global_move.y / f64::from(out_h),
            time_us: 416_000,
        },
    });
    state.handle_input_event(InputEvent::<TestInputBackend>::TouchFrame {
        event: MockTouchFrameEvent { time_us: 416_000 },
    });
    state.handle_input_event(InputEvent::<TestInputBackend>::TouchUp {
        event: MockTouchUpEvent {
            slot,
            time_us: 432_000,
        },
    });
    state.handle_input_event(InputEvent::<TestInputBackend>::TouchFrame {
        event: MockTouchFrameEvent { time_us: 432_000 },
    });
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    let down = app_client.touch_log.iter().find_map(|ev| match ev {
        TouchLog::Down { id, x, y } => Some((*id, *x, *y)),
        _ => None,
    });
    let motion = app_client.touch_log.iter().find_map(|ev| match ev {
        TouchLog::Motion { id, x, y } => Some((*id, *x, *y)),
        _ => None,
    });
    let up = app_client.touch_log.iter().find_map(|ev| match ev {
        TouchLog::Up { id } => Some(*id),
        _ => None,
    });

    let (down_id, down_x, down_y) = down.expect("wl_touch::down delivered");
    assert_eq!(down_id, 0);
    assert!(
        (down_x - local_down.0).abs() < 0.05 && (down_y - local_down.1).abs() < 0.05,
        "wl_touch::down surface-local coords mismatch: got ({down_x}, {down_y}), expected {local_down:?}"
    );

    let (motion_id, motion_x, motion_y) = motion.expect("wl_touch::motion delivered");
    assert_eq!(motion_id, 0);
    assert!(
        (motion_x - local_move.0).abs() < 0.05 && (motion_y - local_move.1).abs() < 0.05,
        "wl_touch::motion surface-local coords mismatch: got ({motion_x}, {motion_y}), expected {local_move:?}"
    );
    assert_eq!(up, Some(0), "wl_touch::up delivered for slot 0");
}

// ===========================================================================
// Scenario 5: Dynamic Cursor Reload via `input.toml` Watcher & HiDPI 64px
// ===========================================================================

#[test]
fn dynamic_cursor_reload_from_input_toml_watcher_resolves_native_hidpi_64px_frame() {
    let tmp = TempDir::new().expect("tempdir");
    let icons_dir = tmp.path().join("icons");
    let my_theme_cursors = icons_dir.join("MyTheme/cursors");
    fs::create_dir_all(&my_theme_cursors).expect("create synthetic cursor theme dir");

    // Deterministic multi-size Xcursor fixture with distinct 32px (1x) and 64px (2x) frames.
    let xcursor_bytes = build_synthetic_xcursor(&[
        SyntheticXcursorFrame {
            nominal: 32,
            w: 32,
            h: 32,
            xhot: 4,
            yhot: 5,
            bgra: [0x11, 0x22, 0x33, 0xff],
        },
        SyntheticXcursorFrame {
            nominal: 64,
            w: 64,
            h: 64,
            xhot: 8,
            yhot: 10,
            bgra: [0xaa, 0xbb, 0xcc, 0xff],
        },
    ]);
    fs::write(my_theme_cursors.join("default"), xcursor_bytes).expect("write synthetic Xcursor");

    let (_display, mut state) = create_isolated_state(
        &tmp,
        "kylver-e2e-cursor-reload",
        Size::new(1280, 720),
        None,
        Some("[cursor]\ntheme = \"InitialTheme\"\nsize = 24\n"),
    );

    let (initial_theme, initial_size) = state.effective_cursor_config();
    assert_eq!(initial_theme, "InitialTheme");
    assert_eq!(initial_size, 24);
    let gen_before = state.cursor_generation();

    let mut cache = CursorThemeCache::new(initial_theme, initial_size, vec![icons_dir]);
    assert_eq!(cache.generation(), 0);

    // Mutate temp `input.toml` on disk and poll `input_watcher` via `poll_config_reloads()`.
    let input_toml_path = tmp.path().join("input.toml");
    fs::write(
        &input_toml_path,
        "[cursor]\ntheme = \"MyTheme\"\nsize = 32\n",
    )
    .expect("mutate temp input.toml");

    let deadline = Instant::now() + Duration::from_secs(3);
    while state.cursor_generation() == gen_before {
        state.poll_config_reloads();
        if state.cursor_generation() > gen_before {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for input_watcher to reload input.toml and bump cursor_generation"
        );
        thread::sleep(Duration::from_millis(25));
    }

    assert_eq!(
        state.cursor_generation(),
        gen_before + 1,
        "cursor_generation must increment on [cursor] change"
    );
    let (new_theme, new_size) = state.effective_cursor_config();
    assert_eq!(new_theme, "MyTheme");
    assert_eq!(new_size, 32);

    // Sync `CursorThemeCache` and resolve 2.0x HiDPI (`scale_120 = 240`) -> native 64px frame!
    assert!(
        cache.reload(new_theme, new_size),
        "CursorThemeCache::reload must report change"
    );
    assert_eq!(cache.generation(), 1);

    let sprite = cache.get_for_scale(CursorIcon::Default, 240).clone();
    assert_eq!(
        (sprite.width, sprite.height),
        (64, 64),
        "2.0x scale on 32px cursor must resolve native 64x64 frame"
    );
    assert_eq!(
        (sprite.logical_width, sprite.logical_height),
        (32, 32),
        "logical dimensions must remain 32x32"
    );
    assert_eq!((sprite.hotspot_x, sprite.hotspot_y), (8, 10));
    assert_eq!((sprite.logical_hotspot_x, sprite.logical_hotspot_y), (4, 5));
    assert_eq!(sprite.scale_120, 240);
    assert_eq!(
        &sprite.argb8888_premul[0..4],
        &[0xaa, 0xbb, 0xcc, 0xff],
        "must pick exact native 64px Xcursor frame rather than resampling 32px frame"
    );
}

// ===========================================================================
// Scenario 6 (Issue #67): Grabbing xdg_popup Survives Active IME Keyboard Grab
// ===========================================================================

fn connect_mock_ime_raw(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> (UnixStream, u32) {
    let (im_srv, mut im_cli) = UnixStream::pair().expect("ime pair");
    let _im_server_client = display
        .handle()
        .insert_client(im_srv, Arc::new(ClientState::default()))
        .expect("insert mock IME client");
    raw_send_and_dispatch(
        &mut im_cli,
        &wl_msg_u32s(1, 1, &[2]), // wl_display::get_registry(2)
        display,
        state,
    );
    let im_globals = parse_registry_globals(&drain_raw_events(&mut im_cli), 2);
    let (seat_g, _) = *im_globals.get("wl_seat").expect("wl_seat");
    let (im_mgr_g, _) = *im_globals
        .get("zwp_input_method_manager_v2")
        .expect("zwp_input_method_manager_v2");

    // Object IDs: 2 = registry, 3 = seat, 4 = zwp_input_method_manager_v2, 5 = zwp_input_method_v2.
    let mut setup = Vec::new();
    setup.extend_from_slice(&wl_bind_msg(2, seat_g, "wl_seat", 7, 3));
    setup.extend_from_slice(&wl_bind_msg(
        2,
        im_mgr_g,
        "zwp_input_method_manager_v2",
        1,
        4,
    ));
    setup.extend_from_slice(&wl_msg_u32s(4, 0, &[3, 5])); // get_input_method(seat=3, id=5)
    raw_send_and_dispatch(&mut im_cli, &setup, display, state);
    let _ = drain_raw_events(&mut im_cli);
    assert!(
        state.ime.has_input_method(),
        "Mock-IME must be registered as active input method"
    );
    (im_cli, 5)
}

#[test]
fn grabbing_xdg_popup_survives_active_ime_keyboard_grab() {
    const BTN_LEFT: u32 = 0x110;
    const BTN_RIGHT: u32 = 0x111;

    let tmp = TempDir::new().expect("tempdir");
    let (mut display, mut state) = create_isolated_state(
        &tmp,
        "kylver-e2e-ime-popup-grab",
        Size::new(1280, 720),
        None,
        None,
    );

    // 1. Connect Mock-IME.
    let (mut im_cli, im_obj_id) = connect_mock_ime_raw(&mut display, &mut state);

    // 2. Connect Client A, map an 800x500 window at (40, 30), bind text-input, focus it.
    let (app_conn, mut app_q, mut app_client) =
        connect_full_client(&mut display, &mut state, ClientState::default());
    let app_qh = app_q.handle();
    let app_seat = app_client.seat.clone().expect("app wl_seat");
    let ti_mgr = app_client
        .text_input_mgr
        .clone()
        .expect("app zwp_text_input_manager_v3");
    let text_input = ti_mgr.get_text_input(&app_seat, &app_qh, ());
    app_client.text_input = Some(text_input.clone());
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    let app_win = map_window(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
        800,
        500,
    );
    let win_id = *state.windows.keys().next().expect("Client A window");
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(40.0, 30.0, 800.0, 500.0),
    });
    settle_animations(&mut state);

    let server_app_surf = state
        .windows
        .get(&win_id)
        .and_then(ManagedWindow::wl_surface)
        .expect("Client A server wl_surface");

    let kbd = state.keyboard.clone();
    kbd.set_focus(
        &mut state,
        Some(FocusTarget::Wayland(server_app_surf.clone())),
        SERIAL_COUNTER.next_serial(),
    );
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    // 3. Enable text-input and have Mock-IME install `InputMethodKeyboardGrab` (id=6).
    text_input.enable();
    text_input.commit();
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    let _ = drain_raw_events(&mut im_cli);
    raw_send_and_dispatch(
        &mut im_cli,
        &wl_msg_u32s(im_obj_id, 5, &[6]), // grab_keyboard(6)
        &mut display,
        &mut state,
    );
    let _ = drain_raw_events(&mut im_cli);
    assert!(
        has_ime_keyboard_grab(&state),
        "IME keyboard grab must be active before opening grabbing xdg_popup"
    );

    // 4. Right-click inside Client A's window to obtain a real pointer button serial.
    app_client.pointer_buttons.clear();
    state.apply_pointer_motion(Point::from((160.0, 160.0)), 100);
    state.apply_pointer_button(BTN_RIGHT, ButtonState::Pressed, 101);
    state.apply_pointer_button(BTN_RIGHT, ButtonState::Released, 102);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    let grab_serial = app_client
        .pointer_buttons
        .iter()
        .find_map(|&(serial, button, pressed)| (button == BTN_RIGHT && pressed).then_some(serial))
        .expect("Client A must receive right-click button serial");

    // 5. Client A creates a grabbing xdg_popup (160x120 anchored at (80, 80)) while IME grab is active.
    let comp = app_client.compositor.clone().expect("wl_compositor");
    let shm = app_client.shm.clone().expect("wl_shm");
    let wm = app_client.wm_base.clone().expect("xdg_wm_base");

    let popup_wl = comp.create_surface(&app_qh, ());
    let popup_xdg = wm.get_xdg_surface(&popup_wl, &app_qh, ());
    let pos = wm.create_positioner(&app_qh, ());
    pos.set_size(160, 120);
    pos.set_anchor_rect(80, 80, 10, 10);
    pos.set_anchor(xdg_positioner::Anchor::BottomRight);
    pos.set_gravity(xdg_positioner::Gravity::BottomRight);
    let popup = popup_xdg.get_popup(Some(&app_win.xdg_surface), &pos, &app_qh, 1);
    popup.grab(&app_seat, grab_serial);
    popup_wl.commit();
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    assert!(
        app_client.popup_done_tags.is_empty(),
        "grabbing xdg_popup must NOT be immediately dismissed while IME keyboard grab is active; got popup_done={:?}",
        app_client.popup_done_tags
    );
    assert!(
        has_ime_keyboard_grab(&state),
        "IME keyboard grab must remain intact after xdg_popup::grab"
    );
    assert!(
        state.pointer.is_grabbed(),
        "PopupPointerGrab must be installed for the grabbing xdg_popup"
    );

    // Attach a buffer and commit the popup so pointer hit-testing works on it.
    let cfg_serial = app_client
        .pending_configure
        .take()
        .expect("popup xdg_surface.configure");
    let pop_fd = memfd_create(c"kylver-e2e-xdg-popup", MemfdFlags::CLOEXEC).expect("popup memfd");
    let mut pop_memfd = File::from(pop_fd);
    let pop_stride = 160 * 4;
    pop_memfd
        .write_all(&vec![0xff_u8; (pop_stride * 120) as usize])
        .expect("write popup buffer");
    let pop_pool = shm.create_pool(pop_memfd.as_fd(), pop_stride * 120, &app_qh, ());
    let pop_buf = pop_pool.create_buffer(0, 160, 120, pop_stride, ShmFormat::Argb8888, &app_qh, ());
    popup_xdg.ack_configure(cfg_serial);
    popup_wl.attach(Some(&pop_buf), 0, 0);
    popup_wl.commit();
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    assert_eq!(
        PopupManager::popups_for_surface(&server_app_surf).count(),
        1,
        "popup must remain tracked under parent toplevel"
    );

    // 6. Click INSIDE the popup: client receives button event, popup stays alive, IME grab intact.
    app_client.pointer_buttons.clear();
    state.apply_pointer_motion(Point::from((180.0, 180.0)), 200);
    state.apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 201);
    state.apply_pointer_button(BTN_LEFT, ButtonState::Released, 202);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    let inner_click_serial = app_client
        .pointer_buttons
        .iter()
        .find_map(|&(serial, button, pressed)| (button == BTN_LEFT && pressed).then_some(serial))
        .expect("Client A must receive pointer button click inside grabbing popup");
    assert!(
        app_client.popup_done_tags.is_empty(),
        "clicking inside the popup must NOT dismiss it"
    );
    assert!(
        has_ime_keyboard_grab(&state),
        "IME keyboard grab must remain intact while interacting with popup"
    );

    // 7. Nested grabbing popup (child of popup 1) must also succeed while IME grab is active.
    let child_wl = comp.create_surface(&app_qh, ());
    let child_xdg = wm.get_xdg_surface(&child_wl, &app_qh, ());
    let child_pos = wm.create_positioner(&app_qh, ());
    child_pos.set_size(120, 80);
    child_pos.set_anchor_rect(100, 20, 10, 10);
    child_pos.set_anchor(xdg_positioner::Anchor::BottomRight);
    child_pos.set_gravity(xdg_positioner::Gravity::BottomRight);
    let child_popup = child_xdg.get_popup(Some(&popup_xdg), &child_pos, &app_qh, 2);
    child_popup.grab(&app_seat, inner_click_serial);
    child_wl.commit();
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        app_client.popup_done_tags.is_empty(),
        "nested grabbing popup must NOT be dismissed while IME keyboard grab is active; got {:?}",
        app_client.popup_done_tags
    );
    assert!(
        has_ime_keyboard_grab(&state),
        "IME keyboard grab must remain intact across nested popup grab"
    );

    // 8. Click OUTSIDE Client A's window/popups -> popups are dismissed AND IME grab stays intact!
    state.apply_pointer_motion(Point::from((1100.0, 620.0)), 300);
    state.apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 301);
    state.apply_pointer_button(BTN_LEFT, ButtonState::Released, 302);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        app_client.popup_done_tags.contains(&1) && app_client.popup_done_tags.contains(&2),
        "clicking outside must dismiss both grabbing popups via popup_done; got {:?}",
        app_client.popup_done_tags
    );
    assert!(
        !state.pointer.is_grabbed(),
        "PopupPointerGrab must be unset after outside click dismissal"
    );
    assert!(
        has_ime_keyboard_grab(&state),
        "IME keyboard grab MUST remain intact after grabbing popups are dismissed"
    );

    // 9. Confirm hardware keys still flow into Mock-IME's keyboard grab after popup dismissal.
    let _ = drain_raw_events(&mut im_cli);
    state.handle_key_event(xkb_keycode(EVDEV_KEY_N), KeyState::Pressed, 400);
    state.handle_key_event(xkb_keycode(EVDEV_KEY_N), KeyState::Released, 410);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    let post_dismiss_im_events = drain_raw_events(&mut im_cli);
    assert!(
        post_dismiss_im_events.iter().any(|(obj, op, payload)| {
            *obj == 6
                && *op == 1
                && payload.len() >= 16
                && decode_u32(payload, 8) == EVDEV_KEY_N
                && decode_u32(payload, 12) == 1
        }),
        "hardware key 'n' must still reach Mock-IME keyboard grab after popup dismissal; got {post_dismiss_im_events:?}"
    );
}

// ===========================================================================
// Scenario 7 (Issue #68): text-input-v3 Emits `done(serial)` on Client Commit
// ===========================================================================

#[test]
fn text_input_v3_emits_done_with_matching_serial_after_client_commit() {
    let tmp = TempDir::new().expect("tempdir");
    let (mut display, mut state) = create_isolated_state(
        &tmp,
        "kylver-e2e-text-input-done",
        Size::new(1280, 720),
        None,
        None,
    );

    // 1. Connect Client A WITHOUT any IME connected, bind zwp_text_input_v3, map & focus window.
    let (app_conn, mut app_q, mut app_client) =
        connect_full_client(&mut display, &mut state, ClientState::default());
    let app_qh = app_q.handle();
    let app_seat = app_client.seat.clone().expect("app wl_seat");
    let ti_mgr = app_client
        .text_input_mgr
        .clone()
        .expect("app zwp_text_input_manager_v3");
    let text_input = ti_mgr.get_text_input(&app_seat, &app_qh, ());
    app_client.text_input = Some(text_input.clone());
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    let _app_win = map_window(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
        800,
        500,
    );
    let win_id = *state.windows.keys().next().expect("Client A window");
    let server_app_surf = state
        .windows
        .get(&win_id)
        .and_then(ManagedWindow::wl_surface)
        .expect("Client A server wl_surface");

    let kbd = state.keyboard.clone();
    kbd.set_focus(
        &mut state,
        Some(FocusTarget::Wayland(server_app_surf)),
        SERIAL_COUNTER.next_serial(),
    );
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    // 2. NO IME connected: enable + set_cursor_rectangle + commit (#1), update rect + commit (#2),
    //    disable + commit (#3) must each produce a single `done(serial)` with matching serial.
    app_client.text_input_log.clear();
    text_input.enable();
    text_input.set_cursor_rectangle(10, 20, 2, 18);
    text_input.commit();
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert_eq!(
        app_client.text_input_log,
        vec![TextInputLog::Done(1)],
        "commit #1 without IME must emit exactly one done(1)"
    );

    app_client.text_input_log.clear();
    text_input.set_cursor_rectangle(30, 40, 2, 18);
    text_input.commit();
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert_eq!(
        app_client.text_input_log,
        vec![TextInputLog::Done(2)],
        "commit #2 (set_cursor_rectangle) without IME must emit exactly one done(2)"
    );

    app_client.text_input_log.clear();
    text_input.disable();
    text_input.commit();
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert_eq!(
        app_client.text_input_log,
        vec![TextInputLog::Done(3)],
        "commit #3 (disable) without IME must emit exactly one done(3)"
    );

    // 3. Connect an IDLE Mock-IME (never replies to client commits).
    let (mut im_cli, im_obj_id) = connect_mock_ime_raw(&mut display, &mut state);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        app_client
            .text_input_log
            .iter()
            .any(|ev| matches!(ev, TextInputLog::Enter)),
        "Client A must receive enter when IME connects"
    );

    // Commit #4: enable + set_cursor_rectangle + commit -> done(4) even when IME sends nothing.
    app_client.text_input_log.clear();
    let _ = drain_raw_events(&mut im_cli);
    text_input.enable();
    text_input.set_cursor_rectangle(100, 200, 2, 18);
    text_input.commit();
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert_eq!(
        app_client.text_input_log,
        vec![TextInputLog::Done(4)],
        "commit #4 (enable) with idle IME must emit exactly one done(4)"
    );
    let _ = drain_raw_events(&mut im_cli); // im.serial is now 1

    // Commit #5: set_cursor_rectangle + commit with idle IME -> done(5).
    app_client.text_input_log.clear();
    text_input.set_cursor_rectangle(140, 220, 2, 18);
    text_input.commit();
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert_eq!(
        app_client.text_input_log,
        vec![TextInputLog::Done(5)],
        "commit #5 (set_cursor_rectangle) with idle IME must emit exactly one done(5)"
    );
    let _ = drain_raw_events(&mut im_cli); // im.serial is now 2

    // 4. Active IME sends preedit_string("ん") + commit(im_serial=2) -> single done(5), NO duplicate.
    app_client.text_input_log.clear();
    let mut preedit_msg = Vec::new();
    let mut preedit_words = Vec::new();
    wl_encode_string(&mut preedit_words, "ん");
    preedit_words.push(0);
    preedit_words.push(3);
    preedit_msg.extend_from_slice(&wl_msg_u32s(im_obj_id, 1, &preedit_words)); // set_preedit_string
    preedit_msg.extend_from_slice(&wl_msg_u32s(im_obj_id, 3, &[2])); // commit(serial=2)
    raw_send_and_dispatch(&mut im_cli, &preedit_msg, &mut display, &mut state);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert_eq!(
        app_client.text_input_log,
        vec![
            TextInputLog::Preedit {
                text: Some("ん".to_owned()),
                cursor_begin: 0,
                cursor_end: 3,
            },
            TextInputLog::Done(5),
        ],
        "IME preedit commit must emit preedit_string + single done(5)"
    );

    // 5. Commit #6 while preedit is active: set_cursor_rectangle + commit must preserve preedit
    //    AND advance done serial to 6!
    app_client.text_input_log.clear();
    text_input.set_cursor_rectangle(152, 220, 2, 18);
    text_input.commit();
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert_eq!(
        app_client.text_input_log,
        vec![
            TextInputLog::Preedit {
                text: Some("ん".to_owned()),
                cursor_begin: 0,
                cursor_end: 3,
            },
            TextInputLog::Done(6),
        ],
        "commit #6 during active preedit must preserve preedit and emit done(6)"
    );
    let _ = drain_raw_events(&mut im_cli); // im.serial is now 3

    // 6. Active IME sends commit_string("日本") + commit(im_serial=3) -> clears preedit, single done(6).
    app_client.text_input_log.clear();
    let mut commit_msg = Vec::new();
    let mut commit_words = Vec::new();
    wl_encode_string(&mut commit_words, "日本");
    commit_msg.extend_from_slice(&wl_msg_u32s(im_obj_id, 0, &commit_words)); // commit_string
    commit_msg.extend_from_slice(&wl_msg_u32s(im_obj_id, 3, &[3])); // commit(serial=3)
    raw_send_and_dispatch(&mut im_cli, &commit_msg, &mut display, &mut state);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert_eq!(
        app_client.text_input_log,
        vec![
            TextInputLog::Commit(Some("日本".to_owned())),
            TextInputLog::Done(6),
        ],
        "IME commit_string + commit must emit commit_string + single done(6)"
    );

    // 7. Commit #7 after preedit cleared: set_cursor_rectangle + commit emits bare done(7).
    app_client.text_input_log.clear();
    text_input.set_cursor_rectangle(164, 220, 2, 18);
    text_input.commit();
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert_eq!(
        app_client.text_input_log,
        vec![TextInputLog::Done(7)],
        "commit #7 after preedit cleared must emit bare done(7) without stale preedit"
    );
}

// ===========================================================================
// Scenario 5: Virtual Keyboard Compositor Keybinds & Custom Keymaps (#65)
// ===========================================================================

fn connect_raw_virtual_keyboard_client(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    keymap_text: &str,
) -> UnixStream {
    let mut dh = display.handle();
    let (srv, mut cli) = UnixStream::pair().expect("vk unix pair");
    let _client = dh
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert privileged vk client");

    // Get registry (2) and enumerate globals.
    raw_send_and_dispatch(&mut cli, &wl_msg_u32s(1, 1, &[2]), display, state);
    let events = drain_raw_events(&mut cli);
    let globals = parse_registry_globals(&events, 2);
    let (seat_name, _) = *globals.get("wl_seat").expect("wl_seat global");
    let (vk_mgr_name, _) = *globals
        .get("zwp_virtual_keyboard_manager_v1")
        .expect("zwp_virtual_keyboard_manager_v1 global");

    // Bind wl_seat (3), zwp_virtual_keyboard_manager_v1 (4), create_virtual_keyboard(seat=3, id=5).
    let mut setup = Vec::new();
    setup.extend_from_slice(&wl_bind_msg(2, seat_name, "wl_seat", 7, 3));
    setup.extend_from_slice(&wl_bind_msg(
        2,
        vk_mgr_name,
        "zwp_virtual_keyboard_manager_v1",
        1,
        4,
    ));
    setup.extend_from_slice(&wl_msg_u32s(4, 0, &[3, 5])); // create_virtual_keyboard(seat=3, id=5)
    raw_send_and_dispatch(&mut cli, &setup, display, state);
    let _ = drain_raw_events(&mut cli);

    // Upload keymap via memfd (NUL-terminated, intentionally NOT rewound to offset 0).
    let mut bytes = keymap_text.as_bytes().to_vec();
    bytes.push(0);
    let fd = memfd_create(c"kylver-e2e-vk-keymap", MemfdFlags::CLOEXEC).expect("vk memfd");
    let mut file = File::from(fd);
    file.write_all(&bytes).expect("write vk keymap");
    let keymap_msg = wl_msg_u32s(
        5,
        0,
        &[
            1, // KeymapFormat::XkbV1
            u32::try_from(bytes.len()).expect("keymap len fits u32"),
        ],
    );
    raw_send_with_fd_and_dispatch(&mut cli, &keymap_msg, file.as_fd(), display, state);
    let post_keymap_events = drain_raw_events(&mut cli);
    assert!(
        !post_keymap_events
            .iter()
            .any(|(id, op, _)| *id == 1 && *op == 0),
        "virtual keyboard setup/keymap produced wl_display.error: {post_keymap_events:?}"
    );
    assert!(
        state.virtual_keyboards.active_count() > 0,
        "virtual keyboard instance must be registered; post_keymap_events={post_keymap_events:?}, vks={:?}",
        state.virtual_keyboards
    );
    cli
}

#[test]
fn virtual_keyboard_triggers_compositor_keybinds_and_supports_custom_keymaps() {
    let tmp = TempDir::new().expect("tempdir");
    let (mut display, mut state) = create_isolated_state(
        &tmp,
        "kylver-e2e-vk-keybinds",
        Size::new(1280, 720),
        None,
        None,
    );

    // 1. Connect trusted shell client to observe `Effect::ToggleLauncher` (`Super+Space`).
    let (shell_srv, shell_cli) = UnixStream::pair().expect("shell pair");
    let _shell_server_client = display
        .handle()
        .insert_client(shell_srv, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell client");
    let shell_conn = Connection::from_socket(shell_cli).expect("shell conn");
    let mut shell_q = shell_conn.new_event_queue::<TrustedShellClient>();
    let shell_qh = shell_q.handle();
    let _shell_reg = shell_conn.display().get_registry(&shell_qh, ());
    let mut shell_client = TrustedShellClient::default();
    pump_client(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_q,
        &mut shell_client,
    );
    assert!(
        shell_client.shell_mgr.is_some(),
        "trusted shell must bind kylver_shell_manager_v1"
    );

    // 2. Connect Client A, map window, and give it keyboard focus.
    let (app_conn, mut app_q, mut app_client) =
        connect_full_client(&mut display, &mut state, ClientState::default());
    let _win = map_window(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
        640,
        480,
    );
    let win_id = *state.windows.keys().next().expect("app window");
    let server_surf = state
        .windows
        .get(&win_id)
        .and_then(ManagedWindow::wl_surface)
        .expect("server wl_surface");
    let kbd = state.keyboard.clone();
    kbd.set_focus(
        &mut state,
        Some(FocusTarget::Wayland(server_surf)),
        SERIAL_COUNTER.next_serial(),
    );
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    // 3. Connect virtual keyboard with standard `us` keymap.
    let xkb_ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let us_keymap = xkb::Keymap::new_from_names(
        &xkb_ctx,
        "",
        "",
        "us",
        "",
        None,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .expect("compile us keymap");
    let us_keymap_text = us_keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
    let mut vk_cli = connect_raw_virtual_keyboard_client(&mut display, &mut state, &us_keymap_text);

    // 4. Case A (#65): Virtual keyboard sends Super+Space via `key(LEFTMETA)` + `key(SPACE)`.
    //    Launcher MUST toggle AND focused Client A MUST NOT receive SPACE!
    shell_client.launcher_commands.clear();
    app_client.keys.clear();
    let mut chord_a = Vec::new();
    chord_a.extend_from_slice(&wl_msg_u32s(5, 1, &[100, EVDEV_KEY_LEFTMETA, 1]));
    chord_a.extend_from_slice(&wl_msg_u32s(5, 1, &[110, EVDEV_KEY_SPACE, 1]));
    chord_a.extend_from_slice(&wl_msg_u32s(5, 1, &[120, EVDEV_KEY_SPACE, 0]));
    chord_a.extend_from_slice(&wl_msg_u32s(5, 1, &[130, EVDEV_KEY_LEFTMETA, 0]));
    raw_send_and_dispatch(&mut vk_cli, &chord_a, &mut display, &mut state);
    pump_client(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_q,
        &mut shell_client,
    );
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    assert!(
        shell_client
            .launcher_commands
            .iter()
            .any(|(action, _)| action == "toggle"),
        "virtual keyboard Super+Space (via key LEFTMETA + key SPACE) must trigger Effect::ToggleLauncher; got {:?}",
        shell_client.launcher_commands
    );
    assert!(
        !app_client.keys.iter().any(|k| k.key == EVDEV_KEY_SPACE),
        "intercepted virtual keyboard Super+Space must NOT leak SPACE to focused client; got {:?}",
        app_client.keys
    );
    assert!(
        !state.modifiers.logo,
        "Super modifier must be released after key(LEFTMETA, 0)"
    );

    // 5. Case B (#65): Virtual keyboard sends Super+Space via `modifiers(Super=0x40)` + `key(SPACE)`
    //    WITHOUT pressing LEFTMETA (just like `wtype -M logo -k space -m logo`).
    shell_client.launcher_commands.clear();
    app_client.keys.clear();
    let mut chord_b = Vec::new();
    chord_b.extend_from_slice(&wl_msg_u32s(5, 2, &[0x40, 0, 0, 0])); // modifiers(Super)
    chord_b.extend_from_slice(&wl_msg_u32s(5, 1, &[200, EVDEV_KEY_SPACE, 1]));
    chord_b.extend_from_slice(&wl_msg_u32s(5, 1, &[210, EVDEV_KEY_SPACE, 0]));
    chord_b.extend_from_slice(&wl_msg_u32s(5, 2, &[0, 0, 0, 0])); // modifiers(clear)
    raw_send_and_dispatch(&mut vk_cli, &chord_b, &mut display, &mut state);
    pump_client(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_q,
        &mut shell_client,
    );
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    assert!(
        shell_client
            .launcher_commands
            .iter()
            .any(|(action, _)| action == "toggle"),
        "virtual keyboard Super+Space (via modifiers(0x40) + key SPACE) must trigger Effect::ToggleLauncher; got {:?}",
        shell_client.launcher_commands
    );
    assert!(
        !app_client.keys.iter().any(|k| k.key == EVDEV_KEY_SPACE),
        "intercepted virtual keyboard modifiers(Super)+Space must NOT leak SPACE to focused client; got {:?}",
        app_client.keys
    );
    assert_eq!(
        state.modifiers.serialized.depressed, 0,
        "modifiers(0) must clear depressed Super modifier"
    );

    // 6. Case C: Normal non-keybind typing (`KEY_A`) still reaches the focused client.
    app_client.keys.clear();
    let mut type_a = Vec::new();
    type_a.extend_from_slice(&wl_msg_u32s(5, 1, &[300, EVDEV_KEY_A, 1]));
    type_a.extend_from_slice(&wl_msg_u32s(5, 1, &[310, EVDEV_KEY_A, 0]));
    raw_send_and_dispatch(&mut vk_cli, &type_a, &mut display, &mut state);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        app_client.keys.iter().any(|k| {
            k.key == EVDEV_KEY_A && k.pressed && k.keysym_raw == Some(xkb::keysyms::KEY_a)
        }),
        "normal virtual keyboard typing must reach focused client; got {:?}",
        app_client.keys
    );

    // 7. Case D: Custom `wtype`-style keymap (German layout where EVDEV_KEY_Y produces 'z')
    //    delivers the custom keysym to Client A, and destroying the VK restores the physical `us`
    //    keymap so subsequent physical EVDEV_KEY_Y produces 'y' again.
    let de_keymap = xkb::Keymap::new_from_names(
        &xkb_ctx,
        "",
        "",
        "de",
        "",
        None,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .expect("compile de keymap");
    let de_keymap_text = de_keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
    let mut vk_custom =
        connect_raw_virtual_keyboard_client(&mut display, &mut state, &de_keymap_text);
    app_client.keys.clear();
    let mut type_y = Vec::new();
    type_y.extend_from_slice(&wl_msg_u32s(5, 1, &[400, EVDEV_KEY_Y, 1]));
    type_y.extend_from_slice(&wl_msg_u32s(5, 1, &[410, EVDEV_KEY_Y, 0]));
    raw_send_and_dispatch(&mut vk_custom, &type_y, &mut display, &mut state);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        app_client.keys.iter().any(|k| {
            k.key == EVDEV_KEY_Y && k.pressed && k.keysym_raw == Some(xkb::keysyms::KEY_z)
        }),
        "custom virtual keyboard keymap must deliver 'z' for EVDEV_KEY_Y; got {:?}",
        app_client.keys
    );

    // Destroy custom VK -> physical `us` keymap must be restored!
    raw_send_and_dispatch(
        &mut vk_custom,
        &wl_msg_u32s(5, 3, &[]),
        &mut display,
        &mut state,
    );
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    app_client.keys.clear();
    state.handle_key_event(xkb_keycode(EVDEV_KEY_Y), KeyState::Pressed, 500);
    state.handle_key_event(xkb_keycode(EVDEV_KEY_Y), KeyState::Released, 510);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        app_client.keys.iter().any(|k| {
            k.key == EVDEV_KEY_Y && k.pressed && k.keysym_raw == Some(xkb::keysyms::KEY_y)
        }),
        "physical keymap must be restored to 'us' ('y') after custom VK destroy; got {:?}",
        app_client.keys
    );
}

// ===========================================================================
// Scenario 6: Virtual Keyboard Destroy & Disconnect Cleanup (#66)
// ===========================================================================

#[test]
fn virtual_keyboard_destroy_and_disconnect_release_keys_and_reset_modifiers() {
    const EVDEV_KEY_LEFTSHIFT: u32 = 42;

    let tmp = TempDir::new().expect("tempdir");
    let (mut display, mut state) = create_isolated_state(
        &tmp,
        "kylver-e2e-vk-cleanup",
        Size::new(1280, 720),
        None,
        None,
    );

    // Connect Client A, map window, and focus it.
    let (app_conn, mut app_q, mut app_client) =
        connect_full_client(&mut display, &mut state, ClientState::default());
    let _win = map_window(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
        640,
        480,
    );
    let win_id = *state.windows.keys().next().expect("app window");
    let server_surf = state
        .windows
        .get(&win_id)
        .and_then(ManagedWindow::wl_surface)
        .expect("server wl_surface");
    let kbd = state.keyboard.clone();
    kbd.set_focus(
        &mut state,
        Some(FocusTarget::Wayland(server_surf)),
        SERIAL_COUNTER.next_serial(),
    );
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    let xkb_ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let us_keymap = xkb::Keymap::new_from_names(
        &xkb_ctx,
        "",
        "",
        "us",
        "",
        None,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .expect("compile us keymap");
    let us_keymap_text = us_keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);

    // 1. Explicit `destroy` mid-press: press LEFTCTRL + modifiers(Ctrl=0x04), then destroy().
    let mut vk1 = connect_raw_virtual_keyboard_client(&mut display, &mut state, &us_keymap_text);
    app_client.keys.clear();
    app_client.modifiers_log.clear();
    let mut hold_ctrl = Vec::new();
    hold_ctrl.extend_from_slice(&wl_msg_u32s(5, 1, &[100, EVDEV_KEY_LEFTCTRL, 1]));
    hold_ctrl.extend_from_slice(&wl_msg_u32s(5, 2, &[0x04, 0, 0, 0]));
    raw_send_and_dispatch(&mut vk1, &hold_ctrl, &mut display, &mut state);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        state.modifiers.ctrl && state.modifiers.serialized.depressed == 0x04,
        "Ctrl must be depressed while VK holds LEFTCTRL; got {:?}",
        state.modifiers
    );
    assert!(
        app_client
            .modifiers_log
            .last()
            .is_some_and(|m| m.depressed == 0x04),
        "Client A must observe depressed=4 while VK holds Ctrl; got {:?}",
        app_client.modifiers_log
    );

    app_client.keys.clear();
    app_client.modifiers_log.clear();
    raw_send_and_dispatch(&mut vk1, &wl_msg_u32s(5, 3, &[]), &mut display, &mut state); // destroy
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        !state.modifiers.ctrl && state.modifiers.serialized.depressed == 0,
        "explicit destroy must clear stuck Ctrl modifier; got {:?}",
        state.modifiers
    );
    assert!(
        app_client
            .keys
            .iter()
            .any(|k| k.key == EVDEV_KEY_LEFTCTRL && !k.pressed),
        "explicit destroy must emit LEFTCTRL release to focused client; got {:?}",
        app_client.keys
    );
    assert!(
        app_client
            .modifiers_log
            .last()
            .is_some_and(|m| m.depressed == 0),
        "explicit destroy must reset client modifiers to depressed=0; got {:?}",
        app_client.modifiers_log
    );

    // 2. Abrupt client disconnect mid-press (no `destroy` request): press LEFTCTRL + modifiers(Ctrl),
    //    then drop the socket.
    let mut vk2 = connect_raw_virtual_keyboard_client(&mut display, &mut state, &us_keymap_text);
    raw_send_and_dispatch(&mut vk2, &hold_ctrl, &mut display, &mut state);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(state.modifiers.ctrl);

    app_client.keys.clear();
    app_client.modifiers_log.clear();
    drop(vk2);
    for _ in 0..4 {
        let _ = display.dispatch_clients(&mut state);
        let _ = display.flush_clients();
    }
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        !state.modifiers.ctrl && state.modifiers.serialized.depressed == 0,
        "client disconnect must clear stuck Ctrl modifier; got {:?}",
        state.modifiers
    );
    assert!(
        app_client
            .keys
            .iter()
            .any(|k| k.key == EVDEV_KEY_LEFTCTRL && !k.pressed),
        "client disconnect must emit LEFTCTRL release to focused client; got {:?}",
        app_client.keys
    );
    assert!(
        app_client
            .modifiers_log
            .last()
            .is_some_and(|m| m.depressed == 0),
        "client disconnect must reset client modifiers to depressed=0; got {:?}",
        app_client.modifiers_log
    );

    // 3. Modifiers-only virtual keyboard (never pressed a key) disconnecting MUST also clear mods.
    let mut vk3 = connect_raw_virtual_keyboard_client(&mut display, &mut state, &us_keymap_text);
    raw_send_and_dispatch(
        &mut vk3,
        &wl_msg_u32s(5, 2, &[0x04, 0, 0, 0]),
        &mut display,
        &mut state,
    );
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(state.modifiers.ctrl);
    app_client.modifiers_log.clear();
    drop(vk3);
    for _ in 0..4 {
        let _ = display.dispatch_clients(&mut state);
        let _ = display.flush_clients();
    }
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        !state.modifiers.ctrl && state.modifiers.serialized.depressed == 0,
        "disconnect of modifiers-only VK must clear Ctrl; got {:?}",
        state.modifiers
    );
    assert!(
        app_client
            .modifiers_log
            .last()
            .is_some_and(|m| m.depressed == 0),
        "disconnect of modifiers-only VK must broadcast depressed=0; got {:?}",
        app_client.modifiers_log
    );

    // 4. Multi-VK + physical modifier preservation:
    //    Physical Shift held + vk_a holds Ctrl + vk_b holds Alt.
    //    Disconnecting vk_a clears Ctrl while preserving physical Shift AND vk_b's Alt;
    //    destroying vk_b clears Alt while still preserving physical Shift!
    state.handle_key_event(xkb_keycode(EVDEV_KEY_LEFTSHIFT), KeyState::Pressed, 200);
    assert!(state.modifiers.shift);

    let mut vk_a = connect_raw_virtual_keyboard_client(&mut display, &mut state, &us_keymap_text);
    let mut vk_b = connect_raw_virtual_keyboard_client(&mut display, &mut state, &us_keymap_text);
    raw_send_and_dispatch(&mut vk_a, &hold_ctrl, &mut display, &mut state);
    let mut hold_alt = Vec::new();
    hold_alt.extend_from_slice(&wl_msg_u32s(5, 1, &[210, EVDEV_KEY_LEFTALT, 1]));
    hold_alt.extend_from_slice(&wl_msg_u32s(5, 2, &[0x08, 0, 0, 0]));
    raw_send_and_dispatch(&mut vk_b, &hold_alt, &mut display, &mut state);
    assert!(
        state.modifiers.shift && state.modifiers.ctrl && state.modifiers.alt,
        "physical Shift + vk_a Ctrl + vk_b Alt must all be active; got {:?}",
        state.modifiers
    );

    drop(vk_a);
    for _ in 0..4 {
        let _ = display.dispatch_clients(&mut state);
        let _ = display.flush_clients();
    }
    assert!(
        state.modifiers.shift && !state.modifiers.ctrl && state.modifiers.alt,
        "disconnecting vk_a must clear only Ctrl and preserve physical Shift + vk_b Alt; got {:?}",
        state.modifiers
    );

    raw_send_and_dispatch(&mut vk_b, &wl_msg_u32s(5, 3, &[]), &mut display, &mut state);
    assert!(
        state.modifiers.shift && !state.modifiers.ctrl && !state.modifiers.alt,
        "destroying vk_b must clear Alt and still preserve physical Shift; got {:?}",
        state.modifiers
    );

    state.handle_key_event(xkb_keycode(EVDEV_KEY_LEFTSHIFT), KeyState::Released, 220);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert_eq!(
        state.modifiers.serialized.depressed, 0,
        "releasing physical Shift must return depressed modifiers to 0"
    );
}

#[test]
fn custom_vk_keymap_restore_preserves_capslock_and_live_vk_modifiers_across_physical_key_and_layout_switch()
 {
    let tmp = TempDir::new().expect("tempdir");
    let (mut display, mut state) = create_isolated_state(
        &tmp,
        "kylver-e2e-vk-restore-locks",
        Size::new(1280, 720),
        None,
        Some("[keyboard]\nlayout = \"us,de\"\n"),
    );

    // Connect Client A, map window, and focus it.
    let (app_conn, mut app_q, mut app_client) =
        connect_full_client(&mut display, &mut state, ClientState::default());
    let _win = map_window(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
        640,
        480,
    );
    let win_id = *state.windows.keys().next().expect("app window");
    let server_surf = state
        .windows
        .get(&win_id)
        .and_then(ManagedWindow::wl_surface)
        .expect("server wl_surface");
    let kbd = state.keyboard.clone();
    kbd.set_focus(
        &mut state,
        Some(FocusTarget::Wayland(server_surf)),
        SERIAL_COUNTER.next_serial(),
    );
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    // 1. Enable physical CapsLock on layout 0 ("us").
    state.handle_key_event(xkb_keycode(EVDEV_KEY_CAPSLOCK), KeyState::Pressed, 100);
    state.handle_key_event(xkb_keycode(EVDEV_KEY_CAPSLOCK), KeyState::Released, 110);
    assert!(
        state.modifiers.caps_lock && state.keyboard_locks.caps_lock,
        "physical CapsLock must be active before VK activity; got {:?}",
        state.modifiers
    );

    // 2. Connect a second VK (`vk_mod`) holding `modifiers(Ctrl=0x04)` AND a custom-keymap VK
    //    (`vk_custom`, single-layout German keymap where EVDEV_KEY_Y produces 'Z' under CapsLock).
    let xkb_ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let us_keymap = xkb::Keymap::new_from_names(
        &xkb_ctx,
        "",
        "",
        "us",
        "",
        None,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .expect("compile us keymap");
    let de_keymap = xkb::Keymap::new_from_names(
        &xkb_ctx,
        "",
        "",
        "de",
        "",
        None,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .expect("compile de keymap");
    let us_keymap_text = us_keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
    let de_keymap_text = de_keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);

    let mut vk_mod = connect_raw_virtual_keyboard_client(&mut display, &mut state, &us_keymap_text);
    raw_send_and_dispatch(
        &mut vk_mod,
        &wl_msg_u32s(5, 2, &[0x04, 0, 0, 0]), // modifiers(Ctrl)
        &mut display,
        &mut state,
    );
    assert!(
        state.modifiers.caps_lock && state.modifiers.ctrl,
        "CapsLock and vk_mod Ctrl must both be active; got {:?}",
        state.modifiers
    );

    let mut vk_custom =
        connect_raw_virtual_keyboard_client(&mut display, &mut state, &de_keymap_text);
    app_client.keys.clear();
    let mut vk_type_y = Vec::new();
    vk_type_y.extend_from_slice(&wl_msg_u32s(5, 1, &[200, EVDEV_KEY_Y, 1]));
    vk_type_y.extend_from_slice(&wl_msg_u32s(5, 1, &[210, EVDEV_KEY_Y, 0]));
    raw_send_and_dispatch(&mut vk_custom, &vk_type_y, &mut display, &mut state);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        state.virtual_keyboards.has_active_virtual_keymap(),
        "custom VK keymap must be active while vk_custom is connected"
    );
    assert!(
        app_client.keys.iter().any(|k| {
            k.key == EVDEV_KEY_Y && k.pressed && k.keysym_raw == Some(xkb::keysyms::KEY_Z)
        }),
        "custom DE VK with CapsLock active must deliver uppercase 'Z'; got {:?}",
        app_client.keys
    );

    // 3. While BOTH `vk_custom` and `vk_mod` remain connected, send a PHYSICAL EVDEV_KEY_Y:
    //    - Physical `us` keymap MUST be restored,
    //    - Physical `CapsLock` MUST stay active (producing uppercase 'Y', NOT 'y'),
    //    - Live `vk_mod` `Ctrl` MUST stay active!
    app_client.keys.clear();
    state.handle_key_event(xkb_keycode(EVDEV_KEY_Y), KeyState::Pressed, 300);
    state.handle_key_event(xkb_keycode(EVDEV_KEY_Y), KeyState::Released, 310);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        !state.virtual_keyboards.has_active_virtual_keymap(),
        "physical keystroke must restore the physical keymap"
    );
    assert!(
        state.modifiers.caps_lock && state.keyboard_locks.caps_lock && state.modifiers.ctrl,
        "restoring physical keymap on physical input must preserve CapsLock and live vk_mod Ctrl; got {:?}",
        state.modifiers
    );
    assert!(
        app_client.keys.iter().any(|k| {
            k.key == EVDEV_KEY_Y
                && k.pressed
                && k.keysym_raw == Some(xkb::keysyms::KEY_Y)
                && (k.mods_depressed & 0x04) != 0
        }),
        "physical EVDEV_KEY_Y after custom VK must decode as uppercase 'Y' with Ctrl depressed; got {:?}",
        app_client.keys
    );

    // 4. Re-activate `vk_custom`'s custom keymap, then call `cycle_keyboard_layout(1)` ->
    //    physical `"us,de"` keymap must restore, switch to layout 1 ("DE"), AND preserve BOTH
    //    `CapsLock` and live `vk_mod` `Ctrl`!
    raw_send_and_dispatch(&mut vk_custom, &vk_type_y, &mut display, &mut state);
    assert!(state.virtual_keyboards.has_active_virtual_keymap());

    let snap_after_cycle = state.cycle_keyboard_layout(1);
    assert_eq!(snap_after_cycle.active_index, 1);
    assert_eq!(snap_after_cycle.active_short_code, "DE");
    assert!(
        !state.virtual_keyboards.has_active_virtual_keymap(),
        "cycle_keyboard_layout must restore physical keymap"
    );
    assert!(
        state.modifiers.caps_lock
            && state.keyboard_locks.caps_lock
            && state.modifiers.ctrl
            && state.modifiers.serialized.layout_effective == 1,
        "cycle_keyboard_layout after custom VK must preserve CapsLock, live vk_mod Ctrl, and switch to group 1; got {:?}",
        state.modifiers
    );

    // 5. Re-activate `vk_custom`'s custom keymap, then call `set_keyboard_layout_index(0)` ->
    //    must restore physical keymap at group 0 ("US") AND preserve CapsLock + live vk_mod Ctrl!
    raw_send_and_dispatch(&mut vk_custom, &vk_type_y, &mut display, &mut state);
    assert!(state.virtual_keyboards.has_active_virtual_keymap());

    let snap_after_set = state
        .set_keyboard_layout_index(0)
        .expect("set layout index 0");
    assert_eq!(snap_after_set.active_index, 0);
    assert_eq!(snap_after_set.active_short_code, "US");
    assert!(
        state.modifiers.caps_lock
            && state.keyboard_locks.caps_lock
            && state.modifiers.ctrl
            && state.modifiers.serialized.layout_effective == 0,
        "set_keyboard_layout_index after custom VK must preserve CapsLock, live vk_mod Ctrl, and switch to group 0; got {:?}",
        state.modifiers
    );

    // 6. Disconnect `vk_mod` -> Ctrl clears while physical CapsLock remains active!
    drop(vk_mod);
    drop(vk_custom);
    for _ in 0..4 {
        let _ = display.dispatch_clients(&mut state);
        let _ = display.flush_clients();
    }
    assert!(
        state.modifiers.caps_lock
            && !state.modifiers.ctrl
            && state.modifiers.serialized.depressed == 0,
        "disconnecting VKs must clear Ctrl while preserving physical CapsLock; got {:?}",
        state.modifiers
    );
}

#[test]
fn ime_grab_forwards_physical_keys_modifiers_and_capslock_via_virtual_keyboard() {
    let tmp = TempDir::new().expect("tempdir");
    let (mut display, mut state) = create_isolated_state(
        &tmp,
        "kylver-e2e-ime-vk-forward",
        Size::new(1920, 1080),
        None,
        Some("[keyboard]\nlayout = \"us\"\n"),
    );

    // 1. Connect Mock-IME binding both `zwp_input_method_v2` (8) and `zwp_virtual_keyboard_v1` (9).
    let (im_srv, mut im_cli) = UnixStream::pair().expect("ime pair");
    let _im_server_client = display
        .handle()
        .insert_client(im_srv, Arc::new(ClientState::default()))
        .expect("insert mock IME client");
    raw_send_and_dispatch(
        &mut im_cli,
        &wl_msg_u32s(1, 1, &[2]), // wl_display::get_registry(2)
        &mut display,
        &mut state,
    );
    let im_globals = parse_registry_globals(&drain_raw_events(&mut im_cli), 2);
    let (seat_g, _) = *im_globals.get("wl_seat").expect("wl_seat");
    let (im_mgr_g, _) = *im_globals
        .get("zwp_input_method_manager_v2")
        .expect("zwp_input_method_manager_v2");
    let (vk_mgr_g, _) = *im_globals
        .get("zwp_virtual_keyboard_manager_v1")
        .expect("zwp_virtual_keyboard_manager_v1");

    // Object IDs (must be sequential):
    // 2: wl_registry, 3: wl_seat, 4: zwp_input_method_manager_v2,
    // 5: zwp_virtual_keyboard_manager_v1, 6: zwp_input_method_v2,
    // 7: zwp_virtual_keyboard_v1, 8: zwp_input_method_keyboard_grab_v2
    let mut im_setup = Vec::new();
    im_setup.extend_from_slice(&wl_bind_msg(2, seat_g, "wl_seat", 7, 3));
    im_setup.extend_from_slice(&wl_bind_msg(
        2,
        im_mgr_g,
        "zwp_input_method_manager_v2",
        1,
        4,
    ));
    im_setup.extend_from_slice(&wl_bind_msg(
        2,
        vk_mgr_g,
        "zwp_virtual_keyboard_manager_v1",
        1,
        5,
    ));
    im_setup.extend_from_slice(&wl_msg_u32s(4, 0, &[3, 6])); // get_input_method(seat=3, id=6)
    im_setup.extend_from_slice(&wl_msg_u32s(5, 0, &[3, 7])); // create_virtual_keyboard(seat=3, id=7)
    raw_send_and_dispatch(&mut im_cli, &im_setup, &mut display, &mut state);
    let _ = drain_raw_events(&mut im_cli);

    // Upload `us` XKB keymap to Mock-IME's `zwp_virtual_keyboard_v1` (id=7).
    let xkb_ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let us_keymap = xkb::Keymap::new_from_names(
        &xkb_ctx,
        "",
        "",
        "us",
        "",
        None,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .expect("compile us XKB keymap");
    let mut vk_keymap_bytes = us_keymap
        .get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
        .into_bytes();
    vk_keymap_bytes.push(0);
    let vk_fd = memfd_create(c"kylver-e2e-fcitx-vk-keymap", MemfdFlags::CLOEXEC).expect("memfd");
    let mut vk_file = File::from(vk_fd);
    vk_file
        .write_all(&vk_keymap_bytes)
        .expect("write vk keymap");
    let vk_keymap_msg = wl_msg_u32s(
        7,
        0,
        &[
            1, // KeymapFormat::XkbV1
            u32::try_from(vk_keymap_bytes.len()).expect("keymap len fits u32"),
        ],
    );
    raw_send_with_fd_and_dispatch(
        &mut im_cli,
        &vk_keymap_msg,
        vk_file.as_fd(),
        &mut display,
        &mut state,
    );
    let _ = drain_raw_events(&mut im_cli);

    // 2. Connect Client A, focus it, enable `zwp_text_input_v3`, and have Mock-IME grab keyboard.
    let (app_conn, mut app_q, mut app_client) =
        connect_full_client(&mut display, &mut state, ClientState::default());
    let app_qh = app_q.handle();
    let app_seat = app_client.seat.clone().expect("app wl_seat");
    let ti_mgr = app_client
        .text_input_mgr
        .clone()
        .expect("app zwp_text_input_manager_v3");
    let text_input = ti_mgr.get_text_input(&app_seat, &app_qh, ());
    app_client.text_input = Some(text_input.clone());
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    let _app_win = map_window(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
        800,
        500,
    );
    let win_id = *state.windows.keys().next().expect("Client A window");
    let server_app_surf = state
        .windows
        .get(&win_id)
        .and_then(ManagedWindow::wl_surface)
        .expect("Client A server wl_surface");
    let kbd = state.keyboard.clone();
    kbd.set_focus(
        &mut state,
        Some(FocusTarget::Wayland(server_app_surf)),
        SERIAL_COUNTER.next_serial(),
    );
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );

    text_input.enable();
    text_input.commit();
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    let _ = drain_raw_events(&mut im_cli);

    // Mock-IME calls `zwp_input_method_v2::grab_keyboard(8)`.
    raw_send_and_dispatch(
        &mut im_cli,
        &wl_msg_u32s(6, 5, &[8]),
        &mut display,
        &mut state,
    );
    let _ = drain_raw_events(&mut im_cli);
    assert!(
        has_ime_keyboard_grab(&state),
        "Mock-IME grab_keyboard must install InputMethodKeyboardGrab"
    );

    // 3. Normal key round trip (the exact `fcitx5` path):
    //    Physical `EVDEV_KEY_A` Pressed -> goes to Mock-IME grab -> Mock-IME echoes
    //    `zwp_virtual_keyboard_v1::key(EVDEV_KEY_A, 1)` WHILE physical `EVDEV_KEY_A` is still held!
    app_client.keys.clear();
    state.handle_key_event(xkb_keycode(EVDEV_KEY_A), KeyState::Pressed, 100);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        app_client.keys.is_empty(),
        "grabbed physical key press must go to IME first, not directly to Client A"
    );
    let ime_events = drain_raw_events(&mut im_cli);
    assert!(
        ime_events.iter().any(|(obj, op, payload)| {
            *obj == 8
                && *op == 1
                && payload.len() >= 16
                && decode_u32(payload, 8) == EVDEV_KEY_A
                && decode_u32(payload, 12) == 1
        }),
        "Mock-IME keyboard grab must receive physical EVDEV_KEY_A press; got {ime_events:?}"
    );

    // Mock-IME forwards unconsumed `EVDEV_KEY_A` press via virtual keyboard while physical key is
    // STILL physically held in `state.xkb_runtime.pressed_keycodes()`.
    raw_send_and_dispatch(
        &mut im_cli,
        &wl_msg_u32s(7, 1, &[101, EVDEV_KEY_A, 1]),
        &mut display,
        &mut state,
    );
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        app_client.keys.iter().any(|k| k.key == EVDEV_KEY_A
            && k.pressed
            && k.keysym_raw == Some(xkb::keysyms::KEY_a)),
        "IME-forwarded EVDEV_KEY_A press while physical key is held MUST reach Client A as 'a'; got {:?}",
        app_client.keys
    );
    let ime_echo_check = drain_raw_events(&mut im_cli);
    assert!(
        !ime_echo_check
            .iter()
            .any(|(obj, op, _)| *obj == 8 && *op == 1),
        "IME-forwarded virtual key must never recurse back into IME keyboard grab; got {ime_echo_check:?}"
    );

    // Physical `EVDEV_KEY_A` Released -> Mock-IME echoes release -> Client A receives release.
    state.handle_key_event(xkb_keycode(EVDEV_KEY_A), KeyState::Released, 110);
    let _ = drain_raw_events(&mut im_cli);
    raw_send_and_dispatch(
        &mut im_cli,
        &wl_msg_u32s(7, 1, &[111, EVDEV_KEY_A, 0]),
        &mut display,
        &mut state,
    );
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        app_client
            .keys
            .iter()
            .any(|k| k.key == EVDEV_KEY_A && !k.pressed),
        "IME-forwarded EVDEV_KEY_A release must reach Client A; got {:?}",
        app_client.keys
    );

    // 4. `Shift + a` -> `'A'` and clean `Shift` release:
    //    Client A must receive `wl_keyboard::modifiers(depressed=1)` on press and `depressed=0`
    //    on release even though `state.keyboard` already updated on the physical Shift transition.
    app_client.keys.clear();
    app_client.modifiers_log.clear();
    state.handle_key_event(xkb_keycode(EVDEV_KEY_LEFTSHIFT), KeyState::Pressed, 200);
    let _ = drain_raw_events(&mut im_cli);
    let mut vk_shift_down = Vec::new();
    vk_shift_down.extend_from_slice(&wl_msg_u32s(7, 1, &[201, EVDEV_KEY_LEFTSHIFT, 1]));
    vk_shift_down.extend_from_slice(&wl_msg_u32s(7, 2, &[1, 0, 0, 0])); // modifiers(Shift)
    raw_send_and_dispatch(&mut im_cli, &vk_shift_down, &mut display, &mut state);

    state.handle_key_event(xkb_keycode(EVDEV_KEY_A), KeyState::Pressed, 210);
    let _ = drain_raw_events(&mut im_cli);
    raw_send_and_dispatch(
        &mut im_cli,
        &wl_msg_u32s(7, 1, &[211, EVDEV_KEY_A, 1]),
        &mut display,
        &mut state,
    );
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        app_client.keys.iter().any(|k| {
            k.key == EVDEV_KEY_A
                && k.pressed
                && k.keysym_raw == Some(xkb::keysyms::KEY_A)
                && (k.mods_depressed & 1) != 0
        }),
        "IME-forwarded Shift+A must deliver uppercase 'A' with Shift modifier active; got keys={:?}, mods={:?}",
        app_client.keys,
        app_client.modifiers_log
    );

    // Release `A` then `Shift` -> Client A must receive `mods_depressed == 0` (Shift not stuck).
    state.handle_key_event(xkb_keycode(EVDEV_KEY_A), KeyState::Released, 220);
    let _ = drain_raw_events(&mut im_cli);
    raw_send_and_dispatch(
        &mut im_cli,
        &wl_msg_u32s(7, 1, &[221, EVDEV_KEY_A, 0]),
        &mut display,
        &mut state,
    );
    state.handle_key_event(xkb_keycode(EVDEV_KEY_LEFTSHIFT), KeyState::Released, 230);
    let _ = drain_raw_events(&mut im_cli);
    let mut vk_shift_up = Vec::new();
    vk_shift_up.extend_from_slice(&wl_msg_u32s(7, 1, &[231, EVDEV_KEY_LEFTSHIFT, 0]));
    vk_shift_up.extend_from_slice(&wl_msg_u32s(7, 2, &[0, 0, 0, 0])); // modifiers(0)
    raw_send_and_dispatch(&mut im_cli, &vk_shift_up, &mut display, &mut state);
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert_eq!(
        app_client.last_mods.depressed, 0,
        "Client A must receive cleared Shift modifier after IME-forwarded Shift release; log={:?}",
        app_client.modifiers_log
    );

    // 5. `CapsLock` toggle ON and OFF must NOT double-toggle XKB state!
    app_client.keys.clear();
    app_client.modifiers_log.clear();
    state.handle_key_event(xkb_keycode(EVDEV_KEY_CAPSLOCK), KeyState::Pressed, 300);
    let _ = drain_raw_events(&mut im_cli);
    let mut vk_caps_down = Vec::new();
    vk_caps_down.extend_from_slice(&wl_msg_u32s(7, 1, &[301, EVDEV_KEY_CAPSLOCK, 1]));
    vk_caps_down.extend_from_slice(&wl_msg_u32s(7, 2, &[0, 0, 2, 0])); // locked=CapsLock (bit 1)
    raw_send_and_dispatch(&mut im_cli, &vk_caps_down, &mut display, &mut state);
    state.handle_key_event(xkb_keycode(EVDEV_KEY_CAPSLOCK), KeyState::Released, 310);
    let _ = drain_raw_events(&mut im_cli);
    raw_send_and_dispatch(
        &mut im_cli,
        &wl_msg_u32s(7, 1, &[311, EVDEV_KEY_CAPSLOCK, 0]),
        &mut display,
        &mut state,
    );
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        state.modifiers.caps_lock && state.keyboard_locks.caps_lock,
        "IME-forwarded CapsLock press must toggle CapsLock ON once (not double-toggle off); got {:?}",
        state.modifiers
    );
    assert_eq!(
        app_client.modifiers_log.last().map(|m| m.locked & 2),
        Some(2),
        "Client A must receive CapsLock locked modifier; log={:?}",
        app_client.modifiers_log
    );

    // Type `a` under CapsLock -> uppercase 'A'.
    state.handle_key_event(xkb_keycode(EVDEV_KEY_A), KeyState::Pressed, 320);
    let _ = drain_raw_events(&mut im_cli);
    raw_send_and_dispatch(
        &mut im_cli,
        &wl_msg_u32s(7, 1, &[321, EVDEV_KEY_A, 1]),
        &mut display,
        &mut state,
    );
    state.handle_key_event(xkb_keycode(EVDEV_KEY_A), KeyState::Released, 330);
    let _ = drain_raw_events(&mut im_cli);
    raw_send_and_dispatch(
        &mut im_cli,
        &wl_msg_u32s(7, 1, &[331, EVDEV_KEY_A, 0]),
        &mut display,
        &mut state,
    );
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        app_client.keys.iter().any(|k| k.key == EVDEV_KEY_A
            && k.pressed
            && k.keysym_raw == Some(xkb::keysyms::KEY_A)),
        "IME-forwarded EVDEV_KEY_A under CapsLock must decode as uppercase 'A'; got {:?}",
        app_client.keys
    );

    // Toggle CapsLock OFF cleanly.
    state.handle_key_event(xkb_keycode(EVDEV_KEY_CAPSLOCK), KeyState::Pressed, 340);
    let _ = drain_raw_events(&mut im_cli);
    let mut vk_caps_off = Vec::new();
    vk_caps_off.extend_from_slice(&wl_msg_u32s(7, 1, &[341, EVDEV_KEY_CAPSLOCK, 1]));
    vk_caps_off.extend_from_slice(&wl_msg_u32s(7, 2, &[0, 0, 0, 0]));
    raw_send_and_dispatch(&mut im_cli, &vk_caps_off, &mut display, &mut state);
    state.handle_key_event(xkb_keycode(EVDEV_KEY_CAPSLOCK), KeyState::Released, 350);
    let _ = drain_raw_events(&mut im_cli);
    raw_send_and_dispatch(
        &mut im_cli,
        &wl_msg_u32s(7, 1, &[351, EVDEV_KEY_CAPSLOCK, 0]),
        &mut display,
        &mut state,
    );
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_q,
        &mut app_client,
    );
    assert!(
        !state.modifiers.caps_lock && !state.keyboard_locks.caps_lock,
        "second IME-forwarded CapsLock press must toggle CapsLock OFF cleanly; got {:?}",
        state.modifiers
    );
    assert_eq!(
        app_client.modifiers_log.last().map(|m| m.locked),
        Some(0),
        "Client A must receive cleared CapsLock locked modifier; log={:?}",
        app_client.modifiers_log
    );

    // 6. Pressing `Super` while IME grab is active, having IME mirror `Super` on its virtual
    //    keyboard, releasing the IME grab before physical `Super` release (e.g. `Super+W` closing
    //    the window), and then releasing physical `Super` must NOT leave `Super` stuck!
    state.handle_key_event(xkb_keycode(EVDEV_KEY_LEFTMETA), KeyState::Pressed, 400);
    let _ = drain_raw_events(&mut im_cli);
    let mut vk_super_down = Vec::new();
    vk_super_down.extend_from_slice(&wl_msg_u32s(7, 1, &[401, EVDEV_KEY_LEFTMETA, 1]));
    vk_super_down.extend_from_slice(&wl_msg_u32s(7, 2, &[0x40, 0, 0, 0])); // Logo
    raw_send_and_dispatch(&mut im_cli, &vk_super_down, &mut display, &mut state);

    // Mock-IME releases `zwp_input_method_keyboard_grab_v2` (id=8, opcode=0 = release).
    raw_send_and_dispatch(
        &mut im_cli,
        &wl_msg_u32s(8, 0, &[]),
        &mut display,
        &mut state,
    );
    assert!(
        !has_ime_keyboard_grab(&state),
        "releasing zwp_input_method_keyboard_grab_v2 must unset InputMethodKeyboardGrab"
    );

    // Physical `Super` release clears Logo completely without stuck virtual modifier state.
    state.handle_key_event(xkb_keycode(EVDEV_KEY_LEFTMETA), KeyState::Released, 410);
    assert!(
        !state.modifiers.logo && state.modifiers.serialized.depressed == 0,
        "Super modifier must not stay stuck after IME grab release + physical Super release; got {:?}",
        state.modifiers
    );
}
