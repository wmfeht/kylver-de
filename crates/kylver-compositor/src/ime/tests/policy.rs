// SPDX-License-Identifier: MIT

//! Popup placement and keyboard routing policy without a Wayland connection.
use crate::ime::{
    IME_POPUP_CARET_GAP_PX, ImeState, compute_ime_popup_position, should_bypass_ime_grab,
};
use kylver_core::Rect;
use kylver_ssd::SsdInsets;
use smithay::{
    input::keyboard::{Keysym, ModifiersState, xkb},
    utils::{Point, Rectangle, Size},
};

#[test]
fn popup_position_anchors_below_caret_in_normal_case() {
    let parent = Rectangle::new((100, 50).into(), (800, 600).into());
    let cursor = Rectangle::new((20, 40).into(), (2, 18).into());
    let popup = Size::from((240, 160));
    let output = Size::from((1920, 1080));

    let pos = compute_ime_popup_position(parent, cursor, popup, output);
    assert_eq!(
        pos,
        Point::from((120, 50 + 40 + 18 + IME_POPUP_CARET_GAP_PX))
    );
}

#[test]
fn popup_position_flips_above_caret_near_bottom_edge() {
    let parent = Rectangle::new((100, 880).into(), (800, 200).into());
    let cursor = Rectangle::new((30, 100).into(), (2, 20).into());
    let popup = Size::from((240, 160));
    let output = Size::from((1920, 1080));

    // Caret Y = 980, below_y = 1004, 1004 + 160 = 1164 > 1080 -> flip above to 980 - 160 - 4 = 816.
    let pos = compute_ime_popup_position(parent, cursor, popup, output);
    assert_eq!(pos, Point::from((130, 816)));
}

#[test]
fn popup_position_clamps_right_and_left_edges() {
    let output = Size::from((1920, 1080));
    let popup = Size::from((260, 140));

    // Right edge overflow: caret_x = 1800 -> clamped to 1920 - 260 = 1660.
    let right_parent = Rectangle::new((1700, 100).into(), (220, 400).into());
    let right_cursor = Rectangle::new((100, 20).into(), (2, 18).into());
    let right_pos = compute_ime_popup_position(right_parent, right_cursor, popup, output);
    assert_eq!(right_pos, Point::from((1660, 142)));

    // Left edge negative overflow: caret_x = -40 -> clamped to 0.
    let left_parent = Rectangle::new((-50, 100).into(), (300, 400).into());
    let left_cursor = Rectangle::new((10, 20).into(), (2, 18).into());
    let left_pos = compute_ime_popup_position(left_parent, left_cursor, popup, output);
    assert_eq!(left_pos, Point::from((0, 142)));
}

#[test]
fn popup_position_clamps_cleanly_on_narrow_output() {
    let parent = Rectangle::new((50, 50).into(), (200, 100).into());
    let cursor = Rectangle::new((40, 40).into(), (2, 16).into());
    let pos = compute_ime_popup_position(parent, cursor, (400, 300).into(), (320, 200).into());
    assert_eq!(pos, Point::from((0, 0)));
}

#[test]
fn popup_position_accounts_for_ssd_inset_offset() {
    let outer = Rect::new(100.0, 50.0, 800.0, 600.0);
    let insets = SsdInsets {
        top: 32.0,
        left: 2.0,
        right: 2.0,
        bottom: 2.0,
    };
    let content = insets.content_rect(outer);
    let parent_rect = Rectangle::new(
        (content.x.round() as i32, content.y.round() as i32).into(),
        (content.width.round() as i32, content.height.round() as i32).into(),
    );
    let cursor = Rectangle::new((20, 10).into(), (2, 18).into());
    let popup = Size::from((220, 120));
    let output = Size::from((1920, 1080));

    // Expected X = 100 + 2 + 20 = 122; Expected Y = 50 + 32 + 10 + 18 + 4 = 114.
    let pos = compute_ime_popup_position(parent_rect, cursor, popup, output);
    assert_eq!(pos, Point::from((122, 114)));
}

// -----------------------------------------------------------------------
// Pure unit tests: `should_bypass_ime_grab`
// -----------------------------------------------------------------------

#[test]
fn ime_grab_bypass_enforces_lock_vt_overview_dnd_super_and_alt_tab() {
    let plain = ModifiersState::default();
    // Session locked ALWAYS bypasses IME grab (even plain password characters).
    assert!(should_bypass_ime_grab(
        &plain,
        Keysym::from(xkb::keysyms::KEY_a),
        false,
        false,
        true,
    ));

    assert_reserved_chords(&plain);
    // Overview mode ALWAYS bypasses.
    assert!(should_bypass_ime_grab(
        &plain,
        Keysym::from(xkb::keysyms::KEY_a),
        true,
        false,
        false,
    ));

    // Active DnD + Escape bypasses; plain Escape without DnD goes to IME (cancel candidate).
    assert!(should_bypass_ime_grab(
        &plain,
        Keysym::from(xkb::keysyms::KEY_Escape),
        false,
        true,
        false,
    ));
    assert!(!should_bypass_ime_grab(
        &plain,
        Keysym::from(xkb::keysyms::KEY_Escape),
        false,
        false,
        false,
    ));

    let ctrl_mod = ModifiersState {
        ctrl: true,
        ..ModifiersState::default()
    };
    // Normal CJK typing & IME toggle (`Ctrl+Space`) MUST NOT bypass IME grab.
    for sym in [
        xkb::keysyms::KEY_a,
        xkb::keysyms::KEY_n,
        xkb::keysyms::KEY_Return,
        xkb::keysyms::KEY_space,
        xkb::keysyms::KEY_BackSpace,
    ] {
        assert!(
            !should_bypass_ime_grab(&plain, Keysym::from(sym), false, false, false),
            "normal typing keysym 0x{sym:x} must flow to IME grab"
        );
    }
    assert!(
        !should_bypass_ime_grab(
            &ctrl_mod,
            Keysym::from(xkb::keysyms::KEY_space),
            false,
            false,
            false,
        ),
        "Ctrl+Space IME toggle must flow to IME grab"
    );
}

fn assert_reserved_chords(plain: &ModifiersState) {
    let ctrl_alt = ModifiersState {
        ctrl: true,
        alt: true,
        ..ModifiersState::default()
    };
    let super_mod = ModifiersState {
        logo: true,
        ..ModifiersState::default()
    };
    let alt_mod = ModifiersState {
        alt: true,
        ..ModifiersState::default()
    };
    for key in [
        xkb::keysyms::KEY_XF86Switch_VT_2,
        xkb::keysyms::KEY_F1,
        xkb::keysyms::KEY_F12,
    ] {
        assert!(should_bypass_ime_grab(
            &ctrl_alt,
            Keysym::from(key),
            false,
            false,
            false
        ));
    }
    // `Super+Space` and any `Super` chord ALWAYS bypasses.
    assert!(should_bypass_ime_grab(
        &super_mod,
        Keysym::from(xkb::keysyms::KEY_space),
        false,
        false,
        false,
    ));

    // Hardware Print, lock, and power/sleep/suspend/hibernate keys ALWAYS bypass.
    for raw_key in [
        xkb::keysyms::KEY_Print,
        xkb::keysyms::KEY_XF86ScreenSaver,
        xkb::keysyms::KEY_XF86PowerOff,
        xkb::keysyms::KEY_XF86Sleep,
        xkb::keysyms::KEY_XF86Suspend,
        xkb::keysyms::KEY_XF86Hibernate,
    ] {
        assert!(
            should_bypass_ime_grab(plain, Keysym::from(raw_key), false, false, false),
            "hardware key {raw_key:#x} must bypass IME keyboard grab"
        );
    }

    // Native Alt chords belong to the client or its input method.
    assert!(!should_bypass_ime_grab(
        &alt_mod,
        Keysym::from(xkb::keysyms::KEY_Tab),
        false,
        false,
        false,
    ));
    assert!(!should_bypass_ime_grab(
        &alt_mod,
        Keysym::from(xkb::keysyms::KEY_ISO_Left_Tab),
        false,
        false,
        false,
    ));
}

#[test]
fn virtual_keyboard_dispatch_guard_is_raii_and_panic_safe() {
    let ime = ImeState::new();
    assert_eq!(ime.virtual_keyboard_dispatch_depth(), 0);
    assert!(!ime.is_virtual_keyboard_dispatching());

    {
        let _outer = ime.enter_virtual_keyboard_dispatch();
        assert_eq!(ime.virtual_keyboard_dispatch_depth(), 1);
        assert!(ime.is_virtual_keyboard_dispatching());

        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _inner = ime.enter_virtual_keyboard_dispatch();
            assert_eq!(ime.virtual_keyboard_dispatch_depth(), 2);
            panic!("simulated unwind during virtual keyboard dispatch");
        }));
        assert!(panicked.is_err());
        assert_eq!(
            ime.virtual_keyboard_dispatch_depth(),
            1,
            "inner RAII guard must decrement depth on panic unwind"
        );
    }

    assert_eq!(ime.virtual_keyboard_dispatch_depth(), 0);
    assert!(!ime.is_virtual_keyboard_dispatching());
}
