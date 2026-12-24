// SPDX-License-Identifier: MIT

use std::num::NonZeroU32;

use kylver_protocol::automation::Coverage;

use super::{
    AtSpiControl, AtSpiSnapshot, AtSpiWindow, BindingReason, GrantedWindow, PATH_ANNOTATED_CAPTURE,
    PATH_POINTER, PATH_SEMANTIC, PROVIDER_ATSPI, WindowBinding, classify_windows,
};

fn pid(value: u32) -> NonZeroU32 {
    NonZeroU32::new(value).expect("non-zero pid")
}

fn granted(target: &str, process: u32, bounds_logical: [f64; 4]) -> GrantedWindow {
    GrantedWindow {
        target: target.to_owned(),
        pid: pid(process),
        generation: 1,
        expected_generation: 1,
        app_id: Some("app".to_owned()),
        bounds_logical,
        window_geometry_offset: [0.0, 0.0],
    }
}

fn with_app(mut window: GrantedWindow, app_id: &str) -> GrantedWindow {
    window.app_id = Some(app_id.to_owned());
    window
}

fn with_offset(mut window: GrantedWindow, offset: [f64; 2]) -> GrantedWindow {
    window.window_geometry_offset = offset;
    window
}

fn control(path: &str, role: &str, actionable: bool, bounds: Option<[f64; 4]>) -> AtSpiControl {
    AtSpiControl {
        object_path: path.to_owned(),
        role: role.to_owned(),
        actionable,
        bounds_window_relative: bounds,
    }
}

fn btn(path: &str, bounds: [f64; 4]) -> AtSpiControl {
    control(path, "push button", true, Some(bounds))
}

fn atspi_window(
    id: (&str, &str),
    process: u32,
    bounds: Option<[f64; 4]>,
    controls: Vec<AtSpiControl>,
) -> AtSpiWindow {
    AtSpiWindow {
        bus_name: id.0.to_owned(),
        object_path: id.1.to_owned(),
        pid: pid(process),
        generation: 1,
        app_id: Some("app".to_owned()),
        bounds_window_relative: bounds,
        controls,
        ambiguous_subtree: false,
    }
}

fn with_atspi_app(mut window: AtSpiWindow, app_id: &str) -> AtSpiWindow {
    window.app_id = Some(app_id.to_owned());
    window
}

fn assert_unmarkable(item: &WindowBinding, coverage: Coverage, reason: BindingReason) {
    assert_eq!(
        (
            item.readiness.coverage,
            item.reason,
            item.readiness.bounds_usable,
            item.actionable_marks_allowed,
            item.readiness.paths.is_empty(),
            item.controls.is_empty(),
        ),
        (coverage, reason, false, false, true, true)
    );
}

fn assert_complete_at(item: &WindowBinding, object_path: &str) {
    assert_eq!(
        (
            item.readiness.coverage,
            item.reason,
            item.readiness.bounds_usable,
            item.actionable_marks_allowed,
            item.matched_object_path.as_deref(),
            item.remedy,
        ),
        (
            Coverage::Complete,
            BindingReason::Bound,
            true,
            true,
            Some(object_path),
            None,
        )
    );
}

#[test]
fn single_window_complete_binding_applies_geometry_offset() {
    let win = with_offset(
        with_app(
            granted("w1", 1200, [100.0, 50.0, 800.0, 600.0]),
            "org.example.Editor",
        ),
        [10.0, 20.0],
    );
    let tree = with_atspi_app(
        atspi_window(
            (":1.42", "/org/a11y/atspi/accessible/1"),
            1200,
            Some([10.0, 20.0, 800.0, 600.0]),
            vec![
                control(
                    "/org/a11y/atspi/accessible/1",
                    "frame",
                    false,
                    Some([10.0, 20.0, 800.0, 600.0]),
                ),
                btn("/org/a11y/atspi/accessible/2", [30.0, 50.0, 120.0, 32.0]),
                btn("/org/a11y/atspi/accessible/3", [950.0, 50.0, 100.0, 32.0]),
                btn("/org/a11y/atspi/accessible/4", [30.0, 50.0, 0.0, 32.0]),
            ],
        ),
        "org.example.editor",
    );

    let results = classify_windows(&[win], &AtSpiSnapshot::available(vec![tree]));
    let bound = &results[0];
    assert_complete_at(bound, "/org/a11y/atspi/accessible/1");
    assert_eq!(bound.readiness.provider, PROVIDER_ATSPI);
    assert_eq!(
        bound.readiness.paths,
        vec![PATH_SEMANTIC, PATH_ANNOTATED_CAPTURE, PATH_POINTER]
    );
    assert_eq!(
        bound
            .controls
            .iter()
            .map(|c| c.bounds_logical)
            .collect::<Vec<_>>(),
        vec![[120.0, 80.0, 120.0, 32.0]]
    );
}

#[test]
fn two_windows_from_one_process_disambiguate_by_geometry() {
    let left = with_app(
        granted("w1", 2200, [0.0, 0.0, 640.0, 720.0]),
        "org.mozilla.firefox",
    );
    let right = with_app(
        granted("w2", 2200, [640.0, 0.0, 800.0, 500.0]),
        "org.mozilla.firefox",
    );
    let snapshot = AtSpiSnapshot::available(vec![
        with_atspi_app(
            atspi_window(
                (":1.50", "/win/left"),
                2200,
                Some([0.0, 0.0, 640.0, 720.0]),
                vec![btn("/win/left/btn", [20.0, 20.0, 80.0, 30.0])],
            ),
            "org.mozilla.firefox",
        ),
        with_atspi_app(
            atspi_window(
                (":1.50", "/win/right"),
                2200,
                Some([0.0, 0.0, 800.0, 500.0]),
                vec![btn("/win/right/btn", [24.0, 20.0, 80.0, 30.0])],
            ),
            "org.mozilla.firefox",
        ),
    ]);

    let results = classify_windows(&[left, right], &snapshot);
    assert_complete_at(&results[0], "/win/left");
    assert_complete_at(&results[1], "/win/right");
}

#[test]
fn overlapping_windows_from_one_process_are_ambiguous_and_unmarkable() {
    let bounds = [100.0, 100.0, 800.0, 600.0];
    let win = with_app(granted("w1", 2200, bounds), "org.mozilla.firefox");
    let snapshot = AtSpiSnapshot::available(vec![
        with_atspi_app(
            atspi_window(
                (":1.50", "/win/a"),
                2200,
                Some(bounds),
                vec![btn("/win/a/btn", [120.0, 120.0, 80.0, 30.0])],
            ),
            "org.mozilla.firefox",
        ),
        with_atspi_app(
            atspi_window(
                (":1.50", "/win/b"),
                2200,
                Some(bounds),
                vec![btn("/win/b/btn", [120.0, 120.0, 80.0, 30.0])],
            ),
            "org.mozilla.firefox",
        ),
    ]);

    let results = classify_windows(&[win], &snapshot);
    assert_unmarkable(
        &results[0],
        Coverage::Ambiguous,
        BindingReason::MultipleCandidates,
    );
}

#[test]
fn reused_target_and_atspi_ids_fail_closed() {
    let bounds = [0.0, 0.0, 400.0, 300.0];
    let dup_a = granted("w-dup", 300, bounds);
    let dup_b = granted("w-dup", 301, [400.0, 0.0, 400.0, 300.0]);
    let reused_atspi = granted("w-reuse", 304, bounds);
    let snapshot = AtSpiSnapshot::available(vec![
        atspi_window(
            (":1.60", "/win/a"),
            300,
            Some(bounds),
            vec![btn("/win/a/btn", [10.0, 10.0, 50.0, 20.0])],
        ),
        atspi_window(
            (":1.62", "/win/same"),
            304,
            Some(bounds),
            vec![btn("/win/same/btn", [10.0, 10.0, 50.0, 20.0])],
        ),
        atspi_window(
            (":1.62", "/win/same"),
            304,
            Some(bounds),
            vec![btn("/win/same/btn", [10.0, 10.0, 50.0, 20.0])],
        ),
    ]);

    let results = classify_windows(&[dup_a, dup_b, reused_atspi], &snapshot);
    for item in &results {
        assert_unmarkable(item, Coverage::Ambiguous, BindingReason::ReusedIdentifier);
    }
}

#[test]
fn stale_generations_fail_closed() {
    let bounds = [0.0, 0.0, 400.0, 300.0];
    let mut stale_window = granted("w-stale", 302, bounds);
    stale_window.generation = 2;
    let stale_atspi_target = granted("w-old", 303, bounds);
    let mut old_atspi = atspi_window(
        (":1.61", "/win/old"),
        303,
        Some(bounds),
        vec![btn("/win/old/btn", [10.0, 10.0, 50.0, 20.0])],
    );
    old_atspi.generation = 99;

    let results = classify_windows(
        &[stale_window, stale_atspi_target],
        &AtSpiSnapshot::available(vec![old_atspi]),
    );
    for item in &results {
        assert_unmarkable(item, Coverage::Ambiguous, BindingReason::StaleGeneration);
    }
}

#[test]
fn shared_atspi_object_across_distinct_granted_windows_is_downgraded() {
    let bounds = [0.0, 0.0, 400.0, 300.0];
    let w1 = granted("w1", 500, bounds);
    let w2 = granted("w2", 500, bounds);
    let snapshot = AtSpiSnapshot::available(vec![atspi_window(
        (":1.70", "/win/only"),
        500,
        Some(bounds),
        vec![btn("/win/only/btn", [10.0, 10.0, 50.0, 20.0])],
    )]);

    let results = classify_windows(&[w1, w2], &snapshot);
    for item in &results {
        assert_unmarkable(item, Coverage::Ambiguous, BindingReason::ReusedIdentifier);
        assert!(item.matched_object_path.is_none());
    }
}

#[test]
fn duplicate_control_paths_inside_window_are_ambiguous() {
    let bounds = [0.0, 0.0, 400.0, 300.0];
    let win = granted("w1", 550, bounds);
    let snapshot = AtSpiSnapshot::available(vec![atspi_window(
        (":1.71", "/win/1"),
        550,
        Some(bounds),
        vec![
            btn("/win/1/dup", [10.0, 10.0, 40.0, 20.0]),
            btn("/win/1/dup", [60.0, 10.0, 40.0, 20.0]),
        ],
    )]);

    let results = classify_windows(&[win], &snapshot);
    assert_unmarkable(
        &results[0],
        Coverage::Ambiguous,
        BindingReason::ReusedIdentifier,
    );
}

#[test]
fn chromium_frame_only_emits_remedy_hint_without_marks() {
    let bounds = [0.0, 0.0, 1280.0, 720.0];
    let win = with_app(granted("w-chrome", 900, bounds), "Chromium");
    let tree = with_atspi_app(
        atspi_window(
            (":1.80", "/org/a11y/atspi/accessible/root"),
            900,
            Some(bounds),
            vec![control(
                "/org/a11y/atspi/accessible/frame",
                "frame",
                false,
                Some(bounds),
            )],
        ),
        "chromium",
    );

    let results = classify_windows(&[win], &AtSpiSnapshot::available(vec![tree]));
    let bound = &results[0];
    assert_eq!(
        (
            bound.readiness.coverage,
            bound.reason,
            bound.readiness.bounds_usable,
            bound.actionable_marks_allowed,
            bound.readiness.paths.as_slice(),
        ),
        (
            Coverage::FrameOnly,
            BindingReason::FrameOnly,
            true,
            false,
            &[PATH_POINTER.to_owned()][..],
        )
    );
    assert!(
        bound
            .remedy
            .expect("remedy")
            .contains("--force-renderer-accessibility=complete")
    );
}

#[test]
fn ambiguous_browser_subtree_is_excluded_from_actionable_marks() {
    let bounds = [0.0, 0.0, 1280.0, 720.0];
    let win = with_app(granted("w-browser", 910, bounds), "Chromium");
    let mut browser = with_atspi_app(
        atspi_window(
            (":1.81", "/org/a11y/atspi/accessible/frame"),
            910,
            Some(bounds),
            vec![btn(
                "/org/a11y/atspi/accessible/btn",
                [10.0, 10.0, 80.0, 28.0],
            )],
        ),
        "Chromium",
    );
    browser.ambiguous_subtree = true;

    let results = classify_windows(&[win], &AtSpiSnapshot::available(vec![browser]));
    assert_unmarkable(
        &results[0],
        Coverage::Ambiguous,
        BindingReason::AmbiguousSubtree,
    );
}

#[test]
fn unreachable_when_bus_down_or_app_absent() {
    let win = with_app(
        granted("w1", 1000, [0.0, 0.0, 500.0, 400.0]),
        "org.example.App",
    );
    let bus_down = classify_windows(std::slice::from_ref(&win), &AtSpiSnapshot::unavailable());
    assert_unmarkable(
        &bus_down[0],
        Coverage::Unreachable,
        BindingReason::AtSpiUnavailable,
    );

    let registry_down = classify_windows(
        std::slice::from_ref(&win),
        &AtSpiSnapshot {
            bus_reachable: true,
            registry_reachable: false,
            windows: Vec::new(),
        },
    );
    assert_unmarkable(
        &registry_down[0],
        Coverage::Unreachable,
        BindingReason::AtSpiUnavailable,
    );

    let absent = classify_windows(&[win], &AtSpiSnapshot::available(Vec::new()));
    assert_unmarkable(&absent[0], Coverage::Unreachable, BindingReason::AppAbsent);
}

#[test]
fn invalid_or_unverified_geometry_is_rejected() {
    let bounds = [0.0, 0.0, 400.0, 300.0];
    let zero_area = granted("w-zero", 700, [0.0, 0.0, 0.0, 400.0]);
    let missing_bounds = granted("w-none", 701, bounds);
    let mismatched = granted("w-mismatch", 702, bounds);
    let snapshot = AtSpiSnapshot::available(vec![
        atspi_window((":1.90", "/win/none"), 701, None, Vec::new()),
        atspi_window(
            (":1.91", "/win/mismatch"),
            702,
            Some([200.0, 200.0, 400.0, 300.0]),
            Vec::new(),
        ),
    ]);

    let results = classify_windows(&[zero_area, missing_bounds, mismatched], &snapshot);
    for item in &results {
        assert_unmarkable(item, Coverage::Ambiguous, BindingReason::InvalidGeometry);
    }
}

#[test]
fn unsafe_app_id_and_sensitive_fields_are_never_emitted() {
    let bounds = [0.0, 0.0, 500.0, 400.0];
    let win = with_app(granted("w-safe", 800, bounds), "SECRET_ENV=canary-title");
    let tree = with_atspi_app(
        atspi_window(
            (":1.95", "/win/safe"),
            800,
            Some(bounds),
            vec![btn("/win/safe/btn", [10.0, 10.0, 50.0, 20.0])],
        ),
        "SECRET_ENV=canary-title",
    );

    let results = classify_windows(&[win], &AtSpiSnapshot::available(vec![tree]));
    let json = serde_json::to_string(&results[0].readiness).expect("serialize");
    assert!(results[0].readiness.app_id.is_none());
    for forbidden in ["canary", "SECRET_ENV", "title", "argv", "env"] {
        assert!(!json.contains(forbidden), "leaked {forbidden}");
    }
}
