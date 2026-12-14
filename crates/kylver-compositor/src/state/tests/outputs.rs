use super::*;

#[test]
fn apply_monitor_set_rejects_dimensions_and_refresh_overflowing_wayland_i32() {
    use smithay::reexports::wayland_server::Display;
    use tempfile::TempDir;

    let tmp = TempDir::new().expect("tempdir");
    let monitors_path = tmp.path().join("monitors.toml");
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-monitor-bounds-test".to_owned(),
        Size::new(1920, 1080),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    state.monitor_store = MonitorConfigStore::load_from_path(&monitors_path);

    let initial_info = state.primary_output().expect("primary").info.clone();
    let initial_mode = state
        .primary_output()
        .expect("primary")
        .wl_output
        .current_mode()
        .expect("initial mode");
    let initial_core_size = state.core.output_size();
    let initial_refresh = state.last_output_refresh_mhz;
    let overflow_min = u32::try_from(i32::MAX).expect("i32::MAX fits u32") + 1;

    for (width, height, refresh, expected_field) in [
        (Some(0), None, None, "width"),
        (Some(overflow_min), None, None, "width"),
        (Some(u32::MAX), None, None, "width"),
        (None, Some(0), None, "height"),
        (None, Some(overflow_min), None, "height"),
        (None, Some(u32::MAX), None, "height"),
        (None, None, Some(999), "refresh_mhz"),
        (None, None, Some(overflow_min), "refresh_mhz"),
        (None, None, Some(u32::MAX), "refresh_mhz"),
    ] {
        let err = state
            .apply_monitor_set(
                &initial_info.name,
                width,
                height,
                refresh,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .expect_err("out-of-range monitor mode must be rejected");
        assert!(
            err.contains(expected_field),
            "expected error mentioning `{expected_field}`, got `{err}`"
        );
        assert_eq!(state.primary_output().expect("primary").info, initial_info);
        assert_eq!(
            state
                .primary_output()
                .expect("primary")
                .wl_output
                .current_mode(),
            Some(initial_mode)
        );
        assert_eq!(state.core.output_size(), initial_core_size);
        assert_eq!(state.last_output_refresh_mhz, initial_refresh);
        assert!(state.take_pending_output_change().is_none());
        assert!(
            !monitors_path.exists(),
            "rejected monitor update must not persist monitors.toml"
        );
    }

    // Valid update succeeds and updates both output_info and Wayland OutputMode.
    let updated = state
        .apply_monitor_set(
            &initial_info.name,
            Some(2560),
            Some(1440),
            Some(120_000),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .expect("valid monitor update should succeed");
    assert_eq!(updated.width, 2560);
    assert_eq!(updated.height, 1440);
    assert_eq!(updated.refresh_mhz, 120_000);
    let current_mode = state
        .primary_output()
        .expect("primary")
        .wl_output
        .current_mode()
        .expect("updated mode");
    assert_eq!(current_mode.size, (2560, 1440).into());
    assert_eq!(current_mode.refresh, 120_000);
    assert!(monitors_path.exists());
}

#[test]
fn apply_monitor_set_rejects_self_mirroring_and_allows_other_connector() {
    use smithay::reexports::wayland_server::Display;
    use tempfile::TempDir;

    let tmp = TempDir::new().expect("tempdir");
    let monitors_path = tmp.path().join("monitors.toml");
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-monitor-mirror-test".to_owned(),
        Size::new(1920, 1080),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    state.monitor_store = MonitorConfigStore::load_from_path(&monitors_path);

    let initial_info = state.primary_output().expect("primary").info.clone();
    let name = initial_info.name.clone();

    for self_target in [
        name.clone(),
        format!("  {name}  "),
        name.to_ascii_lowercase(),
    ] {
        let err = state
            .apply_monitor_set(
                &name,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(self_target.clone()),
                None,
                None,
                None,
            )
            .expect_err("self-mirroring must be rejected");
        assert!(
            err.contains("cannot mirror itself"),
            "unexpected error for `{self_target}`: {err}"
        );
        assert_eq!(state.primary_output().expect("primary").info, initial_info);
        assert!(state.take_pending_output_change().is_none());
        assert!(
            !monitors_path.exists(),
            "rejected self-mirror must not persist monitors.toml"
        );
    }

    // Register a second connected monitor so mirroring a different connector is valid.
    state.outputs.register_output(
        &display.handle(),
        kylver_protocol::ipc::OutputSummary {
            name: "HDMI-A-1".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: 1920,
            y: 0,
            ..kylver_protocol::ipc::OutputSummary::default()
        },
    );

    // Mirroring another connector name succeeds and trims surrounding whitespace.
    let mirrored = state
        .apply_monitor_set(
            &name,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some("  HDMI-A-1  ".to_owned()),
            None,
            None,
            None,
        )
        .expect("mirroring a different connector should succeed");
    assert_eq!(mirrored.mirror_of.as_deref(), Some("HDMI-A-1"));
    assert_eq!(
        state
            .outputs
            .output_by_name(&name)
            .expect("target output")
            .info
            .mirror_of
            .as_deref(),
        Some("HDMI-A-1")
    );

    // Blank mirror_of clears mirroring.
    let cleared = state
        .apply_monitor_set(
            &name,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some("   ".to_owned()),
            None,
            None,
            None,
        )
        .expect("clearing mirror_of should succeed");
    assert_eq!(cleared.mirror_of, None);
    assert_eq!(
        state
            .outputs
            .output_by_name(&name)
            .expect("target output")
            .info
            .mirror_of,
        None
    );
}

#[test]
fn apply_monitor_set_persists_vrr_queues_pending_change_and_syncs_vrr_status() {
    use smithay::reexports::wayland_server::Display;
    use tempfile::TempDir;

    use crate::monitors::VrrMode;

    let tmp = TempDir::new().expect("tempdir");
    let monitors_path = tmp.path().join("monitors.toml");
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-monitor-vrr-test".to_owned(),
        Size::new(2560, 1440),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    state.monitor_store = MonitorConfigStore::load_from_path(&monitors_path);

    let primary_id = state.primary_output().expect("primary").id;
    let name = state.primary_output().expect("primary").info.name.clone();

    // Mark output hardware VRR-capable and inactive initially.
    assert!(state.set_output_vrr_state(primary_id, true, false));
    assert!(!state.set_output_vrr_state(primary_id, true, false));
    let info = &state.outputs.get(primary_id).expect("primary").info;
    assert!(info.vrr_capable);
    assert!(!info.vrr_active);
    assert_eq!(info.vrr, VrrMode::Off);

    // Live reconfiguration to FullscreenOnly updates OutputSummary, queues PendingOutputChange,
    // and persists to monitors.toml.
    let updated = state
        .apply_monitor_set(
            &name,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(VrrMode::FullscreenOnly),
            None,
        )
        .expect("apply FullscreenOnly VRR");
    assert_eq!(updated.vrr, VrrMode::FullscreenOnly);
    assert!(updated.vrr_capable);

    let pending = state
        .take_pending_output_change()
        .expect("pending output change queued");
    assert_eq!(pending.name, name);
    assert_eq!(pending.vrr, VrrMode::FullscreenOnly);

    let reloaded = MonitorConfigStore::load_from_path(&monitors_path);
    assert_eq!(
        reloaded.get(&name).expect("persisted monitor").vrr,
        VrrMode::FullscreenOnly
    );

    // Hardware reports VRR active -> reflected in OutputSummary; setting VrrMode::Off clears vrr_active.
    assert!(state.set_output_vrr_state(primary_id, true, true));
    assert!(
        state
            .outputs
            .get(primary_id)
            .expect("primary")
            .info
            .vrr_active
    );

    let turned_off = state
        .apply_monitor_set(
            &name,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(VrrMode::Off),
            None,
        )
        .expect("apply Off VRR");
    assert_eq!(turned_off.vrr, VrrMode::Off);
    assert!(!turned_off.vrr_active);
    let reloaded_off = MonitorConfigStore::load_from_path(&monitors_path);
    assert_eq!(
        reloaded_off.get(&name).expect("persisted monitor off").vrr,
        VrrMode::Off
    );
}

#[test]
fn apply_monitor_set_persists_and_preserves_tearing_policy_and_capability() {
    use smithay::reexports::wayland_server::Display;
    use tempfile::TempDir;

    let tmp = TempDir::new().expect("tempdir");
    let monitors_path = tmp.path().join("monitors.toml");
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-monitor-tearing-test".to_owned(),
        Size::new(2560, 1440),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    state.monitor_store = MonitorConfigStore::load_from_path(&monitors_path);

    let primary_id = state.primary_output().expect("primary").id;
    let name = state.primary_output().expect("primary").info.name.clone();
    state
        .outputs
        .get_mut(primary_id)
        .expect("primary mut")
        .info
        .async_flip_capable = true;

    // 1. Setting tearing = Fullscreen updates OutputSummary, queues PendingOutputChange,
    //    persists monitors.toml, and preserves read-only async_flip_capable.
    let updated = state
        .apply_monitor_set(
            &name,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(TearingPolicy::Fullscreen),
        )
        .expect("set tearing fullscreen");
    assert_eq!(updated.tearing, TearingPolicy::Fullscreen);
    assert!(updated.async_flip_capable);

    let pending = state
        .take_pending_output_change()
        .expect("pending output change queued");
    assert_eq!(pending.tearing, TearingPolicy::Fullscreen);

    let reloaded = MonitorConfigStore::load_from_path(&monitors_path);
    assert_eq!(
        reloaded.get(&name).expect("persisted monitor").tearing,
        TearingPolicy::Fullscreen
    );

    // 2. Subsequent resolution/scale/position update with tearing = None MUST preserve
    //    the configured tearing policy and async_flip_capable flag.
    let resized = state
        .apply_monitor_set(
            &name,
            Some(1920),
            Some(1080),
            Some(144_000),
            Some(150),
            None,
            Some(100),
            Some(50),
            None,
            None,
            None,
            None,
        )
        .expect("resize preserving tearing");
    assert_eq!(resized.tearing, TearingPolicy::Fullscreen);
    assert!(resized.async_flip_capable);
    let pending_resize = state
        .take_pending_output_change()
        .expect("pending resize change");
    assert_eq!(pending_resize.tearing, TearingPolicy::Fullscreen);
    let reloaded_after_resize = MonitorConfigStore::load_from_path(&monitors_path);
    assert_eq!(
        reloaded_after_resize
            .get(&name)
            .expect("persisted monitor after resize")
            .tearing,
        TearingPolicy::Fullscreen
    );

    // 3. Explicitly setting tearing = Off reverts cleanly across live state and disk.
    let disabled = state
        .apply_monitor_set(
            &name,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(TearingPolicy::Off),
        )
        .expect("set tearing off");
    assert_eq!(disabled.tearing, TearingPolicy::Off);
    assert_eq!(
        state
            .take_pending_output_change()
            .expect("pending off change")
            .tearing,
        TearingPolicy::Off
    );
    let reloaded_off = MonitorConfigStore::load_from_path(&monitors_path);
    assert_eq!(
        reloaded_off.get(&name).expect("persisted off").tearing,
        TearingPolicy::Off
    );
}

#[test]
fn map_normalized_point_to_output_handles_all_eight_transforms_and_non_origin_offset() {
    // Asymmetric physical 1920x1080 panel with non-origin logical offset `(1920, -300)`.
    // On 90/270/Flipped90/Flipped270, logical size is swapped to `1080x1920`.
    let origin_x = 1920.0_f32;
    let origin_y = -300.0_f32;
    let samples = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (0.25, 0.75)];

    let cases: &[(Transform, f32, f32)] = &[
        (Transform::Normal, 1920.0, 1080.0),
        (Transform::_90, 1080.0, 1920.0),
        (Transform::_180, 1920.0, 1080.0),
        (Transform::_270, 1080.0, 1920.0),
        (Transform::Flipped, 1920.0, 1080.0),
        (Transform::Flipped90, 1080.0, 1920.0),
        (Transform::Flipped180, 1920.0, 1080.0),
        (Transform::Flipped270, 1080.0, 1920.0),
    ];

    for &(transform, lw, lh) in cases {
        let rect = Rect::new(origin_x, origin_y, lw, lh);
        let lw_f = f64::from(lw);
        let lh_f = f64::from(lh);

        for &(u, v) in &samples {
            let got = KylverState::map_normalized_point_to_output(u, v, rect, transform);
            let local_x = got.x - f64::from(origin_x);
            let local_y = got.y - f64::from(origin_y);

            // Expected local logical coordinates for each Wayland wl_output::Transform:
            let (exp_x, exp_y) = match transform {
                Transform::Normal => (u * lw_f, v * lh_f),
                Transform::_90 => ((1.0 - v) * lw_f, u * lh_f),
                Transform::_180 => ((1.0 - u) * lw_f, (1.0 - v) * lh_f),
                Transform::_270 => (v * lw_f, (1.0 - u) * lh_f),
                Transform::Flipped => ((1.0 - u) * lw_f, v * lh_f),
                Transform::Flipped90 => (v * lw_f, u * lh_f),
                Transform::Flipped180 => (u * lw_f, (1.0 - v) * lh_f),
                Transform::Flipped270 => ((1.0 - v) * lw_f, (1.0 - u) * lh_f),
            };

            assert!(
                (local_x - exp_x).abs() < 1e-9 && (local_y - exp_y).abs() < 1e-9,
                "transform {transform:?} at ({u}, {v}): got local ({local_x}, {local_y}), expected ({exp_x}, {exp_y})"
            );

            // Round-trip verification against the forward Logical -> Physical mapping used by
            // DRM/GPU/image-capture (`sx = local_x / lw`, `sy = local_y / lh`):
            let sx = local_x / lw_f;
            let sy = local_y / lh_f;
            let (rt_u, rt_v) = match transform {
                Transform::Normal => (sx, sy),
                Transform::_90 => (sy, 1.0 - sx),
                Transform::_180 => (1.0 - sx, 1.0 - sy),
                Transform::_270 => (1.0 - sy, sx),
                Transform::Flipped => (1.0 - sx, sy),
                Transform::Flipped90 => (sy, sx),
                Transform::Flipped180 => (sx, 1.0 - sy),
                Transform::Flipped270 => (1.0 - sy, 1.0 - sx),
            };
            assert!(
                (rt_u - u).abs() < 1e-9 && (rt_v - v).abs() < 1e-9,
                "forward round-trip mismatch for {transform:?}: ({u}, {v}) -> ({rt_u}, {rt_v})"
            );
        }
    }
}

#[test]
fn touch_tablet_and_absolute_pointer_follow_rotated_mapped_output() {
    use smithay::backend::input::{
        DeviceCapability, PointerMotionAbsoluteEvent, TabletToolAxisEvent, TouchDownEvent,
        TouchMotionEvent, UnusedEvent,
    };

    struct RotatedInputBackend;
    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    struct RotatedDevice(&'static str);
    impl Device for RotatedDevice {
        fn id(&self) -> String {
            self.0.to_owned()
        }
        fn name(&self) -> String {
            self.0.to_owned()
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

    #[derive(Clone, Debug)]
    struct RotatedAbsEvent {
        dev: &'static str,
        x: f64,
        y: f64,
        time_us: u64,
    }
    impl Event<RotatedInputBackend> for RotatedAbsEvent {
        fn time(&self) -> u64 {
            self.time_us
        }
        fn device(&self) -> RotatedDevice {
            RotatedDevice(self.dev)
        }
    }
    impl AbsolutePositionEvent<RotatedInputBackend> for RotatedAbsEvent {
        fn x(&self) -> f64 {
            self.x
        }
        fn y(&self) -> f64 {
            self.y
        }
        fn x_transformed(&self, width: i32) -> f64 {
            self.x * f64::from(width)
        }
        fn y_transformed(&self, height: i32) -> f64 {
            self.y * f64::from(height)
        }
    }
    impl PointerMotionAbsoluteEvent<RotatedInputBackend> for RotatedAbsEvent {}
    impl TouchEvent<RotatedInputBackend> for RotatedAbsEvent {
        fn slot(&self) -> TouchSlot {
            TouchSlot::from(Some(0))
        }
    }
    impl TouchDownEvent<RotatedInputBackend> for RotatedAbsEvent {}
    impl TouchMotionEvent<RotatedInputBackend> for RotatedAbsEvent {}
    impl TabletToolEvent<RotatedInputBackend> for RotatedAbsEvent {
        fn delta_x(&self) -> f64 {
            0.0
        }
        fn delta_y(&self) -> f64 {
            0.0
        }
        fn distance(&self) -> f64 {
            0.0
        }
        fn distance_has_changed(&self) -> bool {
            false
        }
        fn pressure(&self) -> f64 {
            0.0
        }
        fn pressure_has_changed(&self) -> bool {
            false
        }
        fn slider_position(&self) -> f64 {
            0.0
        }
        fn slider_has_changed(&self) -> bool {
            false
        }
        fn tilt_x(&self) -> f64 {
            0.0
        }
        fn tilt_x_has_changed(&self) -> bool {
            false
        }
        fn tilt_y(&self) -> f64 {
            0.0
        }
        fn tilt_y_has_changed(&self) -> bool {
            false
        }
        fn rotation(&self) -> f64 {
            0.0
        }
        fn rotation_has_changed(&self) -> bool {
            false
        }
        fn wheel_delta(&self) -> f64 {
            0.0
        }
        fn wheel_delta_discrete(&self) -> i32 {
            0
        }
        fn wheel_has_changed(&self) -> bool {
            false
        }
        fn tool(&self) -> TabletToolDescriptor {
            TabletToolDescriptor {
                tool_type: smithay::backend::input::TabletToolType::Pen,
                hardware_serial: 7,
                hardware_id_wacom: 0,
                capabilities: TabletToolCapabilities::empty(),
            }
        }
    }
    impl TabletToolAxisEvent<RotatedInputBackend> for RotatedAbsEvent {}
    impl TabletToolProximityEvent<RotatedInputBackend> for RotatedAbsEvent {
        fn state(&self) -> ProximityState {
            ProximityState::In
        }
    }
    impl TabletToolTipEvent<RotatedInputBackend> for RotatedAbsEvent {
        fn tip_state(&self) -> TabletToolTipState {
            TabletToolTipState::Down
        }
    }
    impl InputBackend for RotatedInputBackend {
        type Device = RotatedDevice;
        type KeyboardKeyEvent = UnusedEvent;
        type PointerAxisEvent = UnusedEvent;
        type PointerButtonEvent = UnusedEvent;
        type PointerMotionEvent = UnusedEvent;
        type PointerMotionAbsoluteEvent = RotatedAbsEvent;
        type GestureSwipeBeginEvent = UnusedEvent;
        type GestureSwipeUpdateEvent = UnusedEvent;
        type GestureSwipeEndEvent = UnusedEvent;
        type GesturePinchBeginEvent = UnusedEvent;
        type GesturePinchUpdateEvent = UnusedEvent;
        type GesturePinchEndEvent = UnusedEvent;
        type GestureHoldBeginEvent = UnusedEvent;
        type GestureHoldEndEvent = UnusedEvent;
        type TouchDownEvent = RotatedAbsEvent;
        type TouchUpEvent = UnusedEvent;
        type TouchMotionEvent = RotatedAbsEvent;
        type TouchCancelEvent = UnusedEvent;
        type TouchFrameEvent = UnusedEvent;
        type TabletToolAxisEvent = RotatedAbsEvent;
        type TabletToolProximityEvent = RotatedAbsEvent;
        type TabletToolTipEvent = RotatedAbsEvent;
        type TabletToolButtonEvent = UnusedEvent;
        type SwitchToggleEvent = UnusedEvent;
        type SpecialEvent = UnusedEvent;
    }

    let display: smithay::reexports::wayland_server::Display<KylverState> =
        smithay::reexports::wayland_server::Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-rotated-abs-input-test".to_owned(),
        Size::new(1920, 1080),
        false,
        None,
        None,
        None,
    )
    .expect("state");
    let _dp1_id = state.add_output(OutputSummary {
        name: "ROT-DP-1".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 0,
        y: 0,
        transform: 0,
        ..OutputSummary::default()
    });
    // Secondary portrait output rotated 90° CCW (`transform = 1`) at non-origin `(1920, 100)`:
    // physical 1920x1080 -> logical 1080x1920.
    let dp2_id = state.add_output(OutputSummary {
        name: "ROT-DP-2".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 1920,
        y: 100,
        transform: 1,
        ..OutputSummary::default()
    });

    let mapped_ctx = InputDeviceContext {
        mapped_output: Some("ROT-DP-2".to_owned()),
        ..InputDeviceContext::default()
    };
    let ev = RotatedAbsEvent {
        dev: "abs-dev",
        x: 0.25,
        y: 0.75,
        time_us: 10_000,
    };
    // For Rotate90 on 1080x1920 at (1920, 100):
    // local_x = (1 - 0.75) * 1080 = 270.0 -> global_x = 1920 + 270 = 2190.0
    // local_y = 0.25 * 1920 = 480.0       -> global_y = 100 + 480 = 580.0
    let mapped = state.map_absolute_event_to_logical(&ev, Some("ROT-DP-2"));
    assert!((mapped.x - 2190.0).abs() < 1e-6);
    assert!((mapped.y - 580.0).abs() < 1e-6);

    // TabletToolAxis routes through map_absolute_event_to_logical and updates pointer_location.
    state.handle_input_event_with_device_context::<RotatedInputBackend>(
        InputEvent::TabletToolAxis { event: ev.clone() },
        Some(&mapped_ctx),
    );
    assert!(
        (state.pointer_location.x - 2190.0).abs() < 1e-6
            && (state.pointer_location.y - 580.0).abs() < 1e-6,
        "TabletToolAxis on rotated ROT-DP-2 must land at (2190, 580), got {:?}",
        state.pointer_location
    );

    // PointerMotionAbsolute with mapped_output routes through map_absolute_event_to_logical.
    let ev_abs = RotatedAbsEvent {
        dev: "abs-ptr",
        x: 0.5,
        y: 0.25,
        time_us: 20_000,
    };
    // local_x = (1 - 0.25) * 1080 = 810.0 -> global_x = 1920 + 810 = 2730.0
    // local_y = 0.5 * 1920 = 960.0        -> global_y = 100 + 960 = 1060.0
    state.handle_input_event_with_device_context::<RotatedInputBackend>(
        InputEvent::PointerMotionAbsolute { event: ev_abs },
        Some(&mapped_ctx),
    );
    assert!(
        (state.pointer_location.x - 2730.0).abs() < 1e-6
            && (state.pointer_location.y - 1060.0).abs() < 1e-6,
        "PointerMotionAbsolute on rotated ROT-DP-2 must land at (2730, 1060), got {:?}",
        state.pointer_location
    );

    // Reconfigure ROT-DP-2 to 270° CCW (`transform = 3`) and verify map + TouchDown dispatch.
    let mut dp2_rot270 = state.outputs.get(dp2_id).expect("dp2").info.clone();
    dp2_rot270.transform = 3; // Transform::_270
    state
        .reconfigure_output(dp2_id, dp2_rot270)
        .expect("rotate ROT-DP-2 to 270");
    let mapped_270 = state.map_absolute_event_to_logical(&ev, Some("ROT-DP-2"));
    // For Rotate270 on 1080x1920 at (1920, 100):
    // local_x = 0.75 * 1080 = 810.0       -> global_x = 1920 + 810 = 2730.0
    // local_y = (1 - 0.25) * 1920 = 1440  -> global_y = 100 + 1440 = 1540.0
    assert!(
        (mapped_270.x - 2730.0).abs() < 1e-6 && (mapped_270.y - 1540.0).abs() < 1e-6,
        "Transform::_270 on ROT-DP-2 must land at (2730, 1540), got {mapped_270:?}"
    );
    state.handle_input_event_with_device_context::<RotatedInputBackend>(
        InputEvent::TouchDown { event: ev },
        Some(&mapped_ctx),
    );
}
