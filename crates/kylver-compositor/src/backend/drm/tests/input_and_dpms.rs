// SPDX-License-Identifier: MIT

use super::*;

mod wake_mocks {
    use std::path::PathBuf;

    use smithay::backend::input::{
        ButtonState, Device, DeviceCapability, Event, InputBackend, KeyState, KeyboardKeyEvent,
        Keycode, PointerButtonEvent, Switch, SwitchState, SwitchToggleEvent, UnusedEvent,
    };

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub(super) struct TestDev;
    impl Device for TestDev {
        fn id(&self) -> String {
            "test-dev".to_owned()
        }
        fn name(&self) -> String {
            "test-dev".to_owned()
        }
        fn has_capability(&self, _: DeviceCapability) -> bool {
            true
        }
        fn usb_id(&self) -> Option<(u32, u32)> {
            None
        }
        fn syspath(&self) -> Option<PathBuf> {
            None
        }
    }

    pub(super) struct TestBackend;
    pub(super) struct TestKeyEv {
        pub(super) raw: u32,
        pub(super) state: KeyState,
    }
    impl Event<TestBackend> for TestKeyEv {
        fn time(&self) -> u64 {
            0
        }
        fn device(&self) -> TestDev {
            TestDev
        }
    }
    impl KeyboardKeyEvent<TestBackend> for TestKeyEv {
        fn key_code(&self) -> Keycode {
            Keycode::from(self.raw)
        }
        fn state(&self) -> KeyState {
            self.state
        }
        fn count(&self) -> u32 {
            1
        }
    }

    pub(super) struct TestBtnEv {
        pub(super) button: u32,
        pub(super) state: ButtonState,
    }
    impl Event<TestBackend> for TestBtnEv {
        fn time(&self) -> u64 {
            0
        }
        fn device(&self) -> TestDev {
            TestDev
        }
    }
    impl PointerButtonEvent<TestBackend> for TestBtnEv {
        fn button_code(&self) -> u32 {
            self.button
        }
        fn state(&self) -> ButtonState {
            self.state
        }
    }

    pub(super) struct TestSwitchEv {
        pub(super) switch: Option<Switch>,
        pub(super) state: SwitchState,
    }
    impl Event<TestBackend> for TestSwitchEv {
        fn time(&self) -> u64 {
            0
        }
        fn device(&self) -> TestDev {
            TestDev
        }
    }
    impl SwitchToggleEvent<TestBackend> for TestSwitchEv {
        fn switch(&self) -> Option<Switch> {
            self.switch
        }
        fn state(&self) -> SwitchState {
            self.state
        }
    }

    impl InputBackend for TestBackend {
        type Device = TestDev;
        type KeyboardKeyEvent = TestKeyEv;
        type PointerAxisEvent = UnusedEvent;
        type PointerButtonEvent = TestBtnEv;
        type PointerMotionEvent = UnusedEvent;
        type PointerMotionAbsoluteEvent = UnusedEvent;
        type GestureSwipeBeginEvent = UnusedEvent;
        type GestureSwipeUpdateEvent = UnusedEvent;
        type GestureSwipeEndEvent = UnusedEvent;
        type GesturePinchBeginEvent = UnusedEvent;
        type GesturePinchUpdateEvent = UnusedEvent;
        type GesturePinchEndEvent = UnusedEvent;
        type GestureHoldBeginEvent = UnusedEvent;
        type GestureHoldEndEvent = UnusedEvent;
        type TouchDownEvent = UnusedEvent;
        type TouchUpEvent = UnusedEvent;
        type TouchMotionEvent = UnusedEvent;
        type TouchCancelEvent = UnusedEvent;
        type TouchFrameEvent = UnusedEvent;
        type TabletToolAxisEvent = UnusedEvent;
        type TabletToolProximityEvent = UnusedEvent;
        type TabletToolTipEvent = UnusedEvent;
        type TabletToolButtonEvent = UnusedEvent;
        type SwitchToggleEvent = TestSwitchEv;
        type SpecialEvent = UnusedEvent;
    }
}

#[test]
fn drm_input_wake_classification_covers_lid_and_keyboard_events() {
    use smithay::backend::input::{InputEvent, KeyState, Switch, SwitchState};
    use wake_mocks::{TestBackend, TestKeyEv, TestSwitchEv};

    use crate::dpms::{InputWakeKind, should_wake_on_input};

    let lid_close = InputEvent::<TestBackend>::SwitchToggle {
        event: TestSwitchEv {
            switch: Some(Switch::Lid),
            state: SwitchState::On,
        },
    };
    assert_eq!(
        classify_drm_input_wake(&lid_close, false),
        (InputWakeKind::LidClose, None)
    );
    assert!(!should_wake_on_input(InputWakeKind::LidClose));

    let lid_open = InputEvent::<TestBackend>::SwitchToggle {
        event: TestSwitchEv {
            switch: Some(Switch::Lid),
            state: SwitchState::Off,
        },
    };
    assert_eq!(
        classify_drm_input_wake(&lid_open, false).0,
        InputWakeKind::LidOpen
    );
    assert!(should_wake_on_input(InputWakeKind::LidOpen));

    let key_a_press = InputEvent::<TestBackend>::Keyboard {
        event: TestKeyEv {
            raw: 38,
            state: KeyState::Pressed,
        },
    };
    assert_eq!(
        classify_drm_input_wake(&key_a_press, false),
        (InputWakeKind::Keyboard, Some((38, KeyState::Pressed, true)))
    );
    assert_eq!(
        classify_drm_input_wake(&key_a_press, true),
        (
            InputWakeKind::Keyboard,
            Some((38, KeyState::Pressed, false))
        )
    );

    let key_a_release = InputEvent::<TestBackend>::Keyboard {
        event: TestKeyEv {
            raw: 38,
            state: KeyState::Released,
        },
    };
    let (rel_kind, rel_info) = classify_drm_input_wake(&key_a_release, false);
    assert_eq!(
        (rel_kind, should_wake_on_input(rel_kind), rel_info),
        (
            InputWakeKind::Other,
            false,
            Some((38, KeyState::Released, true))
        )
    );
}

#[test]
fn drm_input_wake_classification_covers_pointer_power_key_and_vt_return_lock_policy() {
    use smithay::backend::input::{ButtonState, InputEvent, KeyState};
    use wake_mocks::{TestBackend, TestBtnEv, TestKeyEv};

    use crate::dpms::{InputWakeKind, should_wake_on_input};

    let btn_press = InputEvent::<TestBackend>::PointerButton {
        event: TestBtnEv {
            button: 0x110,
            state: ButtonState::Pressed,
        },
    };
    assert_eq!(
        classify_drm_input_wake(&btn_press, false),
        (InputWakeKind::Pointer, None)
    );

    let btn_release = InputEvent::<TestBackend>::PointerButton {
        event: TestBtnEv {
            button: 0x110,
            state: ButtonState::Released,
        },
    };
    let (btn_rel_kind, _) = classify_drm_input_wake(&btn_release, false);
    assert_eq!(
        (btn_rel_kind, should_wake_on_input(btn_rel_kind)),
        (InputWakeKind::Other, false)
    );

    let key_power = InputEvent::<TestBackend>::Keyboard {
        event: TestKeyEv {
            raw: 124,
            state: KeyState::Pressed,
        },
    };
    let (power_kind, _) = classify_drm_input_wake(&key_power, false);
    assert_eq!(
        (power_kind, should_wake_on_input(power_kind)),
        (InputWakeKind::PowerOffKey, false)
    );

    assert_eq!(
        (
            should_lock_on_vt_return(true, false),
            should_lock_on_vt_return(true, true),
            should_lock_on_vt_return(false, false),
            should_lock_on_vt_return(false, true),
        ),
        (true, false, false, false)
    );
}

#[test]
fn locked_frame_submitted_gate_requires_lock_secure_and_all_active_outputs() {
    use super::{compute_locked_frame_submitted, promote_locked_frame_on_vblank};

    assert_eq!(
        (
            compute_locked_frame_submitted(false, [true, true]),
            compute_locked_frame_submitted(false, std::iter::empty()),
            compute_locked_frame_submitted(true, [true, false]),
            compute_locked_frame_submitted(true, [true, true]),
            compute_locked_frame_submitted(true, std::iter::empty()),
        ),
        (false, false, false, true, true)
    );

    let (mut out0_pending, mut out0_presented) = (true, false);
    let (mut out1_pending, mut out1_presented) = (true, false);
    assert!(!compute_locked_frame_submitted(
        true,
        [out0_presented, out1_presented]
    ));

    promote_locked_frame_on_vblank(&mut out0_pending, &mut out0_presented);
    assert_eq!(
        (
            out0_pending,
            out0_presented,
            compute_locked_frame_submitted(true, [out0_presented, out1_presented])
        ),
        (false, true, false)
    );

    promote_locked_frame_on_vblank(&mut out1_pending, &mut out1_presented);
    assert_eq!(
        (
            out1_pending,
            out1_presented,
            compute_locked_frame_submitted(true, [out0_presented, out1_presented])
        ),
        (false, true, true)
    );
}

#[test]
fn drm_power_and_sleep_key_classification_honors_policy() {
    use kylver_core::PowerButtonAction;

    use super::{DrmPowerKeyAction, classify_drm_power_key_action};

    let cases = [
        (150, PowerButtonAction::Ignore, DrmPowerKeyAction::Suspend),
        (
            213,
            PowerButtonAction::ShowPowerMenu,
            DrmPowerKeyAction::Suspend,
        ),
        (
            124,
            PowerButtonAction::ShowPowerMenu,
            DrmPowerKeyAction::ShowPowerMenu,
        ),
        (124, PowerButtonAction::Suspend, DrmPowerKeyAction::Suspend),
        (124, PowerButtonAction::Lock, DrmPowerKeyAction::Lock),
        (
            124,
            PowerButtonAction::Shutdown,
            DrmPowerKeyAction::PowerOff,
        ),
        (124, PowerButtonAction::Ignore, DrmPowerKeyAction::Ignore),
        (38, PowerButtonAction::Shutdown, DrmPowerKeyAction::None),
    ];
    for (keycode, policy, expected) in cases {
        assert_eq!(classify_drm_power_key_action(keycode, policy), expected);
    }
}

#[test]
fn drm_wait_timeout_picks_earliest_deadline() {
    use super::compute_drm_wait_timeout;

    let base = Duration::from_millis(250);
    assert_eq!(compute_drm_wait_timeout(base, &[None, None]), base);
    assert_eq!(
        compute_drm_wait_timeout(
            base,
            &[
                Some(Duration::from_millis(500)),
                Some(Duration::from_millis(80)),
                None,
                Some(Duration::from_millis(120)),
            ],
        ),
        Duration::from_millis(80)
    );
}

#[test]
fn led_state_to_libinput_leds_maps_all_caps_num_scroll_combinations() {
    let led = |num, caps, scroll| LedState { num, caps, scroll };
    let cases = [
        (led(None, None, None), LibinputLed::empty()),
        (
            led(Some(false), Some(false), Some(false)),
            LibinputLed::empty(),
        ),
        (
            led(Some(false), Some(true), Some(false)),
            LibinputLed::CAPSLOCK,
        ),
        (
            led(Some(true), Some(false), Some(false)),
            LibinputLed::NUMLOCK,
        ),
        (
            led(Some(false), Some(false), Some(true)),
            LibinputLed::SCROLLLOCK,
        ),
        (
            led(Some(true), Some(true), None),
            LibinputLed::NUMLOCK | LibinputLed::CAPSLOCK,
        ),
        (
            led(None, Some(true), Some(true)),
            LibinputLed::CAPSLOCK | LibinputLed::SCROLLLOCK,
        ),
        (
            led(Some(true), Some(false), Some(true)),
            LibinputLed::NUMLOCK | LibinputLed::SCROLLLOCK,
        ),
        (
            led(Some(true), Some(true), Some(true)),
            LibinputLed::NUMLOCK | LibinputLed::CAPSLOCK | LibinputLed::SCROLLLOCK,
        ),
    ];

    for (led_state, expected) in cases {
        assert_eq!(led_state_to_libinput_leds(led_state), expected);
    }
}

mod led_mocks {
    use super::{KeyboardLedDevice, LibinputLed};

    #[derive(Debug, Clone)]
    pub(super) struct FakeLedDevice {
        sysname: String,
        keyboard_cap: bool,
        pub(super) updates: Vec<LibinputLed>,
    }

    impl FakeLedDevice {
        pub(super) fn new(sysname: &str, keyboard_cap: bool) -> Self {
            Self {
                sysname: sysname.to_owned(),
                keyboard_cap,
                updates: Vec::new(),
            }
        }
    }

    impl KeyboardLedDevice for FakeLedDevice {
        fn sysname(&self) -> &str {
            &self.sysname
        }
        fn has_keyboard_capability(&self) -> bool {
            self.keyboard_cap
        }
        fn led_update(&mut self, leds: LibinputLed) {
            self.updates.push(leds);
        }
    }
}

#[test]
fn keyboard_led_tracker_adds_dedups_and_syncs_keyboards() {
    use led_mocks::FakeLedDevice;

    let caps_only = LedState {
        num: Some(false),
        caps: Some(true),
        scroll: Some(false),
    };
    let caps_and_num = LedState {
        num: Some(true),
        caps: Some(true),
        scroll: Some(false),
    };
    let mut tracker: KeyboardLedTracker<FakeLedDevice> = KeyboardLedTracker::new();

    // Non-keyboard device (mouse/touchpad) is ignored without touching LEDs.
    let mouse = FakeLedDevice::new("event4", false);
    assert!(tracker.is_empty());
    assert!(!tracker.on_device_added(mouse.clone(), caps_only));
    assert!(tracker.is_empty());
    assert!(!tracker.on_device_removed(&mouse));

    // Adding a keyboard applies LedState; duplicate sysname deduplicates without growing map.
    let added_ev3 = tracker.on_device_added(FakeLedDevice::new("event3", true), caps_only);
    assert_eq!(
        (
            added_ev3,
            tracker.len(),
            tracker.get("event3").expect("event3").updates.clone()
        ),
        (true, 1, vec![LibinputLed::CAPSLOCK])
    );

    let dedup_ev3 = tracker.on_device_added(FakeLedDevice::new("event3", true), caps_and_num);
    assert_eq!(
        (
            dedup_ev3,
            tracker.len(),
            tracker.get("event3").expect("event3").updates.clone()
        ),
        (true, 1, vec![LibinputLed::CAPSLOCK | LibinputLed::NUMLOCK])
    );

    let added_ev9 = tracker.on_device_added(FakeLedDevice::new("event9", true), caps_and_num);
    assert_eq!(
        (
            added_ev9,
            tracker.len(),
            tracker.get("event9").expect("event9").updates.clone()
        ),
        (true, 2, vec![LibinputLed::CAPSLOCK | LibinputLed::NUMLOCK])
    );
}

#[test]
fn keyboard_led_tracker_flushes_reapplies_on_resume_and_removes_devices() {
    use led_mocks::FakeLedDevice;

    let caps_and_num = LedState {
        num: Some(true),
        caps: Some(true),
        scroll: Some(false),
    };
    let all_on = LedState {
        num: Some(true),
        caps: Some(true),
        scroll: Some(true),
    };
    let all_off = LedState {
        num: Some(false),
        caps: Some(false),
        scroll: Some(false),
    };
    let all_leds = LibinputLed::NUMLOCK | LibinputLed::CAPSLOCK | LibinputLed::SCROLLLOCK;

    let mut tracker: KeyboardLedTracker<FakeLedDevice> = KeyboardLedTracker::new();
    let added = (
        tracker.on_device_added(FakeLedDevice::new("event3", true), caps_and_num),
        tracker.on_device_added(FakeLedDevice::new("event9", true), caps_and_num),
    );
    assert_eq!(added, (true, true));

    let initial = LibinputLed::CAPSLOCK | LibinputLed::NUMLOCK;
    assert_eq!(tracker.flush_pending(None), None);
    assert_eq!(tracker.flush_pending(Some(all_on)), Some(2));
    for name in ["event3", "event9"] {
        let device = tracker.get(name).expect("tracked keyboard");
        assert_eq!(device.updates, [initial, all_leds], "flush {name}");
    }

    assert_eq!(tracker.reapply_on_resume(all_on), 2);
    for name in ["event3", "event9"] {
        let device = tracker.get(name).expect("tracked keyboard");
        assert_eq!(
            device.updates,
            [initial, all_leds, all_leds],
            "resume {name}"
        );
    }

    let removed_dev = FakeLedDevice::new("event3", true);
    let rm = (
        tracker.on_device_removed(&removed_dev),
        tracker.on_device_removed(&removed_dev),
    );
    assert_eq!(
        (rm, tracker.len(), tracker.get("event3").is_none()),
        ((true, false), 1, true)
    );

    let applied = tracker.apply_led_state(all_off);
    assert_eq!(
        (
            applied,
            tracker.get("event9").expect("event9").updates.clone()
        ),
        (
            1,
            vec![
                LibinputLed::CAPSLOCK | LibinputLed::NUMLOCK,
                all_leds,
                all_leds,
                LibinputLed::empty()
            ]
        )
    );
}

mod idle_fixture {
    use std::{os::unix::net::UnixStream, sync::Arc};

    use kylver_core::Size;
    use smithay::reexports::wayland_server::Display;
    use wayland_client::{
        Connection, Dispatch, EventQueue, QueueHandle,
        protocol::{wl_registry, wl_seat},
    };
    use wayland_protocols::ext::idle_notify::v1::client::{
        ext_idle_notification_v1::{self, ExtIdleNotificationV1},
        ext_idle_notifier_v1::ExtIdleNotifierV1,
    };

    use crate::state::{ClientState, KylverState};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum IdleEv {
        Idled,
        Resumed,
    }

    #[derive(Default)]
    struct ClientData {
        seat: Option<wl_seat::WlSeat>,
        notifier: Option<ExtIdleNotifierV1>,
        events: Vec<IdleEv>,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for ClientData {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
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
                    "wl_seat" => state.seat = Some(registry.bind(name, version.min(7), qh, ())),
                    "ext_idle_notifier_v1" => {
                        state.notifier = Some(registry.bind(name, version.min(2), qh, ()));
                    }
                    _ => {}
                }
            }
        }
    }

    impl Dispatch<wl_seat::WlSeat, ()> for ClientData {
        fn event(
            _: &mut Self,
            _: &wl_seat::WlSeat,
            _: wl_seat::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<ExtIdleNotifierV1, ()> for ClientData {
        fn event(
            _: &mut Self,
            _: &ExtIdleNotifierV1,
            _: <ExtIdleNotifierV1 as wayland_client::Proxy>::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<ExtIdleNotificationV1, ()> for ClientData {
        fn event(
            state: &mut Self,
            _: &ExtIdleNotificationV1,
            event: ext_idle_notification_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                ext_idle_notification_v1::Event::Idled => state.events.push(IdleEv::Idled),
                ext_idle_notification_v1::Event::Resumed => state.events.push(IdleEv::Resumed),
                _ => {}
            }
        }
    }

    pub(super) struct IdleFixture {
        pub(super) display: Display<KylverState>,
        pub(super) state: KylverState,
        _server_client: smithay::reexports::wayland_server::Client,
        conn: Connection,
        queue: EventQueue<ClientData>,
        data: ClientData,
        _notif: ExtIdleNotificationV1,
    }

    impl IdleFixture {
        pub(super) fn new(label: &str) -> Self {
            let mut display: Display<KylverState> = Display::new().expect("display");
            let mut state = KylverState::new(
                display.handle(),
                label.to_owned(),
                Size::new(800, 600),
                true,
                None,
                None,
                None,
            )
            .expect("init KylverState");
            state.headless_mode = true;
            let (srv, cli) = UnixStream::pair().expect("socketpair");
            let server_client = display
                .handle()
                .insert_client(srv, Arc::new(ClientState::default()))
                .expect("insert client");
            let conn = Connection::from_socket(cli).expect("client connection");
            let mut queue = conn.new_event_queue::<ClientData>();
            let qh = queue.handle();
            let mut data = ClientData::default();
            let _registry = conn.display().get_registry(&qh, ());
            pump_io(&mut display, &mut state, &conn, &mut queue, &mut data);
            let seat = data.seat.clone().expect("wl_seat bound");
            let notifier = data.notifier.clone().expect("ext_idle_notifier_v1 bound");
            let notif = notifier.get_input_idle_notification(1_000, &seat, &qh, ());
            pump_io(&mut display, &mut state, &conn, &mut queue, &mut data);
            Self {
                display,
                state,
                _server_client: server_client,
                conn,
                queue,
                data,
                _notif: notif,
            }
        }

        pub(super) fn pump(&mut self) {
            pump_io(
                &mut self.display,
                &mut self.state,
                &self.conn,
                &mut self.queue,
                &mut self.data,
            );
        }

        pub(super) fn take_events(&mut self) -> Vec<IdleEv> {
            self.pump();
            std::mem::take(&mut self.data.events)
        }
    }

    fn pump_io(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        conn: &Connection,
        queue: &mut EventQueue<ClientData>,
        data: &mut ClientData,
    ) {
        for _ in 0..3 {
            let _ = conn.flush();
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            let _ = queue.dispatch_pending(data);
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = queue.dispatch_pending(data);
        }
    }
}

#[test]
fn kms_error_escalation_handles_sdr_hdr_budget_reset_and_inactive_skip() {
    use std::io;

    use smithay::backend::drm::DrmError;

    let t0 = Instant::now();

    // Inactive error classification recognizes DeviceInactive, EACCES, and PermissionDenied only.
    let eacces = io::Error::from_raw_os_error(13);
    let perm = io::Error::new(io::ErrorKind::PermissionDenied, "denied");
    let ebusy = io::Error::from_raw_os_error(16);
    let einval = io::Error::from_raw_os_error(22);
    assert!(is_io_error_inactive(&eacces));
    assert!(is_io_error_inactive(&perm));
    assert!(!is_io_error_inactive(&ebusy));
    assert!(!is_io_error_inactive(&einval));
    assert!(is_drm_error_inactive(&DrmError::DeviceInactive));
    assert!(!is_drm_error_inactive(&DrmError::TestFailed(test_crtc(1))));

    // Inactive session or DeviceInactive/EACCES skips escalation without mutating flags.
    let mut esc = KmsErrorEscalationState::new();
    let (mut first, mut hdr_modeset, mut redraw, mut retry_at) = (false, false, false, None);
    assert!(!escalate_modeset_flags_after_kms_error(
        &mut esc,
        KmsModesetEscalationTarget {
            hdr_enabled: true,
            first_frame: &mut first,
            hdr_needs_modeset_commit: &mut hdr_modeset,
            needs_redraw: &mut redraw,
            busy_retry_at: &mut retry_at,
        },
        false,
        false,
        t0,
    ));
    assert!(!escalate_modeset_flags_after_kms_error(
        &mut esc,
        KmsModesetEscalationTarget {
            hdr_enabled: true,
            first_frame: &mut first,
            hdr_needs_modeset_commit: &mut hdr_modeset,
            needs_redraw: &mut redraw,
            busy_retry_at: &mut retry_at,
        },
        true,
        true,
        t0,
    ));
    assert_eq!(
        (
            first,
            hdr_modeset,
            retry_at,
            esc.attempts(),
            esc.is_exhausted()
        ),
        (false, false, None, 0, false)
    );

    // SDR escalation sets first_frame only, applies exponential backoff, exhausts, then resets.
    let expected_ms = [100_u64, 200, 400];
    assert_eq!(MAX_KMS_ERROR_ESCALATIONS as usize, expected_ms.len());
    for (idx, ms) in expected_ms.iter().enumerate() {
        let now = t0 + Duration::from_millis(idx as u64);
        assert!(escalate_modeset_flags_after_kms_error(
            &mut esc,
            KmsModesetEscalationTarget {
                hdr_enabled: false,
                first_frame: &mut first,
                hdr_needs_modeset_commit: &mut hdr_modeset,
                needs_redraw: &mut redraw,
                busy_retry_at: &mut retry_at,
            },
            true,
            false,
            now,
        ));
        assert!(first);
        assert!(!hdr_modeset);
        assert!(!esc.is_hdr_recovery_pending());
        assert_eq!(retry_at, Some(now + Duration::from_millis(*ms)));
        assert_eq!(
            retry_at.expect("retry deadline").duration_since(now),
            HDR_MODESET_RETRY_BACKOFF.saturating_mul(1_u32 << idx)
        );
    }
    redraw = true;
    assert!(!escalate_modeset_flags_after_kms_error(
        &mut esc,
        KmsModesetEscalationTarget {
            hdr_enabled: false,
            first_frame: &mut first,
            hdr_needs_modeset_commit: &mut hdr_modeset,
            needs_redraw: &mut redraw,
            busy_retry_at: &mut retry_at,
        },
        true,
        false,
        t0 + Duration::from_secs(1),
    ));
    assert_eq!(
        (first, hdr_modeset, redraw, retry_at, esc.is_exhausted()),
        (false, false, false, None, true)
    );

    // Reset (on VBlank/resume/DPMS wake) restores budget cleanly; HDR sets hdr_needs_modeset_commit
    // and clears it once exhausted.
    esc.reset();
    assert_eq!(
        (
            esc.attempts(),
            esc.is_exhausted(),
            esc.is_hdr_recovery_pending()
        ),
        (0, false, false)
    );
    for _ in 0..MAX_KMS_ERROR_ESCALATIONS {
        assert!(escalate_modeset_flags_after_kms_error(
            &mut esc,
            KmsModesetEscalationTarget {
                hdr_enabled: true,
                first_frame: &mut first,
                hdr_needs_modeset_commit: &mut hdr_modeset,
                needs_redraw: &mut redraw,
                busy_retry_at: &mut retry_at,
            },
            true,
            false,
            t0,
        ));
        assert_eq!(
            (first, hdr_modeset, esc.is_hdr_recovery_pending()),
            (true, true, true)
        );
    }
    redraw = true;
    assert!(!escalate_modeset_flags_after_kms_error(
        &mut esc,
        KmsModesetEscalationTarget {
            hdr_enabled: true,
            first_frame: &mut first,
            hdr_needs_modeset_commit: &mut hdr_modeset,
            needs_redraw: &mut redraw,
            busy_retry_at: &mut retry_at,
        },
        true,
        false,
        t0 + Duration::from_secs(2),
    ));
    assert_eq!(
        (
            first,
            hdr_modeset,
            redraw,
            retry_at,
            esc.is_exhausted(),
            esc.is_hdr_recovery_pending()
        ),
        (false, false, false, None, true, false)
    );
}

#[test]
fn unified_modeset_failure_reverts_hdr_on_budget_exhaustion_with_fresh_sdr_budget() {
    struct FakeSlot {
        esc: KmsErrorEscalationState,
        hdr_enabled: bool,
        first: bool,
        hdr_modeset: bool,
        redraw: bool,
        retry_at: Option<Instant>,
    }

    impl FakeSlot {
        fn escalate(&mut self, now: Instant) -> bool {
            escalate_modeset_flags_after_kms_error(
                &mut self.esc,
                KmsModesetEscalationTarget {
                    hdr_enabled: self.hdr_enabled,
                    first_frame: &mut self.first,
                    hdr_needs_modeset_commit: &mut self.hdr_modeset,
                    needs_redraw: &mut self.redraw,
                    busy_retry_at: &mut self.retry_at,
                },
                true,
                false,
                now,
            )
        }

        fn fail_modeset(
            &mut self,
            session_active: bool,
            now: Instant,
        ) -> UnifiedModesetFailureAction {
            decide_unified_modeset_failure(
                session_active,
                self.hdr_enabled,
                self.esc.is_hdr_recovery_pending(),
                || self.escalate(now),
            )
        }
    }

    let t0 = Instant::now();
    let mut slot = FakeSlot {
        esc: KmsErrorEscalationState::new(),
        hdr_enabled: true,
        first: false,
        hdr_modeset: true,
        redraw: true,
        retry_at: None,
    };

    // Inactive session skips escalation and HDR revert without consuming budget.
    assert_eq!(
        slot.fail_modeset(false, t0),
        UnifiedModesetFailureAction::Inactive
    );
    assert_eq!(slot.esc.attempts(), 0);

    // Initial HDR modeset failure (no pending HDR recovery) reverts immediately to SDR.
    assert_eq!(
        slot.fail_modeset(true, t0),
        UnifiedModesetFailureAction::RevertHdrToSdr
    );
    assert_eq!(slot.esc.attempts(), 0);

    // Steady-state HDR error arms pending recovery (attempt 1 of MAX).
    assert!(slot.escalate(t0));
    assert!(slot.esc.is_hdr_recovery_pending());

    // Remaining HDR recovery attempts retry in HDR; exhaustion falls through to SDR revert.
    for idx in 1..MAX_KMS_ERROR_ESCALATIONS {
        let action = slot.fail_modeset(true, t0 + Duration::from_millis(u64::from(idx)));
        assert_eq!(action, UnifiedModesetFailureAction::RetryLater);
        assert!(slot.hdr_enabled && slot.hdr_modeset && slot.redraw && slot.retry_at.is_some());
    }
    assert_eq!(
        slot.fail_modeset(true, t0 + Duration::from_secs(1)),
        UnifiedModesetFailureAction::RevertHdrToSdr
    );
    assert!(slot.esc.is_exhausted() && !slot.hdr_modeset && !slot.redraw);

    // Fail-closed SDR revert flips to SDR, re-arms modeset redraw, and resets retry budget.
    arm_sdr_revert_retry_state(SdrRevertRetryState {
        hdr_enabled: &mut slot.hdr_enabled,
        hdr_needs_modeset_commit: &mut slot.hdr_modeset,
        needs_redraw: &mut slot.redraw,
        busy_retry_at: &mut slot.retry_at,
        escalation: &mut slot.esc,
    });
    assert_eq!(
        (
            slot.hdr_enabled,
            slot.hdr_modeset,
            slot.redraw,
            slot.retry_at,
            slot.esc.attempts(),
            slot.esc.is_exhausted(),
            slot.esc.is_hdr_recovery_pending(),
        ),
        (false, true, true, None, 0, false, false)
    );

    // The fail-closed SDR modeset receives a fresh bounded budget, then stops without reverting.
    for idx in 0..MAX_KMS_ERROR_ESCALATIONS {
        let now = t0 + Duration::from_secs(2) + Duration::from_millis(u64::from(idx));
        assert_eq!(
            slot.fail_modeset(true, now),
            UnifiedModesetFailureAction::RetryLater
        );
        assert!(slot.retry_at.is_some());
    }
    assert_eq!(
        slot.fail_modeset(true, t0 + Duration::from_secs(3)),
        UnifiedModesetFailureAction::RetryLater
    );
    assert!(slot.esc.is_exhausted());
    assert_eq!(slot.retry_at, None);
    assert!(!slot.redraw);
}

#[test]
fn swallowed_wake_keystroke_notifies_idle_monitors_via_wayland_resumed() {
    use idle_fixture::{IdleEv, IdleFixture};

    let mut fixture = IdleFixture::new("kylver-drm-swallow-wake-test");
    let t_idle = Instant::now() + Duration::from_secs(5);
    fixture.state.poll_idle_notifications(t_idle);
    assert_eq!(fixture.take_events(), vec![IdleEv::Idled]);

    // A swallowed release or non-waking event must not emit a spurious Resumed.
    finalize_swallowed_wake_input(&mut fixture.state, false, t_idle + Duration::from_secs(1));
    assert!(fixture.take_events().is_empty());

    // A swallowed first wake keystroke that woke DPMS must reset idle timers and emit Resumed.
    finalize_swallowed_wake_input(&mut fixture.state, true, t_idle + Duration::from_secs(2));
    assert_eq!(fixture.take_events(), vec![IdleEv::Resumed]);
}

#[test]
fn lid_open_empty_output_reprobe_triggers_once_per_cooldown_and_notifies_activity() {
    use crate::dpms::InputWakeKind;
    use idle_fixture::{IdleEv, IdleFixture};

    let mut fixture = IdleFixture::new("kylver-drm-lid-open-reprobe-test");
    let t0 = Instant::now();
    let t_idle = t0 + Duration::from_secs(5);
    fixture.state.poll_idle_notifications(t_idle);
    assert_eq!(fixture.take_events(), vec![IdleEv::Idled]);

    let mut last_probe = None;
    let mut probe_count = 0_u32;

    // Inactive session skips both reprobe and activity notification.
    assert!(!apply_lid_opened_empty_output_recovery(
        &mut fixture.state,
        false,
        true,
        &mut last_probe,
        t_idle,
        || probe_count += 1,
    ));
    assert_eq!((probe_count, last_probe), (0, None));
    assert!(fixture.take_events().is_empty());

    // Non-empty outputs skip reprobe while still notifying activity on lid open.
    assert!(!apply_lid_opened_empty_output_recovery(
        &mut fixture.state,
        true,
        false,
        &mut last_probe,
        t_idle + Duration::from_millis(10),
        || probe_count += 1,
    ));
    assert_eq!((probe_count, last_probe), (0, None));
    assert_eq!(fixture.take_events(), vec![IdleEv::Resumed]);

    // Idle again, then trigger LidOpen with empty outputs: reprobe runs and emits Resumed.
    let t_idle2 = t_idle + Duration::from_secs(5);
    fixture.state.poll_idle_notifications(t_idle2);
    assert_eq!(fixture.take_events(), vec![IdleEv::Idled]);
    let t_open = t_idle2 + Duration::from_secs(1);
    assert!(apply_lid_opened_empty_output_recovery(
        &mut fixture.state,
        true,
        true,
        &mut last_probe,
        t_open,
        || probe_count += 1,
    ));
    assert_eq!((probe_count, last_probe), (1, Some(t_open)));
    assert_eq!(fixture.take_events(), vec![IdleEv::Resumed]);

    // Inside cooldown, reprobe is suppressed; at cooldown boundary, it runs again.
    let before = t_open + EMPTY_OUTPUT_REPROBE_COOLDOWN - Duration::from_millis(1);
    let at = t_open + EMPTY_OUTPUT_REPROBE_COOLDOWN;
    assert!(!maybe_run_empty_output_reprobe(
        true,
        true,
        InputWakeKind::LidOpen,
        &mut last_probe,
        before,
        || probe_count += 1,
    ));
    assert_eq!(probe_count, 1);
    assert!(maybe_run_empty_output_reprobe(
        true,
        true,
        InputWakeKind::LidOpen,
        &mut last_probe,
        at,
        || probe_count += 1,
    ));
    assert_eq!((probe_count, last_probe), (2, Some(at)));
}

#[test]
fn sleep_resume_and_lid_close_preserve_dpms_off_without_desync() {
    use idle_fixture::{IdleEv, IdleFixture};
    use kylver_core::{Action, DpmsMode, LidCloseAction};

    let mut fixture = IdleFixture::new("kylver-drm-resume-dpms-test");
    let t_idle = Instant::now() + Duration::from_secs(5);
    fixture.state.poll_idle_notifications(t_idle);
    assert_eq!(fixture.take_events(), vec![IdleEv::Idled]);

    // Simulate single-panel lid close (LockOnly / LockAndSuspend) having turned core DPMS off.
    fixture.state.dispatch(Action::SetDpms(DpmsMode::Off));
    let _ = fixture.state.take_pending_dpms_apply();
    let mut last_core_dpms_on = false;

    let preserve = apply_sleep_resume_dpms_state(
        &mut fixture.state,
        &mut last_core_dpms_on,
        SleepResumeDpmsInput {
            core_dpms_was_on: false,
            lid_closed: true,
            lid_close_action: LidCloseAction::LockOnly,
            has_external_display: false,
            lid_turned_dpms_off: true,
        },
        t_idle + Duration::from_secs(1),
    );
    assert!(preserve);
    assert!(!fixture.state.core.is_dpms_on());
    assert!(!last_core_dpms_on);
    assert!(should_keep_slot_off_on_resume(preserve, false, "eDP-1"));
    assert!(fixture.take_events().is_empty());

    // Spurious s2idle wake via real LogindBridge::poll() path: `PrepareForSleep(false)` flips
    // `core.is_dpms_on()` to `true` and queues pending DPMS=On even though `core_dpms_was_on`
    // was `false` while lid stays closed.
    fixture.state.dispatch(Action::SetDpms(DpmsMode::On));
    assert!(fixture.state.core.is_dpms_on());
    let preserve_spurious = apply_sleep_resume_dpms_state(
        &mut fixture.state,
        &mut last_core_dpms_on,
        SleepResumeDpmsInput {
            core_dpms_was_on: false,
            lid_closed: true,
            lid_close_action: LidCloseAction::LockAndSuspend,
            has_external_display: false,
            lid_turned_dpms_off: false,
        },
        t_idle + Duration::from_secs(2),
    );
    assert!(preserve_spurious);
    assert!(!fixture.state.core.is_dpms_on());
    assert!(!last_core_dpms_on);
    assert!(fixture.state.take_pending_dpms_apply().is_none());
    assert!(fixture.take_events().is_empty());

    // Normal resume with lid open re-enables core DPMS, syncs last_core_dpms_on, and emits Resumed.
    let preserve_open = apply_sleep_resume_dpms_state(
        &mut fixture.state,
        &mut last_core_dpms_on,
        SleepResumeDpmsInput {
            core_dpms_was_on: false,
            lid_closed: false,
            lid_close_action: LidCloseAction::LockAndSuspend,
            has_external_display: false,
            lid_turned_dpms_off: false,
        },
        t_idle + Duration::from_secs(3),
    );
    assert!(!preserve_open);
    assert!(fixture.state.core.is_dpms_on());
    assert!(last_core_dpms_on);
    assert!(!should_keep_slot_off_on_resume(
        preserve_open,
        false,
        "eDP-1"
    ));
    assert!(should_keep_slot_off_on_resume(preserve_open, true, "eDP-1"));
    assert!(!should_keep_slot_off_on_resume(preserve_open, true, "DP-1"));
    assert_eq!(fixture.take_events(), vec![IdleEv::Resumed]);

    // Resume with lid closed and an external display present (e.g. discovered by pre-policy
    // connector reconcile) powers core DPMS back On while keeping the internal panel off.
    let t_idle2 = t_idle + Duration::from_secs(10);
    fixture.state.poll_idle_notifications(t_idle2);
    assert_eq!(fixture.take_events(), vec![IdleEv::Idled]);
    fixture.state.dispatch(Action::SetDpms(DpmsMode::Off));
    let _ = fixture.state.take_pending_dpms_apply();
    last_core_dpms_on = false;

    let preserve_clamshell = apply_sleep_resume_dpms_state(
        &mut fixture.state,
        &mut last_core_dpms_on,
        SleepResumeDpmsInput {
            core_dpms_was_on: false,
            lid_closed: true,
            lid_close_action: LidCloseAction::LockAndSuspend,
            has_external_display: true,
            lid_turned_dpms_off: false,
        },
        t_idle2 + Duration::from_secs(1),
    );
    assert!(!preserve_clamshell);
    assert!(fixture.state.core.is_dpms_on());
    assert!(last_core_dpms_on);
    assert!(should_keep_slot_off_on_resume(
        preserve_clamshell,
        true,
        "eDP-1"
    ));
    assert!(!should_keep_slot_off_on_resume(
        preserve_clamshell,
        true,
        "DP-1"
    ));
    assert_eq!(fixture.take_events(), vec![IdleEv::Resumed]);
}

#[test]
fn sleep_resume_with_lid_changed_resolves_from_reconciled_topology() {
    use crate::{
        dpms::{DpmsController, LidStateSource, should_keep_internal_clamshell_off},
        logind::LogindLidUpdate,
    };
    use idle_fixture::{IdleEv, IdleFixture};
    use kylver_core::{Action, DpmsMode, LidCloseAction};

    struct Case {
        initial_lid_closed: bool,
        core_dpms_was_on: bool,
        lid_update: LogindLidUpdate,
        lid_close_action: LidCloseAction,
        has_external_display: bool,
        expect_lid_closed: bool,
        expect_locked: bool,
        expect_preserve_off: bool,
        expect_suspend: bool,
        expect_resumed_event: bool,
    }

    let cases = [
        // Docked `Changed(true)` in clamshell mode never suspends or preserves global DPMS off.
        Case {
            initial_lid_closed: false,
            core_dpms_was_on: false,
            lid_update: LogindLidUpdate::Changed(true),
            lid_close_action: LidCloseAction::LockAndSuspend,
            has_external_display: true,
            expect_lid_closed: true,
            expect_locked: false,
            expect_preserve_off: false,
            expect_suspend: false,
            expect_resumed_event: true,
        },
        // Docked `LockOnly` locks session without falsely shutting down global DPMS due to
        // temporary `dpms_off = true` slots left by pre-policy connector reconciliation.
        Case {
            initial_lid_closed: false,
            core_dpms_was_on: false,
            lid_update: LogindLidUpdate::Changed(true),
            lid_close_action: LidCloseAction::LockOnly,
            has_external_display: true,
            expect_lid_closed: true,
            expect_locked: true,
            expect_preserve_off: false,
            expect_suspend: false,
            expect_resumed_event: true,
        },
        Case {
            initial_lid_closed: false,
            core_dpms_was_on: false,
            lid_update: LogindLidUpdate::Changed(true),
            lid_close_action: LidCloseAction::DisableInternalPanel,
            has_external_display: true,
            expect_lid_closed: true,
            expect_locked: false,
            expect_preserve_off: false,
            expect_suspend: false,
            expect_resumed_event: true,
        },
        // Undocked `Changed(true)` locks, preserves DPMS off, and requests suspend only for
        // `LockAndSuspend` even after `LogindBridge::poll()` flipped core DPMS to On.
        Case {
            initial_lid_closed: false,
            core_dpms_was_on: false,
            lid_update: LogindLidUpdate::Changed(true),
            lid_close_action: LidCloseAction::LockAndSuspend,
            has_external_display: false,
            expect_lid_closed: true,
            expect_locked: true,
            expect_preserve_off: true,
            expect_suspend: true,
            expect_resumed_event: false,
        },
        Case {
            initial_lid_closed: false,
            core_dpms_was_on: true,
            lid_update: LogindLidUpdate::Changed(true),
            lid_close_action: LidCloseAction::LockOnly,
            has_external_display: false,
            expect_lid_closed: true,
            expect_locked: true,
            expect_preserve_off: true,
            expect_suspend: false,
            expect_resumed_event: false,
        },
        Case {
            initial_lid_closed: false,
            core_dpms_was_on: false,
            lid_update: LogindLidUpdate::Changed(true),
            lid_close_action: LidCloseAction::DisableInternalPanel,
            has_external_display: false,
            expect_lid_closed: true,
            expect_locked: true,
            expect_preserve_off: true,
            expect_suspend: false,
            expect_resumed_event: false,
        },
        Case {
            initial_lid_closed: false,
            core_dpms_was_on: false,
            lid_update: LogindLidUpdate::Changed(true),
            lid_close_action: LidCloseAction::Ignore,
            has_external_display: false,
            expect_lid_closed: true,
            expect_locked: false,
            expect_preserve_off: false,
            expect_suspend: false,
            expect_resumed_event: true,
        },
        // Lid opened (`Changed(false)`) in the same poll as resume clears lid_closed, keeps DPMS
        // on, and wakes idle monitors.
        Case {
            initial_lid_closed: true,
            core_dpms_was_on: false,
            lid_update: LogindLidUpdate::Changed(false),
            lid_close_action: LidCloseAction::LockAndSuspend,
            has_external_display: false,
            expect_lid_closed: false,
            expect_locked: false,
            expect_preserve_off: false,
            expect_suspend: false,
            expect_resumed_event: true,
        },
        // `Synced(true)` preserves DPMS-off when undocked and uses clamshell when docked.
        Case {
            initial_lid_closed: false,
            core_dpms_was_on: false,
            lid_update: LogindLidUpdate::Synced(true),
            lid_close_action: LidCloseAction::LockAndSuspend,
            has_external_display: false,
            expect_lid_closed: true,
            expect_locked: false,
            expect_preserve_off: true,
            expect_suspend: false,
            expect_resumed_event: false,
        },
        Case {
            initial_lid_closed: false,
            core_dpms_was_on: false,
            lid_update: LogindLidUpdate::Synced(true),
            lid_close_action: LidCloseAction::LockAndSuspend,
            has_external_display: true,
            expect_lid_closed: true,
            expect_locked: false,
            expect_preserve_off: false,
            expect_suspend: false,
            expect_resumed_event: true,
        },
    ];

    for (idx, case) in cases.iter().enumerate() {
        let mut fixture = IdleFixture::new(&format!("kylver-drm-resume-lid-{idx}"));
        let t_idle = Instant::now() + Duration::from_secs(5);
        fixture.state.poll_idle_notifications(t_idle);
        assert_eq!(fixture.take_events(), vec![IdleEv::Idled]);

        // Simulate `LogindBridge::poll()` unconditionally dispatching `SetDpms(On)`.
        fixture.state.dispatch(Action::SetDpms(DpmsMode::On));
        let mut last_core_dpms_on = case.core_dpms_was_on;
        let mut dpms = DpmsController::new();
        if case.initial_lid_closed {
            let _ = dpms.apply_lid_state(LidStateSource::LogindSync, true);
        }

        let applied = apply_sleep_resume_with_lid_update(
            &mut fixture.state,
            &mut dpms,
            &mut last_core_dpms_on,
            SleepResumeLidUpdateInput {
                core_dpms_was_on: case.core_dpms_was_on,
                lid_update: Some(case.lid_update),
                lid_close_action: case.lid_close_action,
                has_external_display: case.has_external_display,
            },
            t_idle + Duration::from_secs(1),
        );

        assert_eq!(dpms.is_lid_closed(), case.expect_lid_closed, "case {idx}");
        assert!(dpms.is_logind_lid_authoritative(), "case {idx}");
        assert_eq!(
            fixture.state.core.is_locked(),
            case.expect_locked,
            "case {idx}"
        );
        assert_eq!(
            applied.preserve_dpms_off, case.expect_preserve_off,
            "case {idx}"
        );
        assert_eq!(applied.request_suspend, case.expect_suspend, "case {idx}");
        assert_eq!(
            fixture.state.core.is_dpms_on(),
            !case.expect_preserve_off,
            "case {idx}"
        );
        assert_eq!(last_core_dpms_on, !case.expect_preserve_off, "case {idx}");
        assert!(
            fixture.state.take_pending_dpms_apply().is_none(),
            "case {idx}"
        );
        let expected_events = if case.expect_resumed_event {
            vec![IdleEv::Resumed]
        } else {
            vec![]
        };
        assert_eq!(fixture.take_events(), expected_events, "case {idx}");

        let keep_internal_off = should_keep_internal_clamshell_off(
            dpms.is_lid_closed(),
            case.lid_close_action,
            case.has_external_display,
        );
        if case.has_external_display && !case.expect_preserve_off {
            assert!(
                should_keep_slot_off_on_resume(
                    applied.preserve_dpms_off,
                    keep_internal_off,
                    "eDP-1"
                ),
                "case {idx}"
            );
            assert!(
                !should_keep_slot_off_on_resume(
                    applied.preserve_dpms_off,
                    keep_internal_off,
                    "DP-1"
                ),
                "case {idx}"
            );
        } else if !case.expect_preserve_off {
            assert!(
                !should_keep_slot_off_on_resume(
                    applied.preserve_dpms_off,
                    keep_internal_off,
                    "eDP-1"
                ),
                "case {idx}"
            );
        }
    }
}

#[test]
fn empty_output_input_reprobe_gates_on_session_wake_kind_and_cooldown() {
    use crate::dpms::InputWakeKind;

    let t0 = Instant::now();
    // Inactive session, non-empty outputs, or non-wake events never reprobe.
    assert!(!should_reprobe_empty_outputs_on_input(
        false,
        true,
        InputWakeKind::Keyboard,
        None,
        t0,
    ));
    assert!(!should_reprobe_empty_outputs_on_input(
        true,
        false,
        InputWakeKind::Keyboard,
        None,
        t0,
    ));
    for ignored in [
        InputWakeKind::PowerOffKey,
        InputWakeKind::LidClose,
        InputWakeKind::Other,
    ] {
        assert!(!should_reprobe_empty_outputs_on_input(
            true, true, ignored, None, t0
        ));
    }

    // Wake-eligible inputs trigger immediately when no previous probe exists, then respect cooldown.
    for wake in [
        InputWakeKind::Keyboard,
        InputWakeKind::Pointer,
        InputWakeKind::Touch,
        InputWakeKind::Tablet,
        InputWakeKind::LidOpen,
    ] {
        assert!(should_reprobe_empty_outputs_on_input(
            true, true, wake, None, t0
        ));
    }
    let before_cooldown = t0 + EMPTY_OUTPUT_REPROBE_COOLDOWN - Duration::from_millis(1);
    let at_cooldown = t0 + EMPTY_OUTPUT_REPROBE_COOLDOWN;
    assert!(!should_reprobe_empty_outputs_on_input(
        true,
        true,
        InputWakeKind::Keyboard,
        Some(t0),
        before_cooldown,
    ));
    assert!(should_reprobe_empty_outputs_on_input(
        true,
        true,
        InputWakeKind::Keyboard,
        Some(t0),
        at_cooldown,
    ));
}
