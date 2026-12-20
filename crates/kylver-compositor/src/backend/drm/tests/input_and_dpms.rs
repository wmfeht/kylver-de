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

#[test]
fn sleep_resume_and_reconcile_dpms_sync_policies_cover_all_combinations() {
    assert_eq!(
        (
            should_reconcile_and_restore_on_sleep_resume(false, false),
            should_reconcile_and_restore_on_sleep_resume(false, true),
            should_reconcile_and_restore_on_sleep_resume(true, false),
            should_reconcile_and_restore_on_sleep_resume(true, true),
        ),
        (false, false, false, true)
    );

    let cases = [
        (false, false, false, false),
        (false, true, false, false),
        (true, false, false, false),
        (true, true, true, false),
        (true, true, false, true),
    ];
    for (activated, any_active, core_on, expected) in cases {
        assert_eq!(
            should_sync_core_dpms_on_after_reconcile(activated, any_active, core_on),
            expected,
            "activated={activated} any_active={any_active} core_on={core_on}"
        );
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
