// SPDX-License-Identifier: MIT

use super::{
    DesktopCapabilities, DesktopDrawRangeRecord, DesktopFrameSample, DesktopMeshRecord,
    DesktopPresentedAck, DesktopRejectedDiagnostic, DesktopSceneHeader, DesktopSceneRevision,
    DesktopTrackRecord, DesktopVisibilityUpdate, DesktopWidgetRecord, DesktopWireError,
    DrawRangeKind, FEATURE_CAPTURE_EXCLUSION, FEATURE_GROUP_ISOLATION,
    FEATURE_PER_WIDGET_VISIBILITY, FEATURE_RETAINED_PAINTS, FEATURE_TRACK_SAMPLING,
    MAX_CLIP_GROUP_DEPTH, MAX_MESHES_PER_WIDGET, MAX_WIDGETS_PER_OUTPUT, MeshPointWire,
    TrackEasingWire, TrackKeyframeWire, TrackKindWire, TrackPropertyKind, WIDGET_FLAG_INTERACTIVE,
    WIDGET_FLAG_PRIVATE, WIDGET_FLAG_VISIBLE, WireRect, decode_capabilities, decode_frame_sample,
    decode_presented_ack, decode_rejected_diagnostic, decode_scene_revision,
    decode_visibility_update, encode_capabilities, encode_frame_sample, encode_presented_ack,
    encode_rejected_diagnostic, encode_scene_revision, encode_visibility_update,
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
        widgets: vec![DesktopWidgetRecord {
            placement_slot: 0,
            placement_id_hash: 0xDEAD_BEEF_CAFE_BABE,
            bounds: WireRect::new(96.0, 90.0, 320.0, 320.0),
            z_order: 10,
            opacity: 1.0,
            flags: WIDGET_FLAG_VISIBLE | WIDGET_FLAG_INTERACTIVE | WIDGET_FLAG_PRIVATE,
            draw_range_start: 0,
            draw_range_len: 4,
            clip_depth: 1,
        }],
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
        draw_ranges: sample_draw_ranges(),
    }
}

fn sample_draw_ranges() -> Vec<DesktopDrawRangeRecord> {
    let full = WireRect::new(0.0, 0.0, 320.0, 320.0);
    vec![
        DesktopDrawRangeRecord {
            widget_slot: 0,
            kind: DrawRangeKind::GroupPush,
            start_index: 0,
            count: 0,
            opacity: 0.5,
            clip_rect: full,
            clip_radius: 16.0,
        },
        DesktopDrawRangeRecord {
            widget_slot: 0,
            kind: DrawRangeKind::Mesh,
            start_index: 0,
            count: 1,
            opacity: 1.0,
            clip_rect: full,
            clip_radius: 160.0,
        },
        DesktopDrawRangeRecord {
            widget_slot: 0,
            kind: DrawRangeKind::RuneRange,
            start_index: 0,
            count: 12,
            opacity: 1.0,
            clip_rect: full,
            clip_radius: 0.0,
        },
        DesktopDrawRangeRecord {
            widget_slot: 0,
            kind: DrawRangeKind::GroupPop,
            start_index: 0,
            count: 0,
            opacity: 1.0,
            clip_rect: full,
            clip_radius: 0.0,
        },
    ]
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
fn scene_revision_round_trip_and_bounds_checks() {
    let scene = sample_scene();
    let encoded = encode_scene_revision(&scene).expect("encode scene");
    let decoded = decode_scene_revision(&encoded).expect("decode scene");
    assert_eq!(decoded, scene);

    // Reject too many widgets.
    let mut too_many = sample_scene();
    too_many.header.widget_count = (MAX_WIDGETS_PER_OUTPUT + 1) as u32;
    assert!(matches!(
        encode_scene_revision(&too_many),
        Err(DesktopWireError::LimitExceeded { .. })
    ));

    // Reject >8 meshes on a single widget.
    let mut too_many_meshes = sample_scene();
    too_many_meshes.meshes = (0..=(MAX_MESHES_PER_WIDGET as u8))
        .map(|i| sample_mesh(0, i))
        .collect();
    too_many_meshes.header.mesh_count = too_many_meshes.meshes.len() as u32;
    assert!(matches!(
        encode_scene_revision(&too_many_meshes),
        Err(DesktopWireError::LimitExceeded { .. })
    ));

    // Reject NaN float.
    let mut nan_scene = sample_scene();
    nan_scene.meshes[0].points[0].x = f32::NAN;
    assert!(matches!(
        encode_scene_revision(&nan_scene),
        Err(DesktopWireError::NonFiniteFloat { .. })
    ));

    // Reject unbalanced group push/pop.
    let mut unbal = sample_scene();
    unbal.draw_ranges.pop();
    unbal.header.draw_range_count = unbal.draw_ranges.len() as u32;
    unbal.widgets[0].draw_range_len = unbal.draw_ranges.len() as u32;
    assert!(matches!(
        encode_scene_revision(&unbal),
        Err(DesktopWireError::UnbalancedGroup)
    ));

    // Reject excessive nested group depth.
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
    deep.header.draw_range_count = deep.draw_ranges.len() as u32;
    deep.widgets[0].draw_range_len = deep.draw_ranges.len() as u32;
    assert!(matches!(
        encode_scene_revision(&deep),
        Err(DesktopWireError::ClipDepthExceeded { .. })
    ));

    // Reject trailing bytes and every truncation length (zero panics).
    let mut trailing = encoded.clone();
    trailing.push(0);
    assert!(matches!(
        decode_scene_revision(&trailing),
        Err(DesktopWireError::TrailingBytes(1))
    ));
    for len in 0..encoded.len() {
        assert!(decode_scene_revision(&encoded[..len]).is_err());
    }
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
