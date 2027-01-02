// SPDX-License-Identifier: MIT

use kylver_protocol::desktop_widgets::{
    DesktopCapabilities, DesktopMeshRecord, DesktopSceneHeader, DesktopSceneRevision,
    DesktopTrackRecord, DesktopWidgetRecord, DrawRangeKind, FEATURE_KNOWN_MASK,
    MAX_CLIP_GROUP_DEPTH, MAX_DESKTOP_PAYLOAD_BYTES, MAX_DRAW_RANGES_PER_PLANE,
    MAX_MESHES_PER_WIDGET, MAX_TRACKS_PER_PLANE, MAX_WIDGETS_PER_OUTPUT, MeshPointWire,
    TRACK_FLAG_ALTERNATE, TRACK_FLAG_REDUCED_MOTION_SNAP, TrackEasingWire, TrackKeyframeWire,
    TrackKindWire, TrackPropertyKind, WIDGET_FLAG_INTERACTIVE, WIDGET_FLAG_VISIBLE, WireRect,
    decode_capabilities, decode_frame_sample, decode_presented_ack, decode_rejected_diagnostic,
    decode_scene_revision, decode_visibility_update, encode_capabilities, encode_scene_revision,
};

use super::mesh_oracle::{CheckErr, fail};
use super::rng::Rng64;
use super::wire_raw::{check_control_roundtrips, raw_encode_scene};

pub struct RoundTripSpec {
    pub seed: u64,
    pub variant: u8,
}

pub struct FuzzSpec {
    pub seed: u64,
    pub mode: u8,
}

pub struct InvalidWireSpec {
    pub kind: u8,
    pub seed: u64,
}

struct MeshRef {
    widget_slot: u16,
    mesh_index: u8,
    dim: u8,
}

struct TrackRef {
    widget_slot: u16,
    node_key_hash: u64,
    prop: TrackPropertyKind,
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> WireRect {
    WireRect::new(x, y, w, h)
}

fn valid_mesh(spec: MeshRef) -> DesktopMeshRecord {
    let dim = spec.dim;
    let mut points = Vec::with_capacity((dim as usize) * (dim as usize));
    let step = 1.0 / (dim - 1) as f32;
    for r in 0..dim {
        for c in 0..dim {
            points.push(MeshPointWire {
                x: c as f32 * step,
                y: r as f32 * step,
                r: c as f32 * step,
                g: r as f32 * step,
                b: 0.5,
                a: 1.0,
            });
        }
    }
    DesktopMeshRecord {
        widget_slot: spec.widget_slot,
        mesh_index: spec.mesh_index,
        rows: dim,
        cols: dim,
        bounds: rect(0.0, 0.0, 320.0, 320.0),
        clip_rect: rect(0.0, 0.0, 320.0, 320.0),
        clip_radius: 16.0,
        opacity: 1.0,
        points,
    }
}

fn valid_track(spec: TrackRef) -> DesktopTrackRecord {
    DesktopTrackRecord {
        widget_slot: spec.widget_slot,
        node_key_hash: spec.node_key_hash,
        property_kind: spec.prop,
        track_kind: TrackKindWire::Loop,
        start_ms: 100,
        duration_ms: 900,
        easing: TrackEasingWire::EaseInOut,
        flags: TRACK_FLAG_REDUCED_MOTION_SNAP | TRACK_FLAG_ALTERNATE,
        rest_value: 0.65,
        from_value: 0.45,
        target_value: 0.85,
        keyframes: vec![
            TrackKeyframeWire {
                offset: 0.0,
                value: 0.45,
            },
            TrackKeyframeWire {
                offset: 1.0,
                value: 0.85,
            },
        ],
    }
}

fn empty_scene(seed: u64) -> DesktopSceneRevision {
    DesktopSceneRevision {
        header: DesktopSceneHeader {
            scene_seq: seed,
            generation: 1,
            resource_epoch: 1,
            widget_count: 0,
            mesh_count: 0,
            track_count: 0,
            draw_range_count: 0,
        },
        widgets: Vec::new(),
        meshes: Vec::new(),
        tracks: Vec::new(),
        draw_ranges: Vec::new(),
    }
}

fn grouped_mesh_ranges() -> Vec<kylver_protocol::desktop_widgets::DesktopDrawRangeRecord> {
    use kylver_protocol::desktop_widgets::DesktopDrawRangeRecord;
    let full = rect(0.0, 0.0, 320.0, 320.0);
    vec![
        DesktopDrawRangeRecord {
            widget_slot: 0,
            kind: DrawRangeKind::GroupPush,
            start_index: 0,
            count: 0,
            opacity: 0.5,
            clip_rect: full,
            clip_radius: 8.0,
        },
        DesktopDrawRangeRecord {
            widget_slot: 0,
            kind: DrawRangeKind::Mesh,
            start_index: 0,
            count: 1,
            opacity: 1.0,
            clip_rect: full,
            clip_radius: 8.0,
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

fn sample_scene(spec: RoundTripSpec) -> DesktopSceneRevision {
    if spec.variant == 3 {
        return empty_scene(spec.seed);
    }
    let dim = [2, 3, 8][(spec.variant as usize) % 3];
    let ranges = grouped_mesh_ranges();
    let widgets = vec![DesktopWidgetRecord {
        placement_slot: 0,
        placement_id_hash: spec.seed,
        bounds: rect(10.0, 20.0, 320.0, 320.0),
        z_order: 10,
        opacity: 1.0,
        flags: WIDGET_FLAG_VISIBLE | WIDGET_FLAG_INTERACTIVE,
        draw_range_start: 0,
        draw_range_len: ranges.len() as u32,
        clip_depth: 1,
    }];
    let meshes = vec![valid_mesh(MeshRef {
        widget_slot: 0,
        mesh_index: 0,
        dim,
    })];
    let tracks = vec![valid_track(TrackRef {
        widget_slot: 0,
        node_key_hash: 42,
        prop: TrackPropertyKind::Opacity,
    })];
    DesktopSceneRevision {
        header: DesktopSceneHeader {
            scene_seq: spec.seed,
            generation: 2,
            resource_epoch: 3,
            widget_count: widgets.len() as u32,
            mesh_count: meshes.len() as u32,
            track_count: tracks.len() as u32,
            draw_range_count: ranges.len() as u32,
        },
        widgets,
        meshes,
        tracks,
        draw_ranges: ranges,
    }
}

pub fn check_roundtrip(spec: RoundTripSpec) -> Result<(), CheckErr> {
    let seed = spec.seed;
    let scene = sample_scene(spec);
    let encoded =
        encode_scene_revision(&scene).map_err(|e| fail("encode-valid-scene", format!("{e}")))?;
    let decoded =
        decode_scene_revision(&encoded).map_err(|e| fail("decode-valid-scene", format!("{e}")))?;
    if decoded != scene {
        return Err(fail("scene-roundtrip-eq", "decoded scene differs"));
    }
    check_control_roundtrips(seed)
}

pub fn check_fuzz_mutation(spec: FuzzSpec) -> Result<(), CheckErr> {
    let mut rng = Rng64::new(spec.seed);
    let scene = sample_scene(RoundTripSpec {
        seed: spec.seed,
        variant: 1,
    });
    let base = encode_scene_revision(&scene).map_err(|e| fail("fuzz-base", format!("{e}")))?;
    match spec.mode {
        0 => fuzz_bit_flip(&base, &mut rng),
        1 => fuzz_truncate(&base, &mut rng)?,
        2 => fuzz_trailing(&base)?,
        3 => fuzz_header_reserved(&base)?,
        4 => fuzz_oversized_payload(),
        _ => fuzz_all_decoders_random(&mut rng),
    }
    Ok(())
}

fn fuzz_bit_flip(base: &[u8], rng: &mut Rng64) {
    let mut buf = base.to_vec();
    let idx = rng.range_usize(buf.len());
    let xor = 1u8 << rng.range_usize(8);
    buf[idx] ^= xor;
    let _ = decode_scene_revision(&buf);
}

fn fuzz_truncate(base: &[u8], rng: &mut Rng64) -> Result<(), CheckErr> {
    let cut = rng.range_usize(base.len());
    if decode_scene_revision(&base[..cut]).is_ok() {
        return Err(fail("fuzz-truncate-rejected", format!("cut={cut}")));
    }
    Ok(())
}

fn fuzz_trailing(base: &[u8]) -> Result<(), CheckErr> {
    let mut buf = base.to_vec();
    buf.push(0xAA);
    if decode_scene_revision(&buf).is_ok() {
        return Err(fail("fuzz-trailing-rejected", "trailing byte accepted"));
    }
    Ok(())
}

fn fuzz_header_reserved(base: &[u8]) -> Result<(), CheckErr> {
    let mut buf = base.to_vec();
    buf[12] = 1;
    if decode_scene_revision(&buf).is_ok() {
        return Err(fail("fuzz-reserved-rejected", "non-zero reserved accepted"));
    }
    Ok(())
}

fn fuzz_oversized_payload() {
    let big = vec![0u8; MAX_DESKTOP_PAYLOAD_BYTES + 1];
    let _ = decode_scene_revision(&big);
    let _ = decode_capabilities(&big);
    let _ = decode_visibility_update(&big);
    let _ = decode_frame_sample(&big);
    let _ = decode_presented_ack(&big);
    let _ = decode_rejected_diagnostic(&big);
}

fn fuzz_all_decoders_random(rng: &mut Rng64) {
    let len = rng.range_usize(128);
    let mut buf = Vec::with_capacity(len);
    for _ in 0..len {
        buf.push((rng.next_u64() & 0xFF) as u8);
    }
    let _ = decode_scene_revision(&buf);
    let _ = decode_capabilities(&buf);
    let _ = decode_visibility_update(&buf);
    let _ = decode_frame_sample(&buf);
    let _ = decode_presented_ack(&buf);
    let _ = decode_rejected_diagnostic(&buf);
}

pub fn check_invalid_wire(spec: InvalidWireSpec) -> Result<(), CheckErr> {
    if spec.kind == 14 {
        return check_invalid_caps();
    }
    let mut scene = sample_scene(RoundTripSpec {
        seed: spec.seed,
        variant: 1,
    });
    let label = mutate_invalid_scene(spec.kind, &mut scene);
    assert_both_reject(&scene, label)
}

fn assert_both_reject(scene: &DesktopSceneRevision, label: &str) -> Result<(), CheckErr> {
    if encode_scene_revision(scene).is_ok() {
        return Err(fail(
            "encode-rejects-invalid",
            format!("{label} accepted on encode"),
        ));
    }
    let raw = raw_encode_scene(scene);
    if decode_scene_revision(&raw).is_ok() {
        return Err(fail(
            "decode-rejects-invalid",
            format!("{label} accepted on decode"),
        ));
    }
    Ok(())
}

fn check_invalid_caps() -> Result<(), CheckErr> {
    let bad = DesktopCapabilities {
        feature_bits: FEATURE_KNOWN_MASK | (1 << 31),
        max_widgets: MAX_WIDGETS_PER_OUTPUT as u32,
        max_meshes: 8,
        max_tracks: 8,
        max_payload_bytes: 1024,
    };
    if encode_capabilities(&bad).is_ok() {
        return Err(fail("caps-unknown-flag-encode", "accepted unknown flag"));
    }
    Ok(())
}

fn mutate_invalid_scene(kind: u8, s: &mut DesktopSceneRevision) -> &'static str {
    match kind {
        0 => {
            add_too_many_widgets(s);
            "too-many-widgets"
        }
        1 => {
            add_too_many_meshes(s);
            "too-many-meshes-per-widget"
        }
        2 => {
            add_too_many_tracks(s);
            "too-many-tracks"
        }
        3 => {
            s.meshes[0].rows = 9;
            "mesh-rows-9"
        }
        4 => {
            s.meshes[0].points.pop();
            "mesh-point-count-mismatch"
        }
        5 => {
            let dup = s.tracks[0].clone();
            s.tracks.push(dup);
            s.header.track_count = s.tracks.len() as u32;
            "duplicate-track-writer"
        }
        6 => {
            add_second_widget(s);
            s.draw_ranges[1].widget_slot = 1;
            "cross-widget-draw-range"
        }
        7 => {
            add_second_widget(s);
            s.meshes[0].widget_slot = 1;
            "cross-widget-mesh-ref"
        }
        8 => {
            s.widgets[0].clip_depth = 0;
            "underdeclared-clip-depth"
        }
        9 => {
            s.widgets[0].clip_depth = MAX_CLIP_GROUP_DEPTH + 1;
            "clip-depth-over-max"
        }
        10 => {
            s.meshes[0].points[0].r = 1.25;
            "mesh-color-over-1"
        }
        11 => {
            s.meshes[0].points[0].a = -0.1;
            "mesh-color-negative"
        }
        12 => {
            s.draw_ranges.pop();
            s.widgets[0].draw_range_len -= 1;
            s.header.draw_range_count = s.draw_ranges.len() as u32;
            "unbalanced-group"
        }
        _ => {
            add_too_many_ranges(s);
            "too-many-draw-ranges"
        }
    }
}

fn add_second_widget(s: &mut DesktopSceneRevision) {
    s.widgets.push(DesktopWidgetRecord {
        placement_slot: 1,
        placement_id_hash: 999,
        bounds: rect(0.0, 0.0, 50.0, 50.0),
        z_order: 1,
        opacity: 1.0,
        flags: WIDGET_FLAG_VISIBLE,
        draw_range_start: s.draw_ranges.len() as u32,
        draw_range_len: 0,
        clip_depth: 0,
    });
    s.header.widget_count = s.widgets.len() as u32;
}

fn add_too_many_widgets(s: &mut DesktopSceneRevision) {
    for slot in 1..=(MAX_WIDGETS_PER_OUTPUT as u16) {
        s.widgets.push(DesktopWidgetRecord {
            placement_slot: slot,
            placement_id_hash: u64::from(slot),
            bounds: rect(0.0, 0.0, 10.0, 10.0),
            z_order: 0,
            opacity: 1.0,
            flags: WIDGET_FLAG_VISIBLE,
            draw_range_start: s.draw_ranges.len() as u32,
            draw_range_len: 0,
            clip_depth: 0,
        });
    }
    s.header.widget_count = s.widgets.len() as u32;
}

fn add_too_many_meshes(s: &mut DesktopSceneRevision) {
    for idx in 1..=(MAX_MESHES_PER_WIDGET as u8) {
        s.meshes.push(valid_mesh(MeshRef {
            widget_slot: 0,
            mesh_index: idx,
            dim: 2,
        }));
    }
    s.header.mesh_count = s.meshes.len() as u32;
}

fn add_too_many_tracks(s: &mut DesktopSceneRevision) {
    for i in 1..=(MAX_TRACKS_PER_PLANE as u64) {
        s.tracks.push(valid_track(TrackRef {
            widget_slot: 0,
            node_key_hash: 1000 + i,
            prop: TrackPropertyKind::Opacity,
        }));
    }
    s.header.track_count = s.tracks.len() as u32;
}

fn add_too_many_ranges(s: &mut DesktopSceneRevision) {
    let base = s.draw_ranges.len();
    for _ in base..=MAX_DRAW_RANGES_PER_PLANE {
        s.draw_ranges
            .push(kylver_protocol::desktop_widgets::DesktopDrawRangeRecord {
                widget_slot: 0,
                kind: DrawRangeKind::RuneRange,
                start_index: 0,
                count: 1,
                opacity: 1.0,
                clip_rect: rect(0.0, 0.0, 10.0, 10.0),
                clip_radius: 0.0,
            });
    }
    s.widgets[0].draw_range_len = s.draw_ranges.len() as u32;
    s.header.draw_range_count = s.draw_ranges.len() as u32;
}
