// SPDX-License-Identifier: MIT

use super::*;

fn request(mut recipient: Value, events: Value) -> Value {
    recipient["id"] = json!(1);
    recipient["op"] = json!("input.perform");
    recipient["request_id"] = json!("gesture");
    recipient["events"] = events;
    recipient
}

#[test]
fn gestures_require_an_isolated_session_and_the_right_capture_recipient() {
    let image = json!({"capture":"c"});
    let mark = json!({"capture":"c","mark":1});
    for (event, recipient) in [
        (json!({"hover_px":[0,0]}), &image),
        (json!({"secondary_click_px":[1,2]}), &image),
        (json!({"double_click_px":[2,3]}), &image),
        (
            json!({"scroll_px":{"point":[1,2],"steps":[-10,10]}}),
            &image,
        ),
        (json!({"drag_px":[[0,1],[0,2]]}), &image),
        (json!({"hover":true}), &mark),
        (json!({"secondary_click":true}), &mark),
        (json!({"double_click":true}), &mark),
    ] {
        let input = request(recipient.clone(), json!([event]));
        roundtrip(
            input.clone(),
            Environment::Isolated,
            OutcomeStrength::Accepted,
        );
        for env in [Environment::Offline, Environment::Live] {
            assert_eq!(
                decode(input.clone(), env, OutcomeStrength::Accepted),
                Err(ErrorCode::Unsupported)
            );
        }
        for wrong in [&image, &mark, &json!({"ref":"w1"})] {
            if wrong != recipient {
                rejected(request(wrong.clone(), json!([event])));
            }
        }
        rejected(request(recipient.clone(), json!([event,{"key":"Enter"}])));
        let mut routed = input;
        routed["route"] = json!("compositor");
        rejected(routed);
    }
}

fn rejected(input: Value) {
    assert!(
        decode(
            input.clone(),
            Environment::Isolated,
            OutcomeStrength::Accepted
        )
        .is_err(),
        "{input}"
    );
}

#[test]
fn malformed_points_flags_and_scroll_steps_are_rejected() {
    for event in [
        json!({"hover_px":[0,-1]}),
        json!({"secondary_click_px":[1,2,3]}),
        json!({"double_click_px":[1.5,2]}),
        json!({"hover_px":[1,2],"click_px":[1,2]}),
        json!({"drag_px":[[3,4],[3,4]]}),
        json!({"scroll_px":{"point":[1,1],"steps":[1,0],"extra":true}}),
        json!({"scroll_px":{"point":[1,1]}}),
        json!({"scroll_px":[[1,2],[0,2]]}),
    ] {
        rejected(request(json!({"capture":"c"}), json!([event])));
    }
    for event in [
        json!({"hover":false}),
        json!({"secondary_click":false}),
        json!({"double_click":false}),
    ] {
        rejected(request(json!({"capture":"c","mark":1}), json!([event])));
    }
    for steps in [[0, 0], [-11, 1], [2, 11], [i32::MIN, 0]] {
        rejected(request(
            json!({"capture":"c"}),
            json!([{"scroll_px":{"point":[1,1],"steps":steps}}]),
        ));
        rejected(request(
            json!({"capture":"c","mark":1}),
            json!([{"wheel":steps}]),
        ));
    }
}

#[test]
fn existing_wheel_events_are_bounded_and_mark_only_in_isolated_sessions() {
    let mark = json!({"capture":"c","mark":1});
    let wheel = json!([{"wheel":[0,-1]}]);
    roundtrip(
        request(mark.clone(), wheel.clone()),
        Environment::Isolated,
        OutcomeStrength::Accepted,
    );
    rejected(request(json!({"ref":"w1"}), wheel.clone()));
    rejected(request(json!({"capture":"c"}), wheel));
    rejected(request(
        mark.clone(),
        json!([{"wheel":[0,-1]},{"click":true}]),
    ));
    for recipient in [json!({"ref":"w1"}), mark] {
        let input = request(recipient, json!([{"wheel":[0,0]},{"wheel":[120,-120]}]));
        for env in [Environment::Offline, Environment::Live] {
            roundtrip(input.clone(), env, OutcomeStrength::Accepted);
        }
    }
}
