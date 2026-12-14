use super::wayland_harness::ConnectedTestClient;
use super::*;

#[test]
fn pointer_obstructed_above_windows_uses_panel_output_local_coords_on_secondary_monitor() {
    use kylver_core::{OutputId, Size};
    use kylver_protocol::{
        ipc::OutputSummary,
        wayland::client::kylver_shell_manager_v1::{
            PanelLayer as ClientLayer, PanelRole as ClientRole,
        },
    };
    use smithay::reexports::wayland_server::Display;

    use crate::state::KylverState;

    let mut display: Display<KylverState> = Display::new().expect("create Display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-drm-secondary-panel-test".to_owned(),
        Size::new(1920, 1080),
        false,
        None,
        None,
        None,
    )
    .expect("create KylverState");
    let out2_id = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 1920,
        y: 0,
        ..OutputSummary::default()
    });
    assert_eq!(out2_id, OutputId(2));

    let mut client = ConnectedTestClient::connect_trusted_shell(&mut display, &mut state);
    let wl_out2 = client
        .state
        .outputs
        .iter()
        .find(|(id, _)| client.state.output_names.get(id).map(String::as_str) == Some("DP-2"))
        .map(|(_, o)| o.clone())
        .expect("wl_output for DP-2");
    let compositor = client.state.compositor.clone().expect("wl_compositor");
    let manager = client
        .state
        .shell_manager
        .clone()
        .expect("kylver_shell_manager_v1");

    let surf = compositor.create_surface(&client.qh, ());
    let panel = manager.create_panel(
        &surf,
        Some(&wl_out2),
        ClientRole::Bar,
        ClientLayer::Bar,
        "bar:DP-2".to_owned(),
        &client.qh,
        (),
    );
    panel.set_geometry(0, 0, 1920, 36);
    panel.set_visible(1);
    surf.commit();
    client.pump(&mut display, &mut state);

    state.pointer_location = (100.0, 18.0).into();
    let on_primary = pointer_obstructed_above_windows(&state);
    state.pointer_location = (2020.0, 18.0).into();
    let on_bar = pointer_obstructed_above_windows(&state);
    state.pointer_location = (2020.0, 200.0).into();
    let below_bar = pointer_obstructed_above_windows(&state);
    assert_eq!((on_primary, on_bar, below_bar), (false, true, false));
}

fn base_pointer_motion_context() -> PointerMotionCommitContext {
    PointerMotionCommitContext {
        is_pointer_motion: true,
        woke_dpms: false,
        ssd_hover_changed: false,
        active_grab: false,
        overview_active: false,
        dnd_active: false,
        pointer_constraint_active: false,
        state_needs_redraw: false,
        focused_window_changed: false,
        focused_output_changed: false,
        cursor_owner_output_changed: false,
        vt_switch_pending: false,
    }
}

fn base_cursor_motion_snapshot(fb: framebuffer::Handle) -> OutputCursorMotionSnapshot {
    use smithay::utils::Transform;

    OutputCursorMotionSnapshot {
        is_active_output: true,
        is_mirror: false,
        is_legacy: false,
        pointer_on_this_output: true,
        was_hw_cursor_active: true,
        is_hw_cursor_active: true,
        needs_modeset_or_first_frame: false,
        vblank_pending: false,
        already_needs_redraw: false,
        atomic_cursor_move_supported: true,
        tracker: AtomicCursorPlaneTracker {
            available: true,
            active: true,
            plane_attached: true,
        },
        current_atomic: Some((fb, (320, 180), (4, 6), Transform::Normal)),
        last_applied_atomic: Some((fb, (300, 180), (4, 6), Transform::Normal)),
    }
}

fn test_fb_handle(id: u32) -> framebuffer::Handle {
    framebuffer::Handle::from(NonZeroU32::new(id).expect("non-zero fb"))
}

fn active_attached_tracker() -> AtomicCursorPlaneTracker {
    let mut tracker = AtomicCursorPlaneTracker::default();
    tracker.mark_ready();
    tracker.set_active(true);
    tracker.mark_atomic_commit_applied();
    tracker
}

#[test]
fn pointer_motion_commit_context_gates_cursor_plane_only_path() {
    let base = base_pointer_motion_context();
    assert!(should_use_cursor_plane_only_commit(base));

    let mutations: [fn(&mut PointerMotionCommitContext); 12] = [
        |c| c.is_pointer_motion = false,
        |c| c.woke_dpms = true,
        |c| c.ssd_hover_changed = true,
        |c| c.active_grab = true,
        |c| c.overview_active = true,
        |c| c.dnd_active = true,
        |c| c.pointer_constraint_active = true,
        |c| c.state_needs_redraw = true,
        |c| c.focused_window_changed = true,
        |c| c.focused_output_changed = true,
        |c| c.cursor_owner_output_changed = true,
        |c| c.vt_switch_pending = true,
    ];
    for (idx, mutate) in mutations.into_iter().enumerate() {
        let mut case = base;
        mutate(&mut case);
        assert!(
            !should_use_cursor_plane_only_commit(case),
            "case {idx} must require redraw"
        );
    }
}

#[test]
fn plan_output_cursor_motion_commit_covers_atomic_moves_and_fallbacks() {
    use smithay::utils::Transform;

    let fb1 = test_fb_handle(201);
    let base = base_cursor_motion_snapshot(fb1);

    assert_eq!(
        plan_output_cursor_motion_commit(base),
        PointerMotionCommitPlan::AtomicCursorPlaneMove { origin: (316, 174) }
    );
    assert_eq!(
        plan_output_cursor_motion_commit(OutputCursorMotionSnapshot {
            current_atomic: Some((fb1, (2, 1), (8, 10), Transform::Normal)),
            ..base
        }),
        PointerMotionCommitPlan::AtomicCursorPlaneMove { origin: (-6, -9) }
    );
    assert_eq!(
        plan_output_cursor_motion_commit(OutputCursorMotionSnapshot {
            current_atomic: Some((fb1, (300, 180), (4, 6), Transform::Normal)),
            ..base
        }),
        PointerMotionCommitPlan::NoOp
    );

    let fallback_mutations: [fn(&mut OutputCursorMotionSnapshot); 9] = [
        |s| s.current_atomic = Some((test_fb_handle(202), (320, 180), (4, 6), Transform::Normal)),
        |s| s.current_atomic = Some((test_fb_handle(201), (320, 180), (4, 6), Transform::_90)),
        |s| s.is_hw_cursor_active = false,
        |s| s.was_hw_cursor_active = false,
        |s| s.tracker.plane_attached = false,
        |s| s.needs_modeset_or_first_frame = true,
        |s| s.atomic_cursor_move_supported = false,
        |s| s.vblank_pending = true,
        |s| s.already_needs_redraw = true,
    ];
    for (idx, mutate) in fallback_mutations.into_iter().enumerate() {
        let mut snap = base;
        mutate(&mut snap);
        assert_eq!(
            plan_output_cursor_motion_commit(snap),
            PointerMotionCommitPlan::FallbackNeedsRedraw,
            "atomic fallback case {idx}"
        );
    }
}

#[test]
fn plan_output_cursor_motion_commit_covers_non_owner_inactive_mirror_and_legacy() {
    let base = base_cursor_motion_snapshot(test_fb_handle(201));
    let check = |mutate: fn(&mut OutputCursorMotionSnapshot), expected| {
        let mut snap = base;
        mutate(&mut snap);
        assert_eq!(plan_output_cursor_motion_commit(snap), expected);
    };

    check(
        |s| {
            s.pointer_on_this_output = false;
            s.was_hw_cursor_active = false;
            s.is_hw_cursor_active = false;
            s.tracker = AtomicCursorPlaneTracker {
                available: true,
                active: false,
                plane_attached: false,
            };
            s.last_applied_atomic = None;
        },
        PointerMotionCommitPlan::NoOp,
    );
    check(
        |s| {
            s.pointer_on_this_output = false;
            s.was_hw_cursor_active = false;
            s.is_hw_cursor_active = false;
            s.tracker.active = false;
        },
        PointerMotionCommitPlan::FallbackNeedsRedraw,
    );
    check(
        |s| s.is_active_output = false,
        PointerMotionCommitPlan::NoOp,
    );
    check(
        |s| s.is_mirror = true,
        PointerMotionCommitPlan::FallbackNeedsRedraw,
    );
    check(
        |s| {
            s.is_mirror = true;
            s.pointer_on_this_output = false;
        },
        PointerMotionCommitPlan::NoOp,
    );
    check(
        |s| {
            s.is_legacy = true;
            s.atomic_cursor_move_supported = false;
        },
        PointerMotionCommitPlan::NoOp,
    );
    check(
        |s| {
            s.is_legacy = true;
            s.is_hw_cursor_active = false;
        },
        PointerMotionCommitPlan::FallbackNeedsRedraw,
    );
    check(
        |s| {
            s.is_legacy = true;
            s.pointer_on_this_output = false;
            s.was_hw_cursor_active = false;
            s.is_hw_cursor_active = false;
        },
        PointerMotionCommitPlan::NoOp,
    );
}

mod cursor_drm_mock {
    use std::{
        cell::RefCell,
        fs::File,
        io,
        os::fd::{AsFd, BorrowedFd},
    };

    use smithay::reexports::drm::{
        Device as BasicDrmDevice,
        control::{AtomicCommitFlags, Device as ControlDevice, atomic::AtomicModeReq},
    };

    #[derive(Default)]
    pub(super) struct MockCursorDrmState {
        pub(super) commits: Vec<u32>,
        pub(super) next_error: Option<i32>,
    }

    pub(super) struct MockCursorDrmDevice {
        dummy_fd: File,
        pub(super) state: RefCell<MockCursorDrmState>,
    }

    impl MockCursorDrmDevice {
        pub(super) fn new() -> Self {
            Self {
                dummy_fd: File::open("/dev/null").expect("open /dev/null for mock DRM fd"),
                state: RefCell::new(MockCursorDrmState::default()),
            }
        }
    }

    impl AsFd for MockCursorDrmDevice {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.dummy_fd.as_fd()
        }
    }
    impl BasicDrmDevice for MockCursorDrmDevice {}
    impl ControlDevice for MockCursorDrmDevice {
        fn atomic_commit(&self, flags: AtomicCommitFlags, _req: AtomicModeReq) -> io::Result<()> {
            let mut st = self.state.borrow_mut();
            st.commits.push(flags.bits());
            if let Some(errno) = st.next_error.take() {
                return Err(io::Error::from_raw_os_error(errno));
            }
            Ok(())
        }
    }
}

#[test]
fn submit_drm_cursor_plane_move_uses_nonblock_only_and_handles_ebusy_and_errors() {
    use std::io;

    use cursor_drm_mock::MockCursorDrmDevice;
    use smithay::{
        backend::drm::DrmError, reexports::drm::control::AtomicCommitFlags, utils::Transform,
    };

    let drm = MockCursorDrmDevice::new();
    let plane = plane::Handle::from(NonZeroU32::new(77).expect("non-zero plane"));
    let props = DrmCursorPlaneAtomicProps {
        crtc_x: Some(property::Handle::from(NonZeroU32::new(10).expect("CRTC_X"))),
        crtc_y: Some(property::Handle::from(NonZeroU32::new(11).expect("CRTC_Y"))),
    };
    let fb = test_fb_handle(301);
    let tracker = active_attached_tracker();
    let mut last = Some((fb, (100, 100), (4, 6), Transform::Normal));

    let missing_err =
        submit_drm_cursor_plane_move(&drm, plane, DrmCursorPlaneAtomicProps::default(), (96, 94))
            .expect_err("missing CRTC_X/CRTC_Y must fail");
    assert_eq!(
        (missing_err.kind(), drm.state.borrow().commits.is_empty()),
        (io::ErrorKind::Unsupported, true)
    );

    let moved = Some((fb, (140, 120), (4, 6), Transform::Normal));
    assert!(atomic_cursor_has_pending_update(
        false, tracker, moved, last
    ));
    submit_drm_cursor_plane_move(&drm, plane, props, (136, 114)).expect("move");
    last = moved;
    let flags = drm.state.borrow().commits[0];
    let disallowed = (AtomicCommitFlags::PAGE_FLIP_EVENT
        | AtomicCommitFlags::ALLOW_MODESET
        | AtomicCommitFlags::PAGE_FLIP_ASYNC)
        .bits();
    assert_eq!(
        (
            atomic_cursor_has_pending_update(false, tracker, moved, last),
            flags,
            flags & disallowed,
        ),
        (false, AtomicCommitFlags::NONBLOCK.bits(), 0)
    );

    submit_drm_cursor_plane_move(&drm, plane, props, (-4, -6)).expect("negative origin");
    drm.state.borrow_mut().next_error = Some(16);
    let next_moved = Some((fb, (200, 150), (4, 6), Transform::Normal));
    let ebusy = submit_drm_cursor_plane_move(&drm, plane, props, (196, 144)).expect_err("EBUSY");
    assert_eq!(
        (
            is_io_error_busy(&ebusy),
            is_io_error_busy(&io::Error::new(io::ErrorKind::ResourceBusy, "busy")),
            atomic_cursor_has_pending_update(false, tracker, next_moved, last),
        ),
        (true, true, true)
    );

    drm.state.borrow_mut().next_error = Some(22);
    let einval = submit_drm_cursor_plane_move(&drm, plane, props, (196, 144)).expect_err("EINVAL");
    assert_eq!(
        (
            is_io_error_busy(&einval),
            is_drm_error_busy(&DrmError::DeviceInactive)
        ),
        (false, false)
    );
}
