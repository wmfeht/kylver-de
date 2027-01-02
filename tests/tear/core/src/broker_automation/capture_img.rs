// SPDX-License-Identifier: MIT

use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use kylver_broker::capture::auth::{
    AuthContext, CaptureSpec, CapturedFrame, Readback, capture_access,
};
use kylver_broker::capture::tags::{Layout as TagLayout, touches};
use kylver_broker::capture::{
    FrameIdentity, ProtectionState, Rect, RgbaFrame, SnapshotState, SurfaceGeometry,
};
use kylver_broker::grants::Grants;
use kylver_broker::images::{DeliveryRequest, MAX_EXPORTS, MAX_HANDLES, ReadContext};
use kylver_protocol::automation::command::ImageRead;
use kylver_protocol::automation::{Delivery, ErrorCode};
use serde_json::json;
use tear_host::Failure;

use super::BrokerApp;

pub(super) struct CaptureInput {
    pub transform: u8,
    pub protected: bool,
    pub delivery_mode: u8,
    pub advance_secs: u64,
}

pub(super) fn seed_dirs(cfg_dir: &Path, export_dir: &Path) -> Result<(), Failure> {
    fs::create_dir_all(cfg_dir).map_err(|e| Failure::assert("mkdir-cfg", format!("{e}")))?;
    fs::create_dir_all(export_dir).map_err(|e| Failure::assert("mkdir-exports", format!("{e}")))?;
    #[cfg(unix)]
    fs::set_permissions(export_dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| Failure::assert("chmod-exports", format!("{e}")))?;
    Ok(())
}

pub(super) fn check_capture_and_images(app: &mut BrokerApp, input: CaptureInput) {
    app.clock += Duration::from_secs(input.advance_secs);
    app.err = run_capture_and_deliver(app, input).err();
}

fn verify_geometry_projection(
    transform: u8,
) -> Result<(SurfaceGeometry, [u32; 2]), (String, String)> {
    let geom = SurfaceGeometry {
        origin_logical: [0.0, 0.0],
        size_logical: [100, 80],
        scale_120: 120,
        transform: transform % 4,
    };
    let projected = geom
        .project_logical_rect([10.0, 10.0, 20.0, 15.0])
        .map_err(|_| {
            (
                "capture-project-rect".to_owned(),
                format!(
                    "project_logical_rect failed for transform {}",
                    transform % 4
                ),
            )
        })?;
    let [dw, dh] = geom
        .displayed_pixel_size()
        .map_err(|e| ("capture-display-size".to_owned(), format!("{e:?}")))?;
    if projected[0] + projected[2] > dw || projected[1] + projected[3] > dh {
        return Err((
            "capture-projected-in-bounds".to_owned(),
            format!("projected {projected:?} exceeded displayed {dw}x{dh}"),
        ));
    }
    Ok((geom, [dw, dh]))
}

fn build_snapshot_state(geom: SurfaceGeometry, protected: bool) -> SnapshotState {
    SnapshotState {
        identity: FrameIdentity {
            wl_surface_id: 1,
            generation: 1,
            frame_seq: 1,
            structural_revision: 1,
            semantic_revision: 1,
        },
        geometry: geom,
        protection: ProtectionState {
            protected,
            locked: false,
            modal_replaced: false,
        },
    }
}

fn execute_test_capture(
    app: &mut BrokerApp,
    geom: SurfaceGeometry,
    size: [u32; 2],
    protected: bool,
) -> Result<Option<CapturedFrame>, (String, String)> {
    let deadline = app.clock + Duration::from_secs(60);
    let Ok(mut cap_grants) = Grants::new(app.caller.clone(), deadline) else {
        return Ok(None);
    };
    let access = capture_access("surf-a", 1);
    if let Ok(c) = cap_grants.request(
        &app.caller,
        access,
        2,
        app.clock + Duration::from_secs(30),
        app.clock,
    ) {
        let _ = cap_grants.resolve(&app.caller, c, true, app.clock);
    }
    let state = build_snapshot_state(geom, protected);
    let spec = CaptureSpec {
        surface: "surf-a",
        generation: 1,
        region_px: None,
        before: state,
    };
    let mut ctx = AuthContext {
        grants: &mut cap_grants,
        caller: &app.caller,
        registry: &mut app.capture_reg,
        now: app.clock,
    };
    let cap_res = ctx.execute_capture(
        &spec,
        || {
            let frame = RgbaFrame::from_pixel(size[0], size[1], [10, 20, 30, 255])?;
            Ok(Readback {
                frame,
                surface_bounds_px: [0, 0, size[0], size[1]],
                state,
            })
        },
        || state,
    );
    if protected {
        if cap_res.err() != Some(ErrorCode::Blocked) {
            return Err((
                "capture-protected-blocked".to_owned(),
                "protected surface capture was not Blocked".to_owned(),
            ));
        }
        return Ok(None);
    }
    let captured = cap_res.map_err(|e| {
        (
            "capture-valid-ok".to_owned(),
            format!("capture failed: {e:?}"),
        )
    })?;
    Ok(Some(captured))
}

fn run_capture_and_deliver(
    app: &mut BrokerApp,
    input: CaptureInput,
) -> Result<(), (String, String)> {
    let (geom, size) = verify_geometry_projection(input.transform)?;
    let Some(captured) = execute_test_capture(app, geom, size, input.protected)? else {
        return Ok(());
    };
    deliver_and_verify(
        app,
        &captured,
        input.delivery_mode,
        app.clock + Duration::from_secs(60),
    )
}

fn deliver_and_verify(
    app: &mut BrokerApp,
    captured: &CapturedFrame,
    delivery_mode: u8,
    deadline: Instant,
) -> Result<(), (String, String)> {
    let mode = match delivery_mode % 3 {
        0 => Delivery::Inline,
        1 => Delivery::Handle,
        _ => Delivery::File,
    };
    let del_res = app.images.deliver(
        DeliveryRequest {
            mode,
            capture_id: &captured.capture_id,
            png: captured.png.clone(),
            now: app.clock,
            deadline,
        },
        || Ok(()),
        |desc| Ok(json!({ "image": desc })),
    );
    if mode != Delivery::Handle || del_res.is_err() {
        return Ok(());
    }
    let handle_id = format!("p{}", captured.capture_id);
    app.images
        .read(
            &ImageRead {
                handle: handle_id,
                offset: 0,
                max_bytes: Some(16),
            },
            ReadContext {
                now: app.clock,
                alive: true,
            },
            || Ok(()),
        )
        .map(|_| ())
        .map_err(|e| {
            (
                "image-handle-read".to_owned(),
                format!("handle read failed: {e:?}"),
            )
        })
}

pub(super) fn check_invariants(app: &BrokerApp) -> Result<(), Failure> {
    if app.images.handle_count() > MAX_HANDLES {
        return Err(Failure::assert(
            "image-store-handle-cap",
            format!("handle_count {} > {MAX_HANDLES}", app.images.handle_count()),
        ));
    }
    if app.images.export_count() > MAX_EXPORTS {
        return Err(Failure::assert(
            "image-store-export-cap",
            format!("export_count {} > {MAX_EXPORTS}", app.images.export_count()),
        ));
    }
    check_tag_layout_non_overlap()
}

fn check_tag_layout_non_overlap() -> Result<(), Failure> {
    let mut layout = TagLayout::new([320, 200], None);
    let targets = [[20, 30, 80, 24], [140, 30, 80, 24], [20, 100, 80, 24]];
    for &t in &targets {
        layout.reserve(t, None);
    }
    let placed: Vec<Rect> = targets
        .iter()
        .enumerate()
        .filter_map(|(idx, &t)| layout.place(t, idx + 1).map(|tag| tag.bounds))
        .collect();
    verify_disjoint_rects(&placed)
}

fn verify_disjoint_rects(rects: &[Rect]) -> Result<(), Failure> {
    for (i, &a) in rects.iter().enumerate() {
        if let Some(&b) = rects[i + 1..].iter().find(|&&b| touches(a, b)) {
            return Err(Failure::assert(
                "capture-tags-no-overlap",
                format!("placed tags overlapped: {a:?} vs {b:?}"),
            ));
        }
    }
    Ok(())
}
