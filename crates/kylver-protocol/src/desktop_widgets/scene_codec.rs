// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;

use super::codec::{
    HEADER_SIZE, KIND_SCENE_REVISION, WireReader, WireWriter, validate_opacity, validate_radius,
    validate_rect,
};
use super::mesh_validate::validate_mesh_record;
use super::records::{
    DesktopDrawRangeRecord, DesktopMeshRecord, DesktopSceneHeader, DesktopSceneRevision,
    DesktopTrackRecord, DesktopWidgetRecord, DrawRangeKind, MeshPointWire, TrackEasingWire,
    TrackKeyframeWire, TrackKindWire, TrackPropertyKind,
};
use super::{
    DesktopWireError, MAX_CLIP_GROUP_DEPTH, MAX_DRAW_RANGES_PER_PLANE, MAX_KEYFRAMES_PER_TRACK,
    MAX_MESH_DIM, MAX_MESHES_PER_PLANE, MAX_MESHES_PER_WIDGET, MAX_TRACKS_PER_PLANE,
    MAX_WIDGETS_PER_OUTPUT, MIN_MESH_DIM, TRACK_FLAG_KNOWN_MASK, WIDGET_FLAG_KNOWN_MASK,
};

pub fn encode_scene_revision(rev: &DesktopSceneRevision) -> Result<Vec<u8>, DesktopWireError> {
    validate_scene_revision(rev)?;
    let mut w = WireWriter::with_capacity(HEADER_SIZE + 64);
    w.write_header(KIND_SCENE_REVISION);
    write_header(&mut w, &rev.header);
    for widget in &rev.widgets {
        write_widget(&mut w, widget);
    }
    for mesh in &rev.meshes {
        write_mesh(&mut w, mesh);
    }
    for track in &rev.tracks {
        write_track(&mut w, track);
    }
    for range in &rev.draw_ranges {
        write_draw_range(&mut w, range);
    }
    w.finish()
}

pub fn decode_scene_revision(bytes: &[u8]) -> Result<DesktopSceneRevision, DesktopWireError> {
    let mut r = WireReader::new(bytes)?;
    r.read_header(KIND_SCENE_REVISION)?;
    let header = read_header(&mut r)?;
    validate_header_counts(&header)?;

    let mut widgets = Vec::with_capacity(header.widget_count as usize);
    for _ in 0..header.widget_count {
        widgets.push(read_widget(&mut r)?);
    }
    let mut meshes = Vec::with_capacity(header.mesh_count as usize);
    for _ in 0..header.mesh_count {
        meshes.push(read_mesh(&mut r)?);
    }
    let mut tracks = Vec::with_capacity(header.track_count as usize);
    for _ in 0..header.track_count {
        tracks.push(read_track(&mut r)?);
    }
    let mut draw_ranges = Vec::with_capacity(header.draw_range_count as usize);
    for _ in 0..header.draw_range_count {
        draw_ranges.push(read_draw_range(&mut r)?);
    }
    r.finish()?;

    let rev = DesktopSceneRevision {
        header,
        widgets,
        meshes,
        tracks,
        draw_ranges,
    };
    validate_scene_revision(&rev)?;
    Ok(rev)
}

pub fn validate_scene_revision(rev: &DesktopSceneRevision) -> Result<(), DesktopWireError> {
    validate_header_counts(&rev.header)?;
    check_count(
        "widgets",
        rev.header.widget_count as usize,
        rev.widgets.len(),
    )?;
    check_count("meshes", rev.header.mesh_count as usize, rev.meshes.len())?;
    check_count("tracks", rev.header.track_count as usize, rev.tracks.len())?;
    check_count(
        "draw_ranges",
        rev.header.draw_range_count as usize,
        rev.draw_ranges.len(),
    )?;

    let range_count = rev.draw_ranges.len();

    let valid_slots = validate_widgets(&rev.widgets, range_count)?;
    validate_meshes(&rev.meshes, &valid_slots)?;
    validate_tracks(&rev.tracks, &valid_slots)?;
    validate_draw_ranges(&rev.widgets, &rev.draw_ranges, &rev.meshes)
}

fn validate_header_counts(h: &DesktopSceneHeader) -> Result<(), DesktopWireError> {
    check_limit(
        "widget_count",
        h.widget_count as usize,
        MAX_WIDGETS_PER_OUTPUT,
    )?;
    check_limit("mesh_count", h.mesh_count as usize, MAX_MESHES_PER_PLANE)?;
    check_limit("track_count", h.track_count as usize, MAX_TRACKS_PER_PLANE)?;
    check_limit(
        "draw_range_count",
        h.draw_range_count as usize,
        MAX_DRAW_RANGES_PER_PLANE,
    )
}

fn validate_widgets(
    widgets: &[DesktopWidgetRecord],
    range_count: usize,
) -> Result<BTreeSet<u16>, DesktopWireError> {
    let mut seen_slots = BTreeSet::new();
    for w in widgets {
        if w.placement_slot as usize >= MAX_WIDGETS_PER_OUTPUT {
            return Err(DesktopWireError::OutOfRange {
                field: "widget.placement_slot",
                value: w.placement_slot as usize,
            });
        }
        if !seen_slots.insert(w.placement_slot) {
            return Err(DesktopWireError::DuplicateEntry("widget.placement_slot"));
        }
        if w.flags & !WIDGET_FLAG_KNOWN_MASK != 0 {
            return Err(DesktopWireError::UnknownFlags {
                field: "widget.flags",
                value: w.flags,
            });
        }
        validate_rect(w.bounds, "widget.bounds")?;
        validate_opacity(w.opacity, "widget.opacity")?;
        if w.clip_depth > MAX_CLIP_GROUP_DEPTH {
            return Err(DesktopWireError::ClipDepthExceeded {
                actual: w.clip_depth,
                max: MAX_CLIP_GROUP_DEPTH,
            });
        }
        let end = (w.draw_range_start as usize)
            .checked_add(w.draw_range_len as usize)
            .ok_or(DesktopWireError::Overflow("widget.draw_range"))?;
        if end > range_count {
            return Err(DesktopWireError::IndexOutOfBounds("widget.draw_range"));
        }
    }
    Ok(seen_slots)
}

fn validate_meshes(
    meshes: &[DesktopMeshRecord],
    valid_slots: &BTreeSet<u16>,
) -> Result<(), DesktopWireError> {
    let mut per_widget = [0usize; MAX_WIDGETS_PER_OUTPUT];
    let mut seen = BTreeSet::new();
    for m in meshes {
        if !valid_slots.contains(&m.widget_slot) {
            return Err(DesktopWireError::IndexOutOfBounds("mesh.widget_slot"));
        }
        if !seen.insert((m.widget_slot, m.mesh_index)) {
            return Err(DesktopWireError::DuplicateEntry("mesh_index"));
        }
        per_widget[m.widget_slot as usize] += 1;
        if per_widget[m.widget_slot as usize] > MAX_MESHES_PER_WIDGET {
            return Err(DesktopWireError::LimitExceeded {
                field: "meshes_per_widget",
                actual: per_widget[m.widget_slot as usize],
                max: MAX_MESHES_PER_WIDGET,
            });
        }
        validate_mesh_record(m)?;
    }
    Ok(())
}

fn validate_tracks(
    tracks: &[DesktopTrackRecord],
    valid_slots: &BTreeSet<u16>,
) -> Result<(), DesktopWireError> {
    let mut seen_writers = BTreeSet::new();
    for t in tracks {
        validate_track_record(t, valid_slots)?;
        let writer_key = (t.widget_slot, t.node_key_hash, t.property_kind as u8);
        if !seen_writers.insert(writer_key) {
            return Err(DesktopWireError::DuplicateEntry("track.property"));
        }
    }
    Ok(())
}

fn validate_track_record(
    t: &DesktopTrackRecord,
    valid_slots: &BTreeSet<u16>,
) -> Result<(), DesktopWireError> {
    if !valid_slots.contains(&t.widget_slot) {
        return Err(DesktopWireError::IndexOutOfBounds("track.widget_slot"));
    }
    if t.flags & !TRACK_FLAG_KNOWN_MASK != 0 {
        return Err(DesktopWireError::UnknownFlags {
            field: "track.flags",
            value: t.flags,
        });
    }
    if ![t.rest_value, t.from_value, t.target_value]
        .into_iter()
        .all(f32::is_finite)
    {
        return Err(DesktopWireError::NonFiniteFloat {
            field: "track.value",
        });
    }
    check_limit(
        "track.keyframes",
        t.keyframes.len(),
        MAX_KEYFRAMES_PER_TRACK,
    )?;
    for kf in &t.keyframes {
        validate_keyframe(kf)?;
    }
    Ok(())
}

fn validate_keyframe(kf: &TrackKeyframeWire) -> Result<(), DesktopWireError> {
    if !kf.offset.is_finite() || !kf.value.is_finite() {
        return Err(DesktopWireError::NonFiniteFloat {
            field: "track.keyframe",
        });
    }
    if !(0.0..=1.0).contains(&kf.offset) {
        return Err(DesktopWireError::InvalidKeyframeOffset(format!(
            "{:.4}",
            kf.offset
        )));
    }
    Ok(())
}

fn validate_draw_ranges(
    widgets: &[DesktopWidgetRecord],
    ranges: &[DesktopDrawRangeRecord],
    meshes: &[DesktopMeshRecord],
) -> Result<(), DesktopWireError> {
    let mut covered = vec![false; ranges.len()];
    for w in widgets {
        validate_widget_draw_slice(w, ranges, meshes, &mut covered)?;
    }
    if covered.iter().any(|&used| !used) {
        return Err(DesktopWireError::CrossWidgetReference("draw_range.orphan"));
    }
    Ok(())
}

fn validate_widget_draw_slice(
    w: &DesktopWidgetRecord,
    ranges: &[DesktopDrawRangeRecord],
    meshes: &[DesktopMeshRecord],
    covered: &mut [bool],
) -> Result<(), DesktopWireError> {
    let start = w.draw_range_start as usize;
    let end = start
        .checked_add(w.draw_range_len as usize)
        .ok_or(DesktopWireError::Overflow("widget.draw_range"))?;
    let mut depth: u8 = 0;
    let mut max_depth: u8 = 0;
    for idx in start..end {
        if covered[idx] {
            return Err(DesktopWireError::DuplicateEntry("widget.draw_range"));
        }
        covered[idx] = true;
        let r = &ranges[idx];
        if r.widget_slot != w.placement_slot {
            return Err(DesktopWireError::CrossWidgetReference(
                "draw_range.widget_slot",
            ));
        }
        depth = validate_draw_range_record(r, meshes, depth)?;
        max_depth = max_depth.max(depth);
    }
    if depth != 0 {
        return Err(DesktopWireError::UnbalancedGroup);
    }
    if w.clip_depth < max_depth {
        return Err(DesktopWireError::ClipDepthExceeded {
            actual: max_depth,
            max: w.clip_depth,
        });
    }
    Ok(())
}

fn validate_draw_range_record(
    r: &DesktopDrawRangeRecord,
    meshes: &[DesktopMeshRecord],
    depth: u8,
) -> Result<u8, DesktopWireError> {
    validate_opacity(r.opacity, "draw_range.opacity")?;
    validate_rect(r.clip_rect, "draw_range.clip_rect")?;
    validate_radius(r.clip_radius, "draw_range.clip_radius")?;
    update_draw_range_depth(r, meshes, depth)
}

fn update_draw_range_depth(
    r: &DesktopDrawRangeRecord,
    meshes: &[DesktopMeshRecord],
    depth: u8,
) -> Result<u8, DesktopWireError> {
    match r.kind {
        DrawRangeKind::Mesh => {
            validate_mesh_draw_range(r, meshes)?;
            Ok(depth)
        }
        DrawRangeKind::GroupPush => {
            let next = depth
                .checked_add(1)
                .ok_or(DesktopWireError::ClipDepthExceeded {
                    actual: u8::MAX,
                    max: MAX_CLIP_GROUP_DEPTH,
                })?;
            if next > MAX_CLIP_GROUP_DEPTH {
                return Err(DesktopWireError::ClipDepthExceeded {
                    actual: next,
                    max: MAX_CLIP_GROUP_DEPTH,
                });
            }
            Ok(next)
        }
        DrawRangeKind::GroupPop => depth
            .checked_sub(1)
            .ok_or(DesktopWireError::UnbalancedGroup),
        DrawRangeKind::RuneRange => Ok(depth),
    }
}

fn validate_mesh_draw_range(
    r: &DesktopDrawRangeRecord,
    meshes: &[DesktopMeshRecord],
) -> Result<(), DesktopWireError> {
    let start = r.start_index as usize;
    let end = start
        .checked_add(r.count as usize)
        .ok_or(DesktopWireError::Overflow("draw_range.mesh_index"))?;
    if end > meshes.len() {
        return Err(DesktopWireError::IndexOutOfBounds("draw_range.mesh_index"));
    }
    for mesh in &meshes[start..end] {
        if mesh.widget_slot != r.widget_slot {
            return Err(DesktopWireError::CrossWidgetReference(
                "draw_range.mesh_widget_slot",
            ));
        }
    }
    Ok(())
}

fn check_limit(field: &'static str, actual: usize, max: usize) -> Result<(), DesktopWireError> {
    if actual > max {
        return Err(DesktopWireError::LimitExceeded { field, actual, max });
    }
    Ok(())
}

fn check_count(
    field: &'static str,
    expected: usize,
    actual: usize,
) -> Result<(), DesktopWireError> {
    if expected != actual {
        return Err(DesktopWireError::CountMismatch {
            field,
            expected,
            actual,
        });
    }
    Ok(())
}

fn write_header(w: &mut WireWriter, h: &DesktopSceneHeader) {
    w.write_u64(h.scene_seq);
    w.write_u64(h.generation);
    w.write_u64(h.resource_epoch);
    w.write_u32(h.widget_count);
    w.write_u32(h.mesh_count);
    w.write_u32(h.track_count);
    w.write_u32(h.draw_range_count);
}

fn read_header(r: &mut WireReader<'_>) -> Result<DesktopSceneHeader, DesktopWireError> {
    Ok(DesktopSceneHeader {
        scene_seq: r.read_u64()?,
        generation: r.read_u64()?,
        resource_epoch: r.read_u64()?,
        widget_count: r.read_u32()?,
        mesh_count: r.read_u32()?,
        track_count: r.read_u32()?,
        draw_range_count: r.read_u32()?,
    })
}

fn write_widget(w: &mut WireWriter, rec: &DesktopWidgetRecord) {
    w.write_u16(rec.placement_slot);
    w.write_u64(rec.placement_id_hash);
    w.write_rect(rec.bounds);
    w.write_i32(rec.z_order);
    w.write_f32(rec.opacity);
    w.write_u32(rec.flags);
    w.write_u32(rec.draw_range_start);
    w.write_u32(rec.draw_range_len);
    w.write_u8(rec.clip_depth);
}

fn read_widget(r: &mut WireReader<'_>) -> Result<DesktopWidgetRecord, DesktopWireError> {
    Ok(DesktopWidgetRecord {
        placement_slot: r.read_u16()?,
        placement_id_hash: r.read_u64()?,
        bounds: r.read_rect("widget.bounds")?,
        z_order: r.read_i32()?,
        opacity: r.read_f32("widget.opacity")?,
        flags: r.read_u32()?,
        draw_range_start: r.read_u32()?,
        draw_range_len: r.read_u32()?,
        clip_depth: r.read_u8()?,
    })
}

fn write_mesh(w: &mut WireWriter, m: &DesktopMeshRecord) {
    w.write_u16(m.widget_slot);
    w.write_u8(m.mesh_index);
    w.write_u8(m.rows);
    w.write_u8(m.cols);
    w.write_rect(m.bounds);
    w.write_rect(m.clip_rect);
    w.write_f32(m.clip_radius);
    w.write_f32(m.opacity);
    for pt in &m.points {
        w.write_f32(pt.x);
        w.write_f32(pt.y);
        w.write_f32(pt.r);
        w.write_f32(pt.g);
        w.write_f32(pt.b);
        w.write_f32(pt.a);
    }
}

fn read_mesh(r: &mut WireReader<'_>) -> Result<DesktopMeshRecord, DesktopWireError> {
    let widget_slot = r.read_u16()?;
    let mesh_index = r.read_u8()?;
    let rows = r.read_u8()?;
    let cols = r.read_u8()?;
    if !(MIN_MESH_DIM..=MAX_MESH_DIM).contains(&rows)
        || !(MIN_MESH_DIM..=MAX_MESH_DIM).contains(&cols)
    {
        return Err(DesktopWireError::InvalidMeshDimensions { rows, cols });
    }
    let bounds = r.read_rect("mesh.bounds")?;
    let clip_rect = r.read_rect("mesh.clip_rect")?;
    let clip_radius = r.read_f32("mesh.clip_radius")?;
    let opacity = r.read_f32("mesh.opacity")?;
    let count = (rows as usize) * (cols as usize);
    let mut points = Vec::with_capacity(count);
    for _ in 0..count {
        points.push(MeshPointWire {
            x: r.read_f32("mesh.point.x")?,
            y: r.read_f32("mesh.point.y")?,
            r: r.read_f32("mesh.point.r")?,
            g: r.read_f32("mesh.point.g")?,
            b: r.read_f32("mesh.point.b")?,
            a: r.read_f32("mesh.point.a")?,
        });
    }
    Ok(DesktopMeshRecord {
        widget_slot,
        mesh_index,
        rows,
        cols,
        bounds,
        clip_rect,
        clip_radius,
        opacity,
        points,
    })
}

fn write_track(w: &mut WireWriter, t: &DesktopTrackRecord) {
    w.write_u16(t.widget_slot);
    w.write_u64(t.node_key_hash);
    w.write_u8(t.property_kind as u8);
    w.write_u8(t.track_kind as u8);
    w.write_u64(t.start_ms);
    w.write_u64(t.duration_ms);
    w.write_u8(t.easing as u8);
    w.write_u32(t.flags);
    w.write_f32(t.rest_value);
    w.write_f32(t.from_value);
    w.write_f32(t.target_value);
    w.write_u8(t.keyframes.len() as u8);
    for kf in &t.keyframes {
        w.write_f32(kf.offset);
        w.write_f32(kf.value);
    }
}

fn read_track(r: &mut WireReader<'_>) -> Result<DesktopTrackRecord, DesktopWireError> {
    let widget_slot = r.read_u16()?;
    let node_key_hash = r.read_u64()?;
    let prop_raw = r.read_u8()?;
    let property_kind =
        TrackPropertyKind::from_u8(prop_raw).ok_or(DesktopWireError::InvalidEnumTag {
            field: "track.property_kind",
            value: prop_raw,
        })?;
    let kind_raw = r.read_u8()?;
    let track_kind = TrackKindWire::from_u8(kind_raw).ok_or(DesktopWireError::InvalidEnumTag {
        field: "track.track_kind",
        value: kind_raw,
    })?;
    let start_ms = r.read_u64()?;
    let duration_ms = r.read_u64()?;
    let ease_raw = r.read_u8()?;
    let easing = TrackEasingWire::from_u8(ease_raw).ok_or(DesktopWireError::InvalidEnumTag {
        field: "track.easing",
        value: ease_raw,
    })?;
    let flags = r.read_u32()?;
    let rest_value = r.read_f32("track.rest_value")?;
    let from_value = r.read_f32("track.from_value")?;
    let target_value = r.read_f32("track.target_value")?;
    let kf_count = r.read_u8()? as usize;
    check_limit("track.keyframes", kf_count, MAX_KEYFRAMES_PER_TRACK)?;
    let mut keyframes = Vec::with_capacity(kf_count);
    for _ in 0..kf_count {
        keyframes.push(TrackKeyframeWire {
            offset: r.read_f32("track.keyframe.offset")?,
            value: r.read_f32("track.keyframe.value")?,
        });
    }
    Ok(DesktopTrackRecord {
        widget_slot,
        node_key_hash,
        property_kind,
        track_kind,
        start_ms,
        duration_ms,
        easing,
        flags,
        rest_value,
        from_value,
        target_value,
        keyframes,
    })
}

fn write_draw_range(w: &mut WireWriter, rec: &DesktopDrawRangeRecord) {
    w.write_u16(rec.widget_slot);
    w.write_u8(rec.kind as u8);
    w.write_u32(rec.start_index);
    w.write_u32(rec.count);
    w.write_f32(rec.opacity);
    w.write_rect(rec.clip_rect);
    w.write_f32(rec.clip_radius);
}

fn read_draw_range(r: &mut WireReader<'_>) -> Result<DesktopDrawRangeRecord, DesktopWireError> {
    let widget_slot = r.read_u16()?;
    let kind_raw = r.read_u8()?;
    let kind = DrawRangeKind::from_u8(kind_raw).ok_or(DesktopWireError::InvalidEnumTag {
        field: "draw_range.kind",
        value: kind_raw,
    })?;
    Ok(DesktopDrawRangeRecord {
        widget_slot,
        kind,
        start_index: r.read_u32()?,
        count: r.read_u32()?,
        opacity: r.read_f32("draw_range.opacity")?,
        clip_rect: r.read_rect("draw_range.clip_rect")?,
        clip_radius: r.read_f32("draw_range.clip_radius")?,
    })
}
