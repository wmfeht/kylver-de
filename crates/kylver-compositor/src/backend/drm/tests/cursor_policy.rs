// SPDX-License-Identifier: MIT

use super::*;

fn cursor_caps_64() -> HardwareCursorCaps {
    HardwareCursorCaps {
        max_width: 64,
        max_height: 64,
        supports_argb8888: true,
    }
}

fn test_plane(id: u32) -> plane::Handle {
    plane::Handle::from(NonZeroU32::new(id).expect("non-zero plane"))
}

fn test_fb(id: u32) -> framebuffer::Handle {
    framebuffer::Handle::from(NonZeroU32::new(id).expect("non-zero fb"))
}

fn map_point_on_1080p(pt: (f64, f64), scale: f64, output_transform: OutputTransform) -> (i32, i32) {
    let physical_size = if scale >= 2.0 {
        (3840, 2160)
    } else {
        (1920, 1080)
    };
    map_point_logical_to_physical(LogicalPointTransform {
        local_x: pt.0,
        local_y: pt.1,
        scale,
        physical_size,
        output_transform,
    })
}

fn xcursor_frame(size_and_hot: (u32, (u32, u32)), bgra: [u8; 4]) -> SyntheticXcursorFrame {
    SyntheticXcursorFrame {
        nominal: size_and_hot.0,
        w: size_and_hot.0,
        h: size_and_hot.0,
        xhot: size_and_hot.1.0,
        yhot: size_and_hot.1.1,
        bgra,
    }
}

fn plan_default_named(
    cache: &mut CursorThemeCache,
    scale_and_pos: (u32, (i32, i32)),
) -> (HardwareCursorPlan, (u32, u32, i32, i32)) {
    let caps = cursor_caps_64();
    plan_named_cursor_for_scale(
        cache,
        &caps,
        NamedCursorPlanQuery {
            icon: CursorIcon::Default,
            scale_120: scale_and_pos.0,
            pre_rotate: OutputTransform::Normal,
            available: true,
            pointer_pos: scale_and_pos.1,
        },
    )
}

fn normal_cursor_plane_state(
    tracker: AtomicCursorPlaneTracker,
    handle: plane::Handle,
    fb: framebuffer::Handle,
    pos_and_hot: ((i32, i32), (i32, i32)),
) -> Option<smithay::backend::drm::PlaneState<'static>> {
    build_atomic_cursor_plane_state(AtomicCursorPlaneSpec {
        tracker,
        handle,
        fb_and_size: Some((fb, 64, 64)),
        target_pos: pos_and_hot.0,
        target_hotspot: pos_and_hot.1,
        transform: smithay::utils::Transform::Normal,
    })
}

fn classify_basic(
    status: &CursorImageStatus,
    flags: (bool, bool),
    named_spec: Option<(u32, u32, i32, i32)>,
) -> HardwareCursorSource {
    classify_cursor_status(
        status,
        CursorStatusClassifyInput {
            force_default_cursor: flags.0,
            pointer_locked: flags.1,
            named_spec,
            surface_info: None,
        },
    )
}

#[test]
fn argb8888_cursor_packing_bounds_default_sprite_in_64x64_with_transparent_surround() {
    let sprite = default_cursor_rgba();
    let src_w = u32::try_from(CURSOR_WIDTH).expect("positive cursor width");
    let src_h = u32::try_from(CURSOR_HEIGHT).expect("positive cursor height");
    let caps = cursor_caps_64();
    let (dst_w, dst_h, dst_pitch) = (caps.max_width, caps.max_height, 320_u32);
    let mut dst = vec![0xAA_u8; (dst_pitch * dst_h) as usize];

    pack_rgba_to_argb8888_cursor(
        &sprite,
        &mut dst,
        CursorPackSpec {
            src_w,
            src_h,
            dst_w,
            dst_h,
            dst_pitch,
        },
    )
    .expect("pack default 16x22 pointer sprite into 64x64 ARGB8888 cursor buffer");
    assert_eq!(&dst[0..4], &[20, 14, 11, 255]);
    for y in 0..dst_h {
        for x in 0..dst_w {
            if x >= src_w || y >= src_h {
                let off = (y * dst_pitch + x * 4) as usize;
                assert_eq!(&dst[off..off + 4], &[0, 0, 0, 0]);
            }
        }
    }

    let mut small_dst = vec![0xFF_u8; 4 * 4 * 4];
    pack_rgba_to_argb8888_cursor(
        &[255_u8, 100, 50, 128],
        &mut small_dst,
        CursorPackSpec {
            src_w: 1,
            src_h: 1,
            dst_w: 4,
            dst_h: 4,
            dst_pitch: 16,
        },
    )
    .expect("pack semi-transparent 1x1 pixel");
    let expected = [
        ((50_u16 * 128 + 127) / 255) as u8,
        ((100_u16 * 128 + 127) / 255) as u8,
        ((255_u16 * 128 + 127) / 255) as u8,
        128,
    ];
    assert_eq!(
        (&small_dst[0..4], &small_dst[4..8]),
        (expected.as_slice(), [0, 0, 0, 0].as_slice())
    );
    assert!(
        pack_rgba_to_argb8888_cursor(
            &vec![0_u8; (65 * 16 * 4) as usize],
            &mut dst,
            CursorPackSpec {
                src_w: 65,
                src_h: 16,
                dst_w,
                dst_h,
                dst_pitch,
            },
        )
        .is_err()
    );
}

#[test]
fn hardware_cursor_policy_handles_default_named_and_hidden_cursors() {
    let caps = cursor_caps_64();
    let default_status = CursorImageStatus::default_named();
    let default_src = classify_basic(&default_status, (false, false), None);
    assert_eq!(
        (
            default_src,
            plan_hardware_cursor(&caps, true, default_src, (640, 360))
        ),
        (
            HardwareCursorSource::DefaultOrNamed {
                width: 16,
                height: 22,
                hotspot_x: 0,
                hotspot_y: 0,
            },
            use_hw_plan((640, 360), (0, 0)),
        )
    );

    let named = classify_basic(
        &CursorImageStatus::Named(CursorIcon::Pointer),
        (false, false),
        Some((24, 24, 7, 5)),
    );
    assert_eq!(
        plan_hardware_cursor(&caps, true, named, (100, 200)),
        use_hw_plan((100, 200), (7, 5))
    );

    let hidden = classify_basic(&CursorImageStatus::Hidden, (false, false), None);
    let locked = classify_basic(&default_status, (false, true), None);
    let forced = classify_basic(&CursorImageStatus::Hidden, (true, true), None);
    assert_eq!(
        (
            hidden,
            plan_hardware_cursor(&caps, true, hidden, (640, 360)),
            plan_hardware_cursor(&caps, true, locked, (640, 360)),
            plan_hardware_cursor(&caps, true, forced, (320, 240)),
        ),
        (
            HardwareCursorSource::Hidden,
            HardwareCursorPlan::HideHardware,
            HardwareCursorPlan::HideHardware,
            use_hw_plan((320, 240), (0, 0)),
        )
    );
}

#[test]
fn hardware_cursor_policy_handles_surface_and_unavailable_fallbacks() {
    let caps = cursor_caps_64();
    let default_src = HardwareCursorSource::DefaultOrNamed {
        width: 16,
        height: 22,
        hotspot_x: 0,
        hotspot_y: 0,
    };
    let make_surf = |size, hot: (i32, i32), can_upload| HardwareCursorSource::Surface {
        width: size,
        height: size,
        hotspot_x: hot.0,
        hotspot_y: hot.1,
        is_argb8888: true,
        can_upload_to_dumb: can_upload,
    };
    assert_eq!(
        (
            plan_hardware_cursor(&caps, true, make_surf(128, (4, 4), true), (500, 500)),
            plan_hardware_cursor(&caps, true, make_surf(32, (2, 2), false), (500, 500)),
            plan_hardware_cursor(&caps, true, make_surf(32, (4, 6), true), (500, 500)),
            plan_hardware_cursor(&caps, false, default_src, (640, 360)),
        ),
        (
            HardwareCursorPlan::FallbackSoftware,
            HardwareCursorPlan::FallbackSoftware,
            HardwareCursorPlan::UseHardware {
                x: 500,
                y: 500,
                hotspot_x: 4,
                hotspot_y: 6,
            },
            HardwareCursorPlan::FallbackSoftware,
        )
    );
}

#[test]
fn atomic_cursor_error_fallback_emits_disable_plane_state_until_commit_applied() {
    let (handle, fb) = (test_plane(41), test_fb(77));
    let mut tracker = AtomicCursorPlaneTracker::default();
    tracker.mark_ready();
    tracker.set_active(true);

    let cfg = normal_cursor_plane_state(tracker, handle, fb, ((200, 150), (4, 6)))
        .expect("active cursor")
        .config
        .expect("active cursor config");
    tracker.mark_atomic_commit_applied();
    assert_eq!(
        (
            (cfg.dst.loc.x, cfg.dst.loc.y),
            cursor_plane_origin((200, 150), (4, 6)),
            tracker.plane_attached,
        ),
        ((196, 144), (196, 144), true)
    );

    tracker.disable_after_atomic_error();
    let disable_state = normal_cursor_plane_state(tracker, handle, fb, ((200, 150), (4, 6)))
        .expect("error fallback must emit disable PlaneState");
    assert_eq!(
        (
            tracker.is_active(),
            tracker.plane_attached,
            disable_state.handle,
            disable_state.config.is_none(),
        ),
        (false, true, handle, true)
    );

    tracker.mark_atomic_commit_applied();
    assert_eq!(
        (
            tracker.plane_attached,
            normal_cursor_plane_state(tracker, handle, fb, ((200, 150), (4, 6))).is_none(),
        ),
        (false, true)
    );
}

fn ready_tracker() -> AtomicCursorPlaneTracker {
    let mut t = AtomicCursorPlaneTracker::default();
    t.mark_ready();
    t
}

#[test]
fn multi_output_hardware_cursor_activates_strictly_on_pointer_containing_output() {
    let (out_left, out_right) = (OutputId(1), OutputId(2));
    let rect = |x, w, h| Rect::new(x, 0.0, w, h);
    let outputs = vec![
        (out_left, rect(0.0, 1920.0, 1080.0), true, false),
        (out_right, rect(1920.0, 1280.0, 720.0), true, false),
        (OutputId(3), rect(0.0, 1920.0, 1080.0), true, true),
        (OutputId(4), rect(3200.0, 1920.0, 1080.0), false, false),
    ];
    let (left_plane, right_plane) = (test_plane(51), test_plane(52));
    let (left_fb, right_fb) = (test_fb(81), test_fb(82));
    let (mut left_t, mut right_t) = (ready_tracker(), ready_tracker());

    assert_eq!(
        select_cursor_owner_output(&outputs, (500.0, 300.0).into()),
        Some(out_left)
    );
    left_t.set_active(true);
    let left_pos = map_point_on_1080p((500.0, 300.0), 1.0, OutputTransform::Normal);
    let left_active =
        normal_cursor_plane_state(left_t, left_plane, left_fb, (left_pos, (0, 0))).expect("left");
    let right_detached =
        normal_cursor_plane_state(right_t, right_plane, right_fb, ((0, 0), (0, 0)));
    left_t.mark_atomic_commit_applied();
    assert_eq!(
        (
            left_active.config.is_some(),
            right_detached.is_none(),
            left_t.plane_attached
        ),
        (true, true, true)
    );

    let p_right = Point::<f64, Logical>::from((2120.0, 100.0));
    left_t.set_active(false);
    right_t.set_active(true);
    let left_disable = normal_cursor_plane_state(left_t, left_plane, left_fb, ((500, 300), (0, 0)))
        .expect("disable");
    left_t.mark_atomic_commit_applied();
    let right_phys = map_point_on_1080p(
        (p_right.x - 1920.0, p_right.y),
        1.5,
        OutputTransform::Normal,
    );
    let right_cfg = normal_cursor_plane_state(right_t, right_plane, right_fb, (right_phys, (6, 8)))
        .expect("right")
        .config
        .expect("right config");
    assert_eq!(
        (
            select_cursor_owner_output(&outputs, p_right),
            left_disable.config.is_none(),
            left_t.plane_attached,
            right_phys,
            (right_cfg.dst.loc.x, right_cfg.dst.loc.y),
            select_cursor_owner_output(&outputs, (3300.0, 200.0).into()),
        ),
        (Some(out_right), true, false, (300, 150), (294, 142), None)
    );
}

fn use_hw_plan(pos: (i32, i32), hot: (i32, i32)) -> HardwareCursorPlan {
    HardwareCursorPlan::UseHardware {
        x: pos.0,
        y: pos.1,
        hotspot_x: hot.0,
        hotspot_y: hot.1,
    }
}

fn test_cursor_sprite(size: (u32, u32), hot: (i32, i32)) -> crate::cursor_theme::CursorSprite {
    crate::cursor_theme::CursorSprite {
        width: size.0,
        height: size.1,
        hotspot_x: hot.0,
        hotspot_y: hot.1,
        logical_width: size.0,
        logical_height: size.1,
        logical_hotspot_x: hot.0,
        logical_hotspot_y: hot.1,
        scale_120: 120,
        rgba8_premul: vec![0; (size.0 * size.1 * 4) as usize],
        argb8888_premul: vec![0; (size.0 * size.1 * 4) as usize],
    }
}

#[test]
fn plane_rotation_support_check_vs_prerotate_fallback_and_cursor_hotspot_transform() {
    use smithay::utils::Transform;

    let hw = [
        OutputTransform::Normal,
        OutputTransform::Rotate90,
        OutputTransform::Rotate180,
        OutputTransform::Rotate270,
    ];
    let no_rot = [OutputTransform::Normal];
    assert_eq!(
        (
            resolve_plane_transform_for_buffer(
                OutputTransform::Rotate90,
                OutputTransform::Rotate90,
                &hw
            ),
            resolve_plane_transform_for_buffer(
                OutputTransform::Normal,
                OutputTransform::Rotate90,
                &hw
            ),
            resolve_plane_transform_for_buffer(
                OutputTransform::Normal,
                OutputTransform::Rotate270,
                &no_rot
            ),
            map_point_on_1080p((100.0, 200.0), 1.0, OutputTransform::Rotate90),
            map_point_on_1080p((100.0, 200.0), 1.0, OutputTransform::Rotate180),
        ),
        (
            PlaneTransformPlan {
                kms_transform: Transform::Normal,
                pre_rotate: OutputTransform::Normal
            },
            PlaneTransformPlan {
                kms_transform: Transform::_90,
                pre_rotate: OutputTransform::Normal
            },
            PlaneTransformPlan {
                kms_transform: Transform::Normal,
                pre_rotate: OutputTransform::Rotate270
            },
            (200, 980),
            (1820, 880),
        )
    );

    let sprite = test_cursor_sprite((16, 22), (3, 5));
    let (r90, r270) = (
        sprite.transformed(OutputTransform::Rotate90),
        sprite.transformed(OutputTransform::Rotate270),
    );
    let map_hot = |kms_transform| {
        map_buffer_hotspot_for_transform(BufferHotspotTransform {
            hotspot: (3, 5),
            buffer_size: (16, 22),
            kms_transform,
        })
    };
    assert_eq!(
        (
            (r90.hotspot_x, r90.hotspot_y),
            (r270.hotspot_x, r270.hotspot_y)
        ),
        (map_hot(Transform::_90), map_hot(Transform::_270))
    );
}

#[test]
fn hardware_cursor_rotation_fallback_preserves_availability_and_swaps_nonsquare_dst_axes() {
    use smithay::utils::Transform;

    let (handle, fb) = (test_plane(61), test_fb(91));
    let mut tracker = AtomicCursorPlaneTracker::default();
    tracker.mark_ready();
    tracker.set_active(true);

    let dst_for = |transform| {
        let cfg = build_atomic_cursor_plane_state(AtomicCursorPlaneSpec {
            tracker,
            handle,
            fb_and_size: Some((fb, 64, 32)),
            target_pos: (400, 300),
            target_hotspot: (2, 4),
            transform,
        })
        .expect("cursor plane state")
        .config
        .expect("cursor config");
        (cfg.dst.size.w, cfg.dst.size.h)
    };
    assert_eq!(
        (
            dst_for(Transform::Normal),
            dst_for(Transform::_90),
            dst_for(Transform::_270),
        ),
        ((64, 32), (32, 64), (32, 64))
    );

    let mut supported = vec![
        OutputTransform::Normal,
        OutputTransform::Rotate90,
        OutputTransform::Rotate180,
        OutputTransform::Rotate270,
    ];
    let downgraded = downgrade_cursor_transform_support(&mut supported, Transform::_90);
    let plan = resolve_plane_transform_for_buffer(
        OutputTransform::Normal,
        OutputTransform::Rotate90,
        &supported,
    );
    let repeat_downgrade = downgrade_cursor_transform_support(&mut supported, Transform::Normal);
    assert_eq!(
        (
            downgraded,
            supported,
            tracker.available,
            plan,
            repeat_downgrade
        ),
        (
            true,
            vec![OutputTransform::Normal],
            true,
            PlaneTransformPlan {
                kms_transform: Transform::Normal,
                pre_rotate: OutputTransform::Rotate90,
            },
            false,
        )
    );
}

#[test]
fn atomic_cursor_pending_update_detects_motion_hotspot_fb_transform_and_clears_on_commit() {
    use smithay::utils::Transform;

    let (fb1, fb2) = (test_fb(101), test_fb(102));
    let mut tracker = AtomicCursorPlaneTracker::default();
    tracker.mark_ready();

    let state_a = Some((fb1, (10, 20), (2, 3), Transform::Normal));
    let hidden_pending = atomic_cursor_has_pending_update(
        false,
        tracker,
        Some((fb1, (10, 20), (0, 0), Transform::Normal)),
        None,
    );
    tracker.set_active(true);
    let attach_pending = atomic_cursor_has_pending_update(false, tracker, state_a, None);
    tracker.mark_atomic_commit_applied();
    let stationary = atomic_cursor_has_pending_update(false, tracker, state_a, state_a);
    assert_eq!(
        (hidden_pending, attach_pending, stationary),
        (false, true, false)
    );

    let moved = Some((fb1, (14, 20), (2, 3), Transform::Normal));
    let cases = [
        (moved, state_a, true),
        (moved, moved, false),
        (
            Some((fb1, (14, 20), (8, 8), Transform::Normal)),
            moved,
            true,
        ),
        (
            Some((fb2, (14, 20), (2, 3), Transform::Normal)),
            moved,
            true,
        ),
        (Some((fb1, (14, 20), (2, 3), Transform::_90)), moved, true),
    ];
    for (cur, last, expected) in cases {
        assert_eq!(
            atomic_cursor_has_pending_update(false, tracker, cur, last),
            expected
        );
    }

    tracker.set_active(false);
    let detach = atomic_cursor_has_pending_update(false, tracker, moved, moved);
    tracker.mark_atomic_commit_applied();
    let detached = atomic_cursor_has_pending_update(false, tracker, moved, None);
    tracker.set_active(true);
    let legacy = atomic_cursor_has_pending_update(
        true,
        tracker,
        Some((fb2, (14, 20), (2, 3), Transform::Normal)),
        None,
    );
    assert_eq!((detach, detached, legacy), (true, false, false));
}

fn write_alpha_beta_themes(root: &std::path::Path) {
    write_synthetic_xcursor_theme(
        root,
        "theme_alpha",
        &[
            xcursor_frame((24, (3, 2)), [0, 0, 255, 255]),
            xcursor_frame((48, (6, 4)), [0, 255, 0, 255]),
        ],
    );
    write_synthetic_xcursor_theme(
        root,
        "theme_beta",
        &[
            xcursor_frame((32, (5, 7)), [255, 0, 0, 255]),
            xcursor_frame((64, (10, 14)), [255, 255, 0, 255]),
        ],
    );
}

#[test]
fn drm_hardware_cursor_reloads_on_generation_change_and_scales_physical_hotspot() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write_alpha_beta_themes(tmp.path());

    let mut cache =
        CursorThemeCache::new("theme_alpha".to_owned(), 24, vec![tmp.path().to_path_buf()]);
    let mut generation = u64::MAX;
    let s0 = sync_cursor_theme_for_generation(
        &mut cache,
        &mut generation,
        0,
        ("theme_alpha".to_owned(), 24),
    );
    let s1 = sync_cursor_theme_for_generation(
        &mut cache,
        &mut generation,
        0,
        ("theme_alpha".to_owned(), 24),
    );
    assert_eq!((s0, s1, generation), (false, false, 0));

    let pos_1x = map_point_on_1080p((100.0, 50.0), 1.0, OutputTransform::Normal);
    let (plan_1x, spec_1x) = plan_default_named(&mut cache, (120, pos_1x));
    let pos_2x = map_point_on_1080p((100.0, 50.0), 2.0, OutputTransform::Normal);
    let (plan_2x, spec_2x) = plan_default_named(&mut cache, (240, pos_2x));
    assert_eq!(
        (
            spec_1x,
            plan_1x,
            cursor_plane_origin((100, 50), (3, 2)),
            spec_2x,
            plan_2x,
            cursor_plane_origin((200, 100), (6, 4)),
        ),
        (
            (24, 24, 3, 2),
            use_hw_plan((100, 50), (3, 2)),
            (97, 48),
            (48, 48, 6, 4),
            use_hw_plan((200, 100), (6, 4)),
            (194, 96),
        )
    );

    let reloaded = sync_cursor_theme_for_generation(
        &mut cache,
        &mut generation,
        1,
        ("theme_beta".to_owned(), 32),
    );
    let (plan_beta, spec_beta) = plan_default_named(&mut cache, (240, pos_2x));
    assert_eq!(
        (reloaded, generation, spec_beta, plan_beta),
        (true, 1, (64, 64, 10, 14), use_hw_plan((200, 100), (10, 14)))
    );
}

#[test]
fn drm_hardware_cursor_falls_back_to_software_when_scaled_sprite_exceeds_kms_caps() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write_synthetic_xcursor_theme(
        tmp.path(),
        "theme_large",
        &[
            xcursor_frame((48, (6, 6)), [0, 0, 255, 255]),
            xcursor_frame((96, (12, 12)), [0, 255, 0, 255]),
        ],
    );

    let mut cache =
        CursorThemeCache::new("theme_large".to_owned(), 48, vec![tmp.path().to_path_buf()]);
    let (plan_1x, spec_1x) = plan_default_named(&mut cache, (120, (100, 100)));
    let (plan_2x, spec_2x) = plan_default_named(&mut cache, (240, (200, 200)));
    assert_eq!(
        (spec_1x, plan_1x, spec_2x, plan_2x),
        (
            (48, 48, 6, 6),
            use_hw_plan((100, 100), (6, 6)),
            (96, 96, 12, 12),
            HardwareCursorPlan::FallbackSoftware,
        )
    );
}
