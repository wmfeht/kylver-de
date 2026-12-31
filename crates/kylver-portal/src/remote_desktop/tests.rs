// SPDX-License-Identifier: MIT

use std::sync::Arc;

use super::*;
use crate::portal_wayland::{VirtualInputCommand, VirtualPointerAxis, VirtualPointerAxisSource};

#[test]
fn translator_enforces_granted_device_mask_and_maps_stream_absolute_coords() {
    let mapper = KeysymMapper::default_us();
    let streams = vec![
        StreamRegion {
            node_id: 10,
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            mapping_id: "DP-1".to_owned(),
        },
        StreamRegion {
            node_id: 11,
            x: 1920,
            y: 0,
            width: 1280,
            height: 720,
            mapping_id: "HDMI-A-1".to_owned(),
        },
    ];
    let mut tr = RemoteInputTranslator::new(DEVICE_TYPE_POINTER, streams, (1920, 1080), mapper);
    assert_eq!(tr.desktop_extent(), (3200, 1080));

    // Keyboard and touch events must be dropped when only pointer is granted.
    assert!(
        tr.translate(NormalizedInputEvent::KeyboardKeycode {
            time_ms: 1,
            evdev_keycode: 30,
            pressed: true,
        })
        .is_empty()
    );
    assert!(
        tr.translate(NormalizedInputEvent::TouchDown {
            time_ms: 2,
            stream_id: 10,
            slot: 0,
            x: 10.0,
            y: 10.0,
        })
        .is_empty()
    );

    // Non-finite pointer deltas and coordinates must be dropped safely.
    assert!(
        tr.translate(NormalizedInputEvent::PointerMotion {
            time_ms: 3,
            dx: f64::NAN,
            dy: 5.0,
        })
        .is_empty()
    );

    let abs = tr.translate(NormalizedInputEvent::PointerMotionAbsolute {
        time_ms: 4,
        stream_id: 11,
        x: 100.0,
        y: 50.0,
    });
    assert_eq!(
        abs,
        vec![VirtualInputCommand::PointerMotionAbsolute {
            time_ms: 4,
            x: 2020,
            y: 50,
            x_extent: 3200,
            y_extent: 1080,
        }]
    );

    let axis = tr.translate(NormalizedInputEvent::PointerAxis {
        time_ms: 5,
        dx: 0.0,
        dy: 12.0,
        source: VirtualPointerAxisSource::Continuous,
        finish: true,
    });
    assert_eq!(
        axis,
        vec![
            VirtualInputCommand::PointerAxisSource {
                source: VirtualPointerAxisSource::Continuous,
            },
            VirtualInputCommand::PointerAxis {
                time_ms: 5,
                axis: VirtualPointerAxis::Vertical,
                value: 12.0,
            },
            VirtualInputCommand::PointerAxisStop {
                time_ms: 5,
                axis: VirtualPointerAxis::Horizontal,
            },
            VirtualInputCommand::PointerAxisStop {
                time_ms: 5,
                axis: VirtualPointerAxis::Vertical,
            },
        ]
    );
}

#[test]
fn translator_handles_keysyms_with_auto_shift_touch_and_release_all() {
    let mapper = KeysymMapper::default_us();
    let mut tr =
        RemoteInputTranslator::new(AVAILABLE_DEVICE_TYPES, Vec::new(), (1280, 720), mapper);

    // Uppercase 'A' (0x0041) synthesizes LeftShift + KEY_A (evdev 30).
    let down = tr.translate(NormalizedInputEvent::KeyboardKeysym {
        time_ms: 10,
        keysym: 0x0041,
        pressed: true,
    });
    assert_eq!(
        down,
        vec![
            VirtualInputCommand::KeyboardKey {
                time_ms: 10,
                evdev_keycode: 42,
                pressed: true,
            },
            VirtualInputCommand::KeyboardKey {
                time_ms: 10,
                evdev_keycode: 30,
                pressed: true,
            },
        ]
    );

    let up = tr.translate(NormalizedInputEvent::KeyboardKeysym {
        time_ms: 11,
        keysym: 0x0041,
        pressed: false,
    });
    assert_eq!(
        up,
        vec![
            VirtualInputCommand::KeyboardKey {
                time_ms: 11,
                evdev_keycode: 30,
                pressed: false,
            },
            VirtualInputCommand::KeyboardKey {
                time_ms: 11,
                evdev_keycode: 42,
                pressed: false,
            },
        ]
    );

    // Primary touch maps to abs motion + BTN_LEFT; secondary simultaneous touch is ignored.
    let td0 = tr.translate(NormalizedInputEvent::TouchDown {
        time_ms: 20,
        stream_id: 0,
        slot: 7,
        x: 100.0,
        y: 200.0,
    });
    assert_eq!(td0.len(), 2);
    assert!(
        tr.translate(NormalizedInputEvent::TouchDown {
            time_ms: 21,
            stream_id: 0,
            slot: 8,
            x: 300.0,
            y: 400.0,
        })
        .is_empty()
    );

    let _ = tr.translate(NormalizedInputEvent::KeyboardKeycode {
        time_ms: 22,
        evdev_keycode: 31,
        pressed: true,
    });
    let released = tr.release_all(30);
    assert!(released.contains(&VirtualInputCommand::PointerButton {
        time_ms: 30,
        button: 0x110,
        pressed: false,
    }));
    assert!(released.contains(&VirtualInputCommand::PointerFrame));
    assert!(released.contains(&VirtualInputCommand::KeyboardKey {
        time_ms: 30,
        evdev_keycode: 31,
        pressed: false,
    }));
}

#[test]
fn select_devices_option_validation_rejects_invalid_masks_and_persist_modes() {
    let mut bad = HashMap::new();
    bad.insert("types".to_owned(), OwnedValue::from(16_u32));
    assert!(parse_select_devices_options(&bad).is_err());

    let mut zero = HashMap::new();
    zero.insert("types".to_owned(), OwnedValue::from(0_u32));
    assert!(parse_select_devices_options(&zero).is_err());

    let mut bad_persist = HashMap::new();
    bad_persist.insert("persist_mode".to_owned(), OwnedValue::from(9_u32));
    assert!(parse_select_devices_options(&bad_persist).is_err());

    let defaults = parse_select_devices_options(&HashMap::new()).expect("defaults");
    assert_eq!(defaults.types, AVAILABLE_DEVICE_TYPES);
    assert_eq!(defaults.persist_mode, PersistMode::DoNotPersist);
    assert!(defaults.restore_token.is_none());

    let _ = Arc::new(KeysymMapper::default_us());
}
