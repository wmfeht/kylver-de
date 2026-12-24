// SPDX-License-Identifier: MIT

use std::cell::RefCell;
use std::time::Instant;

use kylver_protocol::automation::command::After;
use kylver_protocol::automation::{
    Capability, Delivery, ErrorCode, ImageDescriptor, Reply, Status,
};
use serde_json::{Value, json};

use crate::grants::{Caller, Grants, Permit, Target};
use crate::images::{DeliveryRequest, ImageError, ImageStore};
use crate::mutations::{
    self, DeliveryError, History, MutationKey, ObservationPlan, ObservationRequest, Plan,
};

use super::auth::{AuthContext, CaptureRegistry, CaptureSpec, CapturedFrame, Readback};
use super::{Rect, SnapshotState};

#[cfg(test)]
mod tests;

pub struct PostActionRequest<'a> {
    pub mutation_key: MutationKey<'a>,
    pub mutation_capability: Capability,
    pub target: Target,
    pub generation: u64,
    pub target_ref: Option<String>,
    pub dry_run: bool,
    pub after: After,
    pub region_px: Option<Rect>,
    pub delivery: Delivery,
}

pub struct PostActionContext<'a> {
    pub grants: &'a mut Grants,
    pub caller: &'a Caller,
    pub history: &'a mut History,
    pub registry: &'a mut CaptureRegistry,
    pub images: &'a mut ImageStore,
    pub now: Instant,
    pub deadline: Instant,
}

pub struct CaptureReadback {
    pub surface: String,
    pub before: SnapshotState,
    pub readback: Readback,
    pub after: SnapshotState,
}

pub fn execute_with_screenshot(
    ctx: &mut PostActionContext<'_>,
    req: &PostActionRequest<'_>,
    deliver: impl FnOnce(&Plan, &mut Grants) -> Result<(Status, bool), DeliveryError>,
    capture_io: impl FnOnce(&ObservationPlan) -> Result<CaptureReadback, ErrorCode>,
) -> Result<Reply, ErrorCode> {
    if !matches!(req.after, After::None | After::Screenshot) {
        return Err(ErrorCode::Unsupported);
    }
    if req.after == After::Screenshot && !matches!(req.target, Target::Surface(_)) {
        return Err(ErrorCode::Denied);
    }
    let mut permit_slot: Option<Permit> = None;
    let obs_plan = mutations::preflight_observation(
        ObservationRequest {
            after: req.after,
            mutation_capability: req.mutation_capability,
            target: req.target.clone(),
            generation: req.generation,
        },
        |access| {
            permit_slot = Some(ctx.grants.acquire(ctx.caller, access, ctx.now)?);
            Ok(())
        },
    )?;
    ctx.history.reserve(&req.mutation_key)?;
    let plan = Plan {
        op: req.mutation_key.op,
        request_id: req.mutation_key.request_id.to_owned(),
        dry_run: req.dry_run,
        target_ref: req.target_ref.clone(),
        pending_dependent_checks: Vec::new(),
        observation: obs_plan,
    };

    let grants_cell = RefCell::new(&mut *ctx.grants);
    mutations::settle(
        ctx.history,
        &plan,
        |active_plan| deliver(active_plan, *grants_cell.borrow_mut()),
        |bound| {
            let permit = permit_slot.take().ok_or(ErrorCode::Denied)?;
            let mut grants = grants_cell.borrow_mut();
            let mut auth_ctx = AuthContext {
                grants: &mut grants,
                caller: ctx.caller,
                registry: ctx.registry,
                now: ctx.now,
            };
            observe_after_mutation(
                (&mut auth_ctx, ctx.images),
                (bound, permit),
                (req, ctx.deadline),
                capture_io,
            )
        },
    )
}

fn observe_after_mutation(
    (auth_ctx, images): (&mut AuthContext<'_>, &mut ImageStore),
    (bound, permit): (&ObservationPlan, Permit),
    (req, deadline): (&PostActionRequest<'_>, Instant),
    capture_io: impl FnOnce(&ObservationPlan) -> Result<CaptureReadback, ErrorCode>,
) -> Result<Value, ErrorCode> {
    if bound.after != After::Screenshot || bound.access.capability != Capability::Capture {
        return Err(ErrorCode::Unsupported);
    }
    let Target::Surface(expected_surface) = &bound.access.target else {
        return Err(ErrorCode::Denied);
    };
    if permit.cancellation().cancelled(auth_ctx.now) {
        return Err(ErrorCode::Revoked);
    }
    let captured_io = capture_io(bound)?;
    if captured_io.surface != *expected_surface {
        return Err(ErrorCode::StaleFrame);
    }
    let spec = CaptureSpec {
        surface: expected_surface,
        generation: bound.access.generation,
        region_px: req.region_px,
        before: captured_io.before,
    };
    let captured = auth_ctx.execute_with_permit(
        (&bound.access, permit, &spec),
        || Ok(captured_io.readback),
        || captured_io.after,
    )?;
    deliver_captured(
        images,
        auth_ctx.registry,
        &captured,
        (req.delivery, auth_ctx.now, deadline),
    )
}

fn deliver_captured(
    images: &mut ImageStore,
    registry: &CaptureRegistry,
    captured: &CapturedFrame,
    (mode, now, deadline): (Delivery, Instant, Instant),
) -> Result<Value, ErrorCode> {
    let delivery_req = DeliveryRequest {
        mode,
        capture_id: &captured.capture_id,
        png: captured.png.clone(),
        now,
        deadline,
    };
    images
        .deliver(
            delivery_req,
            || {
                registry
                    .get_active(&captured.capture_id)
                    .map(|_| ())
                    .ok_or(ErrorCode::StaleCapture)
            },
            |image| Ok(build_observation_payload(captured, image)),
        )
        .map_err(|err| match err {
            ImageError::Code(code) => code,
            ImageError::Size { .. } => ErrorCode::ImageTooLarge,
        })
}

fn build_observation_payload(captured: &CapturedFrame, image: ImageDescriptor) -> Value {
    json!({
        "capture": captured.capture_id,
        "surface": captured.surface,
        "frame_id": captured.identity.frame_seq,
        "source_semantic_revision": captured.identity.semantic_revision,
        "size_px": captured.size_px(),
        "image": image,
    })
}
