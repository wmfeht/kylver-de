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
{"window":{"ref":"one","action":"move_workspace","workspace":2}}
{"window":{"ref":"one","action":"move_output","output":"screen"}}
{"expect":{"window":{"ref":"one","output":"screen","workspace":1}},"message":"moved"}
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
        ("headless", "drm"),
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
fn nested_backend_preflights_options_and_guards_missing_parent_display() {
    let header = r#"{"version":1,"host":"isolated","backend":"nested","scenario":"nested-tiles"}"#;
    let runs = parse(&format!("{header}\n{BINDINGS}\n{SETTLE}")).expect("valid nested preflight");
    assert_eq!(runs[0].backend, Backend::Nested);
    assert_eq!(runs[0].timing, Timing::Realtime);
    let err = crate::scenario::execute::headless(&runs[0])
        .expect_err("nested execution requires a parent display in headless CI");
    assert!(
        err.to_string().contains("parent graphical display"),
        "{err}"
    );
    let multi = r#"{"version":1,"host":"isolated","backend":"nested","scenario":"multi","variants":[{"id":"dual","outputs":[{"size":[1440,900]},{"size":[1280,720]}]}]}"#;
    let multi_runs = parse(&format!("{multi}\n{SETTLE}")).expect("dual nested preflight");
    let multi_err = crate::scenario::execute::headless(&multi_runs[0])
        .expect_err("live multi-output nested requires compositor IPC");
    assert!(
        multi_err.to_string().contains("dynamic virtual output IPC"),
        "{multi_err}"
    );
    for invalid in [
        format!(
            r#"{{"version":1,"host":"isolated","backend":"nested","scenario":"n","variants":[{{"id":"v","timing":"virtual"}}]}}\n{SETTLE}"#
        ),
        format!(r#"{header}\n{{"fault":{{"hotplug_output":true}}}}"#),
        format!(
            r#"{{"version":1,"host":"isolated","backend":"nested","scenario":"n","variants":[{{"id":"v","outputs":[{{"size":[0,900]}}]}}]}}\n{SETTLE}"#
        ),
    ] {
        let invalid = invalid.replace("\\n", "\n");
        assert!(parse(&invalid).is_err(), "accepted {invalid}");
    }
}

#[test]
fn headless_outputs_validate_layout_scale_and_transform_before_launch() {
    let valid = r#"{"version":1,"host":"isolated","backend":"headless","scenario":"multi","variants":[{"id":"dual","outputs":[{"size":[1920,1080],"scale_120":120,"transform":0},{"size":[1280,720],"scale_120":180,"transform":1}]}]}"#;
    let bind = r#"{"remember":{"output":1},"as":"second"}"#;
    let runs = parse(&format!("{valid}\n{bind}\n{SETTLE}")).expect("valid dual outputs");
    assert_eq!(runs[0].outputs.as_ref().expect("outputs").len(), 2);
    let err = crate::scenario::execute::headless(&runs[0])
        .expect_err("custom outputs rejected before host launch");
    assert!(
        err.to_string().contains("custom headless output layouts"),
        "{err}"
    );
    assert!(
        parse(&format!(
            "{valid}\n{{\"remember\":{{\"output\":2}},\"as\":\"third\"}}"
        ))
        .is_err()
    );
    assert!(
        parse(&format!(
            "{valid}\n{{\"fault\":{{\"hotplug_output\":true}}}}"
        ))
        .is_err()
    );
    for bad_outputs in [
        r#"[]"#,
        r#"[{"size":[1440,900]},{"size":[1440,900]},{"size":[1440,900]},{"size":[1440,900]},{"size":[1440,900]}]"#,
        r#"[{"size":[0,900]}]"#,
        r#"[{"size":[1440,9000]}]"#,
        r#"[{"size":[1440,900],"scale_120":59}]"#,
        r#"[{"size":[1440,900],"scale_120":481}]"#,
        r#"[{"size":[1440,900],"transform":4}]"#,
        r#"[{"size":[4096,4096],"scale_120":300}]"#,
        r#"[{"size":[1440]}]"#,
        r#"[{"size":[1440,900],"extra":1}]"#,
        r#"null"#,
    ] {
        let source = format!(
            r#"{{"version":1,"host":"isolated","backend":"headless","scenario":"bad","variants":[{{"id":"v","outputs":{bad_outputs}}}]}}
{SETTLE}"#
        );
        assert!(parse(&source).is_err(), "accepted {bad_outputs}");
    }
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
        r#"{"window":{"ref":"one","action":"move_output","output":"one"}}"#,
        r#"{"window":{"ref":"one","action":"move_output","output":"o123"}}"#,
        r#"{"window":{"ref":"one","action":"move_output","output":"screen","workspace":1}}"#,
        r#"{"window":{"ref":"one","action":"move_output","output":null}}"#,
        r#"{"window":{"ref":"one","action":"move_output","output":"screen","output":"screen"}}"#,
        r#"{"window":{"ref":"one","action":"move_workspace"}}"#,
        r#"{"window":{"ref":"one","action":"move_workspace","workspace":0}}"#,
        r#"{"window":{"ref":"one","action":"move_workspace","workspace":65536}}"#,
        r#"{"window":{"ref":"one","action":"move_workspace","workspace":"2"}}"#,
        r#"{"window":{"ref":"one","action":"move_workspace","workspace":2,"junk":2}}"#,
        r#"{"window":{"ref":"one","action":"move_workspace","workspace":2,"output":"screen"}}"#,
        r#"{"window":{"ref":"one","action":"focus","output":"screen"}}"#,
        r#"{"window":{"ref":"one","action":"focus","action":"move_workspace","workspace":2}}"#,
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
        r#"{"window":{"ref":"one","workspace":0}}"#,
        r#"{"window":{"ref":"one","workspace":65536}}"#,
        r#"{"window":{"ref":"one","output":"one"}}"#,
        r#"{"window":{"ref":"one","output":"unknown"}}"#,
        r#"{"window":{"ref":"one","output":"screen","absent":true}}"#,
        r#"{"window":{"ref":"one","workspace":2,"absent":true}}"#,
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

#[test]
fn headless_hotplug_retires_aliases_until_a_fresh_binding() {
    let connect = r#"{"fault":{"hotplug_output":true}}"#;
    let unplug = r#"{"fault":{"hotplug_output":false}}"#;
    let bind = r#"{"remember":{"output":1},"as":"aux"}"#;
    let action = r#"{"desktop":{"action":"cycle_layout","output":"aux"}}"#;
    let absent = r#"{"expect":{"output":{"ref":"aux","absent":true}},"message":"old output"}"#;
    let bound = format!("{connect}\n{bind}");
    let cycle = format!("{bound}\n{unplug}\n{connect}");
    let fresh = format!("{bind}\n{action}").replace("aux", "new");
    let check = r#"{"expect":{"output":{"ref":"new","bounds_logical":[1440,0,720,1280],"transform":1,"scale_120":180}},"message":"geometry"}"#;
    let source = format!("{cycle}\n{absent}\n{fresh}\n{check}");
    suite(&source).expect("reconnected");
    for rejected in [
        format!("{connect}\n{connect}"),
        format!("{bound}\n{unplug}\n{action}"),
        format!("{cycle}\n{action}"),
        format!("{bound}\n{unplug}\n{bind}"),
    ] {
        assert!(suite(&rejected).is_err(), "{rejected}");
    }
    let pair = format!("{connect}\n{unplug}\n");
    assert!(suite(&pair.repeat(16)).is_ok());
    assert!(suite(&pair.repeat(17)).is_err());
    let mixed = r#"{"id":"virtual"},{"id":"real","timing":"realtime"}"#;
    assert!(variants(mixed, connect).is_err());
}

#[test]
fn headless_hotplug_rejects_invalid_faults_and_output_checks() {
    for invalid in [
        r#"{"fault":{"hotplug_output":false}}"#,
        r#"{"fault":{"hotplug_output":1}}"#,
        r#"{"fault":{"hotplug_output":true,"name":"DP-1"}}"#,
        r#"{"fault":{"hotplug_output":true,"hotplug_output":false}}"#,
        r#"{"fault":[true]}"#,
    ] {
        assert!(suite(invalid).is_err(), "{invalid}");
    }
    for field in [
        r#""scale_120":481"#,
        r#""transform":4"#,
        r#""bounds_logical":[1,0,-1,0]"#,
        r#""bounds_logical":[0,0,1280]"#,
        r#""absent":true,"layout":"master""#,
        r#""absent":true,"scale_120":120"#,
    ] {
        let source = format!(
            r#"{{"expect":{{"output":{{"ref":"screen",{field}}}}},"message":"predicate"}}"#
        );
        assert!(suite(&source).is_err(), "{source}");
    }
}

#[test]
fn headless_moves_require_live_targets_and_virtual_variants() {
    let mixed = r#"{"id":"virtual"},{"id":"real","timing":"realtime"}"#;
    let close = r#"{"window":{"ref":"one","action":"close"}}"#;
    let second_alias = r#"{"remember":{"window":{"app_id":"org.kylver.Fixture1"}},"as":"copy"}"#;
    for step in [
        r#"{"window":{"ref":"one","action":"move_workspace","workspace":2}}"#,
        r#"{"window":{"ref":"one","action":"move_output","output":"screen"}}"#,
    ] {
        suite(step).expect("valid virtual move");
        assert!(variants(mixed, &format!("{BINDINGS}\n{step}")).is_err());
        let stale = step.replace("one", "copy");
        assert!(suite(&format!("{second_alias}\n{close}\n{stale}")).is_err());
    }
}

#[test]
fn snap_refused_on_headless_and_validated_for_nested_readback() {
    let headless_src = r#"{"version":1,"host":"isolated","backend":"headless","scenario":"no-snap"}
{"snap":{"surface":"bar","region_px":[0,0,100,40],"annotate":{"mode":"interactive"}},"as":"shot"}"#;
    let err = parse(headless_src).expect_err("headless snap must be rejected");
    let chain = format!("{err:#}");
    assert!(chain.contains("no-snap:2"), "{chain}");
    assert!(
        chain.contains("placeholder pixels cannot satisfy visual assertions"),
        "{chain}"
    );

    let nested_ok = r#"{"version":1,"host":"isolated","backend":"nested","scenario":"gpu-snap"}
{"snap":{"region_px":[0,0,100,40],"expect":{"size_px":[100,40],"scale_120":120}},"as":"shot"}
{"snap":{"parent":"shot","region_px":[0,0,40,20],"expect":{"unchanged_from":"shot"}}}"#;
    parse(nested_ok).expect("nested readback snap allowed");

    let nested_annotate = r#"{"version":1,"host":"isolated","backend":"nested","scenario":"no-annot"}
{"snap":{"annotate":{"mode":"interactive"}}}"#;
    assert!(
        parse(nested_annotate)
            .expect_err("nested annotate rejected")
            .to_string()
            .contains("no-annot:2")
    );
}

#[test]
fn nested_snap_rejects_nulls_duplicate_keys_and_unsupported_fields() {
    for bad in [
        r#"{"snap":{"region_px":null}}"#,
        r#"{"snap":{"parent":null}}"#,
        r#"{"snap":{"expect":null}}"#,
        r#"{"snap":{"region_px":[0,null,10,10]}}"#,
        r#"{"snap":{"expect":{"size_px":null,"scale_120":null,"transform":null}}}"#,
        r#"{"snap":{"region_px":[0,0,10,10],"region_px":[1,1,10,10]}}"#,
        r#"{"snap":{"expect":{"size_px":[10,10],"size_px":[20,20]}}}"#,
        r#"{"snap":{"surface":"bar"}}"#,
        r#"{"snap":{"max_width_px":640}}"#,
        r#"{"snap":{"expect":{"matches_viewport":true}}}"#,
        r#"{"snap":{"expect":{"matches_variant":true}}}"#,
    ] {
        let src = format!(
            r#"{{"version":1,"host":"isolated","backend":"nested","scenario":"bad-snap"}}
{bad}"#
        );
        let err = parse(&src).expect_err(bad);
        assert!(format!("{err:#}").contains("bad-snap:2"), "{bad}: {err:#}");
    }
}

#[test]
fn expect_error_allows_stale_aliases_only_for_stale_target() {
    let close = r#"{"window":{"ref":"one","action":"close"}}"#;
    let connect = r#"{"fault":{"hotplug_output":true}}"#;
    let bind_aux = r#"{"remember":{"output":1},"as":"aux"}"#;
    let unplug = r#"{"fault":{"hotplug_output":false}}"#;

    for code in ["blocked", "session_locked"] {
        let closed_win = format!(
            "{close}\n{{\"window\":{{\"ref\":\"one\",\"action\":\"focus\"}},\"expect_error\":\"{code}\"}}"
        );
        assert!(suite(&closed_win).is_err(), "accepted {closed_win}");

        let stale_out_desktop = format!(
            "{connect}\n{bind_aux}\n{unplug}\n{{\"desktop\":{{\"action\":\"switch_workspace\",\"output\":\"aux\",\"workspace\":2}},\"expect_error\":\"{code}\"}}"
        );
        assert!(
            suite(&stale_out_desktop).is_err(),
            "accepted {stale_out_desktop}"
        );

        let stale_out_move = format!(
            "{connect}\n{bind_aux}\n{unplug}\n{{\"window\":{{\"ref\":\"one\",\"action\":\"move_output\",\"output\":\"aux\"}},\"expect_error\":\"{code}\"}}"
        );
        assert!(suite(&stale_out_move).is_err(), "accepted {stale_out_move}");
    }

    let ok_stale_win = format!(
        "{close}\n{{\"window\":{{\"ref\":\"one\",\"action\":\"focus\"}},\"expect_error\":\"stale_target\"}}"
    );
    suite(&ok_stale_win).expect("stale_target allows closed window alias");

    let ok_stale_out = format!(
        "{connect}\n{bind_aux}\n{unplug}\n{{\"desktop\":{{\"action\":\"switch_workspace\",\"output\":\"aux\",\"workspace\":2}},\"expect_error\":\"stale_target\"}}\n{{\"window\":{{\"ref\":\"one\",\"action\":\"move_output\",\"output\":\"aux\"}},\"expect_error\":\"stale_target\"}}"
    );
    suite(&ok_stale_out).expect("stale_target allows disconnected output alias");

    let blocked_close = concat!(
        r#"{"window":{"ref":"one","action":"close"},"expect_error":"blocked"}"#,
        "\n",
        r#"{"window":{"ref":"one","action":"focus"}}"#
    );
    suite(blocked_close).expect("expected-error close must not retire live window alias");
}
