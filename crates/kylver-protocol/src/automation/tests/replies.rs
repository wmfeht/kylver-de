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
fn placement_and_pointer_replies_keep_their_outcomes() {
    for wire in [
        json!({"id":"move","ok":true,"request_id":"out","status":"accepted","delivered":true,
            "observation":{"outputs":[{"ref":"o2","active_workspace":1}],
                "windows":[{"ref":"w1","workspace":2,"output":"o2"}]}}),
        json!({"id":6,"ok":true,"request_id":"back","status":"rehearsed","delivered":false}),
        json!({"id":7,"ok":true,"request_id":"drag","ref":"w1","status":"accepted",
            "delivered":true,"observation_error":{"code":"unavailable"}}),
        json!({"id":8,"ok":true,"request_id":"click","status":"unknown"}),
    ] {
        let payload = Value::Object(roundtrip(wire).fields);
        let outcome = Outcome::<Value>::deserialize(&payload).expect("outcome");
        assert_eq!(serde_json::to_value(outcome).expect("serialize"), payload);
    }
}

#[test]
fn image_handle_and_partial_reads_survive_framing() {
    let reply = roundtrip(json!({
        "id":10,"ok":true,"surface":"w1","capture":"c1","frame_id":12,
        "source_semantic_revision":7,"origin_logical":[0.0,0.0],"scale_120":120,
        "scale":1.0,"transform":"normal","preview_scale":1.0,"size_px":[320,240],
        "image":{"type":"image/png","bytes":5800,"delivery":"handle","handle":"h1"}
    }));
    let image = Image::deserialize(&Value::Object(reply.fields)).expect("image");
    assert_eq!(
        image.image.source,
        ImageSource::Handle {
            handle: "h1".into()
        }
    );
    roundtrip(json!({"id":11,"ok":true,"encoding":"base64","data":"iVBO",
        "offset":0,"bytes":3,"next_offset":3}));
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
