// SPDX-License-Identifier: MIT

use super::*;
use crate::capture::tags::touches;
use crate::capture::{FrameIdentity, SurfaceGeometry};

struct CaptureFixture<'a> {
    capture_id: &'a str,
    size_logical: [u32; 2],
    scale_120: u32,
    transform: u8,
    crop_offset_px: [u32; 2],
    frame_size: [u32; 2],
    frame_seq: u64,
}

fn make_capture(fixture: CaptureFixture<'_>) -> CapturedFrame {
    CapturedFrame {
        capture_id: fixture.capture_id.into(),
        surface: "surf-1".into(),
        parent: None,
        identity: FrameIdentity {
            wl_surface_id: 11,
            generation: 5,
            frame_seq: fixture.frame_seq,
            structural_revision: 2,
            semantic_revision: 7,
        },
        geometry: SurfaceGeometry {
            origin_logical: [0.0, 0.0],
            size_logical: fixture.size_logical,
            scale_120: fixture.scale_120,
            transform: fixture.transform,
        },
        surface_origin_px: [0, 0],
        crop_offset_px: fixture.crop_offset_px,
        native_frame: RgbaFrame::from_pixel(
            fixture.frame_size[0],
            fixture.frame_size[1],
            [10, 20, 30, 255],
        )
        .expect("frame"),
        png: Vec::new(),
    }
}

fn simple_capture(capture_id: &str, size: [u32; 2], frame_seq: u64) -> CapturedFrame {
    make_capture(CaptureFixture {
        capture_id,
        size_logical: size,
        scale_120: 120,
        transform: 0,
        crop_offset_px: [0, 0],
        frame_size: size,
        frame_seq,
    })
}

fn button(id: u32, name: &str, bounds_logical: [f64; 4], enabled: bool) -> MarkCandidate {
    MarkCandidate {
        id,
        role: "button".into(),
        name: Some(name.into()),
        name_status: NameStatus::Ok,
        states: if enabled {
            vec![]
        } else {
            vec![ControlState::Disabled]
        },
        actions: vec!["click".into()],
        bounds_logical,
        visible: true,
        enabled,
        interactive: true,
        key: None,
        parent: None,
    }
}

fn assert_no_overlaps(annotated: &AnnotatedCapture) {
    let placed: Vec<_> = annotated
        .marks
        .iter()
        .filter_map(|m| m.tag_bounds_px.map(|tag| (m.mark, tag)))
        .collect();
    for (i, &(ma, ta)) in placed.iter().enumerate() {
        for &(mb, tb) in &placed[i + 1..] {
            assert!(
                !touches(ta, tb),
                "tags {ma} ({ta:?}) and {mb} ({tb:?}) overlap"
            );
        }
        for target in &annotated.marks {
            assert!(
                !touches(ta, target.bounds_px),
                "tag {ma} ({ta:?}) overlaps target {} ({:?})",
                target.mark,
                target.bounds_px
            );
        }
    }
}

#[test]
fn annotations_leave_raw_frame_untouched_and_bind_every_mark() {
    let capture = simple_capture("c1", [320, 180], 10);
    let raw_before = capture.native_frame.clone();
    let candidates = vec![
        button(1, "Save", [20.0, 24.0, 70.0, 28.0], true),
        button(2, "Cancel", [110.0, 24.0, 70.0, 28.0], true),
    ];
    let annotated =
        annotate_capture(&capture, &candidates, &AnnotationRequest::default()).expect("annotate");
    assert_eq!(capture.native_frame, raw_before);
    assert!(annotated.png.starts_with(b"\x89PNG"));
    assert_eq!(annotated.marks.len(), 2);
    assert_no_overlaps(&annotated);
    for mark in &annotated.marks {
        assert_eq!(mark.binding.capture_id, "c1");
        assert_eq!(mark.binding.surface_generation, 5);
        assert_eq!(mark.binding.structural_revision, 2);
        assert_eq!(mark.binding.semantic_revision, 7);
        assert_eq!(mark.binding.frame_seq, 10);
    }
}

#[test]
fn raw_pagination_and_deterministic_ranking_behave_predictably() {
    let capture = simple_capture("c1", [400, 240], 1);
    let candidates = vec![
        button(10, "Disabled", [20.0, 20.0, 60.0, 24.0], false),
        button(20, "Bottom", [20.0, 140.0, 60.0, 24.0], true),
        button(30, "TopRight", [160.0, 20.0, 60.0, 24.0], true),
        button(40, "TopLeft", [20.0, 70.0, 60.0, 24.0], true),
    ];

    let page1 = annotate_capture(
        &capture,
        &candidates,
        &AnnotationRequest {
            strategy: Strategy::Raw,
            cursor: 0,
            limit: 2,
            ..AnnotationRequest::default()
        },
    )
    .expect("page1");
    assert_eq!(
        page1
            .marks
            .iter()
            .map(|m| m.candidate_id)
            .collect::<Vec<_>>(),
        [10, 20]
    );
    assert_eq!(page1.next_cursor, Some(2));

    let page2 = annotate_capture(
        &capture,
        &candidates,
        &AnnotationRequest {
            strategy: Strategy::Raw,
            cursor: 2,
            limit: 2,
            ..AnnotationRequest::default()
        },
    )
    .expect("page2");
    assert_eq!(
        page2
            .marks
            .iter()
            .map(|m| m.candidate_id)
            .collect::<Vec<_>>(),
        [30, 40]
    );
    assert_eq!(page2.next_cursor, None);

    let det = annotate_capture(
        &capture,
        &candidates,
        &AnnotationRequest {
            strategy: Strategy::Deterministic,
            limit: 4,
            ..AnnotationRequest::default()
        },
    )
    .expect("det");
    assert_eq!(
        det.marks.iter().map(|m| m.candidate_id).collect::<Vec<_>>(),
        [30, 40, 20, 10]
    );
}

#[test]
fn dense_rows_multi_digit_fractional_scales_and_rotations_stay_disjoint() {
    let mut candidates = Vec::new();
    for row in 0..3 {
        for col in 0..5 {
            let id = row * 5 + col + 1;
            let x = 20.0 + f64::from(col) * 80.0;
            let y = 30.0 + f64::from(row) * 70.0;
            candidates.push(button(id, &format!("Item {id}"), [x, y, 50.0, 24.0], true));
        }
    }

    for (scale_120, transform) in [(180, 0), (180, 1), (180, 2), (180, 3)] {
        let geom = SurfaceGeometry {
            origin_logical: [0.0, 0.0],
            size_logical: [440, 260],
            scale_120,
            transform,
        };
        let frame_size = geom.displayed_pixel_size().expect("size");
        let capture = make_capture(CaptureFixture {
            capture_id: "c-rot",
            size_logical: [440, 260],
            scale_120,
            transform,
            crop_offset_px: [0, 0],
            frame_size,
            frame_seq: 3,
        });
        let annotated = annotate_capture(
            &capture,
            &candidates,
            &AnnotationRequest {
                limit: 15,
                ..AnnotationRequest::default()
            },
        )
        .expect("annotated");
        assert_eq!(annotated.marks.len(), 15);
        assert!(annotated.marks.iter().any(|m| m.mark.get() >= 10));
        assert_no_overlaps(&annotated);
    }

    let tiny = simple_capture("c-tiny", [16, 16], 4);
    let tiny_out = annotate_capture(
        &tiny,
        &[button(1, "Tiny", [2.0, 2.0, 12.0, 12.0], true)],
        &AnnotationRequest::default(),
    )
    .expect("tiny");
    assert_eq!(tiny_out.unplaced_count, 1);
    assert!(tiny_out.marks[0].tag_bounds_px.is_none());

    let zoom = make_capture(CaptureFixture {
        capture_id: "c-zoom",
        size_logical: [440, 260],
        scale_120: 180,
        transform: 0,
        crop_offset_px: [30, 45],
        frame_size: [150, 120],
        frame_seq: 3,
    });
    let zoom_out = annotate_capture(&zoom, &candidates, &AnnotationRequest::default()).expect("z");
    assert_no_overlaps(&zoom_out);
}

fn assert_lookup_err(store: &MarkStore, query: MarkQuery<'_>, expected: ErrorCode) {
    assert_eq!(store.lookup(&query), Err(expected));
}

#[test]
fn state_drift_refuses_stale_marks() {
    let c1 = simple_capture("c1", [320, 180], 10);
    let candidates = vec![button(1, "Apply", [40.0, 40.0, 70.0, 28.0], true)];
    let a1 = annotate_capture(&c1, &candidates, &AnnotationRequest::default()).expect("a1");
    let mark1 = NonZeroU32::new(1).expect("mark");
    let mut store = MarkStore::new();
    store.record("surf-1", &a1);

    let bounds = Some(a1.marks[0].bounds_px);
    let ok = store
        .lookup(&MarkQuery {
            capture_id: "c1",
            mark: mark1,
            current: &a1.binding,
            current_bounds_px: bounds,
        })
        .expect("fresh");
    assert_eq!(ok.candidate_id, 1);

    assert_lookup_err(
        &store,
        MarkQuery {
            capture_id: "c1",
            mark: mark1,
            current: &a1.binding,
            current_bounds_px: Some([41, 40, 70, 28]),
        },
        ErrorCode::StaleTarget,
    );
    let rev_drift = MarkBinding {
        semantic_revision: 8,
        ..a1.binding.clone()
    };
    assert_lookup_err(
        &store,
        MarkQuery {
            capture_id: "c1",
            mark: mark1,
            current: &rev_drift,
            current_bounds_px: bounds,
        },
        ErrorCode::StaleTarget,
    );
    let gen_drift = MarkBinding {
        surface_generation: 6,
        ..a1.binding.clone()
    };
    assert_lookup_err(
        &store,
        MarkQuery {
            capture_id: "c1",
            mark: mark1,
            current: &gen_drift,
            current_bounds_px: bounds,
        },
        ErrorCode::StaleTarget,
    );
}

#[test]
fn second_capture_supersedes_prior_marks() {
    let candidates = vec![button(1, "Apply", [40.0, 40.0, 70.0, 28.0], true)];
    let c1 = simple_capture("c1", [320, 180], 10);
    let a1 = annotate_capture(&c1, &candidates, &AnnotationRequest::default()).expect("a1");
    let c2 = simple_capture("c2", [320, 180], 11);
    let a2 = annotate_capture(&c2, &candidates, &AnnotationRequest::default()).expect("a2");
    let mark1 = NonZeroU32::new(1).expect("mark");
    let mut store = MarkStore::new();
    store.record("surf-1", &a1);
    store.record("surf-1", &a2);
    assert_lookup_err(
        &store,
        MarkQuery {
            capture_id: "c1",
            mark: mark1,
            current: &a1.binding,
            current_bounds_px: Some(a1.marks[0].bounds_px),
        },
        ErrorCode::StaleCapture,
    );
    assert!(
        store
            .lookup(&MarkQuery {
                capture_id: "c2",
                mark: mark1,
                current: &a2.binding,
                current_bounds_px: None,
            })
            .is_ok()
    );
}

#[test]
fn annotate_with_order_rejects_duplicate_candidate_ids() {
    let capture = simple_capture("c1", [320, 180], 10);
    let default_req = AnnotationRequest::default();
    let limit_one = AnnotationRequest {
        limit: 1,
        ..AnnotationRequest::default()
    };
    let candidates = [
        button(1, "Save", [20.0, 24.0, 70.0, 28.0], true),
        button(2, "Cancel", [110.0, 24.0, 70.0, 28.0], true),
    ];
    for req in [&default_req, &limit_one] {
        let err = annotate_with_order(&capture, &candidates, req, &[1, 1])
            .expect_err("duplicate ids must fail");
        assert_eq!(err, ErrorCode::InvalidArgument);
    }

    let first = button(1, "Save", [20.0, 24.0, 70.0, 28.0], true);
    let dup = [
        first.clone(),
        button(1, "Save Copy", [110.0, 24.0, 70.0, 28.0], true),
    ];
    let mut hidden_dup = button(1, "Hidden Copy", [110.0, 24.0, 70.0, 28.0], true);
    hidden_dup.visible = false;
    let filtered = [first.clone(), hidden_dup];
    let clipped = [
        first,
        button(1, "Clipped Copy", [500.0, 500.0, 40.0, 20.0], true),
    ];
    for (label, list, req, order) in [
        ("default", &dup[..], &default_req, None),
        ("limit 1", &dup[..], &limit_one, None),
        ("ordered subset", &dup[..], &default_req, Some(&[1][..])),
        ("filtered dup", &filtered[..], &default_req, None),
        ("clipped dup", &clipped[..], &default_req, None),
    ] {
        let res = match order {
            Some(ids) => annotate_with_order(&capture, list, req, ids),
            None => annotate_capture(&capture, list, req),
        };
        assert_eq!(res.expect_err(label), ErrorCode::InvalidArgument, "{label}");
    }
}

#[test]
fn bar_edge_extension_matches_rendered_size() {
    let capture = simple_capture("c-bar", [240, 60], 1);
    let candidates = vec![button(1, "Menu", [20.0, 16.0, 60.0, 28.0], true)];
    let annotated = annotate_capture(
        &capture,
        &candidates,
        &AnnotationRequest {
            bar_edge: Some(BarEdge::Bottom),
            ..AnnotationRequest::default()
        },
    )
    .expect("bar edge annotation");
    assert_eq!(annotated.rendered_size_px, annotated.frame.size_px());
    assert!(annotated.rendered_size_px[1] > annotated.content_size_px[1]);
    let tag_bounds = annotated.marks[0].tag_bounds_px.expect("tag bounds");
    assert!(tag_bounds[0] + tag_bounds[2] <= annotated.rendered_size_px[0]);
    assert!(tag_bounds[1] + tag_bounds[3] <= annotated.rendered_size_px[1]);
}
