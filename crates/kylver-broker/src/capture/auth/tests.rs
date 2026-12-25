// SPDX-License-Identifier: MIT

use std::num::NonZeroU32;
use std::time::{Duration, Instant};

use kylver_protocol::automation::Isolation;

use super::*;
use crate::capture::ProtectionState;
use crate::grants::Revocation;

const TTL: Duration = Duration::from_secs(10);

fn caller() -> Caller {
    Caller {
        uid: 1000,
        pid: NonZeroU32::new(77).expect("pid"),
        process_generation: 3,
        session: "cap-s1".into(),
        isolation: Isolation::Sandboxed,
    }
}

fn approve(grants: &mut Grants, access: Access, uses: u16, now: Instant) {
    let consent = grants
        .request(&caller(), access, uses, now + TTL, now)
        .expect("consent");
    grants
        .resolve(&caller(), consent, true, now)
        .expect("approve");
}

fn sample_state(generation: u64, frame_seq: u64, scale_120: u32, transform: u8) -> SnapshotState {
    SnapshotState {
        identity: FrameIdentity {
            wl_surface_id: 42,
            generation,
            frame_seq,
            structural_revision: 5,
            semantic_revision: 9,
        },
        geometry: SurfaceGeometry {
            origin_logical: [10.0, 20.0],
            size_logical: [100, 60],
            scale_120,
            transform,
        },
        protection: ProtectionState::default(),
    }
}

fn sample_output(width: u32, height: u32, surface_bounds: Rect) -> RgbaFrame {
    let mut frame = RgbaFrame::from_pixel(width, height, [200, 0, 0, 255]).expect("bg");
    let [sx, sy, sw, sh] = surface_bounds;
    for y in sy..sy + sh {
        for x in sx..sx + sw {
            let color = [((x - sx) % 256) as u8, ((y - sy) % 256) as u8, 128, 255];
            frame.put_pixel(x, y, color);
        }
    }
    frame
}

#[test]
fn capture_grant_never_authorizes_inspect_or_mutations() {
    let now = Instant::now();
    let mut grants = Grants::new(caller(), now + TTL * 2).expect("grants");
    approve(&mut grants, capture_access("surf-a", 7), 4, now);
    assert!(
        grants
            .acquire(&caller(), &capture_access("surf-a", 7), now)
            .is_ok()
    );

    for (capability, target) in [
        (Capability::Inspect, Target::Surface("surf-a".into())),
        (Capability::SemanticAct, Target::Surface("surf-a".into())),
        (
            Capability::ForegroundInput,
            Target::Surface("surf-a".into()),
        ),
        (Capability::WindowManage, Target::Surface("surf-a".into())),
        (Capability::DesktopManage, Target::Surface("surf-a".into())),
        (
            Capability::AudioSetMuted,
            Target::Reference("audio-1".into()),
        ),
        (
            Capability::RemoteDecisionsApi,
            Target::Surface("surf-a".into()),
        ),
    ] {
        let forbidden = Access {
            capability,
            target,
            generation: 7,
        };
        assert_eq!(
            grants
                .acquire(&caller(), &forbidden, now)
                .expect_err("denied"),
            ErrorCode::Denied
        );
    }

    let inspect_only = Access {
        capability: Capability::Inspect,
        target: Target::Surface("surf-b".into()),
        generation: 7,
    };
    approve(&mut grants, inspect_only, 2, now);
    assert_eq!(
        grants
            .acquire(&caller(), &capture_access("surf-b", 7), now)
            .expect_err("inspect does not grant capture"),
        ErrorCode::Denied
    );
}

#[test]
fn crop_rgba_rejects_empty_oob_overflow_and_neighboring_surface() {
    let surface_bounds = [40, 30, 100, 60];
    let output = sample_output(200, 150, surface_bounds);

    for bad in [
        [40, 30, 0, 10],
        [40, 30, 10, 0],
        [u32::MAX, 0, 4, 4],
        [0, u32::MAX, 4, 4],
        [150, 100, 60, 60],
    ] {
        assert!(crop_rgba(&output, bad).is_err());
    }

    for neighbor in [
        [0, 30, 40, 60],
        [39, 30, 100, 60],
        [40, 30, 101, 60],
        [140, 30, 20, 20],
        [40, 90, 20, 20],
    ] {
        assert_eq!(
            crop_surface_rgba(&output, surface_bounds, Some(neighbor)).expect_err("blocked"),
            ErrorCode::Blocked
        );
    }

    let (cropped, rect) =
        crop_surface_rgba(&output, surface_bounds, Some([50, 40, 20, 15])).expect("crop");
    assert_eq!(rect, [50, 40, 20, 15]);
    assert_eq!(cropped.size_px(), [20, 15]);
    assert_eq!(cropped.get_pixel(0, 0), [10, 10, 128, 255]);
    assert_eq!(output.get_pixel(0, 0), [200, 0, 0, 255]);
}

#[test]
fn transforms_and_fractional_scales_project_accurately() {
    for (scale_120, transform, expected_size) in [
        (120, 0, [100, 60]),
        (180, 0, [150, 90]),
        (180, 1, [90, 150]),
        (180, 2, [150, 90]),
        (180, 3, [90, 150]),
    ] {
        let geom = SurfaceGeometry {
            origin_logical: [0.0, 0.0],
            size_logical: [100, 60],
            scale_120,
            transform,
        };
        assert_eq!(geom.displayed_pixel_size().expect("size"), expected_size);
        let projected = geom
            .project_logical_rect([10.0, 20.0, 30.0, 10.0])
            .expect("rect");
        assert!(rect_contains(
            [0, 0, expected_size[0], expected_size[1]],
            projected
        ));
    }

    let bad = SurfaceGeometry {
        origin_logical: [0.0, 0.0],
        size_logical: [100, 60],
        scale_120: 120,
        transform: 4,
    };
    assert_eq!(bad.validate(), Err(ErrorCode::InvalidArgument));
}

fn run_revalidation_case(before: SnapshotState, after: SnapshotState, bounds: Rect) -> ErrorCode {
    let now = Instant::now();
    let mut grants = Grants::new(caller(), now + TTL * 2).expect("grants");
    let mut registry = CaptureRegistry::new();
    approve(&mut grants, capture_access("surf-a", 7), 1, now);
    let spec = CaptureSpec {
        surface: "surf-a",
        generation: 7,
        region_px: None,
        before,
    };
    let mut ctx = AuthContext {
        grants: &mut grants,
        caller: &caller(),
        registry: &mut registry,
        now,
    };
    let err = ctx
        .execute_capture(
            &spec,
            || {
                Ok(Readback {
                    frame: sample_output(200, 150, bounds),
                    surface_bounds_px: bounds,
                    state: before,
                })
            },
            || after,
        )
        .expect_err("revalidation must fail");
    assert!(registry.active_for_surface("surf-a").is_none());
    err
}

#[test]
fn post_readback_revalidation_blocks_protection() {
    let base = sample_state(7, 1, 180, 0);
    let bounds = [10, 10, 150, 90];
    let cases = [
        SnapshotState {
            protection: ProtectionState {
                protected: true,
                ..ProtectionState::default()
            },
            ..base
        },
        SnapshotState {
            protection: ProtectionState {
                locked: true,
                ..ProtectionState::default()
            },
            ..base
        },
        SnapshotState {
            protection: ProtectionState {
                modal_replaced: true,
                ..ProtectionState::default()
            },
            ..base
        },
    ];
    for after in cases {
        assert_eq!(
            run_revalidation_case(base, after, bounds),
            ErrorCode::Blocked
        );
    }
}

#[test]
fn post_readback_revalidation_rejects_revoked_permit() {
    let now = Instant::now();
    let base = sample_state(7, 1, 180, 0);
    let spec = CaptureSpec {
        surface: "surf-a",
        generation: 7,
        region_px: None,
        before: base,
    };
    let mut grants = Grants::new(caller(), now + TTL * 2).expect("grants");
    let mut registry = CaptureRegistry::new();
    approve(&mut grants, capture_access("surf-a", 7), 1, now);
    let access = capture_access("surf-a", 7);
    let permit = authorize_capture(&mut grants, &caller(), &access, now).expect("p");
    grants.revoke(Revocation::Lock);
    let mut ctx = AuthContext {
        grants: &mut grants,
        caller: &caller(),
        registry: &mut registry,
        now,
    };
    let err = ctx
        .execute_with_permit(
            (&access, permit, &spec),
            || panic!("must not read back after revocation"),
            || base,
        )
        .expect_err("revoked");
    assert_eq!(err, ErrorCode::Revoked);
    assert!(registry.active_for_surface("surf-a").is_none());
}

#[test]
fn post_readback_revalidation_rejects_identity_and_geometry_drift() {
    let base = sample_state(7, 1, 180, 0);
    let bounds = [10, 10, 150, 90];
    let drifted_states = [
        SnapshotState {
            identity: FrameIdentity {
                wl_surface_id: 99,
                ..base.identity
            },
            ..base
        },
        SnapshotState {
            identity: FrameIdentity {
                generation: 8,
                ..base.identity
            },
            ..base
        },
        SnapshotState {
            identity: FrameIdentity {
                frame_seq: 2,
                ..base.identity
            },
            ..base
        },
        SnapshotState {
            geometry: SurfaceGeometry {
                origin_logical: [11.0, 20.0],
                ..base.geometry
            },
            ..base
        },
        SnapshotState {
            geometry: SurfaceGeometry {
                size_logical: [101, 60],
                ..base.geometry
            },
            ..base
        },
        SnapshotState {
            geometry: SurfaceGeometry {
                scale_120: 120,
                ..base.geometry
            },
            ..base
        },
        SnapshotState {
            geometry: SurfaceGeometry {
                transform: 2,
                ..base.geometry
            },
            ..base
        },
    ];
    for drifted in drifted_states {
        assert_eq!(
            run_revalidation_case(base, drifted, bounds),
            ErrorCode::StaleFrame
        );
    }
}

fn capture_frame(ctx: &mut AuthContext<'_>, state: SnapshotState, bounds: Rect) -> CapturedFrame {
    let spec = CaptureSpec {
        surface: "surf-a",
        generation: 7,
        region_px: None,
        before: state,
    };
    ctx.execute_capture(
        &spec,
        || {
            Ok(Readback {
                frame: sample_output(200, 150, bounds),
                surface_bounds_px: bounds,
                state,
            })
        },
        || state,
    )
    .expect("capture")
}

#[test]
fn zoom_binds_parent_capture_and_supersedes_on_second_capture() {
    let now = Instant::now();
    let mut grants = Grants::new(caller(), now + TTL * 2).expect("grants");
    let mut registry = CaptureRegistry::new();
    approve(&mut grants, capture_access("surf-a", 7), 5, now);
    let mut ctx = AuthContext {
        grants: &mut grants,
        caller: &caller(),
        registry: &mut registry,
        now,
    };

    let first_state = sample_state(7, 1, 180, 0);
    let bounds = [10, 20, 150, 90];
    let parent = capture_frame(&mut ctx, first_state, bounds);
    assert!(parent.png.starts_with(b"\x89PNG"));

    let zoom_spec = ZoomSpec {
        parent_capture_id: &parent.capture_id,
        surface: "surf-a",
        generation: 7,
        region_px: [20, 10, 40, 30],
        before: first_state,
    };
    let zoomed = ctx.execute_zoom(&zoom_spec, || first_state).expect("zoom");
    assert_eq!(zoomed.parent.as_deref(), Some(parent.capture_id.as_str()));
    assert_eq!(zoomed.size_px(), [40, 30]);
    assert_eq!(zoomed.crop_offset_px, [20, 10]);
    assert_eq!(zoomed.native_frame.get_pixel(0, 0), [20, 10, 128, 255]);

    let oob_zoom = ZoomSpec {
        region_px: [140, 80, 40, 30],
        ..zoom_spec.clone()
    };
    assert_eq!(
        ctx.execute_zoom(&oob_zoom, || first_state)
            .expect_err("oob"),
        ErrorCode::InvalidArgument
    );

    let second = capture_frame(&mut ctx, sample_state(7, 2, 180, 0), bounds);
    assert_ne!(second.capture_id, parent.capture_id);
    assert!(ctx.registry.get_active(&parent.capture_id).is_none());
    assert!(ctx.registry.get_active(&zoomed.capture_id).is_none());
    assert_eq!(
        ctx.execute_zoom(&zoom_spec, || first_state)
            .expect_err("superseded"),
        ErrorCode::StaleCapture
    );
}

#[test]
fn readback_protection_blocks_even_when_before_and_after_are_clear() {
    let base = sample_state(7, 1, 180, 0);
    let bounds = [10, 10, 150, 90];
    let cases = [
        ProtectionState {
            protected: true,
            ..ProtectionState::default()
        },
        ProtectionState {
            locked: true,
            ..ProtectionState::default()
        },
        ProtectionState {
            modal_replaced: true,
            ..ProtectionState::default()
        },
    ];
    for protection in cases {
        let now = Instant::now();
        let mut grants = Grants::new(caller(), now + TTL * 2).expect("grants");
        let mut registry = CaptureRegistry::new();
        approve(&mut grants, capture_access("surf-a", 7), 1, now);
        let spec = CaptureSpec {
            surface: "surf-a",
            generation: 7,
            region_px: None,
            before: base,
        };
        let mut ctx = AuthContext {
            grants: &mut grants,
            caller: &caller(),
            registry: &mut registry,
            now,
        };
        let err = ctx
            .execute_capture(
                &spec,
                || {
                    Ok(Readback {
                        frame: sample_output(200, 150, bounds),
                        surface_bounds_px: bounds,
                        state: SnapshotState { protection, ..base },
                    })
                },
                || base,
            )
            .expect_err("blocked readback must fail");
        assert_eq!(err, ErrorCode::Blocked);
        assert!(registry.active_for_surface("surf-a").is_none());
    }
}

#[test]
fn zoom_of_zoom_is_rejected_without_consuming_grant_use() {
    let now = Instant::now();
    let mut grants = Grants::new(caller(), now + TTL * 2).expect("grants");
    let mut registry = CaptureRegistry::new();
    approve(&mut grants, capture_access("surf-a", 7), 3, now);
    let mut ctx = AuthContext {
        grants: &mut grants,
        caller: &caller(),
        registry: &mut registry,
        now,
    };

    let state = sample_state(7, 1, 180, 0);
    let bounds = [10, 20, 150, 90];
    let parent = capture_frame(&mut ctx, state, bounds);
    let zoom_spec = ZoomSpec {
        parent_capture_id: &parent.capture_id,
        surface: "surf-a",
        generation: 7,
        region_px: [20, 10, 40, 30],
        before: state,
    };
    let zoomed = ctx.execute_zoom(&zoom_spec, || state).expect("first zoom");
    let nested_spec = ZoomSpec {
        parent_capture_id: &zoomed.capture_id,
        region_px: [5, 5, 10, 10],
        ..zoom_spec.clone()
    };
    assert_eq!(
        ctx.execute_zoom(&nested_spec, || state)
            .expect_err("zoom of zoom must fail"),
        ErrorCode::InvalidArgument
    );
    let second_zoom = ctx
        .execute_zoom(&zoom_spec, || state)
        .expect("grant use preserved after rejected zoom of zoom");
    assert_eq!(
        second_zoom.parent.as_deref(),
        Some(parent.capture_id.as_str())
    );
}
