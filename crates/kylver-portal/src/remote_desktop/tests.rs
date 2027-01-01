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

#[test]
fn translator_preserves_explicit_left_shift_across_uppercase_keysym() {
    let mapper = KeysymMapper::default_us();
    let mut tr = RemoteInputTranslator::new(DEVICE_TYPE_KEYBOARD, Vec::new(), (1280, 720), mapper);

    let shift_down = tr.translate(NormalizedInputEvent::KeyboardKeycode {
        time_ms: 1,
        evdev_keycode: 42,
        pressed: true,
    });
    assert_eq!(
        shift_down,
        vec![VirtualInputCommand::KeyboardKey {
            time_ms: 1,
            evdev_keycode: 42,
            pressed: true,
        }]
    );

    let sym_down = tr.translate(NormalizedInputEvent::KeyboardKeysym {
        time_ms: 2,
        keysym: 0x0041,
        pressed: true,
    });
    assert_eq!(
        sym_down,
        vec![VirtualInputCommand::KeyboardKey {
            time_ms: 2,
            evdev_keycode: 30,
            pressed: true,
        }]
    );

    let sym_up = tr.translate(NormalizedInputEvent::KeyboardKeysym {
        time_ms: 3,
        keysym: 0x0041,
        pressed: false,
    });
    assert_eq!(
        sym_up,
        vec![VirtualInputCommand::KeyboardKey {
            time_ms: 3,
            evdev_keycode: 30,
            pressed: false,
        }]
    );

    let shift_up = tr.translate(NormalizedInputEvent::KeyboardKeycode {
        time_ms: 4,
        evdev_keycode: 42,
        pressed: false,
    });
    assert_eq!(
        shift_up,
        vec![VirtualInputCommand::KeyboardKey {
            time_ms: 4,
            evdev_keycode: 42,
            pressed: false,
        }]
    );

    // Reverse handoff: auto-shift upgraded to explicit shift, then explicit released first.
    let auto_down = tr.translate(NormalizedInputEvent::KeyboardKeysym {
        time_ms: 10,
        keysym: 0x0041,
        pressed: true,
    });
    assert_eq!(auto_down.len(), 2);
    assert!(
        tr.translate(NormalizedInputEvent::KeyboardKeycode {
            time_ms: 11,
            evdev_keycode: 42,
            pressed: true,
        })
        .is_empty()
    );
    assert!(
        tr.translate(NormalizedInputEvent::KeyboardKeycode {
            time_ms: 12,
            evdev_keycode: 42,
            pressed: false,
        })
        .is_empty()
    );
    let final_up = tr.translate(NormalizedInputEvent::KeyboardKeysym {
        time_ms: 13,
        keysym: 0x0041,
        pressed: false,
    });
    assert_eq!(
        final_up,
        vec![
            VirtualInputCommand::KeyboardKey {
                time_ms: 13,
                evdev_keycode: 30,
                pressed: false,
            },
            VirtualInputCommand::KeyboardKey {
                time_ms: 13,
                evdev_keycode: 42,
                pressed: false,
            },
        ]
    );
}

#[test]
fn start_rollback_preserves_unselected_devices_for_screencast_only_session() {
    use crate::screencast::{ScreenCastBackend, SelectSourcesParams};

    struct UnusedMedia;
    impl crate::screencast::ScreenCastMediaBackend for UnusedMedia {
        fn catalog(
            &self,
        ) -> Result<crate::wayland_capture::CaptureCatalog, crate::screencast::ScreenCastError>
        {
            Ok(crate::wayland_capture::CaptureCatalog::new())
        }

        fn populate_thumbnails<'a>(
            &'a self,
            _offered: &'a mut [crate::picker_client::OfferedCandidate],
            _thumb_dir: &'a crate::picker_client::ThumbnailDirGuard,
            _cancel_token: &'a RequestCancelToken,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
            Box::pin(async {})
        }

        fn start_stream<'a>(
            &'a self,
            _session_label: String,
            _stream_index: usize,
            _source: crate::screencast::ResolvedCaptureSource,
            _cursor_mode: crate::wayland_capture::CursorMode,
            _cancel_token: RequestCancelToken,
            _on_target_closed: Arc<dyn Fn() + Send + Sync>,
        ) -> crate::screencast::MediaFuture<'a, StartedMediaStream> {
            Box::pin(async { Err(crate::screencast::ScreenCastError::Cancelled) })
        }
    }

    struct UnusedPicker;
    impl PortalPickerTransport for UnusedPicker {
        fn pick_sources<'a>(
            &'a self,
            _request_id: &'a str,
            _app_id: &'a str,
            _options_json: &'a str,
            _candidates_json: &'a str,
        ) -> crate::picker_client::PickerFuture<'a, (bool, String, bool)> {
            Box::pin(async { Ok((false, "[]".to_owned(), false)) })
        }

        fn cancel_pick<'a>(
            &'a self,
            _request_id: &'a str,
        ) -> crate::picker_client::PickerFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }

    let requests = RequestRegistry::new();
    let sessions_reg = SessionRegistry::new();
    let sc = ScreenCastBackend::with_components(
        requests.clone(),
        sessions_reg.clone(),
        RestoreTokenStore::in_memory(),
        Arc::new(UnusedMedia),
        Arc::new(UnusedPicker),
    );
    let wayland = Arc::new(
        PortalWaylandClient::connect_socket(std::path::PathBuf::from(
            "/nonexistent/kylver-rd-unit.sock",
        ))
        .expect("lazy client"),
    );
    let rd = RemoteDesktopBackend::from_screencast(&sc, requests, sessions_reg, wayland);
    let sess_path =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/unit/s1").expect("path");
    let req_path =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/unit/r1").expect("req");
    {
        let mut guard = rd
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(
            sess_path.to_string(),
            RemoteDesktopSessionRecord {
                owner_app_id: "com.example.Test".to_owned(),
                owner_bus_name: None,
                state: SessionState::Configuring {
                    devices: None,
                    screencast: Some(SelectSourcesParams {
                        types: 1,
                        multiple: false,
                        cursor_mode: crate::wayland_capture::CursorMode::Embedded,
                        restore_token: None,
                        persist_mode: PersistMode::DoNotPersist,
                    }),
                },
            },
        );
    }

    let cancel = RequestCancelToken::new();
    let start_req = StartRequest {
        backend: &rd,
        request_handle: &req_path,
        session_key: sess_path.as_str(),
        app_id: "com.example.Test",
        cancel_token: &cancel,
    };
    let params = start_req.begin(None).expect("begin");
    start_req.rollback(params);

    let mut dev_opts = HashMap::new();
    dev_opts.insert("types".to_owned(), OwnedValue::from(DEVICE_TYPE_POINTER));
    let (code, _) = rd.select_devices(None, &req_path, &sess_path, "com.example.Test", &dev_opts);
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);
}

#[test]
fn translator_separates_touch_and_pointer_left_tracks_shift_and_rejects_unknown_stream() {
    let mapper = KeysymMapper::default_us();
    let streams = vec![StreamRegion {
        node_id: 42,
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        mapping_id: "DP-1".to_owned(),
    }];
    let mut tr = RemoteInputTranslator::new(AVAILABLE_DEVICE_TYPES, streams, (1920, 1080), mapper);

    // Unknown nonzero stream_id must be rejected instead of falling back to global coordinates.
    assert!(
        tr.translate(NormalizedInputEvent::PointerMotionAbsolute {
            time_ms: 1,
            stream_id: 99,
            x: 10.0,
            y: 20.0,
        })
        .is_empty()
    );

    // Touch and pointer left buttons are tracked separately.
    let ptr_down = tr.translate(NormalizedInputEvent::PointerButton {
        time_ms: 2,
        button: 0x110,
        pressed: true,
    });
    assert_eq!(ptr_down.len(), 1);
    let touch_down = tr.translate(NormalizedInputEvent::TouchDown {
        time_ms: 3,
        stream_id: 42,
        slot: 1,
        x: 100.0,
        y: 100.0,
    });
    assert!(
        !touch_down
            .iter()
            .any(|c| matches!(c, VirtualInputCommand::PointerButton { .. }))
    );
    let ptr_up = tr.translate(NormalizedInputEvent::PointerButton {
        time_ms: 4,
        button: 0x110,
        pressed: false,
    });
    assert!(ptr_up.is_empty(), "touch still holds left button");
    let touch_up = tr.translate(NormalizedInputEvent::TouchUp {
        time_ms: 5,
        slot: 1,
    });
    assert_eq!(
        touch_up,
        vec![VirtualInputCommand::PointerButton {
            time_ms: 5,
            button: 0x110,
            pressed: false,
        }]
    );

    // Auto-shifted keysym released via raw keycode must release synthesized left shift.
    let sym_down = tr.translate(NormalizedInputEvent::KeyboardKeysym {
        time_ms: 6,
        keysym: 0x0041,
        pressed: true,
    });
    assert_eq!(
        sym_down,
        vec![
            VirtualInputCommand::KeyboardKey {
                time_ms: 6,
                evdev_keycode: 42,
                pressed: true,
            },
            VirtualInputCommand::KeyboardKey {
                time_ms: 6,
                evdev_keycode: 30,
                pressed: true,
            },
        ]
    );
    let raw_up = tr.translate(NormalizedInputEvent::KeyboardKeycode {
        time_ms: 7,
        evdev_keycode: 30,
        pressed: false,
    });
    assert_eq!(
        raw_up,
        vec![
            VirtualInputCommand::KeyboardKey {
                time_ms: 7,
                evdev_keycode: 30,
                pressed: false,
            },
            VirtualInputCommand::KeyboardKey {
                time_ms: 7,
                evdev_keycode: 42,
                pressed: false,
            },
        ]
    );
}
