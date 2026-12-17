// SPDX-License-Identifier: MIT

//! Issue #67: nested xdg_popup grabs coexist with the IME keyboard grab.
use crate::harness::*;
use kylver_compositor::ime::has_ime_keyboard_grab;
use rustix::fs::{MemfdFlags, memfd_create};
use smithay::{
    backend::input::{ButtonState, KeyState},
    desktop::PopupManager,
    utils::Point,
};
use std::{
    fs::File,
    io::Write,
    os::{fd::AsFd, unix::net::UnixStream},
};
use wayland_client::protocol::{
    wl_buffer::WlBuffer, wl_shm::Format as ShmFormat, wl_shm_pool::WlShmPool, wl_surface::WlSurface,
};
use wayland_protocols::xdg::shell::client::{
    xdg_popup::XdgPopup,
    xdg_positioner::{self, XdgPositioner},
    xdg_surface::XdgSurface,
};

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;

pub(super) fn check_nested_popups(mut server: Server) {
    // 1. Connect Mock-IME.
    let (mut im_cli, im_obj_id) = server.connect_mock_ime_raw();

    // 2. Connect Client A, map an 800x500 window at (40, 30), bind text-input, focus it.
    let mut editor = TextApp::connect(&mut server, true);
    install_grab(&mut server, &mut editor, &mut im_cli, im_obj_id);
    let serial = right_click(&mut server, &mut editor.app);
    let popup = open_popup(&mut server, &mut editor, serial);
    let _buffer = attach_buffer(&mut server, &mut editor, &popup);
    let serial = click_inside(&mut server, &mut editor.app);
    let _child = open_child(&mut server, &mut editor, &popup, serial);
    click_outside(&mut server, &mut editor.app);
    verify_keyboard_grab(&mut server, &mut editor.app, &mut im_cli);
}

fn install_grab(
    server: &mut Server,
    editor: &mut TextApp,
    im_cli: &mut UnixStream,
    im_obj_id: u32,
) {
    let app = &mut editor.app;
    let text_input = &editor.input;
    // 3. Enable text-input and have Mock-IME install `InputMethodKeyboardGrab` (id=6).
    text_input.enable();
    text_input.commit();
    app.pump(server);
    let _ = drain_raw_events(im_cli);
    server.send(
        im_cli,
        &wl_msg_u32s(im_obj_id, 5, &[6]), // grab_keyboard(6)
    );
    let _ = drain_raw_events(im_cli);
    assert!(
        has_ime_keyboard_grab(&server.state),
        "IME keyboard grab must be active before opening grabbing xdg_popup"
    );
}

fn right_click(server: &mut Server, app: &mut App) -> u32 {
    // 4. Right-click inside Client A's window to obtain a real pointer button serial.
    app.events.pointer_buttons.clear();
    server
        .state
        .apply_pointer_motion(Point::from((160.0, 160.0)), 100);
    server
        .state
        .apply_pointer_button(BTN_RIGHT, ButtonState::Pressed, 101);
    server
        .state
        .apply_pointer_button(BTN_RIGHT, ButtonState::Released, 102);
    app.pump(server);
    app.events
        .pointer_buttons
        .iter()
        .find_map(|&(serial, button, pressed)| (button == BTN_RIGHT && pressed).then_some(serial))
        .expect("Client A must receive right-click button serial")
}

struct Popup {
    _popup: XdgPopup,
    _positioner: XdgPositioner,
    xdg: XdgSurface,
    surface: WlSurface,
}

fn open_popup(server: &mut Server, editor: &mut TextApp, grab_serial: u32) -> Popup {
    let app = &mut editor.app;
    let app_qh = app.queue.handle();
    // 5. Client A creates a grabbing xdg_popup (160x120 anchored at (80, 80)) while IME grab is active.
    let comp = app.events.compositor.clone().expect("wl_compositor");
    let wm = app.events.wm_base.clone().expect("xdg_wm_base");

    let popup_wl = comp.create_surface(&app_qh, ());
    let popup_xdg = wm.get_xdg_surface(&popup_wl, &app_qh, ());
    let pos = wm.create_positioner(&app_qh, ());
    pos.set_size(160, 120);
    pos.set_anchor_rect(80, 80, 10, 10);
    pos.set_anchor(xdg_positioner::Anchor::BottomRight);
    pos.set_gravity(xdg_positioner::Gravity::BottomRight);
    let popup = popup_xdg.get_popup(Some(&editor.window.xdg_surface), &pos, &app_qh, 1);
    popup.grab(&editor.seat, grab_serial);
    popup_wl.commit();
    app.pump(server);

    assert!(
        app.events.popup_done_tags.is_empty(),
        "grabbing xdg_popup must NOT be immediately dismissed while IME keyboard grab is active; got popup_done={:?}",
        app.events.popup_done_tags
    );
    assert!(
        has_ime_keyboard_grab(&server.state),
        "IME keyboard grab must remain intact after xdg_popup::grab"
    );
    assert!(
        server.state.pointer.is_grabbed(),
        "PopupPointerGrab must be installed for the grabbing xdg_popup"
    );

    Popup {
        _popup: popup,
        _positioner: pos,
        xdg: popup_xdg,
        surface: popup_wl,
    }
}

fn attach_buffer(
    server: &mut Server,
    editor: &mut TextApp,
    popup: &Popup,
) -> (WlBuffer, WlShmPool, File) {
    let app = &mut editor.app;
    let app_qh = app.queue.handle();
    let shm = app.events.shm.clone().expect("wl_shm");

    // Attach a buffer and commit the popup so pointer hit-testing works on it.
    let cfg_serial = app
        .events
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
    popup.xdg.ack_configure(cfg_serial);
    popup.surface.attach(Some(&pop_buf), 0, 0);
    popup.surface.commit();
    app.pump(server);

    assert_eq!(
        PopupManager::popups_for_surface(&editor.surface).count(),
        1,
        "popup must remain tracked under parent toplevel"
    );

    (pop_buf, pop_pool, pop_memfd)
}

fn click_inside(server: &mut Server, app: &mut App) -> u32 {
    // 6. Click INSIDE the popup: client receives button event, popup stays alive, IME grab intact.
    app.events.pointer_buttons.clear();
    server
        .state
        .apply_pointer_motion(Point::from((180.0, 180.0)), 200);
    server
        .state
        .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 201);
    server
        .state
        .apply_pointer_button(BTN_LEFT, ButtonState::Released, 202);
    app.pump(server);
    let inner_click_serial = app
        .events
        .pointer_buttons
        .iter()
        .find_map(|&(serial, button, pressed)| (button == BTN_LEFT && pressed).then_some(serial))
        .expect("Client A must receive pointer button click inside grabbing popup");
    assert!(
        app.events.popup_done_tags.is_empty(),
        "clicking inside the popup must NOT dismiss it"
    );
    assert!(
        has_ime_keyboard_grab(&server.state),
        "IME keyboard grab must remain intact while interacting with popup"
    );

    inner_click_serial
}

fn open_child(
    server: &mut Server,
    editor: &mut TextApp,
    parent: &Popup,
    inner_click_serial: u32,
) -> Popup {
    let app = &mut editor.app;
    let app_qh = app.queue.handle();
    let comp = app.events.compositor.clone().expect("wl_compositor");
    let wm = app.events.wm_base.clone().expect("xdg_wm_base");

    // 7. Nested grabbing popup (child of popup 1) must also succeed while IME grab is active.
    let child_wl = comp.create_surface(&app_qh, ());
    let child_xdg = wm.get_xdg_surface(&child_wl, &app_qh, ());
    let child_pos = wm.create_positioner(&app_qh, ());
    child_pos.set_size(120, 80);
    child_pos.set_anchor_rect(100, 20, 10, 10);
    child_pos.set_anchor(xdg_positioner::Anchor::BottomRight);
    child_pos.set_gravity(xdg_positioner::Gravity::BottomRight);
    let child_popup = child_xdg.get_popup(Some(&parent.xdg), &child_pos, &app_qh, 2);
    child_popup.grab(&editor.seat, inner_click_serial);
    child_wl.commit();
    app.pump(server);
    assert!(
        app.events.popup_done_tags.is_empty(),
        "nested grabbing popup must NOT be dismissed while IME keyboard grab is active; got {:?}",
        app.events.popup_done_tags
    );
    assert!(
        has_ime_keyboard_grab(&server.state),
        "IME keyboard grab must remain intact across nested popup grab"
    );

    Popup {
        _popup: child_popup,
        _positioner: child_pos,
        xdg: child_xdg,
        surface: child_wl,
    }
}

fn click_outside(server: &mut Server, app: &mut App) {
    // 8. Click OUTSIDE Client A's window/popups -> popups are dismissed AND IME grab stays intact!
    server
        .state
        .apply_pointer_motion(Point::from((1100.0, 620.0)), 300);
    server
        .state
        .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 301);
    server
        .state
        .apply_pointer_button(BTN_LEFT, ButtonState::Released, 302);
    app.pump(server);
    assert!(
        app.events.popup_done_tags.contains(&1) && app.events.popup_done_tags.contains(&2),
        "clicking outside must dismiss both grabbing popups via popup_done; got {:?}",
        app.events.popup_done_tags
    );
    assert!(
        !server.state.pointer.is_grabbed(),
        "PopupPointerGrab must be unset after outside click dismissal"
    );
    assert!(
        has_ime_keyboard_grab(&server.state),
        "IME keyboard grab MUST remain intact after grabbing popups are dismissed"
    );
}

fn verify_keyboard_grab(server: &mut Server, app: &mut App, im_cli: &mut UnixStream) {
    // 9. Confirm hardware keys still flow into Mock-IME's keyboard grab after popup dismissal.
    let _ = drain_raw_events(im_cli);
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_N), KeyState::Pressed, 400);
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_N), KeyState::Released, 410);
    app.pump(server);
    let post_dismiss_im_events = drain_raw_events(im_cli);
    assert!(
        grabbed_key(&post_dismiss_im_events, 6, EVDEV_KEY_N, KeyState::Pressed),
        "hardware key 'n' must still reach Mock-IME keyboard grab after popup dismissal; got {post_dismiss_im_events:?}"
    );
}
