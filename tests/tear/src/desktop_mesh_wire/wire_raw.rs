// SPDX-License-Identifier: MIT

use kylver_protocol::desktop_widgets::{
    DESKTOP_WIRE_MAGIC, DESKTOP_WIRE_VERSION, DesktopCapabilities, DesktopFrameSample,
    DesktopMeshRecord, DesktopPresentedAck, DesktopRejectedDiagnostic, DesktopSceneRevision,
    DesktopTrackRecord, DesktopVisibilityUpdate, DesktopWidgetRecord, FEATURE_KNOWN_MASK,
    MAX_DESKTOP_PAYLOAD_BYTES, MAX_MESHES_PER_PLANE, MAX_TRACKS_PER_PLANE, MAX_WIDGETS_PER_OUTPUT,
    WireRect, decode_capabilities, decode_frame_sample, decode_presented_ack,
    decode_rejected_diagnostic, decode_visibility_update, encode_capabilities, encode_frame_sample,
    encode_presented_ack, encode_rejected_diagnostic, encode_visibility_update,
};

use super::mesh_oracle::{CheckErr, fail};

pub fn check_control_roundtrips(seed: u64) -> Result<(), CheckErr> {
    let caps = DesktopCapabilities {
        feature_bits: FEATURE_KNOWN_MASK,
        max_widgets: MAX_WIDGETS_PER_OUTPUT as u32,
        max_meshes: MAX_MESHES_PER_PLANE as u32,
        max_tracks: MAX_TRACKS_PER_PLANE as u32,
        max_payload_bytes: MAX_DESKTOP_PAYLOAD_BYTES as u32,
    };
    let cb = encode_capabilities(&caps).map_err(|e| fail("enc-caps", format!("{e}")))?;
    if decode_capabilities(&cb).map_err(|e| fail("dec-caps", format!("{e}")))? != caps {
        return Err(fail("caps-rt", "mismatch"));
    }
    let vis = DesktopVisibilityUpdate {
        generation: seed,
        widget_slot: (seed as u16) % (MAX_WIDGETS_PER_OUTPUT as u16),
        visible: (seed & 1) == 0,
        occluded: (seed & 2) != 0,
        capture_active: (seed & 4) != 0,
    };
    let vb = encode_visibility_update(&vis).map_err(|e| fail("enc-vis", format!("{e}")))?;
    if decode_visibility_update(&vb).map_err(|e| fail("dec-vis", format!("{e}")))? != vis {
        return Err(fail("vis-rt", "mismatch"));
    }
    let fs = DesktopFrameSample {
        generation: seed,
        output_id_hash: seed.wrapping_mul(3),
        monotonic_ms: 42_000 + seed,
        refresh_mhz: 144_000,
    };
    let fb = encode_frame_sample(&fs).map_err(|e| fail("enc-fs", format!("{e}")))?;
    if decode_frame_sample(&fb).map_err(|e| fail("dec-fs", format!("{e}")))? != fs {
        return Err(fail("fs-rt", "mismatch"));
    }
    let ack = DesktopPresentedAck {
        scene_seq: seed,
        generation: 1,
        monotonic_ms: 99_000,
        input_applied: (seed & 1) == 1,
    };
    let ab = encode_presented_ack(&ack).map_err(|e| fail("enc-ack", format!("{e}")))?;
    if decode_presented_ack(&ab).map_err(|e| fail("dec-ack", format!("{e}")))? != ack {
        return Err(fail("ack-rt", "mismatch"));
    }
    let diag = DesktopRejectedDiagnostic {
        scene_seq: seed,
        generation: 1,
        record_kind: 2,
        record_index: 0,
        error_code: 7,
        message: "bad record".to_owned(),
    };
    let db = encode_rejected_diagnostic(&diag).map_err(|e| fail("enc-diag", format!("{e}")))?;
    if decode_rejected_diagnostic(&db).map_err(|e| fail("dec-diag", format!("{e}")))? != diag {
        return Err(fail("diag-rt", "mismatch"));
    }
    Ok(())
}

pub fn raw_encode_scene(s: &DesktopSceneRevision) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&DESKTOP_WIRE_MAGIC);
    b.extend_from_slice(&DESKTOP_WIRE_VERSION.to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(&s.header.scene_seq.to_le_bytes());
    b.extend_from_slice(&s.header.generation.to_le_bytes());
    b.extend_from_slice(&s.header.resource_epoch.to_le_bytes());
    b.extend_from_slice(&s.header.widget_count.to_le_bytes());
    b.extend_from_slice(&s.header.mesh_count.to_le_bytes());
    b.extend_from_slice(&s.header.track_count.to_le_bytes());
    b.extend_from_slice(&s.header.draw_range_count.to_le_bytes());
    for w in &s.widgets {
        put_widget(&mut b, w);
    }
    for m in &s.meshes {
        put_mesh(&mut b, m);
    }
    for t in &s.tracks {
        put_track(&mut b, t);
    }
    for r in &s.draw_ranges {
        b.extend_from_slice(&r.widget_slot.to_le_bytes());
        b.push(r.kind as u8);
        b.extend_from_slice(&r.start_index.to_le_bytes());
        b.extend_from_slice(&r.count.to_le_bytes());
        b.extend_from_slice(&r.opacity.to_le_bytes());
        put_rect(&mut b, r.clip_rect);
        b.extend_from_slice(&r.clip_radius.to_le_bytes());
    }
    b
}

fn put_rect(b: &mut Vec<u8>, r: WireRect) {
    for v in [r.x, r.y, r.width, r.height] {
        b.extend_from_slice(&v.to_le_bytes());
    }
}

fn put_widget(b: &mut Vec<u8>, w: &DesktopWidgetRecord) {
    b.extend_from_slice(&w.placement_slot.to_le_bytes());
    b.extend_from_slice(&w.placement_id_hash.to_le_bytes());
    put_rect(b, w.bounds);
    b.extend_from_slice(&w.z_order.to_le_bytes());
    b.extend_from_slice(&w.opacity.to_le_bytes());
    b.extend_from_slice(&w.flags.to_le_bytes());
    b.extend_from_slice(&w.draw_range_start.to_le_bytes());
    b.extend_from_slice(&w.draw_range_len.to_le_bytes());
    b.push(w.clip_depth);
}

fn put_mesh(b: &mut Vec<u8>, m: &DesktopMeshRecord) {
    b.extend_from_slice(&m.widget_slot.to_le_bytes());
    b.push(m.mesh_index);
    b.push(m.rows);
    b.push(m.cols);
    put_rect(b, m.bounds);
    put_rect(b, m.clip_rect);
    b.extend_from_slice(&m.clip_radius.to_le_bytes());
    b.extend_from_slice(&m.opacity.to_le_bytes());
    for pt in &m.points {
        for v in [pt.x, pt.y, pt.r, pt.g, pt.b, pt.a] {
            b.extend_from_slice(&v.to_le_bytes());
        }
    }
}

fn put_track(b: &mut Vec<u8>, t: &DesktopTrackRecord) {
    b.extend_from_slice(&t.widget_slot.to_le_bytes());
    b.extend_from_slice(&t.node_key_hash.to_le_bytes());
    b.push(t.property_kind as u8);
    b.push(t.track_kind as u8);
    b.extend_from_slice(&t.start_ms.to_le_bytes());
    b.extend_from_slice(&t.duration_ms.to_le_bytes());
    b.push(t.easing as u8);
    b.extend_from_slice(&t.flags.to_le_bytes());
    b.extend_from_slice(&t.rest_value.to_le_bytes());
    b.extend_from_slice(&t.from_value.to_le_bytes());
    b.extend_from_slice(&t.target_value.to_le_bytes());
    b.push(t.keyframes.len() as u8);
    for kf in &t.keyframes {
        b.extend_from_slice(&kf.offset.to_le_bytes());
        b.extend_from_slice(&kf.value.to_le_bytes());
    }
}
