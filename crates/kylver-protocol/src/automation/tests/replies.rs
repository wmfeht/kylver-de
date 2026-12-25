// SPDX-License-Identifier: MIT

use super::*;

fn roundtrip(wire: Value) -> Reply {
    let bytes = format!("{wire}\n");
    let reply: Reply = read_frame(&mut bytes.as_bytes(), MAX_REPLY_BYTES)
        .expect("read v1 reply")
        .expect("complete frame");
    let mut out = Vec::new();
    write_frame(&mut out, &reply, MAX_REPLY_BYTES).expect("write v1 reply");
    assert_eq!(serde_json::from_slice::<Value>(&out).expect("reply"), wire);
    reply
}

fn error_code_wire(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::MalformedFrame => "malformed_frame",
        ErrorCode::FrameTooLarge => "frame_too_large",
        ErrorCode::UnsupportedVersion => "unsupported_version",
        ErrorCode::InvalidArgument => "invalid_argument",
        ErrorCode::Unsupported => "unsupported",
        ErrorCode::Denied => "denied",
        ErrorCode::Revoked => "revoked",
        ErrorCode::SessionLocked => "session_locked",
        ErrorCode::ProtectedSurface => "protected_surface",
        ErrorCode::NotFound => "not_found",
        ErrorCode::Ambiguous => "ambiguous",
        ErrorCode::StaleTarget => "stale_target",
        ErrorCode::StaleCapture => "stale_capture",
        ErrorCode::StaleFrame => "stale_frame",
        ErrorCode::CursorExpired => "cursor_expired",
        ErrorCode::Disabled => "disabled",
        ErrorCode::Blocked => "blocked",
        ErrorCode::Interrupted => "interrupted",
        ErrorCode::Timeout => "timeout",
        ErrorCode::ImageTooLarge => "image_too_large",
        ErrorCode::RequestConflict => "request_conflict",
        ErrorCode::Unavailable => "unavailable",
        ErrorCode::Internal => "internal",
    }
}

const ALL_ERROR_CODES: [ErrorCode; 23] = [
    ErrorCode::MalformedFrame,
    ErrorCode::FrameTooLarge,
    ErrorCode::UnsupportedVersion,
    ErrorCode::InvalidArgument,
    ErrorCode::Unsupported,
    ErrorCode::Denied,
    ErrorCode::Revoked,
    ErrorCode::SessionLocked,
    ErrorCode::ProtectedSurface,
    ErrorCode::NotFound,
    ErrorCode::Ambiguous,
    ErrorCode::StaleTarget,
    ErrorCode::StaleCapture,
    ErrorCode::StaleFrame,
    ErrorCode::CursorExpired,
    ErrorCode::Disabled,
    ErrorCode::Blocked,
    ErrorCode::Interrupted,
    ErrorCode::Timeout,
    ErrorCode::ImageTooLarge,
    ErrorCode::RequestConflict,
    ErrorCode::Unavailable,
    ErrorCode::Internal,
];

fn sample_control_value() -> Value {
    json!({
        "ref":"c7","revision":4,"role":"button","name":"Mute",
        "name_status":"ok","states":["focused"],"actions":["click"],
        "scroll_parent":null,"bounds_logical":[8.0,0.0,24.0,30.0],"bounds_px":[8,0,24,30]
    })
}

fn sample_surface_value() -> Value {
    json!({
        "ref":"w1","owner":"client","instance_gen":1,
        "output":{"ref":"o1","output_epoch":2},"workspace":"1",
        "bounds_logical":[0.0,0.0,800.0,600.0],
        "desired_bounds_logical":null,"visual_bounds_logical":null,
        "clipped_bounds_logical":[0.0,0.0,800.0,600.0],
        "floating":false,"fullscreen":false,"stashed":false,
        "tab_group":null,"stacking_layer":"tiled","modal_parent":null,
        "input_eligible":true,"protected":false,"semantic_revision":3,
        "frame_id":9,"renderer":"wayland"
    })
}

fn sample_image_value(delivery: Value, parent: Option<&str>) -> Value {
    let mut wire = json!({
        "capture":"c1","frame_id":12,"source_semantic_revision":7,
        "origin_logical":[0.0,0.0],"scale_120":120,"scale":1.0,
        "transform":"normal","preview_scale":1.0,"size_px":[320,240],
        "image":delivery
    });
    if let Some(parent) = parent {
        wire["parent"] = json!(parent);
    }
    wire
}

fn assert_typed_roundtrip<T>(wire: Value) -> T
where
    T: serde::de::DeserializeOwned + Serialize,
{
    let parsed: T = serde_json::from_value(wire.clone()).expect("deserialize typed reply");
    assert_eq!(serde_json::to_value(&parsed).expect("serialize"), wire);
    parsed
}

fn decode_request(
    input: Value,
    environment: Environment,
    ceiling: OutcomeStrength,
) -> Result<command::TypedRequest, ErrorCode> {
    let req: Request = serde_json::from_value(input).expect("request envelope");
    req.decode(environment, ceiling)
}

#[test]
fn v1_replies_preserve_ids_and_additive_fields() {
    let query = roundtrip(json!({
        "id":"read-1","ok":true,"ref":"d7","revision":8,"muted":false,
        "volume_pct":68,"actions":["set_muted"],"extension":{"tags":["α",null]}
    }));
    let audio = AudioOutput::deserialize(&Value::Object(query.fields)).expect("audio");
    assert_eq!(audio.target, "d7");
    assert_eq!(audio.volume_pct, 68);
    let denied = roundtrip(json!({"id":9,"ok":false,"error":{"code":"denied"}}));
    assert_eq!(denied.error.expect("error").code, ErrorCode::Denied);
    roundtrip(json!({
        "id":4,"ok":true,"environment":"offline","scenario":"mute-preserves-volume",
        "fixture":"rich","variant":"compact","status":"diverged","first_divergence":2,
        "trace":[{"line":2,"start_ms":0,"at_ms":20,"changes":{"surface":["bar","audio"]}}]
    }));
}

#[test]
fn hello_snapshot_inspect_find_and_wait_replies_roundtrip() {
    let hello_reply = roundtrip(json!({
        "id":1,"ok":true,"version":1,"session":"s1","timing":"realtime",
        "environment":"live","isolation":"local-unconfined",
        "max_outcome_strength":"accepted","limits":Limits::default(),
        "granted":["inspect"],"expires_in_s":120,"delivery_modes":["handle","inline"],
        "server_extension":{"build":42}
    }));
    let hello: Hello = serde_json::from_value(Value::Object(hello_reply.fields)).expect("hello");
    assert_eq!(hello.version, VERSION);
    assert_eq!(hello.limits.max_inline_png_bytes, MAX_INLINE_PNG_BYTES);

    let snapshot = roundtrip(json!({
        "id":"snap","ok":true,"cursor":15,
        "desktop":{
            "session":"s1","environment":"isolated","max_outcome_strength":"committed",
            "structural_revision":9,"active_output":"o1","active_workspace":"1",
            "active_layout":"tiling","settling":false,"focused_window":"w1",
            "keyboard_owner":{"ref":"c7","surface":"w1"},
            "pointer_target":null,"selected_item":null,"blocking_modal":null,
            "locked":false,"granted":["inspect"]
        },
        "surfaces":[sample_surface_value()],
        "controls":[sample_control_value()],
        "future_field":true
    }));
    let obs: Observation =
        serde_json::from_value(Value::Object(snapshot.fields)).expect("observation");
    assert_eq!(obs.cursor, 15);
    assert_eq!(obs.surfaces[0].panel_id, None);
    assert_eq!(obs.controls[0].test_key, None);

    let page = roundtrip(json!({
        "id":"inspect","ok":true,"scope":"bar","cursor":2,
        "items":[sample_control_value()],"extra_page_flag":1
    }));
    let scoped: ScopedObservation<Control> =
        serde_json::from_value(Value::Object(page.fields)).expect("scoped");
    assert!(scoped.removed.is_empty());
    assert_eq!(scoped.next_cursor, None);

    let found = roundtrip(json!({
        "id":"find","ok":true,"ref":"c7","revision":4,"role":"button",
        "name":"Mute","future_rank":0.9
    }));
    assert_eq!(found.fields["ref"], "c7");

    let wait = roundtrip(json!({
        "id":"wait","ok":true,"request_id":"w1","status":"committed",
        "ref":"d1","revision":2,"muted":true,"volume_pct":50,"actions":["set_muted"],
        "extra_wait":"ok"
    }));
    let waited: WaitOutcome<AudioOutput> =
        serde_json::from_value(Value::Object(wait.fields)).expect("wait");
    assert_eq!(waited.status, Status::Committed);
    assert_eq!(waited.observation.phase, None);
}

#[test]
fn mutation_sequence_and_placement_replies_keep_their_outcomes() {
    for wire in [
        json!({"id":"act","ok":true,"request_id":"a1","status":"applied","delivered":true,
            "ref":"d7","revision":9,"would_act":null}),
        json!({"id":"desktop","ok":true,"request_id":"d1","status":"committed","delivered":true,
            "observation":{"desktop":{"active_workspace":"2"}}}),
        json!({"id":"move","ok":true,"request_id":"out","status":"accepted","delivered":true,
            "observation":{"outputs":[{"ref":"o2","active_workspace":1}],
                "windows":[{"ref":"w1","workspace":2,"output":"o2"}]}}),
        json!({"id":6,"ok":true,"request_id":"back","status":"rehearsed","delivered":false,
            "would_act":"window.manage"}),
        json!({"id":7,"ok":true,"request_id":"drag","ref":"w1","status":"accepted",
            "delivered":true,"observation_error":{"code":"unavailable"}}),
        json!({"id":8,"ok":true,"request_id":"click","status":"unknown"}),
        json!({"id":"seq-ok","ok":true,"request_id":"q1","status":"applied","delivered":true,
            "completed":[0,1]}),
        json!({"id":"seq-int","ok":true,"request_id":"q2","status":"interrupted",
            "delivered":true,"completed":[0,1],"stopped_before":2,
            "partial_event_count":1,"reason":"modal_opened"}),
    ] {
        let mut payload = Value::Object(roundtrip(wire.clone()).fields);
        if payload.get("would_act").is_some_and(Value::is_null) {
            let outcome = Outcome::<Value>::deserialize(&payload).expect("outcome");
            assert_eq!(outcome.would_act, None);
            payload.as_object_mut().expect("map").remove("would_act");
        }
        let outcome: Outcome<Value> = assert_typed_roundtrip(payload);
        if wire["id"] == "seq-int" {
            assert_eq!(outcome.status, Status::Interrupted);
            assert_eq!(outcome.completed.as_deref(), Some(&[0, 1][..]));
            assert_eq!(outcome.stopped_before, Some(2));
            assert_eq!(outcome.partial_event_count, Some(1));
            assert_eq!(outcome.reason.as_deref(), Some("modal_opened"));
        }
    }
}

#[test]
fn screenshot_deliveries_control_map_zoom_and_image_reads_survive_framing() {
    let deliveries = [
        (
            json!({"type":"image/png","bytes":5800,"delivery":"handle","handle":"h1"}),
            ImageSource::Handle {
                handle: "h1".into(),
            },
        ),
        (
            json!({"type":"image/png","bytes":1200,"delivery":"file","path":"/tmp/x.png","expires_in_s":60}),
            ImageSource::File {
                path: "/tmp/x.png".into(),
                expires_in_s: 60,
            },
        ),
        (
            json!({"type":"image/png","bytes":3,"delivery":"inline","encoding":"base64","data":"iVBO"}),
            ImageSource::Inline {
                encoding: "base64".into(),
                data: "iVBO".into(),
            },
        ),
    ];
    for (delivery, expected) in deliveries {
        let mut wire = sample_image_value(delivery, None);
        wire["id"] = json!("shot");
        wire["ok"] = json!(true);
        let reply = roundtrip(wire);
        let image: Image = serde_json::from_value(Value::Object(reply.fields)).expect("image");
        assert_eq!(image.image.source, expected);
    }

    let mut zoom_wire = sample_image_value(
        json!({"type":"image/png","bytes":3,"delivery":"inline","encoding":"base64","data":"iVBO"}),
        Some("c1"),
    );
    zoom_wire["id"] = json!("zoom");
    zoom_wire["ok"] = json!(true);
    zoom_wire["control_map"] = json!({
        "capture":"c2",
        "marks":[{
            "mark":1,"tag_bounds_px":null,"ref":"c7","revision":4,"role":"button",
            "name":"Mute","name_status":"ok","states":[],"actions":["click"],
            "scroll_parent":null,"bounds_logical":[8.0,0.0,24.0,30.0],"bounds_px":[8,0,24,30]
        }]
    });
    let zoom_reply = roundtrip(zoom_wire);
    let zoomed: Image =
        serde_json::from_value(Value::Object(zoom_reply.fields.clone())).expect("zoom");
    assert_eq!(zoomed.parent.as_deref(), Some("c1"));
    let omitted: ControlMap =
        serde_json::from_value(zoom_reply.fields["control_map"].clone()).expect("control map");
    assert_eq!(omitted.content_size_px, None);
    assert_eq!(omitted.marks[0].tag_bounds_px, None);

    let mut visible_map = zoom_reply.fields["control_map"].clone();
    visible_map["content_size_px"] = json!([640, 480]);
    visible_map["marks"][0]["tag_bounds_px"] = json!([4, 2, 16, 12]);
    let visible: ControlMap = assert_typed_roundtrip(visible_map);
    assert_eq!(visible.content_size_px, Some([640, 480]));
    assert_eq!(visible.marks[0].tag_bounds_px, Some([4, 2, 16, 12]));

    roundtrip(json!({"id":11,"ok":true,"encoding":"base64","data":"iVBO",
        "offset":0,"bytes":3,"next_offset":3}));
    roundtrip(json!({"id":12,"ok":true,"encoding":"base64","data":"AA==",
        "offset":3,"bytes":1,"next_offset":null}));
}

#[test]
fn doctor_automation_reply_roundtrips_with_additive_fields_and_defaults() {
    let reply = roundtrip(json!({
        "id":"doc","ok":true,"version":1,"isolation":"local-unconfined",
        "granted":["inspect"],"expires_in_s":60,"atspi_bus":true,"atspi_registry":true,
        "delivery_modes":["handle","file","inline"],"max_inline_png_bytes":MAX_INLINE_PNG_BYTES,
        "private_exports":true,"foreground_input":false,"physical_abort":false,
        "windows":[
            {"ref":"w1","provider":"atspi","coverage":"complete","bounds_usable":true,"paths":["semantic"]},
            {"ref":"w2","provider":"atspi","coverage":"frame-only","bounds_usable":false,"paths":[]},
            {"ref":"w3","provider":"atspi","coverage":"unreachable","bounds_usable":false,"paths":[]},
            {"ref":"w4","provider":"atspi","coverage":"ambiguous","bounds_usable":false,"paths":[]}
        ],
        "future_check":{"ok":true}
    }));
    let report: DoctorAutomationReport =
        serde_json::from_value(Value::Object(reply.fields)).expect("report");
    assert!(!report.compositor_ready);
    assert_eq!(report.windows.len(), 4);
}

#[test]
fn all_error_codes_roundtrip_through_framing() {
    for code in ALL_ERROR_CODES {
        let spelling = error_code_wire(code);
        let minimal = json!({"id":spelling,"ok":false,"error":{"code":spelling}});
        let parsed = roundtrip(minimal);
        let err = parsed.error.expect("error");
        assert_eq!(err.code, code);
        assert!(err.message.is_empty());
        assert!(err.details.is_empty());

        let mut detailed = Reply::failure(json!(spelling), code, format!("err:{spelling}"));
        let details = &mut detailed.error.as_mut().expect("error").details;
        details.insert("retryable".into(), json!(false));
        let mut wire = Vec::new();
        write_frame(&mut wire, &detailed, MAX_REPLY_BYTES).expect("write detailed");
        let decoded: Reply = read_frame(&mut wire.as_slice(), MAX_REPLY_BYTES)
            .expect("read detailed")
            .expect("frame");
        assert_eq!(decoded, detailed);
    }
}

#[test]
fn protocol_byte_limits_match_exact_v1_boundaries() {
    assert_eq!(MAX_REQUEST_BYTES, 65_536);
    assert_eq!(MAX_REPLY_BYTES, 262_144);
    assert_eq!(MAX_INLINE_PNG_BYTES, 49_152);

    let req = |extra| json!({"id":1,"op":"hello","version":1,"client_name":"a".repeat(extra)});
    let req_overhead = serde_json::to_vec(&req(0)).expect("req size").len() + 1;
    let req_cap = MAX_REQUEST_BYTES - req_overhead;
    let mut out = Vec::new();
    write_frame(&mut out, &req(req_cap), MAX_REQUEST_BYTES).expect("65536");
    assert_eq!(out.len(), 65_536);
    assert!(
        read_frame::<Request>(&mut out.as_slice(), MAX_REQUEST_BYTES)
            .expect("read 65536")
            .is_some()
    );
    let mut rejected = Vec::new();
    assert!(matches!(
        write_frame(&mut rejected, &req(req_cap + 1), MAX_REQUEST_BYTES),
        Err(FrameError::TooLarge)
    ));
    assert!(rejected.is_empty());
    let too_large_req = format!("{}\n", req(req_cap + 1));
    assert_eq!(too_large_req.len(), 65_537);
    assert!(matches!(
        read_frame::<Request>(&mut too_large_req.as_bytes(), MAX_REQUEST_BYTES),
        Err(FrameError::TooLarge)
    ));

    let valid_read = json!({"id":1,"op":"image.read","handle":"h1","offset":0,"max_bytes":49_152});
    assert!(decode_request(valid_read, Environment::Live, OutcomeStrength::Accepted).is_ok());
    let over_read = json!({"id":1,"op":"image.read","handle":"h1","offset":0,"max_bytes":49_153});
    assert_eq!(
        decode_request(over_read, Environment::Live, OutcomeStrength::Accepted),
        Err(ErrorCode::InvalidArgument)
    );

    let max_b64_len = MAX_INLINE_PNG_BYTES.div_ceil(3) * 4;
    let inline = sample_image_value(
        json!({
            "type":"image/png","bytes":MAX_INLINE_PNG_BYTES,
            "delivery":"inline","encoding":"base64","data":"A".repeat(max_b64_len)
        }),
        None,
    );
    let mut inline_reply = inline;
    inline_reply["id"] = json!("max-png");
    inline_reply["ok"] = json!(true);
    let reply = roundtrip(inline_reply);
    let image: Image = serde_json::from_value(Value::Object(reply.fields)).expect("inline image");
    assert_eq!(image.image.bytes, MAX_INLINE_PNG_BYTES);
    assert!(matches!(image.image.source, ImageSource::Inline { .. }));
}

#[test]
fn explicit_nulls_are_rejected_on_strict_typed_request_fields() {
    for input in [
        json!({"id":1,"op":"desktop.snapshot","require_strength":null}),
        json!({"id":1,"op":"hello","version":null}),
        json!({"id":1,"op":"hello","version":1,"dry_run":null}),
        json!({"id":1,"op":"hello","version":1,"journal":null}),
        json!({"id":1,"op":"hello","version":1,"request":null}),
        json!({"id":1,"op":"ui.inspect","ref":"c1","include_non_actionable":null}),
        json!({"id":1,"op":"ui.screenshot","annotate":null}),
        json!({"id":1,"op":"ui.zoom","capture":"c1","region_px":[0,0,10,10],"annotate":null}),
        json!({"id":1,"op":"ui.act","request_id":null,"ref":"d1","action":"click"}),
        json!({"id":1,"op":"ui.act","request_id":"a1","ref":"d1","action":"set_muted","value":true,"preconditions":null}),
        json!({"id":1,"op":"ui.act","request_id":"a1","ref":"d1","action":"click","observation":null}),
        json!({"id":1,"op":"ui.act","request_id":"a1","ref":"d1","action":"click","observe_after":"screenshot","observation":{"annotate":null}}),
        json!({"id":1,"op":"input.perform","request_id":"i1","capture":"c1","events":[{"scroll_px":null}]}),
        json!({"id":1,"op":"harness.replay","header":{"host":"offline"},"variant":"default","steps":[{"tick":{"ms":10}}],"preserve_timing":null}),
    ] {
        assert_eq!(
            decode_request(
                input.clone(),
                Environment::Offline,
                OutcomeStrength::RenderedOffline
            ),
            Err(ErrorCode::InvalidArgument),
            "{input}"
        );
    }
}

#[test]
fn reply_limit_counts_utf8_bytes_and_the_newline_before_writing() {
    let failure = |extra| {
        Reply::failure(
            json!("α"),
            ErrorCode::InvalidArgument,
            format!("漢字{}", "x".repeat(extra)),
        )
    };
    let overhead = serde_json::to_vec(&failure(0)).expect("size").len() + 1;
    let capacity = MAX_REPLY_BYTES - overhead;
    let reply = failure(capacity);
    let mut out = Vec::new();
    write_frame(&mut out, &reply, MAX_REPLY_BYTES).expect("exact limit");
    assert_eq!(out.len(), MAX_REPLY_BYTES);
    assert_eq!(out.last(), Some(&b'\n'));
    assert_eq!(
        read_frame(&mut out.as_slice(), MAX_REPLY_BYTES).expect("read"),
        Some(reply)
    );

    let reply = failure(capacity + 1);
    let mut buffer = Vec::new();
    assert!(matches!(
        write_frame(&mut buffer, &reply, MAX_REPLY_BYTES),
        Err(FrameError::TooLarge)
    ));
    assert!(buffer.is_empty());
    let bytes = format!("{}\n", serde_json::to_string(&reply).expect("encode"));
    assert_eq!(bytes.len(), MAX_REPLY_BYTES + 1);
    assert!(matches!(
        read_frame::<Reply>(&mut bytes.as_bytes(), MAX_REPLY_BYTES),
        Err(FrameError::TooLarge)
    ));
}
