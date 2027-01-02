// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_luau::desktop::{
    DesktopClock, DesktopModuleBundle, DesktopNodeKind, DesktopPaint, DesktopThemeSnapshot,
    DesktopValue, DesktopWidgetInstance, QueuedEvent,
};
use kylver_shell_harness::desktop_trace::{
    DesktopTrace, TRACE_FORMAT_VERSION, TraceEvent, TraceThemeConfig, TrackStopReason,
    format_utc_clock, replay_desktop_trace, replay_desktop_trace_with_permissions,
};

use super::{base_context, load_bundled_widget, mount_bundled};

const BASE_UNIX: i64 = 1_798_828_976;

fn tide_replay_trace() -> DesktopTrace {
    let mut events = Vec::new();
    for sec in 1..=10u64 {
        let clock = format_utc_clock(BASE_UNIX + sec as i64, Some("UTC".to_owned()));
        events.push(TraceEvent::WallClockTick {
            at_ms: sec * 1_000,
            unix_s: clock.unix_s,
            time: clock.time,
            weekday: clock.weekday,
            date: clock.date,
        });
        match sec {
            1 => events.push(TraceEvent::AdvanceTime { at_ms: 1_450 }),
            3 => events.push(TraceEvent::Activate {
                at_ms: 3_500,
                node_key: "mode".to_owned(),
                tag: "Toggle".to_owned(),
            }),
            4 => events.push(TraceEvent::AdvanceTime { at_ms: 4_400 }),
            6 => events.push(TraceEvent::Activate {
                at_ms: 6_500,
                node_key: "mode".to_owned(),
                tag: "Toggle".to_owned(),
            }),
            7 => events.push(TraceEvent::AdvanceTime { at_ms: 7_400 }),
            _ => {}
        }
    }
    DesktopTrace {
        version: TRACE_FORMAT_VERSION,
        plugin_id: "kylver.tide".to_owned(),
        initial_unix_s: BASE_UNIX,
        timezone: "UTC".to_owned(),
        locale: "en-US".to_owned(),
        bounds: [0.0, 0.0, 320.0, 320.0],
        scale: 1.0,
        theme: TraceThemeConfig {
            preset: "everfjord".to_owned(),
            is_light: false,
            sans: "FiraCode Nerd Font".to_owned(),
            mono: "FiraCode Nerd Font".to_owned(),
            base_size: 12.0,
            roundness: 1.0,
            animations_enabled: true,
        },
        settings: BTreeMap::from([("intensity".to_owned(), DesktopValue::Number(1.0))]),
        initial_snapshots: BTreeMap::new(),
        events,
        steps: Vec::new(),
        blocked_external_effects: Vec::new(),
    }
}

fn find_sea_mesh(inst: &DesktopWidgetInstance) -> &kylver_core::desktop_widgets::mesh::MeshGrid {
    let DesktopNodeKind::Scene { children } = &inst.scene().root.kind else {
        panic!("expected scene root");
    };
    let sea = children
        .iter()
        .find(|n| n.key == "sea")
        .expect("sea node present");
    let DesktopNodeKind::Circle {
        fill: Some(DesktopPaint::Mesh(mesh)),
        ..
    } = &sea.kind
    else {
        panic!("expected mesh fill on sea");
    };
    mesh
}

fn find_node_text<'a>(inst: &'a DesktopWidgetInstance, key: &str) -> &'a str {
    let DesktopNodeKind::Scene { children } = &inst.scene().root.kind else {
        panic!("expected scene root");
    };
    children
        .iter()
        .find(|n| n.key == key)
        .and_then(|n| match &n.kind {
            DesktopNodeKind::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing text node {key}"))
}

#[test]
fn replays_bundled_tide_clock_study_deterministically() {
    let trace = tide_replay_trace();
    let (_, _, b1) = load_bundled_widget("kylver.tide");
    let (_, _, b2) = load_bundled_widget("kylver.tide");

    let r1 = replay_desktop_trace(b1, &trace).expect("replay 1");
    let r2 = replay_desktop_trace(b2, &trace).expect("replay 2");
    assert_eq!(r1.steps, r2.steps);
    assert_eq!(r1.final_live_timers, 1);

    let step_4400 = r1.steps.iter().find(|s| s.at_ms == 4_400).expect("4.4s");
    let op_4400 = step_4400
        .tracks
        .iter()
        .find(|t| t.node_key == "sea" && t.field == "opacity")
        .expect("opacity track");
    assert_eq!(op_4400.current, "0.3500");
    assert_eq!(op_4400.stop_reason, TrackStopReason::Completed);

    let step_7400 = r1.steps.iter().find(|s| s.at_ms == 7_400).expect("7.4s");
    let op_7400 = step_7400
        .tracks
        .iter()
        .find(|t| t.node_key == "sea" && t.field == "opacity")
        .expect("opacity track");
    assert_eq!(op_7400.current, "1.0000");
}

fn collect_child_keys(inst: &DesktopWidgetInstance) -> Vec<String> {
    let DesktopNodeKind::Scene { children } = &inst.scene().root.kind else {
        panic!("expected scene root");
    };
    children.iter().map(|n| n.key.clone()).collect()
}

fn cpu_sample(
    at_ms: u64,
    available: bool,
    pct: Option<f64>,
) -> kylver_shell_harness::desktop_trace::TraceEvent {
    let mut map = BTreeMap::from([("available".to_owned(), DesktopValue::Bool(available))]);
    if let Some(p) = pct {
        map.insert("percent".to_owned(), DesktopValue::Number(p));
        map.insert(
            "sample_time_ms".to_owned(),
            DesktopValue::Number(at_ms as f64),
        );
    }
    TraceEvent::ServiceSample {
        at_ms,
        key: "cpu".to_owned(),
        source: "system.cpu".to_owned(),
        available,
        value: DesktopValue::Record(map),
    }
}

fn send_cpu_sample(
    inst: &mut DesktopWidgetInstance,
    at_ms: u64,
    available: bool,
    pct: Option<f64>,
) {
    let revision = inst.subscriptions().get("cpu").map_or(0, |s| s.revision);
    let mut map = BTreeMap::from([("available".to_owned(), DesktopValue::Bool(available))]);
    if let Some(p) = pct {
        map.insert("percent".to_owned(), DesktopValue::Number(p));
        map.insert(
            "sample_time_ms".to_owned(),
            DesktopValue::Number(at_ms as f64),
        );
    }
    inst.dispatch_event(
        QueuedEvent::ServiceSample {
            key: "cpu".to_owned(),
            revision,
            source: "system.cpu".to_owned(),
            value: DesktopValue::Record(map),
            available,
            sample_ms: at_ms,
        },
        at_ms,
    )
    .expect("sample");
}

fn monitor_pause_resume_trace() -> DesktopTrace {
    DesktopTrace {
        version: TRACE_FORMAT_VERSION,
        plugin_id: "kylver.desktop-monitor".to_owned(),
        initial_unix_s: BASE_UNIX,
        timezone: "UTC".to_owned(),
        locale: "en-US".to_owned(),
        bounds: [0.0, 0.0, 320.0, 140.0],
        scale: 1.0,
        theme: TraceThemeConfig {
            preset: "everfjord".to_owned(),
            is_light: false,
            sans: "Inter".to_owned(),
            mono: "FiraCode Nerd Font".to_owned(),
            base_size: 12.0,
            roundness: 1.0,
            animations_enabled: true,
        },
        settings: BTreeMap::new(),
        initial_snapshots: BTreeMap::new(),
        events: vec![
            cpu_sample(1_000, true, Some(44.0)),
            cpu_sample(2_000, false, None),
            TraceEvent::Activate {
                at_ms: 3_000,
                node_key: "pause-toggle".to_owned(),
                tag: "Pause".to_owned(),
            },
        ],
        steps: Vec::new(),
        blocked_external_effects: Vec::new(),
    }
}

#[test]
fn bundled_monitor_handles_samples_pause_resume_gaps_and_unavailable() {
    let (_, perms, bundle) = load_bundled_widget("kylver.desktop-monitor");
    let ctx = base_context(
        BASE_UNIX,
        DesktopThemeSnapshot::from_snapshot(&kylver_tokens::ThemeStore::default().snapshot()),
    );
    let (mut inst, _) = DesktopWidgetInstance::mount_with_permissions(
        "mon-1",
        (bundle.clone(), Some(perms.clone())),
        ctx,
        0,
    )
    .expect("mount monitor");
    assert_eq!(find_node_text(&inst, "value"), "\u{2014}");
    assert!(find_node_text(&inst, "unavailable").contains("CPU readings unavailable"));

    send_cpu_sample(&mut inst, 1_000, true, Some(44.0));
    send_cpu_sample(&mut inst, 2_000, true, Some(52.0));
    let pause = QueuedEvent::Activate {
        node_key: "pause-toggle".to_owned(),
        tag: "Pause".to_owned(),
    };
    inst.dispatch_event(pause.clone(), 3_000).expect("pause");
    send_cpu_sample(&mut inst, 4_000, true, Some(99.0));
    assert_eq!(find_node_text(&inst, "value"), "52%");

    inst.dispatch_event(pause, 5_000).expect("resume");
    send_cpu_sample(&mut inst, 10_000, true, Some(30.0));
    send_cpu_sample(&mut inst, 11_000, true, Some(35.0));
    let keys = collect_child_keys(&inst);
    assert!(keys.contains(&"series-1".to_owned()) && keys.contains(&"series-2".to_owned()));

    let report =
        replay_desktop_trace_with_permissions(bundle, Some(perms), &monitor_pause_resume_trace())
            .expect("replay");
    assert_eq!(
        report.steps[1]
            .model
            .as_record()
            .expect("record")
            .get("available"),
        Some(&DesktopValue::Bool(false))
    );
    assert_eq!(
        report.steps[2]
            .model
            .as_record()
            .expect("record")
            .get("paused"),
        Some(&DesktopValue::Bool(true))
    );
}

fn theme_pair() -> (DesktopThemeSnapshot, DesktopThemeSnapshot) {
    let mut dark =
        DesktopThemeSnapshot::from_snapshot(&kylver_tokens::ThemeStore::default().snapshot());
    dark.name = "Dark".to_owned();
    dark.revision = "rev-dark".to_owned();
    dark.is_light = false;
    dark.text.accent = "#73f5dcff".to_owned();
    dark.surface.base = "#102331ff".to_owned();

    let mut light = dark.clone();
    light.name = "Light".to_owned();
    light.revision = "rev-light".to_owned();
    light.is_light = true;
    light.text.accent = "#0a5ec2ff".to_owned();
    light.surface.base = "#f5f7faff".to_owned();
    (dark, light)
}

fn assert_theme_mutation_rejected() {
    let mutate_src = r#"
return {
    init = function(ctx)
        ctx.theme.name = "hacked"
        return {}, {}
    end,
    subscriptions = function() return {} end,
    update = function(m) return m, {} end,
    view = function() return { kind = "scene", key = "root", box = { 0, 0, 100, 100 }, children = {} } end,
}
"#;
    let bad = DesktopModuleBundle::compile_from_source("local.mutator", mutate_src)
        .expect("compile mutator");
    let res = DesktopWidgetInstance::mount(
        "mut-1",
        bad,
        base_context(
            BASE_UNIX,
            DesktopThemeSnapshot::from_snapshot(&kylver_tokens::ThemeStore::default().snapshot()),
        ),
        0,
    );
    assert!(res.is_err(), "mutating frozen ctx.theme must fail");
}

#[test]
fn theme_switch_updates_inherited_colors_preserves_authored_and_rejects_mutation() {
    let (dark, light) = theme_pair();
    let mut tide = mount_bundled("kylver.tide", "tide-1", 1, base_context(BASE_UNIX, dark));
    assert_eq!(tide.live_timer_count(), 1);
    let authored_before = find_sea_mesh(&tide).point(0, 2).color;
    let inherited_before = find_sea_mesh(&tide).point(0, 0).color;

    let mut next_ctx = tide.context().clone();
    next_ctx.theme = light.clone();
    tide.dispatch_event(
        QueuedEvent::ContextRefresh {
            context: Box::new(next_ctx),
        },
        500,
    )
    .expect("theme switch");
    assert_ne!(find_sea_mesh(&tide).point(0, 0).color, inherited_before);
    assert_eq!(find_sea_mesh(&tide).point(0, 2).color, authored_before);

    let mut motif = mount_bundled(
        "kylver.desktop-motif",
        "motif-1",
        1,
        base_context(BASE_UNIX, light),
    );
    assert!(motif.subscriptions().is_empty());
    let mut motif_ctx = motif.context().clone();
    motif_ctx.theme.revision = "rev-3".to_owned();
    motif
        .dispatch_event(
            QueuedEvent::ContextRefresh {
                context: Box::new(motif_ctx),
            },
            600,
        )
        .expect("static motif refreshes without subscribing");
    assert!(motif.subscriptions().is_empty());

    let mut compact_ctx = tide.context().clone();
    compact_ctx.theme.typography.font_scale = 1.5;
    compact_ctx.clock.date = "Wednesday, 27 January 2027".to_owned();
    tide.dispatch_event(
        QueuedEvent::WallClockTick {
            key: "seconds".to_owned(),
            revision: 1,
            clock: DesktopClock {
                unix_s: BASE_UNIX + 1,
                time: "18:42:57".to_owned(),
                weekday: "Wednesday".to_owned(),
                date: "Wednesday, 27 January 2027".to_owned(),
                timezone: Some("UTC".to_owned()),
            },
        },
        1_000,
    )
    .expect("compact tick");
    tide.dispatch_event(
        QueuedEvent::ContextRefresh {
            context: Box::new(compact_ctx),
        },
        1_001,
    )
    .expect("compact scale");
    assert!(find_node_text(&tide, "date").len() <= 20);
    assert_theme_mutation_rejected();
}
