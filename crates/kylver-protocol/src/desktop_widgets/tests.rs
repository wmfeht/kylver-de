// SPDX-License-Identifier: MIT

use super::{
    DesktopCapabilities, DesktopDrawRangeRecord, DesktopFrameSample, DesktopMeshRecord,
    DesktopPresentedAck, DesktopRejectedDiagnostic, DesktopSceneHeader, DesktopSceneRevision,
    DesktopTrackRecord, DesktopVisibilityUpdate, DesktopWidgetRecord, DesktopWireError,
    DrawRangeKind, FEATURE_CAPTURE_EXCLUSION, FEATURE_GROUP_ISOLATION,
    FEATURE_PER_WIDGET_VISIBILITY, FEATURE_RETAINED_PAINTS, FEATURE_TRACK_SAMPLING,
    MAX_CLIP_GROUP_DEPTH, MAX_DIAGNOSTIC_MESSAGE_BYTES, MAX_MESHES_PER_WIDGET,
    MAX_WIDGETS_PER_OUTPUT, MeshPointWire, TrackEasingWire, TrackKeyframeWire, TrackKindWire,
    TrackPropertyKind, WIDGET_FLAG_INTERACTIVE, WIDGET_FLAG_PRIVATE, WIDGET_FLAG_VISIBLE, WireRect,
    decode_capabilities, decode_frame_sample, decode_presented_ack, decode_rejected_diagnostic,
    decode_scene_revision, decode_visibility_update, encode_capabilities, encode_frame_sample,
    encode_presented_ack, encode_rejected_diagnostic, encode_scene_revision,
    encode_visibility_update,
};

fn sample_mesh(widget_slot: u16, mesh_index: u8) -> DesktopMeshRecord {
    let mut points = Vec::with_capacity(9);
    for r in 0..3 {
        for c in 0..3 {
            points.push(MeshPointWire {
                x: c as f32 / 2.0,
                y: r as f32 / 2.0,
                r: 0.2,
                g: 0.5,
                b: 0.9,
                a: 1.0,
            });
        }
    }
    DesktopMeshRecord {
        widget_slot,
        mesh_index,
        rows: 3,
        cols: 3,
        bounds: WireRect::new(0.0, 0.0, 320.0, 320.0),
        clip_rect: WireRect::new(0.0, 0.0, 320.0, 320.0),
        clip_radius: 160.0,
        opacity: 1.0,
        points,
    }
}

fn sample_widget(slot: u16, start: u32, len: u32) -> DesktopWidgetRecord {
    DesktopWidgetRecord {
        placement_slot: slot,
        placement_id_hash: 0xDEAD_BEEF_CAFE_BABE + u64::from(slot),
        bounds: WireRect::new(96.0, 90.0, 320.0, 320.0),
        z_order: 10,
        opacity: 1.0,
        flags: WIDGET_FLAG_VISIBLE | WIDGET_FLAG_INTERACTIVE | WIDGET_FLAG_PRIVATE,
        draw_range_start: start,
        draw_range_len: len,
        clip_depth: 1,
    }
}

fn sample_draw_ranges(slot: u16) -> Vec<DesktopDrawRangeRecord> {
    let full = WireRect::new(0.0, 0.0, 320.0, 320.0);
    vec![
        DesktopDrawRangeRecord {
            widget_slot: slot,
            kind: DrawRangeKind::GroupPush,
            start_index: 0,
            count: 0,
            opacity: 0.5,
            clip_rect: full,
            clip_radius: 16.0,
        },
        DesktopDrawRangeRecord {
            widget_slot: slot,
            kind: DrawRangeKind::Mesh,
            start_index: 0,
            count: 1,
            opacity: 1.0,
            clip_rect: full,
            clip_radius: 160.0,
        },
        DesktopDrawRangeRecord {
            widget_slot: slot,
            kind: DrawRangeKind::RuneRange,
            start_index: 0,
            count: 12,
            opacity: 1.0,
            clip_rect: full,
            clip_radius: 0.0,
        },
        DesktopDrawRangeRecord {
            widget_slot: slot,
            kind: DrawRangeKind::GroupPop,
            start_index: 0,
            count: 0,
            opacity: 1.0,
            clip_rect: full,
            clip_radius: 0.0,
        },
    ]
}

fn sample_scene() -> DesktopSceneRevision {
    DesktopSceneRevision {
        header: DesktopSceneHeader {
            scene_seq: 42,
            generation: 3,
            resource_epoch: 1,
            widget_count: 1,
            mesh_count: 1,
            track_count: 1,
            draw_range_count: 4,
        },
        widgets: vec![sample_widget(0, 0, 4)],
        meshes: vec![sample_mesh(0, 0)],
        tracks: vec![DesktopTrackRecord {
            widget_slot: 0,
            node_key_hash: 12345,
            property_kind: TrackPropertyKind::Opacity,
            track_kind: TrackKindWire::Loop,
            start_ms: 1000,
            duration_ms: 4000,
            easing: TrackEasingWire::Linear,
            flags: 0,
            rest_value: 0.65,
            from_value: 0.45,
            target_value: 0.85,
            keyframes: vec![
                TrackKeyframeWire {
                    offset: 0.0,
                    value: 0.45,
                },
                TrackKeyframeWire {
                    offset: 0.5,
                    value: 0.85,
                },
                TrackKeyframeWire {
                    offset: 1.0,
                    value: 0.45,
                },
            ],
        }],
        draw_ranges: sample_draw_ranges(0),
    }
}

fn sync_header(scene: &mut DesktopSceneRevision) {
    scene.header.widget_count = scene.widgets.len() as u32;
    scene.header.mesh_count = scene.meshes.len() as u32;
    scene.header.track_count = scene.tracks.len() as u32;
    scene.header.draw_range_count = scene.draw_ranges.len() as u32;
}

#[test]
fn control_messages_round_trip() {
    let caps = DesktopCapabilities {
        feature_bits: FEATURE_RETAINED_PAINTS
            | FEATURE_TRACK_SAMPLING
            | FEATURE_PER_WIDGET_VISIBILITY
            | FEATURE_CAPTURE_EXCLUSION
            | FEATURE_GROUP_ISOLATION,
        max_widgets: 16,
        max_meshes: 128,
        max_tracks: 64,
        max_payload_bytes: 512 * 1024,
    };
    let bytes = encode_capabilities(&caps).expect("encode caps");
    assert_eq!(decode_capabilities(&bytes).expect("decode caps"), caps);

    let vis = DesktopVisibilityUpdate {
        generation: 7,
        widget_slot: 2,
        visible: true,
        occluded: false,
        capture_active: true,
    };
    assert_eq!(
        decode_visibility_update(&encode_visibility_update(&vis).expect("enc")).expect("dec"),
        vis
    );

    let sample = DesktopFrameSample {
        generation: 7,
        output_id_hash: 99,
        monotonic_ms: 123_456,
        refresh_mhz: 144_000,
    };
    assert_eq!(
        decode_frame_sample(&encode_frame_sample(&sample).expect("enc")).expect("dec"),
        sample
    );

    let ack = DesktopPresentedAck {
        scene_seq: 11,
        generation: 7,
        monotonic_ms: 123_470,
        input_applied: true,
    };
    assert_eq!(
        decode_presented_ack(&encode_presented_ack(&ack).expect("enc")).expect("dec"),
        ack
    );

    let diag = DesktopRejectedDiagnostic {
        scene_seq: 12,
        generation: 7,
        record_kind: 2,
        record_index: 0,
        error_code: 400,
        message: "bad mesh point".into(),
    };
    assert_eq!(
        decode_rejected_diagnostic(&encode_rejected_diagnostic(&diag).expect("enc")).expect("dec"),
        diag
    );
}

#[test]
fn header_and_control_validation_reject_bad_inputs() {
    let vis = DesktopVisibilityUpdate {
        generation: 1,
        widget_slot: 0,
        visible: true,
        occluded: false,
        capture_active: false,
    };
    let valid = encode_visibility_update(&vis).expect("encode vis");

    let mut bad_magic = valid.clone();
    bad_magic[0] ^= 0xFF;
    assert_eq!(
        decode_visibility_update(&bad_magic),
        Err(DesktopWireError::InvalidMagic)
    );

    let mut bad_ver = valid.clone();
    bad_ver[8..10].copy_from_slice(&99u16.to_le_bytes());
    assert_eq!(
        decode_visibility_update(&bad_ver),
        Err(DesktopWireError::UnsupportedVersion(99))
    );

    let mut bad_kind = valid.clone();
    bad_kind[10..12].copy_from_slice(&1u16.to_le_bytes());
    assert_eq!(
        decode_visibility_update(&bad_kind),
        Err(DesktopWireError::InvalidFrameKind(1))
    );

    let mut bad_res = valid.clone();
    bad_res[12] = 1;
    assert_eq!(
        decode_visibility_update(&bad_res),
        Err(DesktopWireError::NonZeroReserved)
    );

    let mut bad_bool = valid.clone();
    bad_bool[26] = 2;
    assert!(matches!(
        decode_visibility_update(&bad_bool),
        Err(DesktopWireError::InvalidEnumTag { .. })
    ));

    let mut bad_pad = valid;
    bad_pad[29] = 1;
    assert_eq!(
        decode_visibility_update(&bad_pad),
        Err(DesktopWireError::NonZeroReserved)
    );
}

#[test]
fn visibility_slot_and_diagnostic_bounds_rejected() {
    let vis = DesktopVisibilityUpdate {
        generation: 1,
        widget_slot: MAX_WIDGETS_PER_OUTPUT as u16,
        visible: true,
        occluded: false,
        capture_active: false,
    };
    assert!(matches!(
        encode_visibility_update(&vis),
        Err(DesktopWireError::OutOfRange { .. })
    ));

    let long_diag = DesktopRejectedDiagnostic {
        scene_seq: 1,
        generation: 1,
        record_kind: 2,
        record_index: 0,
        error_code: 1,
        message: "x".repeat(MAX_DIAGNOSTIC_MESSAGE_BYTES + 1),
    };
    assert!(matches!(
        encode_rejected_diagnostic(&long_diag),
        Err(DesktopWireError::LimitExceeded { .. })
    ));

    let mut bad_utf8 = encode_rejected_diagnostic(&DesktopRejectedDiagnostic {
        message: "ab".into(),
        ..long_diag
    })
    .expect("enc diag");
    let len = bad_utf8.len();
    bad_utf8[len - 1] = 0xFF;
    assert_eq!(
        decode_rejected_diagnostic(&bad_utf8),
        Err(DesktopWireError::InvalidUtf8)
    );
}

#[test]
fn scene_revision_round_trip_and_bounds_checks() {
    let scene = sample_scene();
    let encoded = encode_scene_revision(&scene).expect("encode scene");
    assert_eq!(decode_scene_revision(&encoded).expect("decode"), scene);

    let mut too_many = sample_scene();
    too_many.header.widget_count = (MAX_WIDGETS_PER_OUTPUT + 1) as u32;
    assert!(matches!(
        encode_scene_revision(&too_many),
        Err(DesktopWireError::LimitExceeded { .. })
    ));

    let mut too_many_meshes = sample_scene();
    too_many_meshes.meshes = (0..=(MAX_MESHES_PER_WIDGET as u8))
        .map(|i| sample_mesh(0, i))
        .collect();
    sync_header(&mut too_many_meshes);
    assert!(matches!(
        encode_scene_revision(&too_many_meshes),
        Err(DesktopWireError::LimitExceeded { .. })
    ));

    let mut unbal = sample_scene();
    unbal.draw_ranges.pop();
    unbal.widgets[0].draw_range_len = unbal.draw_ranges.len() as u32;
    sync_header(&mut unbal);
    assert_eq!(
        encode_scene_revision(&unbal),
        Err(DesktopWireError::UnbalancedGroup)
    );

    let mut underdeclared_depth = sample_scene();
    underdeclared_depth.widgets[0].clip_depth = 0;
    assert_eq!(
        encode_scene_revision(&underdeclared_depth),
        Err(DesktopWireError::ClipDepthExceeded { actual: 1, max: 0 })
    );

    assert_deep_group_rejected();

    let mut trailing = encoded.clone();
    trailing.push(0);
    assert_eq!(
        decode_scene_revision(&trailing),
        Err(DesktopWireError::TrailingBytes(1))
    );
    for len in 0..encoded.len() {
        assert!(decode_scene_revision(&encoded[..len]).is_err());
    }
}

fn assert_deep_group_rejected() {
    let mut deep = sample_scene();
    deep.draw_ranges.clear();
    for _ in 0..=MAX_CLIP_GROUP_DEPTH {
        deep.draw_ranges.push(DesktopDrawRangeRecord {
            widget_slot: 0,
            kind: DrawRangeKind::GroupPush,
            start_index: 0,
            count: 0,
            opacity: 1.0,
            clip_rect: WireRect::new(0.0, 0.0, 10.0, 10.0),
            clip_radius: 0.0,
        });
    }
    deep.widgets[0].draw_range_len = deep.draw_ranges.len() as u32;
    sync_header(&mut deep);
    assert!(matches!(
        encode_scene_revision(&deep),
        Err(DesktopWireError::ClipDepthExceeded { .. })
    ));
}

#[test]
fn scene_rejects_cross_widget_duplicate_and_bad_mesh_records() {
    assert_duplicate_and_cross_widget_errors();
    assert_mesh_topology_and_color_errors();
    assert_track_validation_errors();
}

fn assert_duplicate_and_cross_widget_errors() {
    let mut dup_slot = sample_scene();
    dup_slot.widgets.push(sample_widget(0, 0, 0));
    sync_header(&mut dup_slot);
    assert_eq!(
        encode_scene_revision(&dup_slot),
        Err(DesktopWireError::DuplicateEntry("widget.placement_slot"))
    );

    let mut dup_mesh = sample_scene();
    dup_mesh.meshes.push(sample_mesh(0, 0));
    sync_header(&mut dup_mesh);
    assert_eq!(
        encode_scene_revision(&dup_mesh),
        Err(DesktopWireError::DuplicateEntry("mesh_index"))
    );

    let mut bad_mesh_slot = sample_scene();
    bad_mesh_slot.meshes[0].widget_slot = 5;
    assert_eq!(
        encode_scene_revision(&bad_mesh_slot),
        Err(DesktopWireError::IndexOutOfBounds("mesh.widget_slot"))
    );

    let mut bad_count = sample_scene();
    bad_count.draw_ranges[1].count = 2;
    assert_eq!(
        encode_scene_revision(&bad_count),
        Err(DesktopWireError::IndexOutOfBounds("draw_range.mesh_index"))
    );

    let mut cross_group = sample_scene();
    cross_group.widgets = vec![sample_widget(0, 0, 1), sample_widget(1, 1, 1)];
    cross_group.draw_ranges = vec![
        DesktopDrawRangeRecord {
            kind: DrawRangeKind::GroupPush,
            ..sample_draw_ranges(0)[0]
        },
        DesktopDrawRangeRecord {
            kind: DrawRangeKind::GroupPop,
            ..sample_draw_ranges(1)[3]
        },
    ];
    sync_header(&mut cross_group);
    assert_eq!(
        encode_scene_revision(&cross_group),
        Err(DesktopWireError::UnbalancedGroup)
    );

    let mut cross_mesh = sample_scene();
    cross_mesh.widgets.push(sample_widget(1, 4, 1));
    cross_mesh.draw_ranges.push(DesktopDrawRangeRecord {
        widget_slot: 1,
        kind: DrawRangeKind::Mesh,
        start_index: 0,
        count: 1,
        opacity: 1.0,
        clip_rect: WireRect::new(0.0, 0.0, 10.0, 10.0),
        clip_radius: 0.0,
    });
    sync_header(&mut cross_mesh);
    assert_eq!(
        encode_scene_revision(&cross_mesh),
        Err(DesktopWireError::CrossWidgetReference(
            "draw_range.mesh_widget_slot"
        ))
    );
}

fn assert_mesh_topology_and_color_errors() {
    let mut bad_nan = sample_scene();
    bad_nan.meshes[0].points[0].x = f32::NAN;
    assert!(matches!(
        encode_scene_revision(&bad_nan),
        Err(DesktopWireError::NonFiniteFloat { .. })
    ));

    let mut bad_color = sample_scene();
    bad_color.meshes[0].points[4].a = 1.5;
    assert_eq!(
        encode_scene_revision(&bad_color),
        Err(DesktopWireError::MeshColorOutOfBounds(4))
    );

    let mut bad_corner = sample_scene();
    bad_corner.meshes[0].points[0].x = 0.2;
    assert_eq!(
        encode_scene_revision(&bad_corner),
        Err(DesktopWireError::InvalidMeshCorner(0))
    );

    let mut bad_edge = sample_scene();
    bad_edge.meshes[0].points[1].y = 0.1;
    assert_eq!(
        encode_scene_revision(&bad_edge),
        Err(DesktopWireError::InvalidMeshBoundary(1))
    );

    let mut fold = sample_scene();
    let mut pts = Vec::with_capacity(16);
    for r in 0..4 {
        for c in 0..4 {
            pts.push(MeshPointWire {
                x: c as f32 / 3.0,
                y: r as f32 / 3.0,
                r: 0.2,
                g: 0.4,
                b: 0.8,
                a: 1.0,
            });
        }
    }
    pts[5].x = 0.9;
    pts[5].y = 0.9;
    fold.meshes[0].rows = 4;
    fold.meshes[0].cols = 4;
    fold.meshes[0].points = pts;
    assert!(matches!(
        encode_scene_revision(&fold),
        Err(DesktopWireError::DegenerateMeshCell { .. })
    ));
}

fn assert_track_validation_errors() {
    let mut dup_track = sample_scene();
    dup_track.tracks.push(dup_track.tracks[0].clone());
    sync_header(&mut dup_track);
    assert_eq!(
        encode_scene_revision(&dup_track),
        Err(DesktopWireError::DuplicateEntry("track.property"))
    );

    let mut neg_kf = sample_scene();
    neg_kf.tracks[0].keyframes[0].offset = -0.25;
    assert!(matches!(
        encode_scene_revision(&neg_kf),
        Err(DesktopWireError::InvalidKeyframeOffset(ref s)) if s.starts_with('-')
    ));
}

#[test]
fn corrupted_and_garbage_bytes_never_panic() {
    let inputs: [&[u8]; 4] = [
        &[],
        b"KYLVDW01",
        &[0xFF; 64],
        b"BADMAGIC\x01\x00\x02\x00\x00\x00\x00\x00",
    ];
    for bytes in inputs {
        let _ = decode_capabilities(bytes);
        let _ = decode_visibility_update(bytes);
        let _ = decode_frame_sample(bytes);
        let _ = decode_presented_ack(bytes);
        let _ = decode_rejected_diagnostic(bytes);
        let _ = decode_scene_revision(bytes);
    }
}
