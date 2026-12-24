// SPDX-License-Identifier: MIT

use std::cell::Cell;
use std::num::NonZeroU32;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use kylver_protocol::automation::{Isolation, Operation};
use sha2::{Digest, Sha256};

use super::*;
use crate::capture::auth::capture_access;
use crate::capture::{FrameIdentity, ProtectionState, RgbaFrame, SurfaceGeometry};
use crate::grants::Access;

const TTL: Duration = Duration::from_secs(10);

fn caller() -> Caller {
    Caller {
        uid: 1000,
        pid: NonZeroU32::new(55).expect("pid"),
        process_generation: 2,
        session: "post-s1".into(),
        isolation: Isolation::LocalUnconfined,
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

fn sample_io(surface: &str, generation: u64, frame_seq: u64) -> CaptureReadback {
    let state = SnapshotState {
        identity: FrameIdentity {
            wl_surface_id: 21,
            generation,
            frame_seq,
            structural_revision: 3,
            semantic_revision: 4,
        },
        geometry: SurfaceGeometry {
            origin_logical: [0.0, 0.0],
            size_logical: [64, 48],
            scale_120: 120,
            transform: 0,
        },
        protection: ProtectionState::default(),
    };
    let frame = RgbaFrame::from_pixel(64, 48, [40, 120, 200, 255]).expect("frame");
    CaptureReadback {
        surface: surface.into(),
        before: state,
        readback: Readback {
            frame,
            surface_bounds_px: [0, 0, 64, 48],
            state,
        },
        after: state,
    }
}

fn key(request_id: &str) -> MutationKey<'_> {
    MutationKey {
        request_id,
        op: Operation::UiAct,
        digest: Sha256::digest(request_id.as_bytes()).into(),
    }
}

fn assert_screenshot_denied(
    grants: &mut Grants,
    (request_id, target_ref): (&str, &str),
    target: Target,
    now: Instant,
) {
    let mut history = History::new();
    let mut registry = CaptureRegistry::new();
    let mut images = ImageStore::new();
    let deliveries = Cell::new(0);
    let mut ctx = PostActionContext {
        grants,
        caller: &caller(),
        history: &mut history,
        registry: &mut registry,
        images: &mut images,
        now,
        deadline: now + TTL,
    };
    let req = PostActionRequest {
        mutation_key: key(request_id),
        mutation_capability: Capability::SemanticAct,
        target,
        generation: 7,
        target_ref: Some(target_ref.to_owned()),
        dry_run: false,
        after: After::Screenshot,
        region_px: None,
        delivery: Delivery::Inline,
    };
    let err = execute_with_screenshot(
        &mut ctx,
        &req,
        |_, _| {
            deliveries.set(deliveries.get() + 1);
            Ok((Status::Applied, true))
        },
        |_| panic!("must not capture"),
    )
    .expect_err("denied");
    assert_eq!(
        (err, deliveries.get(), images.handle_count()),
        (ErrorCode::Denied, 0, 0)
    );
}

#[test]
fn observe_after_screenshot_preflights_capture_before_mutating() {
    let now = Instant::now();
    let mut grants = Grants::new(caller(), now + TTL * 2).expect("grants");
    assert_screenshot_denied(
        &mut grants,
        ("m1", "b1"),
        Target::Surface("surf-orig".into()),
        now,
    );
}

#[test]
fn post_mutation_revocation_keeps_applied_with_zero_images_and_one_effect() {
    let now = Instant::now();
    let dir = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .expect("private dir");

    for delivery in [Delivery::Inline, Delivery::Handle, Delivery::File] {
        let mut grants = Grants::new(caller(), now + TTL * 2).expect("grants");
        let original = Target::Surface("surf-orig".into());
        approve(&mut grants, capture_access("surf-orig", 7), 1, now);
        let mut history = History::new();
        let mut registry = CaptureRegistry::new();
        let mut images = ImageStore::with_export_dir(dir.path().to_path_buf());
        let deliveries = Cell::new(0);
        let capture_calls = Cell::new(0);

        let mut ctx = PostActionContext {
            grants: &mut grants,
            caller: &caller(),
            history: &mut history,
            registry: &mut registry,
            images: &mut images,
            now,
            deadline: now + TTL,
        };
        let req = PostActionRequest {
            mutation_key: key("m-revoke"),
            mutation_capability: Capability::SemanticAct,
            target: original.clone(),
            generation: 7,
            target_ref: Some("b1".into()),
            dry_run: false,
            after: After::Screenshot,
            region_px: None,
            delivery,
        };
        let reply = execute_with_screenshot(
            &mut ctx,
            &req,
            |_, g| {
                deliveries.set(deliveries.get() + 1);
                g.invalidate(&original);
                Ok((Status::Applied, true))
            },
            |_| {
                capture_calls.set(capture_calls.get() + 1);
                Ok(sample_io("surf-orig", 7, 2))
            },
        )
        .expect("applied reply");

        assert_eq!(deliveries.get(), 1);
        assert_eq!(capture_calls.get(), 0);
        assert_eq!(reply.fields["status"], "applied");
        assert_eq!(reply.fields["delivered"], true);
        assert_eq!(reply.fields["observation_error"]["code"], "revoked");
        assert!(reply.fields.get("observation").is_none());
        assert_eq!(images.handle_count(), 0);
        assert_eq!(images.export_count(), 0);
        assert!(registry.active_for_surface("surf-orig").is_none());
        assert_eq!(std::fs::read_dir(dir.path()).expect("dir").count(), 0);
    }
}

#[test]
fn post_mutation_screenshot_succeeds_on_original_target() {
    let now = Instant::now();
    let mut grants = Grants::new(caller(), now + TTL * 2).expect("grants");
    approve(&mut grants, capture_access("surf-orig", 7), 1, now);
    let mut history = History::new();
    let mut registry = CaptureRegistry::new();
    let mut images = ImageStore::new();
    let deliveries = Cell::new(0);

    let mut ctx = PostActionContext {
        grants: &mut grants,
        caller: &caller(),
        history: &mut history,
        registry: &mut registry,
        images: &mut images,
        now,
        deadline: now + TTL,
    };
    let req = PostActionRequest {
        mutation_key: key("m-ok"),
        mutation_capability: Capability::SemanticAct,
        target: Target::Surface("surf-orig".into()),
        generation: 7,
        target_ref: Some("b1".into()),
        dry_run: false,
        after: After::Screenshot,
        region_px: None,
        delivery: Delivery::Handle,
    };
    let reply = execute_with_screenshot(
        &mut ctx,
        &req,
        |_, _| {
            deliveries.set(deliveries.get() + 1);
            Ok((Status::Applied, true))
        },
        |bound| {
            assert_eq!(bound.access.target, Target::Surface("surf-orig".into()));
            assert_eq!(bound.access.generation, 7);
            Ok(sample_io("surf-orig", 7, 9))
        },
    )
    .expect("applied with screenshot");

    assert_eq!(deliveries.get(), 1);
    assert_eq!(reply.fields["status"], "applied");
    assert!(reply.fields.get("observation_error").is_none());
    assert_eq!(reply.fields["observation"]["phase"], "after");
    assert_eq!(reply.fields["observation"]["surface"], "surf-orig");
    assert_eq!(reply.fields["observation"]["frame_id"], 9);
    assert_eq!(reply.fields["observation"]["image"]["delivery"], "handle");
    assert_eq!(images.handle_count(), 1);
}

#[test]
fn non_screenshot_after_modes_are_rejected_before_preflight_and_delivery() {
    let now = Instant::now();
    let inspect = Access {
        capability: Capability::Inspect,
        target: Target::Surface("surf-orig".into()),
        generation: 7,
    };
    let mut grants = Grants::new(caller(), now + TTL * 2).expect("grants");
    approve(&mut grants, capture_access("surf-orig", 7), 1, now);
    approve(&mut grants, inspect.clone(), 1, now);
    let mut history = History::new();
    let mut registry = CaptureRegistry::new();
    let mut images = ImageStore::new();
    let deliveries = Cell::new(0);

    for (idx, after) in [After::Ui, After::Desktop].into_iter().enumerate() {
        let req_id = format!("m-unsupported-{idx}");
        let mut ctx = PostActionContext {
            grants: &mut grants,
            caller: &caller(),
            history: &mut history,
            registry: &mut registry,
            images: &mut images,
            now,
            deadline: now + TTL,
        };
        let req = PostActionRequest {
            mutation_key: key(&req_id),
            mutation_capability: Capability::SemanticAct,
            target: Target::Surface("surf-orig".into()),
            generation: 7,
            target_ref: Some("b1".into()),
            dry_run: false,
            after,
            region_px: None,
            delivery: Delivery::Handle,
        };
        let err = execute_with_screenshot(
            &mut ctx,
            &req,
            |_, _| {
                deliveries.set(deliveries.get() + 1);
                Ok((Status::Applied, true))
            },
            |_| panic!("must not capture"),
        )
        .expect_err("non-screenshot after must be unsupported");
        assert_eq!(err, ErrorCode::Unsupported);
    }
    assert_eq!(deliveries.get(), 0);
    assert_eq!(images.handle_count(), 0);
    assert!(
        grants
            .acquire(&caller(), &capture_access("surf-orig", 7), now)
            .is_ok()
    );
    assert!(grants.acquire(&caller(), &inspect, now).is_ok());
}

#[test]
fn screenshot_on_non_surface_target_is_rejected_before_preflight_and_delivery() {
    let now = Instant::now();
    let ref_capture = Access {
        capability: Capability::Capture,
        target: Target::Reference("ref-1".into()),
        generation: 7,
    };
    let mut grants = Grants::new(caller(), now + TTL * 2).expect("grants");
    approve(&mut grants, ref_capture.clone(), 1, now);
    assert_screenshot_denied(
        &mut grants,
        ("m-non-surface", "ref-1"),
        Target::Reference("ref-1".into()),
        now,
    );
    assert!(grants.acquire(&caller(), &ref_capture, now).is_ok());
}
