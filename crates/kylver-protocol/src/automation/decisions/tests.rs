// SPDX-License-Identifier: MIT

use super::*;
use serde_json::json;

fn request() -> Request {
    Request {
        frame_id: 7,
        semantic_revision: 2,
        max_marks: 2,
        intent: None,
        size_px: [100, 50],
        candidates: (1..=3)
            .map(|id| Candidate {
                id,
                role: "button".into(),
                name: None,
                states: vec![],
                bounds_px: [80, 30, 20, 20],
                actions: vec!["click".into()],
                parent: (id > 1).then_some(1),
            })
            .collect(),
        png_base64: None,
    }
}

fn ranking(ids: &[u32]) -> Ranking {
    Ranking {
        choices: ids
            .iter()
            .map(|&id| Choice {
                id,
                suggested_label: None,
            })
            .collect(),
    }
}

#[test]
fn decisions_round_trip_omits_optional_fields() {
    let mut wire = Vec::new();
    crate::automation::write_frame(&mut wire, &request(), MAX_FRAME_BYTES).expect("encode");
    let decoded: Request = crate::automation::read_frame(&mut wire.as_slice(), MAX_FRAME_BYTES)
        .expect("decode")
        .expect("request");
    assert_eq!(decoded, request());
    let payload = serde_json::to_value(decoded).expect("request JSON");
    assert!(payload.get("intent").is_none());
    assert!(payload.get("png_base64").is_none());
    assert!(payload["candidates"][0].get("parent").is_none());
    assert_eq!(
        serde_json::to_value(Response { ranking: None }).expect("fallback"),
        json!({})
    );
}

#[test]
fn decisions_models_cannot_supply_targets_or_actions() {
    for extra in ["ref", "bounds_px", "action", "actions", "name", "state"] {
        let forged = json!({"choices":[{"id":1, (extra):"forged"}]});
        assert!(serde_json::from_value::<Ranking>(forged).is_err());
    }
    let mut payload = serde_json::to_value(request()).expect("request JSON");
    payload["candidates"][0]["ref"] = json!("b1");
    assert!(serde_json::from_value::<Request>(payload).is_err());
    let forged = json!({"ranking":{"choices":[]}, "role":"button"});
    assert!(serde_json::from_value::<Response>(forged).is_err());
    assert!(serde_json::from_str::<Ranking>(r#"{"choices":[{"id":2,"id":1}]}"#).is_err());
}

#[test]
fn decisions_select_only_existing_unique_candidates_within_budget() {
    let req = request();
    assert!(req.accepts(&ranking(&[3, 1])));
    for ids in [&[][..], &[0], &[4], &[1, 1], &[1, 2, 3]] {
        assert!(!req.accepts(&ranking(ids)));
    }
    let mut response = ranking(&[2]);
    response.choices[0].suggested_label = Some("é".repeat(64));
    assert!(req.accepts(&response));
    for invalid in [
        "é".repeat(65),
        " \t".into(),
        "fake\nlabel".into(),
        "\u{202e}label".into(),
    ] {
        response.choices[0].suggested_label = Some(invalid);
        assert!(!req.accepts(&response));
    }
}

#[test]
fn decisions_reject_invalid_candidate_sets() {
    let mut req = request();
    req.candidates[0].parent = Some(3);
    assert!(!req.is_valid());
    req.candidates[0].parent = Some(9);
    assert!(!req.is_valid());
    req.candidates[0].parent = None;
    req.candidates[1].id = 0;
    assert!(!req.is_valid());
    req.candidates[1].id = 1;
    assert!(!req.accepts(&ranking(&[1])));
    req.candidates.clear();
    assert!(!req.is_valid());
    let item = request().candidates.remove(0);
    req.candidates = (1..=MAX_CANDIDATES as u32)
        .map(|id| Candidate { id, ..item.clone() })
        .collect();
    assert!(req.is_valid());
    req.candidates.push(Candidate { id: 500, ..item });
    assert!(!req.is_valid());
}

#[test]
fn decisions_validate_control_metadata_and_crop() {
    for bounds in [
        [0, 0, 0, 1],
        [0, 0, 1, 0],
        [1, 0, 100, 50],
        [0, 1, 100, 50],
        [u32::MAX, 0, 1, 1],
        [0, 1, 1, u32::MAX],
    ] {
        let mut req = request();
        req.candidates[0].bounds_px = bounds;
        assert!(!req.is_valid());
    }
    let mut req = request();
    req.candidates[0].role.clear();
    assert!(!req.is_valid());
    req.candidates[0].role = "button".into();
    req.candidates[0].name = Some("a".repeat(513));
    assert!(!req.is_valid());
    req.candidates[0].name = None;
    req.candidates[0].states = vec!["disabled".into(); 33];
    assert!(!req.is_valid());
    req.candidates[0].states.clear();
    req.candidates[0].actions.push("forged\n".into());
    assert!(!req.is_valid());
}

#[test]
fn decisions_bound_intent_crop_and_mark_count() {
    let mut req = request();
    req.max_marks = 128;
    req.intent = Some("a".repeat(MAX_INTENT_BYTES));
    req.png_base64 = Some("A".repeat(MAX_PNG_BASE64));
    assert!(req.is_valid());
    req.max_marks = 129;
    assert!(!req.is_valid());
    req.max_marks = 0;
    assert!(!req.is_valid());
    req.max_marks = 1;
    req.intent = Some("a".repeat(MAX_INTENT_BYTES + 1));
    assert!(!req.is_valid());
    req.intent = None;
    req.png_base64 = Some("A".repeat(MAX_PNG_BASE64 + 1));
    assert!(!req.is_valid());
}
