// SPDX-License-Identifier: MIT

mod replies;

use std::io::BufWriter;

use serde_json::json;

use super::geometry::{CoordinateMapper, Transform, window_point_logical};
use super::*;

#[test]
fn request_round_trips_and_flushes_individual_objects() {
    let input = json!({
        "id":1, "op":"hello", "version":1,
        "request":["audio.inspect","audio.set_muted"]
    });
    let mut out = BufWriter::new(Vec::new());
    write_frame(&mut out, &input, MAX_REQUEST_BYTES).expect("write hello");
    let mut wire = out.get_ref().as_slice();
    let request: Request = read_frame(&mut wire, MAX_REQUEST_BYTES)
        .expect("read hello")
        .expect("complete frame");
    assert!(wire.is_empty());
    assert_eq!(request.op, Operation::Hello);
    assert_eq!(serde_json::to_value(&request).expect("serialize"), input);
    let hello: HelloRequest =
        serde_json::from_value(Value::Object(request.args)).expect("hello arguments");
    assert_eq!(hello.version, VERSION);
    assert!(!hello.dry_run && !hello.journal);
    let flags: HelloRequest =
        serde_json::from_value(json!({"version":1,"dry_run":true,"journal":true}))
            .expect("session flags");
    assert!(flags.dry_run && flags.journal);
    assert_eq!(hello.request, ["audio.inspect", "audio.set_muted"]);
    assert!(
        serde_json::from_value::<HelloRequest>(json!({"version":1, "fixture":"rich"})).is_err()
    );
}

#[test]
fn frame_byte_budget_includes_newline_and_prevents_partial_writes() {
    let frame = json!({"text":"漢字"});
    let encoded = format!("{frame}\n");
    let mut out = Vec::new();
    assert!(matches!(
        write_frame(&mut out, &frame, encoded.len() - 1),
        Err(FrameError::TooLarge)
    ));
    assert!(out.is_empty());
    write_frame(&mut out, &frame, encoded.len()).expect("exact budget");
    assert_eq!(out, encoded.as_bytes());
    assert_eq!(
        read_frame::<Value>(&mut out.as_slice(), encoded.len()).expect("read"),
        Some(frame)
    );
    assert!(matches!(
        read_frame::<Value>(&mut out.as_slice(), encoded.len() - 1),
        Err(FrameError::TooLarge)
    ));
    let mut long = &b"abcdefghi"[..];
    assert!(matches!(
        read_frame::<Value>(&mut long, 3),
        Err(FrameError::TooLarge)
    ));
    assert_eq!(long, b"efghi");
}

#[test]
fn malformed_frames_are_rejected_and_unterminated_command_is_discarded() {
    let mut input = &b"\xff\n[]\n{} {}\n\n{\"op\":1,\"op\":2}\n{\"args\":[{\"ref\":1,\"ref\":2}]}\n{}\n{\"op\":\"ui.act\"}"[..];
    for _ in 0..6 {
        assert!(matches!(
            read_frame::<Value>(&mut input, MAX_REQUEST_BYTES),
            Err(FrameError::Malformed)
        ));
    }
    assert_eq!(
        read_frame::<Value>(&mut input, MAX_REQUEST_BYTES).expect("object"),
        Some(json!({}))
    );
    assert!(
        read_frame::<Value>(&mut input, MAX_REQUEST_BYTES)
            .expect("truncated EOF")
            .is_none()
    );
    assert!(matches!(
        write_frame(&mut Vec::new(), &json!([1]), 32),
        Err(FrameError::Malformed)
    ));
}

#[test]
fn rejects_unknown_operations_and_unbound_marks() {
    assert!(serde_json::from_value::<Request>(json!({"id":1,"op":"quit_session"})).is_err());
    for value in [
        json!({"mark":1}),
        json!({"mark":0,"capture":"c1"}),
        json!({"ref":"x","mark":1,"capture":"c1"}),
        json!({"ref":"x","window":"y"}),
    ] {
        assert!(serde_json::from_value::<TargetRef>(value).is_err());
    }
    for value in [json!({"ref":"x"}), json!({"capture":"c1","mark":1})] {
        let parsed: TargetRef = serde_json::from_value(value.clone()).expect("target");
        assert_eq!(serde_json::to_value(parsed).expect("serialize"), value);
    }
}

#[test]
fn control_map_round_trips_visible_and_omitted_tag_bounds() {
    let input = json!({
        "capture":"c1","marks":[{
            "mark":12,"ref":"button","revision":7,"role":"button","name":"Mute",
            "name_status":"ok","states":[],"actions":["click"],"scroll_parent":null,
            "bounds_logical":[8.0,0.0,24.0,30.0],"bounds_px":[8,0,24,30]
        }]
    });
    let legacy: ControlMap = serde_json::from_value(input.clone()).expect("missing tag bounds");
    assert_eq!(legacy.content_size_px, None);
    assert_eq!(legacy.marks[0].tag_bounds_px, None);
    let strip = Some([1440, 30]);
    for (size, bounds) in [
        (None, None),
        (None, Some([38, 8, 18, 14])),
        (strip, None),
        (strip, Some([11, 35, 18, 14])),
    ] {
        let mut wire = input.clone();
        if let Some(size) = size {
            wire["content_size_px"] = json!(size);
        }
        wire["marks"][0]["tag_bounds_px"] = json!(bounds);
        let map: ControlMap = serde_json::from_value(wire.clone()).expect("control map");
        assert_eq!(map.content_size_px, size);
        assert_eq!(map.marks[0].tag_bounds_px, bounds);
        assert_eq!(serde_json::to_value(map).expect("serialize"), wire);
    }
}

#[test]
fn errors_and_readiness_keep_wire_spellings() {
    let reply = Reply::failure(json!(2), ErrorCode::StaleTarget, "target changed");
    assert_eq!(
        serde_json::to_value(reply).expect("serialize"),
        json!({"id":2,"ok":false,"error":{"code":"stale_target","message":"target changed"}})
    );
    let mut report = json!({
        "version":1, "isolation":"local-unconfined", "granted":["inspect"], "expires_in_s":120,
        "atspi_bus":true, "atspi_registry":true, "delivery_modes":["handle","inline"],
        "max_inline_png_bytes":49152, "private_exports":false, "foreground_input":false,
        "physical_abort":false, "windows":[{"ref":"w4","provider":"atspi","coverage":"frame-only",
            "bounds_usable":false,"paths":[]}]
    });
    let legacy: DoctorAutomationReport =
        serde_json::from_value(report.clone()).expect("legacy report");
    assert!(!legacy.compositor_ready);
    for ready in [false, true] {
        report["compositor_ready"] = json!(ready);
        let parsed: DoctorAutomationReport =
            serde_json::from_value(report.clone()).expect("report");
        assert_eq!(parsed.compositor_ready, ready);
        assert_eq!(parsed.windows[0].coverage, Coverage::FrameOnly);
        assert_eq!(serde_json::to_value(parsed).expect("serialize"), report);
    }
}

#[test]
fn evidence_ceiling_distinguishes_offline_rendering_from_scanout() {
    use OutcomeStrength::*;
    assert!(Presented.supports(Composited));
    assert!(Composited.supports(Committed));
    assert!(!Composited.supports(Presented));
    assert!(!Committed.supports(Composited));
    assert!(RenderedOffline.supports(Applied));
    assert!(RenderedOffline.supports(RenderedOffline));
    assert!(!RenderedOffline.supports(Committed));
    assert!(!Presented.supports(RenderedOffline));
}

#[test]
fn preview_pixel_centers_map_through_every_orientation_and_scale() {
    use Transform::*;
    for (transform, [x, y]) in [
        (Normal, [3., 5.]),
        (Rotate90, [7., 3.]),
        (Rotate180, [17., 7.]),
        (Rotate270, [5., 17.]),
        (Flipped, [17., 5.]),
        (Flipped90, [5., 3.]),
        (Flipped180, [3., 7.]),
        (Flipped270, [7., 17.]),
    ] {
        for scale in [120, 150, 180, 210, 240] {
            let mapper = CoordinateMapper::new([-900., 12.], scale, transform, [20, 12], [10, 6])
                .expect("mapper");
            let point = mapper.pixel_center_logical([1, 2]).expect("point");
            assert_eq!(
                point,
                [
                    -900. + x * 120. / f64::from(scale),
                    12. + y * 120. / f64::from(scale)
                ]
            );
            assert_eq!(mapper.pixel_center_logical([10, 2]), None);
            assert_eq!(mapper.pixel_center_logical([1, 6]), None);
        }
    }
}

#[test]
fn native_zoom_rounds_crop_outward_and_checks_extent() {
    let mapper = CoordinateMapper::new([0., 0.], 150, Transform::Rotate90, [101, 52], [50, 25])
        .expect("mapper");
    assert_eq!(mapper.native_region([1, 1, 2, 2]), Some([2, 2, 5, 5]));
    assert_eq!(mapper.native_region([0, 0, 50, 25]), Some([0, 0, 101, 52]));
    for region in [
        [0, 0, 0, 2],
        [1, 0, 50, 2],
        [0, 1, 1, 25],
        [u32::MAX, 0, 2, 1],
    ] {
        assert_eq!(mapper.native_region(region), None);
    }
    assert!(CoordinateMapper::new([0., 0.], 0, Transform::Normal, [2, 2], [2, 2]).is_none());
    assert!(CoordinateMapper::new([0., 0.], 120, Transform::Normal, [2, 2], [1, 0]).is_none());
    assert!(CoordinateMapper::new([0., 0.], 120, Transform::Normal, [2, 2], [1, 3]).is_none());
    assert_eq!(
        window_point_logical([-100., 4.], [2., 6.], [5., 3.]),
        Some([-103., 7.])
    );
    assert_eq!(
        window_point_logical([f64::NAN, 0.], [0., 0.], [0., 0.]),
        None
    );
}

#[test]
fn flattened_fields_cannot_shadow_reply_envelope() {
    let mut reply = Reply::success(json!(1), Map::new());
    reply.fields.insert("id".into(), json!(2));
    let mut bytes = Vec::new();
    assert!(matches!(
        write_frame(&mut bytes, &reply, MAX_REPLY_BYTES),
        Err(FrameError::Malformed)
    ));
    assert!(bytes.is_empty());
}
