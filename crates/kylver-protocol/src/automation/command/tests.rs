// SPDX-License-Identifier: MIT

mod pointer;

use serde_json::json;

use super::super::{
    AudioOutput, FrameError, MAX_REQUEST_BYTES, ObservationPhase, Outcome, ScopedObservation,
    WaitOutcome, read_frame, write_frame,
};
use super::*;

fn decode(
    input: Value,
    environment: Environment,
    ceiling: OutcomeStrength,
) -> Result<TypedRequest, ErrorCode> {
    let mut frame = Vec::new();
    write_frame(&mut frame, &input, MAX_REQUEST_BYTES).expect("write v1");
    let req: Request = read_frame(&mut frame.as_slice(), MAX_REQUEST_BYTES)
        .expect("read v1")
        .expect("complete");
    req.decode(environment, ceiling)
}

fn roundtrip(input: Value, environment: Environment, ceiling: OutcomeStrength) -> TypedRequest {
    let request = decode(input.clone(), environment, ceiling)
        .unwrap_or_else(|code| panic!("{input}: {code:?}"));
    let serialized = serde_json::to_value(&request).expect("typed request");
    assert_eq!(
        decode(serialized, environment, ceiling),
        Ok(request.clone())
    );
    request
}

#[test]
fn existing_driver_and_broker_requests_roundtrip_through_v1() {
    for input in [
        json!({"id":1,"op":"hello","version":1,"request":["inspect","audio.inspect","future.capability"]}),
        json!({"id":"doctor","op":"doctor.automation","dry_run":true}),
        json!({"id":3,"op":"ui.inspect","scope":"audio.default_output"}),
        json!({"id":4,"op":"desktop.snapshot","changes_since":8,"max_items":128}),
        json!({"id":5,"op":"ui.inspect","ref":"b7","cursor":9,"depth":2,"include_non_actionable":true}),
        json!({"id":6,"op":"ui.inspect","capture":"c3","mark":1}),
        json!({"id":7,"op":"ui.find","within":{"surface":"audio"},"role":"button","name":"Mute default output"}),
        json!({"id":8,"op":"ui.wait","until":{"ref":"d7","muted":true},"timeout_ms":1500,"request_id":"m1"}),
        json!({"id":9,"op":"ui.wait","request_id":"q"}),
        json!({"id":10,"op":"ui.act","request_id":"m1","ref":"d7","expected_revision":18,"preconditions":{"still_default":true},"action":"set_muted","value":true}),
        json!({"id":11,"op":"ui.screenshot","scope":"bar","region_px":[1,1,180,16],"delivery":"inline","annotate":{"mode":"accessibility","strategy":"adaptive","intent":"Find audio","max_marks":3}}),
        json!({"id":12,"op":"ui.zoom","capture":"c1","region_px":[0,0,20,20],"delivery":"file"}),
        json!({"id":13,"op":"image.read","handle":"h","offset":0,"max_bytes":49152}),
        json!({"id":14,"op":"input.perform","request_id":"m2","mark":3,"capture":"c2","events":[{"click":true}]}),
        json!({"id":15,"op":"sequence","request_id":"q1","window":"w4","timeout_ms":1500,"steps":[{"op":"input.perform","ref":"field7","events":[{"click":true}],"expect_focus":"field7"},{"op":"input.perform","ref":"field7","events":[{"text":"Cedar Ridge"},{"key":"Enter"}]}],"observe_after":"ui"}),
        json!({"id":16,"op":"ui.act","request_id":"m3","capture":"c1","mark":3,"action":"click","observe_after":"screenshot","observation":{"max_width_px":300}}),
    ] {
        roundtrip(input, Environment::Live, OutcomeStrength::Accepted);
    }
    let audio = roundtrip(
        json!({"id":1,"op":"ui.inspect","scope":"audio.default_output"}),
        Environment::Live,
        OutcomeStrength::Accepted,
    );
    assert!(matches!(
        audio.command,
        Command::UiInspect(Inspect {
            subject: Subject::Scope {
                scope: Scope::Audio(AudioScope::DefaultOutput)
            },
            ..
        })
    ));
}

#[test]
fn isolated_and_offline_requests_preserve_backend_boundaries() {
    let isolated = Environment::Isolated;
    let live = Environment::Live;
    let committed = OutcomeStrength::Committed;
    for input in [
        json!({"id":1,"op":"desktop.manage","action":"switch_workspace","workspace":2,"output":"o1","request_id":"s"}),
        json!({"id":2,"op":"window.manage","action":"focus","window":"w1","request_id":"f"}),
        json!({"id":"move","op":"window.manage","action":"move_workspace","window":"w1","workspace":2,"request_id":"out","observe_after":"desktop"}),
        json!({"id":6,"op":"window.manage","action":"move_output","window":"w1","output":"o2","request_id":"back","dry_run":true}),
        json!({"id":3,"op":"ui.wait","until":{"settled":true},"require_strength":"committed"}),
        json!({"id":4,"op":"desktop.manage","action":"overview.open","request_id":"o","dry_run":true}),
        json!({"id":5,"op":"ui.screenshot","window":"w1","annotate":{"mode":"accessibility","name_suffix":".md","role":"list item"}}),
    ] {
        roundtrip(input, isolated, committed);
    }
    let input = json!({"id":5,"op":"input.perform","request_id":"p","ref":"w1","route":"compositor","events":[{"key":"a","mods":["ctrl"],"action":"press"}]});
    roundtrip(input.clone(), isolated, committed);
    assert_eq!(decode(input, live, committed), Err(ErrorCode::Unsupported));
    for input in [
        json!({"id":6,"op":"ui.find","within":{"surface":"bar"},"key":"luau-bar:kylver.audio:audio_bar_btn"}),
        json!({"id":8,"op":"harness.replay","header":{"host":"offline","fixture":"rich","version":1},"steps":[{"tick":{"ms":20}}],"variant":"default","expected_trace":[{"ms":20}],"preserve_timing":true}),
        json!({"id":7,"op":"harness.replay","header":{"host":"offline","fixture":"rich","version":1},"steps":[{"tick":{"ms":20}}],"variant":"default"}),
    ] {
        roundtrip(
            input.clone(),
            Environment::Offline,
            OutcomeStrength::RenderedOffline,
        );
        assert_eq!(decode(input, live, committed), Err(ErrorCode::Unsupported));
    }
    for strength in ["presented", "composited", "rendered_offline"] {
        assert_eq!(
            decode(
                json!({"id":8,"op":"desktop.snapshot","require_strength":strength}),
                isolated,
                committed
            ),
            Err(ErrorCode::Unsupported)
        );
    }
    assert_eq!(
        decode(json!({"id":9,"op":"hello","version":2}), live, committed),
        Err(ErrorCode::UnsupportedVersion)
    );
}

#[test]
fn invalid_commands_never_become_a_broader_query_or_action() {
    for input in [
        json!({"id":1,"op":"ui.inspect","bogus":true}),
        json!({"id":1,"op":"ui.wait","until":["d1",true]}),
        json!({"id":1,"op":"ui.act","action":"set_muted","request_id":"k","value":true,"ref":"d1","preconditions":[true]}),
        json!({"id":1,"op":"input.perform","request_id":"k","ref":"b","events":[[true]]}),
        json!({"id":1,"op":"ui.screenshot","annotate":["accessibility"]}),
        json!({"id":1,"op":"ui.inspect","ref":"b","scope":"bar"}),
        json!({"id":1,"op":"ui.inspect","scope":"bar","mark":1}),
        json!({"id":1,"op":"ui.inspect","capture":"c","mark":0}),
        json!({"id":1,"op":"ui.inspect","scope":""}),
        json!({"id":1,"op":"ui.inspect","cursor":-1}),
        json!({"id":1,"op":"desktop.snapshot","max_items":129}),
        json!({"id":1,"op":"ui.wait","until":{"settled":true},"timeout_ms":15001}),
        json!({"id":1,"op":"ui.wait","until":{"settled":true,"extra":true}}),
        json!({"id":1,"op":"ui.wait"}),
        json!({"id":1,"op":"ui.find","role":"button","name":"Mute","within":{"surface":"audio","window":"w1"}}),
        json!({"id":1,"op":"ui.find","role":"button","name":"Mute","key":"k","within":{"surface":"audio"}}),
        json!({"id":1,"op":"ui.act","request_id":"a","action":"click","ref":"d1","other":true}),
        json!({"id":1,"op":"ui.act","request_id":"a","action":"set_muted","ref":"d1","value":1}),
        json!({"id":1,"op":"ui.act","request_id":"a","action":"click","ref":"d1","capture":"c","mark":3}),
        json!({"id":1,"op":"input.perform","request_id":"a","events":[{"click":true,"text":"a"}],"ref":"b"}),
        json!({"id":1,"op":"window.manage","request_id":"a","action":"focus"}),
        json!({"id":1,"op":"window.manage","request_id":"a","action":"move_output","window":"w"}),
        json!({"id":1,"op":"desktop.manage","request_id":"a","action":"overview.open","window":"w"}),
        json!({"id":1,"op":"sequence","request_id":"q","steps":[{"op":"sequence","steps":[]}]}),
        json!({"id":1,"op":"sequence","request_id":"q","steps":[{"op":"ui.act","action":"click","ref":"b","dry_run":false}]}),
        json!({"id":1,"op":"sequence","request_id":"q","steps":vec![json!({"op":"ui.act","ref":"b","action":"click"});17]}),
        json!({"id":1,"op":"ui.screenshot","annotate":{"mode":"interactive","send_crop":true}}),
        json!({"id":1,"op":"ui.zoom","capture":"c","region_px":[u32::MAX,1,20,20]}),
        json!({"id":1,"op":"image.read","handle":"h","offset":0,"max_bytes":49153}),
        json!({"id":1,"op":"harness.replay","header":{"host":"live"},"steps":[{"tick":{"ms":20}}],"variant":"default"}),
        json!({"id":1,"op":"harness.replay","header":{"host":"offline"},"steps":[{"tick":{"ms":20}}],"variant":"default","preserve_timing":true}),
    ] {
        assert_eq!(
            decode(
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
fn exact_request_byte_limit_precedes_typed_decoding() {
    let mut frame = json!({"id":1,"op":"hello","version":1,"client_name":""});
    let capacity = MAX_REQUEST_BYTES - frame.to_string().len() - 1;
    frame["client_name"] = json!("x".repeat(capacity));
    roundtrip(frame.clone(), Environment::Live, OutcomeStrength::Accepted);
    frame["client_name"] = json!("x".repeat(capacity + 1));
    let bytes = format!("{frame}\n");
    assert!(matches!(
        read_frame::<Request>(&mut bytes.as_bytes(), MAX_REQUEST_BYTES),
        Err(FrameError::TooLarge)
    ));
}

#[test]
fn scoped_observations_and_outcomes_keep_the_original_effect() {
    let audio = json!({"ref":"d7","revision":8,"muted":true,"volume_pct":68,"actions":[]});
    let page = json!({"scope":"audio.default_output","cursor":89,"next_cursor":90,"items":[audio]});
    let parsed: ScopedObservation<AudioOutput> =
        serde_json::from_value(page.clone()).expect("page");
    assert_eq!(parsed.items[0].volume_pct, 68);
    assert_eq!(serde_json::to_value(parsed).expect("write"), page);
    for value in [
        json!({"request_id":"m","status":"applied","delivered":true,"observation":audio}),
        json!({"request_id":"m","status":"applied","delivered":true,"observation_error":{"code":"revoked"}}),
        json!({"request_id":"q","status":"interrupted","completed":[0,1],"stopped_before":2,"partial_event_count":1,"reason":"modal_opened"}),
        json!({"request_id":"lost","status":"unknown"}),
    ] {
        let result: Outcome<AudioOutput> = serde_json::from_value(value.clone()).expect("outcome");
        assert_eq!(serde_json::to_value(result).expect("write"), value);
    }
}

#[test]
fn isolated_management_only_confirms_acceptance() {
    let env = Environment::Isolated;
    let ceiling = OutcomeStrength::Committed;
    for mut request in [
        json!({"id":1,"op":"desktop.manage","request_id":"d","action":"switch_workspace","workspace":2,"output":"o1"}),
        json!({"id":2,"op":"window.manage","request_id":"w","action":"focus","window":"w1"}),
    ] {
        request["require_strength"] = json!("accepted");
        roundtrip(request.clone(), env, ceiling);
        for strength in ["applied", "committed"] {
            request["require_strength"] = json!(strength);
            assert_eq!(
                decode(request.clone(), env, ceiling),
                Err(ErrorCode::Unsupported)
            );
        }
    }
    roundtrip(
        json!({"id":3,"op":"desktop.snapshot","require_strength":"committed"}),
        env,
        ceiling,
    );
}

#[test]
fn diff_annotations_require_an_explicit_previous_capture() {
    let env = Environment::Live;
    let ceiling = OutcomeStrength::Accepted;
    let screenshot = |annotation: Value| json!({"id":1,"op":"ui.screenshot","annotate":annotation});
    roundtrip(screenshot(json!({"mode":"windows"})), env, ceiling);
    roundtrip(
        screenshot(json!({"mode":"diff","previous_capture":"c8"})),
        env,
        ceiling,
    );
    for annotation in [
        json!({"mode":"window"}),
        json!({"mode":"diff"}),
        json!({"mode":"diff","previous_capture":"  "}),
        json!({"mode":"diff","previous_capture":"x".repeat(129)}),
        json!({"mode":"windows","previous_capture":"c8"}),
    ] {
        assert_eq!(
            decode(screenshot(annotation), env, ceiling),
            Err(ErrorCode::InvalidArgument)
        );
    }
}

#[test]
fn audio_action_and_wait_preserve_the_driver_observation_shapes() {
    let wait = json!({
        "request_id":"m1","status":"applied","ref":"d1","revision":2,
        "actions":["set_muted"],"muted":true,"volume_pct":68
    });
    let result: WaitOutcome<AudioOutput> = serde_json::from_value(wait.clone()).expect("wait");
    assert!(result.observation.muted);
    assert_eq!(result.observation.phase, None);
    assert_eq!(serde_json::to_value(result).expect("write wait"), wait);
    for (delivered, status, wire_phase, phase) in [
        (true, "applied", "after", ObservationPhase::After),
        (false, "rehearsed", "current", ObservationPhase::Current),
    ] {
        let revision = if delivered { 2 } else { 1 };
        let mut action = json!({
            "request_id":"m1","status":status,"ref":"d1","revision":revision,
            "delivered":delivered,"observation":{
                "actions":["set_muted"],"muted":delivered,"phase":wire_phase,
                "ref":"d1","revision":revision,"volume_pct":68
            }
        });
        if !delivered {
            action["would_act"] = json!("ui.act");
        }
        let result: Outcome<AudioOutput> = serde_json::from_value(action.clone()).expect("action");
        assert_eq!(
            result.observation.as_ref().expect("audio").phase,
            Some(phase)
        );
        assert_eq!(serde_json::to_value(result).expect("write action"), action);
    }
}

#[test]
fn session_clock_modes_and_waits_respect_their_environment_and_budget() {
    let isolated = Environment::Isolated;
    let ceiling = OutcomeStrength::Committed;
    for mode in ["virtual", "hybrid", "realtime"] {
        let hello = json!({"id":1,"op":"hello","version":1,"timing":mode});
        roundtrip(hello.clone(), isolated, ceiling);
        assert_eq!(
            decode(hello.clone(), Environment::Offline, ceiling).is_ok(),
            mode == "virtual"
        );
        assert_eq!(
            decode(hello, Environment::Live, ceiling).is_ok(),
            mode == "realtime"
        );
    }
    roundtrip(
        json!({"id":2,"op":"ui.wait","until":{"surface":"w4","stable_ms":150},"timeout_ms":150}),
        isolated,
        ceiling,
    );
    let virtual_wait = json!({"id":3,"op":"ui.wait","until":{"virtual_ms":200}});
    roundtrip(
        virtual_wait.clone(),
        Environment::Offline,
        OutcomeStrength::RenderedOffline,
    );
    assert_eq!(
        decode(virtual_wait, Environment::Live, ceiling),
        Err(ErrorCode::Unsupported)
    );
    for invalid in [
        json!({"id":1,"op":"hello","version":1,"timing":"frozen"}),
        json!({"id":2,"op":"ui.wait","until":{"surface":"w4","stable_ms":0}}),
        json!({"id":2,"op":"ui.wait","until":{"surface":"w4","stable_ms":15001}}),
        json!({"id":2,"op":"ui.wait","until":{"surface":"w4","stable_ms":150},"timeout_ms":149}),
        json!({"id":2,"op":"ui.wait","until":{"surface":"","stable_ms":150}}),
        json!({"id":2,"op":"ui.wait","until":{"surface":"w4","virtual_ms":150}}),
    ] {
        assert_eq!(
            decode(invalid, isolated, ceiling),
            Err(ErrorCode::InvalidArgument)
        );
    }
}

#[test]
fn application_overlay_rejects_invalid_suffixes() {
    for suffix in [" ".to_owned(), "a\n".to_owned(), "b".repeat(257)] {
        assert_eq!(
            decode(
                json!({"id":1,"op":"ui.screenshot","window":"w1","annotate":{"mode":"accessibility","name_suffix":suffix}}),
                Environment::Isolated,
                OutcomeStrength::Committed
            ),
            Err(ErrorCode::InvalidArgument)
        );
    }
}
