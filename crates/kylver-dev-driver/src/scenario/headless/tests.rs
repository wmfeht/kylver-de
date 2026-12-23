// SPDX-License-Identifier: MIT

use super::*;

const HEADER: &str = r#"{"version":1,"host":"isolated","backend":"headless","scenario":"tiles"}"#;
const SETTLE: &str = r#"{"settle":{"timeout_ms":1500}}"#;
const BINDINGS: &str = r#"{"remember":{"output":0},"as":"screen"}
{"remember":{"window":{"app_id":"org.kylver.Fixture1"}},"as":"one"}"#;

fn suite(steps: &str) -> Result<Vec<Run>> {
    parse(&format!("{HEADER}\n{BINDINGS}\n{steps}"))
}

fn variants(items: &str, tail: &str) -> Result<Vec<Run>> {
    parse(&format!(
        r#"{},"variants":[{items}]}}
{tail}"#,
        HEADER.trim_end_matches('}')
    ))
}

#[test]
fn headless_defaults_and_round_trips() {
    let commands = r#"{"window":{"ref":"one","action":"focus"}}
{"desktop":{"action":"set_layout","layout":"master","output":"screen"}}
{"settle":{"timeout_ms":15000}}
{"expect":{"settled":true},"message":"settled"}
{"expect":{"window":{"ref":"one","focused":true,"floating":false,"stashed":false,"bounds_match":true}},"message":"first tile"}
{"expect":{"output":{"ref":"screen","layout":"master","workspace":1}},"message":"screen"}
{"expect":{"tiled_nonoverlap":true},"message":"tiled"}
{"desktop":{"action":"overview.open"}}
{"desktop":{"action":"overview.set_filter","filter":"Fixture 1"}}
{"expect":{"overview":{"active":true,"visible":["one"],"selected":"one","filter":"Fixture 1"}},"message":"found"}
{"desktop":{"action":"overview.close"}}
{"window":{"ref":"one","action":"close"}}
{"expect":{"window":{"ref":"one","absent":true}},"message":"closed"}"#;
    let runs = suite(commands).expect("fixture");
    let run = &runs[0];
    assert_eq!(run.name(), "tiles/default");
    assert_eq!(run.timing, Timing::Virtual);
    assert_eq!(run.clients, 2);
    let source = format!("{BINDINGS}\n{commands}");
    assert_eq!(run.steps.len(), source.lines().count());
    for (step, line) in run.steps.iter().zip(source.lines()) {
        assert_eq!(
            serde_json::to_value(step).expect("step"),
            serde_json::from_str::<Value>(line).expect("input")
        );
    }
}

#[test]
fn checks_all_variants_even_if_a_later_selection_would_skip_one() {
    let items = r#"{"id":"four","timing":"realtime","clients":4},{"id":"small"}"#;
    let runs = variants(items, BINDINGS).expect("both variants");
    assert_eq!(runs[0].timing, Timing::Realtime);
    assert_eq!(runs[0].name(), "tiles/four");
    assert!(Arc::ptr_eq(&runs[0].steps, &runs[1].steps));
    assert!(variants(items, &BINDINGS.replace("Fixture1", "Fixture3")).is_err());
    for invalid in [
        "",
        r#"{"id":"one","clients":1}"#,
        r#"{"id":"five","clients":5}"#,
        r#"{"id":".."}"#,
        r#"{"id":"a"},{"id":"a"}"#,
        r#"{"id":"bad","timing":"hybrid"}"#,
        r#"{"id":"bad","app":"strata"}"#,
        r#"{"id":"bad","clients":2,"clients":3}"#,
        r#"["positional",2,"virtual"]"#,
    ] {
        assert!(variants(invalid, SETTLE).is_err(), "accepted {invalid}");
    }
}

#[test]
fn rejects_other_hosts_and_malformed_headers() {
    for (from, to) in [
        ("1", "2"),
        ("isolated", "live"),
        ("isolated", "offline"),
        ("headless", "nested"),
        ("tiles", "../x"),
        ("}", r#","app_exec":"test"}"#),
        ("}", r#","host":"isolated"}"#),
        ("}", r#","variants":null}"#),
    ] {
        let header = HEADER.replace(from, to);
        assert!(
            parse(&format!("{header}\n{SETTLE}")).is_err(),
            "accepted {header}"
        );
    }
    assert!(parse("").is_err());
    assert!(parse(HEADER).is_err());
}

#[test]
fn invalid_tails_fail_preflight_with_the_line_number() {
    for bad in [
        r#"{"tick":{"ms":1}}"#,
        r#"{"click":{}}"#,
        r#"{"settle":{"timeout_ms":0}}"#,
        r#"{"settle":{"timeout_ms":15001}}"#,
        r#"{"settle":{"timeout_ms":1,"extra":0}}"#,
        r#"{"window":{"ref":"screen","action":"close"}}"#,
        r#"{"window":{"ref":"one","action":"move_output"}}"#,
        r#"{"window":{"ref":"one","ref":"one","action":"focus"}}"#,
        r#"{"window":{"ref":"one","action":{"focus":null}}}"#,
        r#"{"window":["one","focus"]}"#,
        r#"{"remember":{"output":1},"as":"other"}"#,
        r#"{"remember":{"output":0},"as":"one"}"#,
        r#"{"remember":{"window":{"app_id":"org.kylver.Fixture01"}},"as":"other"}"#,
        r#"{"desktop":{"action":"launcher.open"}}"#,
        r#"{"desktop":{"action":"overview.confirm_pull"}}"#,
        r#"{"desktop":{"action":"overview.open","extra":"x"}}"#,
        r#"{"desktop":{"action":"overview.move_selection","direction":"diagonal"}}"#,
        r#"{"desktop":{"action":"overview.set_filter","filter":" x"}}"#,
        r#"{"desktop":{"action":"overview.set_filter","filter":"x\ny"}}"#,
        r#"{"desktop":{"action":"cycle_layout","output":"one"}}"#,
        r#"{"desktop":{"action":"set_layout","output":"screen","layout":"bad"}}"#,
        r#"{"desktop":{"action":"switch_workspace","output":"screen","workspace":65536}}"#,
        r#"{"expect":{"settled":true},"message":"  "}"#,
        "{",
    ] {
        let err = suite(&format!("{SETTLE}\n{bad}")).expect_err(bad);
        assert_eq!(err.to_string(), "tiles:5", "{bad}");
    }
}

#[test]
fn rejects_invalid_assertions() {
    for bad in [
        r#"{"window":{"ref":"unknown","focused":true}}"#,
        r#"{"window":{"ref":"one"}}"#,
        r#"{"window":{"ref":"one","floating":null,"stashed":true}}"#,
        r#"{"window":{"ref":"one","absent":true,"stashed":false}}"#,
        r#"{"window":{"ref":"one","focused":true,"stashed":true}}"#,
        r#"{"output":{"ref":"one","layout":"dwindle"}}"#,
        r#"{"output":{"ref":"screen","workspace":0}}"#,
        r#"{"output":{"ref":"screen"}}"#,
        r#"{"overview":{"active":false,"filter":"test"}}"#,
        r#"{"overview":{"active":true,"selected":"screen"}}"#,
        r#"{"overview":{"active":true,"selected":"one","visible":[]}}"#,
        r#"{"overview":{"active":true,"visible":["one","one"]}}"#,
        r#"{"settled":true,"tiled_nonoverlap":true}"#,
    ] {
        assert!(
            suite(&format!(r#"{{"expect":{bad},"message":"check"}}"#)).is_err(),
            "accepted {bad}"
        );
    }
}

#[test]
fn observes_file_line_step_and_history_limits() {
    let action = "{\"desktop\":{\"action\":\"overview.toggle\"}}\n";
    assert!(suite(&action.repeat(256)).is_ok());
    assert!(suite(&action.repeat(257)).is_err());
    assert!(suite(&format!("{SETTLE}\n").repeat(4095)).is_err());
    assert!(suite(&format!("{SETTLE}{}", " ".repeat(MAX_REQUEST_BYTES))).is_err());
    assert!(suite(&" ".repeat(1 << 20)).is_err());
    let filter = "x".repeat(kylver_core::MAX_OVERVIEW_FILTER_CHARS + 1);
    assert!(
        suite(&format!(
            r#"{{"desktop":{{"action":"overview.set_filter","filter":"{filter}"}}}}"#
        ))
        .is_err()
    );
}
