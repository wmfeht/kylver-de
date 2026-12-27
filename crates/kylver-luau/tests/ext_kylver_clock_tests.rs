// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use kylver_luau::{
    ActionRef, ExtensionCapability, ExtensionKind, ExtensionManager, HostBridge, HostError,
    HostResult, MonitorCtx, PanelCtx, ServiceDomain, UiCommand, ViewNode,
};
use serde_json::{Value, json};

#[derive(Clone, Debug)]
struct MockClockSnapshot {
    time_short: String,
    time_seconds: String,
    date_short: String,
    date_iso: String,
    unix_seconds: i64,
}

impl MockClockSnapshot {
    fn from_parts(date: (&str, &str), time: (&str, &str), unix_seconds: i64) -> Self {
        let (date_iso, date_short) = date;
        let (time_short, time_seconds) = time;
        Self {
            time_short: time_short.to_owned(),
            time_seconds: time_seconds.to_owned(),
            date_short: date_short.to_owned(),
            date_iso: date_iso.to_owned(),
            unix_seconds,
        }
    }
}

struct ClockMockState {
    clock: MockClockSnapshot,
    tz_offsets: HashMap<String, i32>,
    tz_queries: Vec<(String, Value)>,
    config_patches: Vec<Value>,
    ui_commands: Vec<UiCommand>,
    toggle_panel_visible: Option<bool>,
}

impl Default for ClockMockState {
    fn default() -> Self {
        Self {
            clock: MockClockSnapshot::from_parts(
                ("2025-12-10", "Wed Dec 10"),
                ("09:42", "09:42:15"),
                1_765_359_735,
            ),
            tz_offsets: HashMap::new(),
            tz_queries: Vec::new(),
            config_patches: Vec::new(),
            ui_commands: Vec::new(),
            toggle_panel_visible: None,
        }
    }
}

#[derive(Default)]
struct ClockMockBridge {
    state: Mutex<ClockMockState>,
}

impl ClockMockBridge {
    fn with_clock(clock: MockClockSnapshot) -> Self {
        Self {
            state: Mutex::new(ClockMockState {
                clock,
                ..ClockMockState::default()
            }),
        }
    }

    fn with_state<R>(&self, f: impl FnOnce(&mut ClockMockState) -> R) -> R {
        match self.state.lock() {
            Ok(mut guard) => f(&mut guard),
            Err(poisoned) => f(&mut poisoned.into_inner()),
        }
    }
}

impl HostBridge for ClockMockBridge {
    fn ui_command(&self, _ext_id: &str, command: UiCommand) -> HostResult<Value> {
        self.with_state(|s| {
            let visible = if matches!(command, UiCommand::TogglePanel { .. }) {
                s.toggle_panel_visible
            } else {
                None
            };
            s.ui_commands.push(command);
            if let Some(v) = visible {
                Ok(json!({ "ok": true, "visible": v }))
            } else {
                Ok(json!({ "ok": true }))
            }
        })
    }

    fn config_update_self(&self, _ext_id: &str, patch: Value) -> HostResult<Value> {
        self.with_state(|s| {
            s.config_patches.push(patch.clone());
            Ok(patch)
        })
    }

    fn tz_query(&self, _ext_id: &str, action: &str, params: Value) -> HostResult<Value> {
        self.with_state(|s| {
            s.tz_queries.push((action.to_owned(), params.clone()));
            match action {
                "offset" | "offset_secs" => {
                    let zone = params
                        .as_object()
                        .and_then(|obj| {
                            obj.get("zone")
                                .or_else(|| obj.get("iana"))
                                .or_else(|| obj.get("tz"))
                        })
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            HostError::InvalidArgument("tz.offset requires `zone`".to_owned())
                        })?;
                    let offset = s.tz_offsets.get(zone).copied().ok_or_else(|| {
                        HostError::InvalidArgument(format!("unknown timezone `{zone}`"))
                    })?;
                    // Mirrors `crates/kylver-shell-core/src/luau_host.rs::tz_query`:
                    // `"offset"` returns a bare JSON integer (`utc_offset_secs`).
                    Ok(json!(offset))
                }
                other => Err(HostError::Unsupported(format!("tz_query({other})"))),
            }
        })
    }

    fn service_call(
        &self,
        _ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        _params: Value,
    ) -> HostResult<Value> {
        if domain != ServiceDomain::Clock {
            return Ok(json!({ "ok": true }));
        }
        self.with_state(|s| match method {
            "now" | "snapshot" | "status" | "read" => Ok(json!({
                "time_short": s.clock.time_short,
                "time_seconds": s.clock.time_seconds,
                "date_short": s.clock.date_short,
                "date_iso": s.clock.date_iso,
                "unix_seconds": s.clock.unix_seconds,
            })),
            "format" => Ok(Value::String(format!(
                "{} {}",
                s.clock.date_short, s.clock.time_short
            ))),
            other => Err(HostError::Unsupported(format!("service.clock.{other}"))),
        })
    }
}

fn bundled_extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")
}

fn load_clock_manager(bridge: Arc<ClockMockBridge>) -> ExtensionManager {
    let mut mgr = ExtensionManager::with_dirs(
        bridge as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    let errs = mgr.discover_and_load();
    assert!(
        errs.is_empty(),
        "bundled extensions must load cleanly: {errs:?}"
    );
    mgr
}

fn default_monitor_ctx() -> MonitorCtx {
    MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        width: 2560,
        height: 1440,
        scale: 1.0,
        bar_position: "top".to_owned(),
        bar_thickness: 32.0,
        available_bar_span: None,
        font_scale: 1.0,
        vertical: false,
        panel_open: false,
        fullscreen: false,
        reduce_motion: false,
    }
}

fn default_panel_ctx() -> PanelCtx {
    PanelCtx {
        monitor_name: "DP-1".to_owned(),
        panel_id: Some("kylver.clock".to_owned()),
        width: 360.0,
        max_height: 540.0,
        font_scale: 1.0,
        reduce_motion: false,
    }
}

fn render_panel_ok(mgr: &mut ExtensionManager) -> ViewNode {
    match mgr.render_panel("kylver.clock", &default_panel_ctx()) {
        Some(node) => node,
        None => panic!("kylver.clock render_panel returned None"),
    }
}

fn render_bar_ok(mgr: &mut ExtensionManager, ctx: &MonitorCtx) -> ViewNode {
    match mgr.render_bar("kylver.clock", ctx) {
        Some(node) => node,
        None => panic!("kylver.clock render_bar returned None"),
    }
}

fn dispatch_ok(mgr: &mut ExtensionManager, action: &str, payload: Value) {
    if let Err(err) = mgr.dispatch_action("kylver.clock", action, payload) {
        panic!("dispatch_action({action}) failed: {err:?}");
    }
}

fn ipc_ok(mgr: &mut ExtensionManager, action: &str, args: Vec<Value>) -> Value {
    match mgr.on_ipc("kylver.clock", action, args) {
        Ok(val) => val,
        Err(err) => panic!("on_ipc({action}) failed: {err:?}"),
    }
}

fn config_changed_ok(mgr: &mut ExtensionManager, new_config: Value) {
    if let Err(err) = mgr.on_config_changed("kylver.clock", new_config) {
        panic!("on_config_changed failed: {err:?}");
    }
}

fn node_key(node: &ViewNode) -> Option<&str> {
    match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Button { props, .. }
        | ViewNode::Progress { props, .. }
        | ViewNode::PanelHero { props, .. }
        | ViewNode::SectionHeader { props, .. }
        | ViewNode::Separator { props, .. } => props.events.key.as_deref(),
        _ => None,
    }
}

fn find_node_by_key<'a>(node: &'a ViewNode, target_key: &str) -> Option<&'a ViewNode> {
    if node_key(node) == Some(target_key) {
        return Some(node);
    }
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                if let Some(found) = find_node_by_key(child, target_key) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn collect_texts(node: &ViewNode, out: &mut Vec<String>) {
    match node {
        ViewNode::Text { text, .. } => out.push(text.clone()),
        ViewNode::Button { label, .. } => out.push(label.clone()),
        ViewNode::PanelHero {
            title, subtitle, ..
        } => {
            out.push(title.clone());
            if let Some(sub) = subtitle {
                out.push(sub.clone());
            }
        }
        ViewNode::SectionHeader { title, .. } => out.push(title.clone()),
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                collect_texts(child, out);
            }
        }
        _ => {}
    }
}

fn first_text(node: &ViewNode) -> Option<String> {
    let mut texts = Vec::new();
    collect_texts(node, &mut texts);
    texts.into_iter().next()
}

fn action_handler(action: Option<&ActionRef>) -> Option<&str> {
    action.map(|a| a.handler.as_str())
}

#[test]
fn manifest_declares_panel_capabilities_and_calendar_schema() {
    let bridge = Arc::new(ClockMockBridge::default());
    let mgr = load_clock_manager(bridge);

    let Some(manifest) = mgr.extension_manifest("kylver.clock") else {
        panic!("kylver.clock manifest must be loaded");
    };

    assert!(manifest.has_kind(ExtensionKind::Bar));
    assert!(manifest.has_kind(ExtensionKind::Panel));
    for cap in [
        ExtensionCapability::Clock,
        ExtensionCapability::Config,
        ExtensionCapability::Timer,
        ExtensionCapability::Tz,
        ExtensionCapability::Ui,
        ExtensionCapability::Ipc,
    ] {
        assert!(
            manifest.has_capability(cap),
            "kylver.clock manifest missing capability {cap}"
        );
    }

    let keys: Vec<&str> = manifest
        .settings_schema
        .iter()
        .map(|s| s.key.as_str())
        .collect();
    for required in [
        "show_date",
        "show_seconds",
        "format",
        "week_start_day",
        "show_iso_weeks",
        "show_year_progress",
        "world_clocks",
    ] {
        assert!(
            keys.contains(&required),
            "settings_schema missing key `{required}`; got {keys:?}"
        );
    }
}

#[test]
fn leap_year_feb_29_and_non_leap_feb_28_calendar_layout() {
    // 2024-02-29 is Thursday, ISO W09, Day 60 of 366.
    let bridge = Arc::new(ClockMockBridge::with_clock(MockClockSnapshot::from_parts(
        ("2024-02-29", "Thu Feb 29"),
        ("14:20", "14:20:05"),
        1_709_216_405,
    )));
    let mut mgr = load_clock_manager(bridge);

    let panel = render_panel_ok(&mut mgr);
    assert_leap_day_hero(&panel);

    // Year progress bar must be rendered by default.
    assert!(find_node_by_key(&panel, "clock-year-progress").is_some());
    assert_leap_month_grid(&panel);

    // Advance 12 months to non-leap February 2025: Feb 28 exists, Feb 29 must NOT exist.
    dispatch_ok(&mut mgr, "next_year", Value::Null);
    let panel_2025 = render_panel_ok(&mut mgr);
    let Some(title_node) = find_node_by_key(&panel_2025, "clock-month-title-text") else {
        panic!("expected clock-month-title-text");
    };
    assert_eq!(first_text(title_node).as_deref(), Some("February 2025"));
    assert_non_leap_month_end(&panel_2025);
}

fn assert_leap_day_hero(panel: &ViewNode) {
    let Some(ViewNode::Col {
        props: hero_props, ..
    }) = find_node_by_key(panel, "clock-panel-hero")
    else {
        panic!("expected Col with key clock-panel-hero");
    };
    let text_of = |k| find_node_by_key(panel, k).and_then(first_text);
    assert_eq!(
        [
            text_of("clock-panel-hero-title"),
            text_of("clock-panel-hero-subtitle"),
            text_of("clock-year-progress-pct"),
        ],
        [
            Some("Thursday, 29 February 2024".to_owned()),
            Some("Week 9 · Day 60 of 366".to_owned()),
            Some("16%".to_owned()),
        ]
    );
    assert_eq!(
        action_handler(hero_props.events.on_press.as_ref()),
        Some("jump_today")
    );
}

fn assert_leap_month_grid(panel: &ViewNode) {
    let Some(ViewNode::Grid {
        columns,
        children: grid_cells,
        ..
    }) = find_node_by_key(panel, "clock-calendar-grid")
    else {
        panic!("expected clock-calendar-grid");
    };
    assert_eq!((*columns, grid_cells.len()), (7, 42));
    assert!(
        find_node_by_key(panel, "clock-week-header").is_some()
            && find_node_by_key(panel, "clock-week-divider").is_some()
    );

    let Some(ViewNode::Box {
        props: feb29_props,
        children: feb29_children,
    }) = find_node_by_key(panel, "clock-day-2024-02-29")
    else {
        panic!("leap day 2024-02-29 must exist in Feb 2024 calendar");
    };
    assert_eq!(
        (
            feb29_props.style.bg.as_deref(),
            feb29_props.style.border_color.as_deref()
        ),
        (Some("accent"), None)
    );
    if let ViewNode::Text { props, .. } = &feb29_children[0] {
        assert_eq!(props.style.color.as_deref(), Some("text.inverse"));
    } else {
        panic!("expected Text child for today cell");
    }
    assert_eq!(first_text(&feb29_children[0]).as_deref(), Some("29"));

    let Some(ViewNode::Box {
        children: jan29_children,
        ..
    }) = find_node_by_key(panel, "clock-day-2024-01-29")
    else {
        panic!("leading overflow day 2024-01-29 must exist in Monday-start Feb 2024");
    };
    if let ViewNode::Text { props, .. } = &jan29_children[0] {
        assert_eq!(
            (props.style.color.as_deref(), props.style.opacity),
            (Some("text.muted"), None)
        );
    } else {
        panic!("expected Text child for day cell");
    }
}

fn assert_non_leap_month_end(panel: &ViewNode) {
    assert!(find_node_by_key(panel, "clock-day-2025-02-28").is_some());
    assert!(find_node_by_key(panel, "clock-day-2025-02-29").is_none());
    assert!(find_node_by_key(panel, "clock-day-2025-03-01").is_some());
}

fn iso_week_labels(panel: &ViewNode) -> Vec<String> {
    (0..6)
        .filter_map(|row| {
            let key = format!("clock-iso-w-{row}");
            find_node_by_key(panel, &key).and_then(first_text)
        })
        .collect()
}

#[test]
fn iso_week_1_52_53_edge_cases_are_exact() {
    let cases = [
        (
            "2020-12-31",
            "Thu Dec 31",
            1_609_416_000_i64,
            "Week 53 · Day 366 of 366",
            "53",
        ),
        (
            "2021-01-01",
            "Fri Jan 1",
            1_609_502_400_i64,
            "Week 53 · Day 1 of 365",
            "53",
        ),
        (
            "2025-12-29",
            "Mon Dec 29",
            1_766_966_400_i64,
            "Week 1 · Day 363 of 365",
            "01",
        ),
        (
            "2026-01-01",
            "Thu Jan 1",
            1_767_225_600_i64,
            "Week 1 · Day 1 of 365",
            "01",
        ),
    ];

    for (date_iso, date_short, unix_secs, expected_subtitle, expected_iso_row_week) in cases {
        let bridge = Arc::new(ClockMockBridge::with_clock(MockClockSnapshot::from_parts(
            (date_iso, date_short),
            ("12:00", "12:00:00"),
            unix_secs,
        )));
        let mut mgr = load_clock_manager(bridge);
        let panel = render_panel_ok(&mut mgr);

        let subtitle = find_node_by_key(&panel, "clock-panel-hero-subtitle").and_then(first_text);
        assert_eq!(
            subtitle.as_deref(),
            Some(expected_subtitle),
            "hero ISO week subtitle mismatch for {date_iso}"
        );

        let week_texts = iso_week_labels(&panel);
        assert_eq!(
            week_texts.len(),
            6,
            "expected 6 ISO week cells for {date_iso}"
        );
        assert!(
            week_texts.iter().any(|w| w == expected_iso_row_week),
            "expected ISO week {expected_iso_row_week} in grid weeks {week_texts:?} for {date_iso}"
        );

        assert_iso_week_rollover(date_iso, &week_texts);
    }
}

fn assert_iso_week_rollover(date_iso: &str, week_texts: &[String]) {
    if date_iso == "2025-12-29" {
        assert!(
            week_texts.contains(&"52".to_owned()) && week_texts.contains(&"01".to_owned()),
            "Dec 2025 should span W52 and W01, got {week_texts:?}"
        );
    }
    if date_iso == "2021-01-01" {
        assert_eq!(week_texts[0], "53");
        assert_eq!(week_texts[1], "01");
    }
}

#[test]
fn monday_vs_sunday_week_start_alignment_and_toggle_persists_config() {
    // 2024-02-01 is Thursday:
    // - Monday-start: leading = 3 -> grid starts Mon 2024-01-29
    // - Sunday-start: leading = 4 -> grid starts Sun 2024-01-28
    let bridge = Arc::new(ClockMockBridge::with_clock(MockClockSnapshot::from_parts(
        ("2024-02-15", "Thu Feb 15"),
        ("10:00", "10:00:00"),
        1_707_991_200,
    )));
    let mut mgr = load_clock_manager(Arc::clone(&bridge));

    let panel_mon = render_panel_ok(&mut mgr);
    let Some(week_hdr) = find_node_by_key(&panel_mon, "clock-week-header") else {
        panic!("expected clock-week-header");
    };
    if let ViewNode::Box { props, .. } = week_hdr {
        assert_eq!(
            action_handler(props.events.on_press.as_ref()),
            Some("toggle_week_start")
        );
    } else {
        panic!("expected Box for clock-week-header");
    }

    let mon_headers: Vec<String> = (1..=7)
        .filter_map(|i| {
            find_node_by_key(&panel_mon, &format!("clock-dow-{i}")).and_then(first_text)
        })
        .collect();
    assert_eq!(mon_headers, vec!["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"]);
    assert!(find_node_by_key(&panel_mon, "clock-day-2024-01-29").is_some());
    assert!(find_node_by_key(&panel_mon, "clock-day-2024-01-28").is_none());

    // Click W header -> toggle to Sunday start & persist via shell.config.update_self.
    dispatch_ok(&mut mgr, "toggle_week_start", Value::Null);

    let patches = bridge.with_state(|s| s.config_patches.clone());
    assert_eq!(patches, vec![json!({ "week_start_day": "sunday" })]);

    let panel_sun = render_panel_ok(&mut mgr);
    let sun_headers: Vec<String> = (1..=7)
        .filter_map(|i| {
            find_node_by_key(&panel_sun, &format!("clock-dow-{i}")).and_then(first_text)
        })
        .collect();
    assert_eq!(sun_headers, vec!["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"]);
    assert!(find_node_by_key(&panel_sun, "clock-day-2024-01-28").is_some());

    // Also verify show_iso_weeks = false and show_year_progress = false hide those sections.
    config_changed_ok(
        &mut mgr,
        json!({
            "week_start_day": "sunday",
            "show_iso_weeks": false,
            "show_year_progress": false,
        }),
    );
    let panel_minimal = render_panel_ok(&mut mgr);
    for hidden in [
        "clock-year-progress",
        "clock-year-progress-pct",
        "clock-week-header",
        "clock-week-divider",
        "clock-iso-w-0",
    ] {
        assert!(
            find_node_by_key(&panel_minimal, hidden).is_none(),
            "expected {hidden} to be hidden"
        );
    }
    let Some(ViewNode::Grid {
        columns: minimal_columns,
        children: minimal_cells,
        ..
    }) = find_node_by_key(&panel_minimal, "clock-calendar-grid")
    else {
        panic!("expected clock-calendar-grid");
    };
    assert_eq!((*minimal_columns, minimal_cells.len()), (7, 42));
}

#[test]
fn month_rollover_across_year_boundaries_keyboard_wheel_and_jump_today() {
    let bridge = Arc::new(ClockMockBridge::with_clock(MockClockSnapshot::from_parts(
        ("2025-12-15", "Mon Dec 15"),
        ("08:30", "08:30:00"),
        1_765_787_400,
    )));
    let mut mgr = load_clock_manager(Arc::clone(&bridge));

    let month_title = |m: &mut ExtensionManager| -> String {
        let p = render_panel_ok(m);
        find_node_by_key(&p, "clock-month-title-text")
            .and_then(first_text)
            .unwrap_or_default()
    };

    assert_eq!(month_title(&mut mgr), "December 2025");

    // Dec 2025 -> Jan 2026 via next_month
    dispatch_ok(&mut mgr, "next_month", Value::Null);
    assert_eq!(month_title(&mut mgr), "January 2026");

    // Jan 2026 -> Dec 2025 via prev_month
    dispatch_ok(&mut mgr, "prev_month", Value::Null);
    assert_eq!(month_title(&mut mgr), "December 2025");

    // Keyboard navigation: l / ] / Right advance; h / [ / Left retreat; t jumps to today.
    dispatch_ok(&mut mgr, "panel_key", json!({ "key": "l" }));
    assert_eq!(month_title(&mut mgr), "January 2026");
    dispatch_ok(&mut mgr, "panel_key", json!({ "key": "]" }));
    assert_eq!(month_title(&mut mgr), "February 2026");
    dispatch_ok(&mut mgr, "panel_key", json!({ "key": "Right" }));
    assert_eq!(month_title(&mut mgr), "March 2026");

    dispatch_ok(&mut mgr, "panel_key", json!({ "key": "h" }));
    assert_eq!(month_title(&mut mgr), "February 2026");
    dispatch_ok(&mut mgr, "panel_key", json!({ "key": "[" }));
    assert_eq!(month_title(&mut mgr), "January 2026");
    dispatch_ok(&mut mgr, "panel_key", json!({ "key": "Left" }));
    assert_eq!(month_title(&mut mgr), "December 2025");
    dispatch_ok(&mut mgr, "panel_key", json!({ "key": "Left" }));
    assert_eq!(month_title(&mut mgr), "November 2025");

    // Jump back to today with `t`.
    dispatch_ok(&mut mgr, "panel_key", json!({ "key": "t" }));
    assert_eq!(month_title(&mut mgr), "December 2025");

    // Wheel navigation.
    dispatch_ok(&mut mgr, "panel_wheel", json!({ "delta_y": 1 }));
    assert_eq!(month_title(&mut mgr), "January 2026");
    dispatch_ok(&mut mgr, "panel_wheel", json!({ "delta_y": -1 }));
    assert_eq!(month_title(&mut mgr), "December 2025");

    // Escape closes panel via shell.ui.close_panel.
    dispatch_ok(&mut mgr, "panel_key", json!({ "key": "Escape" }));
    let closed = bridge.with_state(|s| {
        s.ui_commands.iter().any(|cmd| {
            matches!(
                cmd,
                UiCommand::ClosePanel { panel_id } if panel_id.as_deref() == Some("kylver.clock")
            )
        })
    });
    assert!(closed, "Escape key must invoke shell.ui.close_panel");

    // IPC navigation actions: next_month, prev_month, jump_today.
    let res_next = ipc_ok(&mut mgr, "next_month", vec![]);
    assert_eq!(res_next["view_year"], json!(2026));
    assert_eq!(res_next["view_month"], json!(1));
    let res_today = ipc_ok(&mut mgr, "jump_today", vec![]);
    assert_eq!(res_today["view_year"], json!(2025));
    assert_eq!(res_today["view_month"], json!(12));
    let res_prev = ipc_ok(&mut mgr, "prev_month", vec![]);
    assert_eq!(res_prev["view_year"], json!(2025));
    assert_eq!(res_prev["view_month"], json!(11));
}

#[test]
fn world_clocks_query_shell_tz_offset_and_skip_invalid_zones() {
    // 2026-06-15 20:30:00 UTC (days_from_civil(2026, 6, 15) = 20619 -> 20619*86400 + 20*3600 + 30*60 = 1_781_555_400)
    let bridge = Arc::new(ClockMockBridge::with_clock(MockClockSnapshot::from_parts(
        ("2026-06-15", "Mon Jun 15"),
        ("20:30", "20:30:00"),
        1_781_555_400,
    )));
    bridge.with_state(|s| {
        s.tz_offsets.insert("UTC".to_owned(), 0);
        s.tz_offsets.insert("Asia/Tokyo".to_owned(), 9 * 3600);
        s.tz_offsets
            .insert("America/New_York".to_owned(), -4 * 3600);
        s.tz_offsets
            .insert("Asia/Kolkata".to_owned(), 5 * 3600 + 30 * 60);
    });
    let mut mgr = load_clock_manager(Arc::clone(&bridge));

    // With default empty world_clocks, section must NOT render and zero tz queries are issued.
    let panel_empty = render_panel_ok(&mut mgr);
    assert!(find_node_by_key(&panel_empty, "clock-world-clocks").is_none());
    assert!(bridge.with_state(|s| s.tz_queries.is_empty()));

    // Configure world clocks including one invalid zone that fails lookup.
    config_changed_ok(
        &mut mgr,
        json!({
            "world_clocks": ["UTC", "Asia/Tokyo", "Invalid/Zone", "America/New_York", "Asia/Kolkata"]
        }),
    );

    let panel_wc = render_panel_ok(&mut mgr);
    assert!(find_node_by_key(&panel_wc, "clock-world-clocks").is_some());

    // Verify tz_query received action="offset" with exact luau_host.rs keys `zone` & `unix_secs`.
    let queries = bridge.with_state(|s| s.tz_queries.clone());
    assert_eq!(queries.len(), 5);
    for (action, params) in &queries {
        assert_eq!(action, "offset");
        assert!(params.get("zone").and_then(Value::as_str).is_some());
        assert_eq!(params.get("unix_secs"), Some(&json!(1_781_555_400_i64)));
    }

    // 4 valid zones rendered (Invalid/Zone skipped cleanly).
    for (row, label, time, badge) in [
        (1, "UTC", "20:30", "+0h"),
        (2, "Tokyo", "05:30", "+9h · Tomorrow"),
        (3, "New York", "16:30", "-4h"),
        (4, "Kolkata", "02:00", "+5h30 · Tomorrow"),
    ] {
        let key = format!("clock-world-label-{row}");
        assert_eq!(
            find_node_by_key(&panel_wc, &key)
                .and_then(first_text)
                .as_deref(),
            Some(label)
        );
        assert_world_time(&panel_wc, row, time, badge);
    }
    assert!(find_node_by_key(&panel_wc, "clock-world-row-5").is_none());
}

fn assert_world_time(panel: &ViewNode, row: usize, time: &str, badge: &str) {
    for (field, expected) in [("time", time), ("badge", badge)] {
        let key = format!("clock-world-{field}-{row}");
        assert_eq!(
            find_node_by_key(panel, &key)
                .and_then(first_text)
                .as_deref(),
            Some(expected),
            "{key}"
        );
    }
}

#[test]
fn world_clock_shows_yesterday_for_negative_offset_across_midnight() {
    // Now test Yesterday day-delta at 2026-06-15 02:15:00 UTC with America/New_York (-5h = -18000s).
    let bridge_yest = Arc::new(ClockMockBridge::with_clock(MockClockSnapshot::from_parts(
        ("2026-06-15", "Mon Jun 15"),
        ("02:15", "02:15:00"),
        1_781_489_700,
    )));
    bridge_yest.with_state(|s| {
        s.tz_offsets
            .insert("America/New_York".to_owned(), -5 * 3600);
    });
    let mut mgr_yest = load_clock_manager(Arc::clone(&bridge_yest));
    config_changed_ok(
        &mut mgr_yest,
        json!({ "world_clocks": ["America/New_York"] }),
    );
    let panel_yest = render_panel_ok(&mut mgr_yest);
    assert_world_time(&panel_yest, 1, "21:15", "-5h · Yesterday");
}

#[test]
fn world_clock_day_badges_use_the_local_calendar_date() {
    // Non-UTC local timezone case: local date is 2026-06-15 (22:30 PDT, UTC-7) while the
    // UTC timestamp 1_781_587_800 is already 2026-06-16 05:30:00 UTC. Day-delta badges must
    // anchor to the local calendar date (`2026-06-15`), so UTC is Tomorrow and PDT is same-day.
    let bridge_local = Arc::new(ClockMockBridge::with_clock(MockClockSnapshot::from_parts(
        ("2026-06-15", "Mon Jun 15"),
        ("22:30", "22:30:00"),
        1_781_587_800,
    )));
    bridge_local.with_state(|s| {
        s.tz_offsets.insert("UTC".to_owned(), 0);
        s.tz_offsets
            .insert("America/Los_Angeles".to_owned(), -7 * 3600);
        s.tz_offsets.insert("Asia/Tokyo".to_owned(), 9 * 3600);
    });
    let mut mgr_local = load_clock_manager(Arc::clone(&bridge_local));
    config_changed_ok(
        &mut mgr_local,
        json!({ "world_clocks": ["UTC", "America/Los_Angeles", "Asia/Tokyo"] }),
    );
    let panel_local = render_panel_ok(&mut mgr_local);
    assert_world_time(&panel_local, 1, "05:30", "+0h · Tomorrow");
    assert_world_time(&panel_local, 2, "22:30", "-7h");
    assert_world_time(&panel_local, 3, "14:30", "+9h · Tomorrow");
}

#[test]
fn bar_spans_full_thickness_and_highlights_when_open() {
    let bridge = Arc::new(ClockMockBridge::default());
    let mut mgr = load_clock_manager(bridge);

    let bar = render_bar_ok(&mut mgr, &default_monitor_ctx());
    let ViewNode::Box { props, .. } = &bar else {
        panic!("expected Box root for bar");
    };
    assert_eq!(
        (
            props.style.height,
            props.style.radius,
            props.style.bg.as_deref(),
            props.style.hover_bg.as_deref(),
        ),
        (Some(32.0), Some(0.0), None, Some("hover"))
    );

    let mut open_ctx = default_monitor_ctx();
    open_ctx.panel_open = true;
    let bar_open = render_bar_ok(&mut mgr, &open_ctx);
    let ViewNode::Box { props, .. } = &bar_open else {
        panic!("expected Box root for open bar");
    };
    assert_eq!(
        (
            props.style.height,
            props.style.bg.as_deref(),
            props.style.hover_bg.as_deref(),
        ),
        (Some(32.0), Some("accent.bg"), Some("accent.bg"))
    );

    let mut vert_ctx = default_monitor_ctx();
    vert_ctx.vertical = true;
    vert_ctx.bar_position = "left".to_owned();
    let bar_vert = render_bar_ok(&mut mgr, &vert_ctx);
    let ViewNode::Box { props, .. } = &bar_vert else {
        panic!("expected Box root for vertical bar");
    };
    assert_eq!((props.style.width, props.style.height), (Some(32.0), None));
}

#[test]
fn toggle_panel_syncs_visible_from_host_and_resets_view_to_today() {
    let bridge = Arc::new(ClockMockBridge::default());
    bridge.with_state(|s| {
        s.toggle_panel_visible = Some(true);
    });
    let mut mgr = load_clock_manager(Arc::clone(&bridge));

    let bar = render_bar_ok(&mut mgr, &default_monitor_ctx());
    if let ViewNode::Box { props, .. } = &bar {
        let payload = props
            .events
            .on_press
            .as_ref()
            .and_then(|a| a.payload.as_ref());
        assert_eq!(
            (
                action_handler(props.events.on_press.as_ref()),
                payload,
                action_handler(props.events.on_secondary_press.as_ref()),
                action_handler(props.events.on_middle_press.as_ref()),
            ),
            (
                Some("toggle_panel"),
                Some(&json!({ "monitor": "DP-1" })),
                Some("cycle_mode"),
                Some("toggle_seconds"),
            )
        );
    } else {
        panic!("expected Box root for bar");
    }

    // Open panel via toggle_panel -> host returns visible=true.
    dispatch_ok(&mut mgr, "toggle_panel", json!({ "monitor": "DP-1" }));
    assert_eq!(
        ipc_ok(&mut mgr, "status", vec![])["panel_open"],
        json!(true)
    );

    // User navigates two months ahead to February 2026.
    dispatch_ok(&mut mgr, "next_month", Value::Null);
    dispatch_ok(&mut mgr, "next_month", Value::Null);
    let status_away = ipc_ok(&mut mgr, "status", vec![]);
    assert_eq!(status_away["view_year"], json!(2026));
    assert_eq!(status_away["view_month"], json!(2));

    // Simulate external Escape/backdrop dismiss: Lua still thinks panel_open == true,
    // so next bar click returns host `visible: true` (reopening). Lua must sync to true
    // AND reset view_year/view_month back to today (December 2025)!
    bridge.with_state(|s| {
        s.toggle_panel_visible = Some(true);
    });
    dispatch_ok(&mut mgr, "toggle_panel", json!({ "monitor": "DP-1" }));
    let status_reopened = ipc_ok(&mut mgr, "status", vec![]);
    assert_eq!(status_reopened["panel_open"], json!(true));
    assert_eq!(status_reopened["view_year"], json!(2025));
    assert_eq!(status_reopened["view_month"], json!(12));

    // Clicking again closes the panel (`visible: false`).
    bridge.with_state(|s| {
        s.toggle_panel_visible = Some(false);
    });
    dispatch_ok(&mut mgr, "toggle_panel", json!({ "monitor": "DP-1" }));
    assert_eq!(
        ipc_ok(&mut mgr, "status", vec![])["panel_open"],
        json!(false)
    );

    // IPC open / close / toggle work cleanly too.
    let res_open = ipc_ok(&mut mgr, "open", vec![json!("DP-1")]);
    assert_eq!(res_open["visible"], json!(true));
    let res_close = ipc_ok(&mut mgr, "close", vec![]);
    assert_eq!(res_close["visible"], json!(false));
}

#[test]
fn preserves_bar_format_cycling_vertical_rendering_and_toggle_seconds() {
    let bridge = Arc::new(ClockMockBridge::default());
    let mut mgr = load_clock_manager(Arc::clone(&bridge));
    let mon = default_monitor_ctx();

    // Default mode: date_time
    let bar0 = render_bar_ok(&mut mgr, &mon);
    assert_eq!(first_text(&bar0).as_deref(), Some("Wed Dec 10  09:42"));

    // Each vertical line is measured and centered independently.
    let mut mon_vert = mon.clone();
    mon_vert.vertical = true;
    let bar_vert = render_bar_ok(&mut mgr, &mon_vert);
    let mut lines = Vec::new();
    collect_texts(&bar_vert, &mut lines);
    assert_eq!(lines, ["09", "42"]);

    // Secondary-click action `cycle_mode`: date_time -> time_only -> iso_date_time -> date_time
    dispatch_ok(&mut mgr, "cycle_mode", Value::Null);
    assert_eq!(
        first_text(&render_bar_ok(&mut mgr, &mon)).as_deref(),
        Some("09:42")
    );
    dispatch_ok(&mut mgr, "cycle_mode", Value::Null);
    assert_eq!(
        first_text(&render_bar_ok(&mut mgr, &mon)).as_deref(),
        Some("2025-12-10 09:42")
    );
    dispatch_ok(&mut mgr, "cycle_mode", Value::Null);
    assert_eq!(
        first_text(&render_bar_ok(&mut mgr, &mon)).as_deref(),
        Some("Wed Dec 10  09:42")
    );

    // Middle-click action `toggle_seconds` enables seconds and persists patch.
    dispatch_ok(&mut mgr, "toggle_seconds", Value::Null);
    assert_eq!(
        first_text(&render_bar_ok(&mut mgr, &mon)).as_deref(),
        Some("Wed Dec 10  09:42:15")
    );
    let patches = bridge.with_state(|s| s.config_patches.clone());
    assert!(patches.contains(&json!({ "show_seconds": true })));

    // Existing IPC actions `refresh`, `cycle_mode`, `status` preserved.
    let refreshed = ipc_ok(&mut mgr, "refresh", vec![]);
    assert_eq!(refreshed["ok"], json!(true));
    assert_eq!(refreshed["text"], json!("Wed Dec 10  09:42:15"));

    let cycled = ipc_ok(&mut mgr, "cycle_mode", vec![]);
    assert_eq!(cycled["ok"], json!(true));
    assert_eq!(cycled["mode"], json!("time_only"));
    assert_eq!(cycled["text"], json!("09:42:15"));

    let status = ipc_ok(&mut mgr, "status", vec![]);
    assert_eq!(status["mode"], json!("time_only"));
    assert_eq!(status["show_seconds"], json!(true));
    assert_eq!(status["date_iso"], json!("2025-12-10"));
}

#[test]
fn direct_render_panel_reopen_resets_view_to_today() {
    let bridge = Arc::new(ClockMockBridge::default());
    let mut mgr = load_clock_manager(Arc::clone(&bridge));

    // Initial direct render_panel opens the panel on today's month.
    let p0 = render_panel_ok(&mut mgr);
    assert_eq!(
        find_node_by_key(&p0, "clock-month-title-text")
            .and_then(first_text)
            .as_deref(),
        Some("December 2025")
    );
    assert_eq!(
        ipc_ok(&mut mgr, "status", vec![])["panel_open"],
        json!(true)
    );

    // Navigate two months ahead while open; subsequent render_panel must preserve view.
    dispatch_ok(&mut mgr, "next_month", Value::Null);
    dispatch_ok(&mut mgr, "next_month", Value::Null);
    let p_away = render_panel_ok(&mut mgr);
    assert_eq!(
        find_node_by_key(&p_away, "clock-month-title-text")
            .and_then(first_text)
            .as_deref(),
        Some("February 2026")
    );

    // Close panel (e.g. Escape key), then reopen directly via render_panel.
    dispatch_ok(&mut mgr, "panel_key", json!({ "key": "Escape" }));
    assert_eq!(
        ipc_ok(&mut mgr, "status", vec![])["panel_open"],
        json!(false)
    );

    // Direct render_panel reopen must reset view_year/view_month back to today.
    let p_reopened = render_panel_ok(&mut mgr);
    assert_eq!(
        find_node_by_key(&p_reopened, "clock-month-title-text")
            .and_then(first_text)
            .as_deref(),
        Some("December 2025")
    );
    let status = ipc_ok(&mut mgr, "status", vec![]);
    assert_eq!(status["panel_open"], json!(true));
    assert_eq!(status["view_year"], json!(2025));
    assert_eq!(status["view_month"], json!(12));
}

#[test]
fn monitorless_ipc_open_and_escape_dismiss_resets_view_on_reopen() {
    let bridge = Arc::new(ClockMockBridge::default());
    let mut mgr = load_clock_manager(Arc::clone(&bridge));

    // 1. Monitor-less IPC `open` (must not synthesize a stale `"primary"` monitor key).
    let res_open = ipc_ok(&mut mgr, "open", vec![]);
    assert_eq!(res_open["visible"], json!(true));
    assert_eq!(
        ipc_ok(&mut mgr, "status", vec![])["panel_open"],
        json!(true)
    );

    // 2. Navigate month forward while open.
    dispatch_ok(&mut mgr, "next_month", Value::Null);
    let status_nav = ipc_ok(&mut mgr, "status", vec![]);
    assert_eq!(status_nav["view_year"], json!(2026));
    assert_eq!(status_nav["view_month"], json!(1));

    // 3. Render panel on "DP-1": records "DP-1" in panel_open_by_monitor and keeps January 2026.
    let panel_jan = render_panel_ok(&mut mgr);
    assert_eq!(
        find_node_by_key(&panel_jan, "clock-month-title-text")
            .and_then(first_text)
            .as_deref(),
        Some("January 2026")
    );

    // 4. External Escape/backdrop dismiss observed via render_bar("DP-1", panel_open = false).
    //    Because no synthetic "primary" key leaked, panel_open transitions cleanly to false!
    let mut mon_closed = default_monitor_ctx();
    mon_closed.monitor_name = "DP-1".to_owned();
    mon_closed.panel_open = false;
    let _ = render_bar_ok(&mut mgr, &mon_closed);
    assert_eq!(
        ipc_ok(&mut mgr, "status", vec![])["panel_open"],
        json!(false)
    );

    // 5. Reopen on "DP-1" -> view_year/view_month must reset back to today (December 2025).
    let panel_reopened = render_panel_ok(&mut mgr);
    assert_eq!(
        find_node_by_key(&panel_reopened, "clock-month-title-text")
            .and_then(first_text)
            .as_deref(),
        Some("December 2025")
    );
    let status_after = ipc_ok(&mut mgr, "status", vec![]);
    assert_eq!(status_after["panel_open"], json!(true));
    assert_eq!(status_after["view_year"], json!(2025));
    assert_eq!(status_after["view_month"], json!(12));
}

#[test]
fn clock_on_event_skips_redraw_when_seconds_hidden_and_minute_unchanged() {
    let bridge = Arc::new(ClockMockBridge::default());
    let mut mgr = load_clock_manager(Arc::clone(&bridge));
    let mon = default_monitor_ctx();
    let _ = render_bar_ok(&mut mgr, &mon);

    let same_minute = json!({
        "time_short": "09:42",
        "time_seconds": "09:42:59",
        "date_short": "Wed Dec 10",
        "date_iso": "2025-12-10",
        "unix_seconds": 1_765_359_779,
    });
    assert!(mgr.deliver_event("clock.changed", same_minute).is_empty());

    let next_minute = json!({
        "time_short": "09:43",
        "time_seconds": "09:43:00",
        "date_short": "Wed Dec 10",
        "date_iso": "2025-12-10",
        "unix_seconds": 1_765_359_780,
    });
    assert_eq!(
        mgr.deliver_event("clock.changed", next_minute),
        vec!["kylver.clock".to_owned()]
    );

    dispatch_ok(&mut mgr, "toggle_seconds", Value::Null);
    let _ = render_bar_ok(&mut mgr, &mon);

    let next_second = json!({
        "time_short": "09:43",
        "time_seconds": "09:43:01",
        "date_short": "Wed Dec 10",
        "date_iso": "2025-12-10",
        "unix_seconds": 1_765_359_781,
    });
    assert_eq!(
        mgr.deliver_event("clock.changed", next_second),
        vec!["kylver.clock".to_owned()]
    );
}
