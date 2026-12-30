// SPDX-License-Identifier: MIT

use std::fs;
use std::num::NonZeroU32;

use kylver_broker::binding::{
    AtSpiControl, AtSpiSnapshot, AtSpiWindow, BindingReason, GrantedWindow, WindowBinding,
    classify_windows,
};
use kylver_broker::decisions_config::Config;
use kylver_protocol::automation::Coverage;

use super::BrokerApp;

fn base_granted(target: &str, pid: u32, app_id: &str) -> GrantedWindow {
    GrantedWindow {
        target: target.to_owned(),
        pid: NonZeroU32::new(pid).expect("pid"),
        generation: 5,
        expected_generation: 5,
        app_id: Some(app_id.to_owned()),
        bounds_logical: [100.0, 200.0, 800.0, 600.0],
        window_geometry_offset: [0.0, 0.0],
    }
}

fn base_atspi(pid: u32, app_id: &str, controls: Vec<AtSpiControl>) -> AtSpiWindow {
    AtSpiWindow {
        bus_name: ":1.55".to_owned(),
        object_path: "/org/a11y/atspi/accessible/1".to_owned(),
        pid: NonZeroU32::new(pid).expect("pid"),
        generation: 5,
        app_id: Some(app_id.to_owned()),
        bounds_window_relative: Some([0.0, 0.0, 800.0, 600.0]),
        controls,
        ambiguous_subtree: false,
    }
}

pub(super) fn check_binding(app: &mut BrokerApp, scenario: u8) {
    app.err = match scenario % 7 {
        0 => check_unavailable(),
        1 => check_complete_reverse_dns(),
        2 => check_frame_only_chromium(),
        3 => check_shared_downgraded(),
        4 => check_stale_gen(),
        5 => check_invalid_geom(),
        _ => check_ambiguous_subtree(),
    }
    .err();
}

fn check_unavailable() -> Result<(), (String, String)> {
    let g = vec![base_granted("w1", 100, "org.mozilla.firefox")];
    let res = classify_windows(&g, &AtSpiSnapshot::unavailable());
    expect_single_reason(&res, BindingReason::AtSpiUnavailable, "binding-unavailable")
}

fn check_complete_reverse_dns() -> Result<(), (String, String)> {
    let g = vec![base_granted("w1", 100, "org.mozilla.firefox")];
    let ctrl = AtSpiControl {
        object_path: "/btn/ok".to_owned(),
        role: "push-button".to_owned(),
        name: Some("OK".to_owned()),
        actionable: true,
        bounds_window_relative: Some([10.0, 20.0, 100.0, 40.0]),
    };
    let snap = AtSpiSnapshot::available(vec![base_atspi(100, "firefox", vec![ctrl])]);
    let res = classify_windows(&g, &snap);
    let complete = res.first().is_some_and(|b| {
        b.readiness.coverage == Coverage::Complete
            && b.actionable_marks_allowed
            && b.controls.len() == 1
    });
    if !complete {
        return Err((
            "binding-complete-reverse-dns".to_owned(),
            format!("expected Complete reverse-DNS bind, got {res:?}"),
        ));
    }
    Ok(())
}

fn check_frame_only_chromium() -> Result<(), (String, String)> {
    let g = vec![base_granted("w1", 100, "chromium")];
    let snap = AtSpiSnapshot::available(vec![base_atspi(100, "chromium", Vec::new())]);
    let res = classify_windows(&g, &snap);
    expect_single_reason(
        &res,
        BindingReason::FrameOnly,
        "binding-frame-only-chromium",
    )?;
    if res[0].remedy.is_none_or(|r| !r.contains("Chromium")) {
        return Err((
            "binding-frame-only-chromium".to_owned(),
            format!("missing Chromium remedy: {:?}", res[0].remedy),
        ));
    }
    Ok(())
}

fn check_shared_downgraded() -> Result<(), (String, String)> {
    let g = vec![
        base_granted("w1", 100, "app"),
        base_granted("w2", 100, "app"),
    ];
    let ctrl = AtSpiControl {
        object_path: "/btn/1".to_owned(),
        role: "button".to_owned(),
        name: Some("Go".to_owned()),
        actionable: true,
        bounds_window_relative: Some([10.0, 10.0, 50.0, 30.0]),
    };
    let snap = AtSpiSnapshot::available(vec![base_atspi(100, "app", vec![ctrl])]);
    let res = classify_windows(&g, &snap);
    if res
        .iter()
        .any(|b| b.reason != BindingReason::ReusedIdentifier)
    {
        return Err((
            "binding-shared-downgraded".to_owned(),
            format!("shared AT-SPI binding was not downgraded: {res:?}"),
        ));
    }
    Ok(())
}

fn check_stale_gen() -> Result<(), (String, String)> {
    let mut g1 = base_granted("w1", 100, "app");
    g1.generation = 4;
    let snap = AtSpiSnapshot::available(vec![base_atspi(100, "app", Vec::new())]);
    let res = classify_windows(&[g1], &snap);
    expect_single_reason(&res, BindingReason::StaleGeneration, "binding-stale-gen")
}

fn check_invalid_geom() -> Result<(), (String, String)> {
    let mut g1 = base_granted("w1", 100, "app");
    g1.bounds_logical = [f64::NAN, 0.0, 800.0, 600.0];
    let snap = AtSpiSnapshot::available(vec![base_atspi(100, "app", Vec::new())]);
    let res = classify_windows(&[g1], &snap);
    expect_single_reason(&res, BindingReason::InvalidGeometry, "binding-invalid-geom")
}

fn check_ambiguous_subtree() -> Result<(), (String, String)> {
    let g = vec![base_granted("w1", 100, "app")];
    let mut w = base_atspi(100, "app", Vec::new());
    w.ambiguous_subtree = true;
    let snap = AtSpiSnapshot::available(vec![w]);
    let res = classify_windows(&g, &snap);
    expect_single_reason(
        &res,
        BindingReason::AmbiguousSubtree,
        "binding-ambiguous-subtree",
    )
}

fn expect_single_reason(
    res: &[WindowBinding],
    expected: BindingReason,
    name: &str,
) -> Result<(), (String, String)> {
    if res.len() != 1 || res[0].reason != expected {
        return Err((
            name.to_owned(),
            format!("expected {expected:?}, got {res:?}"),
        ));
    }
    Ok(())
}

pub(super) fn check_decisions_config(app: &mut BrokerApp, variant: u8) {
    let path = app.cfg_dir.join(format!("decisions-{variant}.toml"));
    let (body, expect_ok) = config_case(variant);
    if fs::write(&path, body).is_err() {
        return;
    }
    let res = Config::load(Some(&path));
    if res.is_ok() != expect_ok {
        app.err = Some((
            "decisions-config-validation".to_owned(),
            format!(
                "variant {variant} expect_ok={expect_ok}, got is_ok={}",
                res.is_ok()
            ),
        ));
    }
}

fn config_case(variant: u8) -> (String, bool) {
    match variant % 6 {
        0 => (
            "enabled = false\nprovider = \"gemini\"\nmodel = \"gemini-decision-2\"\ntimeout_ms = 2500\nmax_requests = 8\napi_key_env = \"MY_KEY_1\"\n".to_owned(),
            true,
        ),
        1 => ("unknown_key = true\n".to_owned(), false),
        2 => ("provider = \"openai\"\n".to_owned(), false),
        3 => ("timeout_ms = 50\n".to_owned(), false),
        4 => ("api_key_env = \"1BAD\"\n".to_owned(), false),
        _ => ("# ".to_owned() + &"a".repeat(20_000), false),
    }
}
