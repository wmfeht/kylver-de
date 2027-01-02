// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::path::Path;

use kylver_luau::ExtensionManifest;
use kylver_luau::desktop::{DesktopModuleBundle, DesktopValue};
use kylver_luau::ext_manifest::compile_desktop_permissions;
use kylver_shell_harness::desktop_trace::{
    DesktopTrace, TRACE_FORMAT_VERSION, TraceEvent, TraceThemeConfig, TrackStopReason,
    export_sanitized_trace, format_utc_clock, replay_desktop_trace,
    replay_desktop_trace_with_permissions, sanitize_trace_json, validate_sanitized_trace_json,
};
use serde_json::json;

const BASE_UNIX: i64 = 1_798_828_976;

const TIDE_SCRIPT: &str = r##"
local function point(x, y, color)
    return { x = x, y = y, color = color }
end

local function init(ctx)
    return { clock = ctx.clock, calm = false }, {}
end

local function subscriptions(_, _)
    return { { kind = "wall_clock", key = "seconds", step_ms = 1000, tag = "Tick" } }
end

local function update(m, msg, _ctx)
    if msg.tag == "Tick" then
        return { clock = msg.clock, calm = m.calm }, {}
    end
    return { clock = m.clock, calm = not m.calm }, {}
end

local function view(m, ctx)
    local phase = (m.clock.unix_s % 8) * math.pi / 4
    local theme = ctx.theme
    local font = theme.typography
    local live = theme.motion.animations_enabled and not m.calm
    local x = if live then 0.5 + 0.18 * math.cos(phase) else 0.5
    local y = if live then 0.5 + 0.18 * math.sin(phase) else 0.5
    local mesh = {
        kind = "mesh", rows = 3, cols = 3,
        points = {
            point(0, 0, theme.text.accent), point(x, 0, theme.surface.accent), point(1, 0, "#9877fd"),
            point(0, y, theme.surface.accent), point(x, y, theme.text.accent), point(1, y, "#9877fd"),
            point(0, 1, "#9877fdb3"), point(x, 1, "#ffae97"), point(1, 1, "#ffae9740"),
        },
    }
    return {
        kind = "scene", key = "root", box = { 0, 0, 320, 320 },
        children = {
            { kind = "circle", key = "sea", cx = 160, cy = 160, r = 160, fill = mesh,
              opacity = ctx.settings.intensity * (if m.calm then 0.35 else 1),
              tween = { fields = { "fill.points", "opacity" }, ms = 900, ease = "linear" } },
            { kind = "circle", key = "face", cx = 160, cy = 160, r = 120, fill = theme.surface.base },
            { kind = "text", key = "day", x = 160, y = 106, align = "center",
              text = m.clock.weekday, font = font.sans, size = 14 * font.font_scale,
              color = theme.text.accent },
            { kind = "text", key = "time", x = 160, y = 158, align = "center",
              text = m.clock.time, font = font.mono, size = 66 * font.font_scale,
              color = theme.text.strong, tabular = true },
            { kind = "text", key = "date", x = 160, y = 212, align = "center",
              text = m.clock.date, font = font.sans, size = 16 * font.font_scale,
              color = theme.text.base },
            { kind = "button", key = "mode", box = { 76, 76, 168, 168 },
              label = "Calm colors", pressed = m.calm, on_activate = { tag = "Toggle" } },
        },
    }
end

return { init = init, subscriptions = subscriptions, update = update, view = view }
"##;

const CPU_MONITOR_MANIFEST: &str = r#"
id = "local.cpu-monitor"
name = "CPU Monitor"
version = "1.0.0"
entry = "init.luau"
kinds = ["desktop"]
capabilities = ["ui", "system"]

[desktop]
api = 1
preferred_size = [320, 140]
min_size = [240, 120]

[permissions.services]
read = ["system.cpu"]
"#;

const CPU_MONITOR_SCRIPT: &str = r##"
local function init(_ctx)
    return {
        samples = {},
        paused = false,
        available = true,
        last_ok_ms = nil,
    }, {}
end

local function subscriptions(m, _ctx)
    if m.paused then
        return {}
    end
    return { { kind = "service", key = "cpu", source = "system.cpu", tag = "CpuSample" } }
end

local function update(m, msg, _ctx)
    if msg.tag == "Pause" then
        return {
            samples = m.samples,
            paused = not m.paused,
            available = m.available,
            last_ok_ms = m.last_ok_ms,
        }, {}
    end
    if msg.tag == "CpuSample" then
        if not msg.available then
            return {
                samples = m.samples,
                paused = m.paused,
                available = false,
                last_ok_ms = m.last_ok_ms,
            }, {}
        end
        local now_ms = msg.sample_ms or 0
        local cutoff = now_ms - 60000
        local kept = {}
        for _, entry in ipairs(m.samples) do
            if entry.t >= cutoff then
                table.insert(kept, entry)
            end
        end
        local pct = if msg.value and msg.value.percent then msg.value.percent else 0
        table.insert(kept, { t = now_ms, pct = pct })
        return {
            samples = kept,
            paused = m.paused,
            available = true,
            last_ok_ms = now_ms,
        }, {}
    end
    return m, {}
end

local function view(m, ctx)
    local theme = ctx.theme
    local status = "No samples yet"
    if not m.available then
        local last = if m.last_ok_ms then tostring(m.last_ok_ms) .. "ms" else "never"
        status = "CPU readings unavailable (last: " .. last .. ")"
    elseif #m.samples > 0 then
        local latest = m.samples[#m.samples].pct
        status = tostring(latest) .. "%"
    end
    local btn_label = if m.paused then "Resume" else "Pause"
    local points = {}
    for _, entry in ipairs(m.samples) do
        local x = 16 + (entry.t % 60000) / 60000 * 288
        local y = 112 - (entry.pct / 100) * 60
        table.insert(points, { x, y })
    end
    local children = {
        { kind = "rect", key = "bg", box = { 0, 0, 320, 140 }, radius = 8, fill = theme.surface.base },
        { kind = "text", key = "reserve", x = 24, y = 24, text = "100%", size = 14, color = theme.text.muted, tabular = true },
        { kind = "text", key = "readout", x = 24, y = 44, text = status, size = 14, color = theme.text.strong, tabular = true },
        { kind = "button", key = "pause-btn", box = { 216, 12, 88, 32 }, label = btn_label, pressed = m.paused, on_activate = { tag = "Pause" } },
    }
    if #points > 0 then
        table.insert(children, { kind = "polyline", key = "plot", points = points, stroke = { color = theme.text.accent, width = 2 } })
    end
    return {
        kind = "scene", key = "root", box = { 0, 0, 320, 140 },
        children = children,
    }
end

return { init = init, subscriptions = subscriptions, update = update, view = view }
"##;

fn tide_trace() -> DesktopTrace {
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
        plugin_id: "local.tide".to_owned(),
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

fn find_track<'a>(
    step: &'a kylver_shell_harness::desktop_trace::TraceStepRecord,
    node_key: &str,
    field: &str,
) -> &'a kylver_shell_harness::desktop_trace::TraceTrackSnapshot {
    step.tracks
        .iter()
        .find(|t| t.node_key == node_key && t.field == field)
        .expect("track present")
}

#[test]
fn replays_tide_clock_study_deterministically() {
    let trace = tide_trace();
    let b1 = DesktopModuleBundle::compile_from_source("local.tide", TIDE_SCRIPT).expect("compile");
    let b2 = DesktopModuleBundle::compile_from_source("local.tide", TIDE_SCRIPT).expect("compile");

    let r1 = replay_desktop_trace(b1, &trace).expect("replay 1");
    let r2 = replay_desktop_trace(b2, &trace).expect("replay 2");

    assert_eq!(r1.steps, r2.steps);
    assert_eq!(r1.final_live_timers, 1);
    assert!(r1.blocked_external_effects.is_empty());

    let step_1450 = r1.steps.iter().find(|s| s.at_ms == 1_450).expect("1.45s");
    let mesh_1450 = find_track(step_1450, "sea", "fill.points");
    assert_eq!(mesh_1450.current, "(0.6536,0.5636)");
    assert_eq!(mesh_1450.target, "(0.6273,0.6273)");

    let step_3500 = r1.steps.iter().find(|s| s.at_ms == 3_500).expect("3.5s");
    assert_eq!(
        step_3500.model.as_record().expect("record").get("calm"),
        Some(&DesktopValue::Bool(true))
    );
    let op_3500 = find_track(step_3500, "sea", "opacity");
    assert_eq!(op_3500.target, "0.3500");
    assert_eq!(op_3500.deadline_ms, Some(4_400));

    let step_4000 = r1.steps.iter().find(|s| s.at_ms == 4_000).expect("4s");
    assert_eq!(
        step_4000
            .model
            .as_record()
            .expect("record")
            .get("clock")
            .and_then(DesktopValue::as_record)
            .and_then(|c| c.get("time"))
            .and_then(DesktopValue::as_str),
        Some("18:43:00")
    );
    assert_eq!(
        find_track(step_4000, "sea", "opacity").deadline_ms,
        Some(4_400)
    );

    let step_4400 = r1.steps.iter().find(|s| s.at_ms == 4_400).expect("4.4s");
    let op_4400 = find_track(step_4400, "sea", "opacity");
    assert_eq!(op_4400.current, "0.3500");
    assert_eq!(op_4400.stop_reason, TrackStopReason::Completed);

    let step_6500 = r1.steps.iter().find(|s| s.at_ms == 6_500).expect("6.5s");
    assert_eq!(find_track(step_6500, "sea", "opacity").target, "1.0000");
    assert_eq!(
        find_track(step_6500, "sea", "opacity").deadline_ms,
        Some(7_400)
    );
    assert_eq!(
        find_track(step_6500, "sea", "fill.points").target,
        "(0.5000,0.3200)"
    );

    let step_7400 = r1.steps.iter().find(|s| s.at_ms == 7_400).expect("7.4s");
    assert_eq!(find_track(step_7400, "sea", "opacity").current, "1.0000");

    let sanitized = export_sanitized_trace(&trace).expect("sanitized trace");
    validate_sanitized_trace_json(&sanitized).expect("valid sanitized trace");
}

#[test]
fn replays_cpu_monitor_history_pause_resume_and_unavailable() {
    let manifest =
        ExtensionManifest::from_toml_str(CPU_MONITOR_MANIFEST, Path::new("manifest.toml"))
            .expect("manifest");
    let perms = compile_desktop_permissions(&manifest).expect("permissions");
    let bundle = DesktopModuleBundle::compile_from_source("local.cpu-monitor", CPU_MONITOR_SCRIPT)
        .expect("compile");

    let trace = cpu_monitor_trace();
    let report =
        replay_desktop_trace_with_permissions(bundle, Some(perms), &trace).expect("replay");
    assert!(report.blocked_external_effects.is_empty());

    let after_evict = &report.steps[1].model;
    let samples = after_evict
        .as_record()
        .expect("record")
        .get("samples")
        .and_then(DesktopValue::as_array)
        .expect("samples");
    assert_eq!(samples.len(), 1);
    assert_eq!(
        samples[0]
            .as_record()
            .expect("record")
            .get("t")
            .and_then(DesktopValue::as_f64),
        Some(65_000.0)
    );

    let after_pause = &report.steps[2];
    assert!(after_pause.subscriptions.is_empty());
    let dropped_during_pause = &report.steps[3];
    let samples_paused = dropped_during_pause
        .model
        .as_record()
        .expect("record")
        .get("samples")
        .and_then(DesktopValue::as_array)
        .expect("samples");
    assert_eq!(samples_paused.len(), 1);

    let after_resume = &report.steps[4];
    assert_eq!(after_resume.subscriptions, vec!["cpu".to_owned()]);

    assert_eq!(
        report.final_scene_texts.get("reserve").map(String::as_str),
        Some("100%")
    );
    let readout = report
        .final_scene_texts
        .get("readout")
        .expect("readout text");
    assert!(readout.contains("CPU readings unavailable"));
    assert!(readout.contains("65000ms"));
    assert_eq!(
        report
            .final_scene_buttons
            .get("pause-btn")
            .map(String::as_str),
        Some("Pause")
    );
}

fn cpu_event(at_ms: u64, available: bool, pct: f64) -> TraceEvent {
    let value = if available {
        DesktopValue::Record(BTreeMap::from([(
            "percent".to_owned(),
            DesktopValue::Number(pct),
        )]))
    } else {
        DesktopValue::Null
    };
    TraceEvent::ServiceSample {
        at_ms,
        key: "cpu".to_owned(),
        source: "system.cpu".to_owned(),
        available,
        value,
    }
}

fn pause_event(at_ms: u64) -> TraceEvent {
    TraceEvent::Activate {
        at_ms,
        node_key: "pause-btn".to_owned(),
        tag: "Pause".to_owned(),
    }
}

fn cpu_monitor_trace() -> DesktopTrace {
    DesktopTrace {
        version: TRACE_FORMAT_VERSION,
        plugin_id: "local.cpu-monitor".to_owned(),
        initial_unix_s: BASE_UNIX,
        timezone: "UTC".to_owned(),
        locale: "en-US".to_owned(),
        bounds: [0.0, 0.0, 320.0, 140.0],
        scale: 1.0,
        theme: TraceThemeConfig::default(),
        settings: BTreeMap::new(),
        initial_snapshots: BTreeMap::new(),
        events: vec![
            cpu_event(1_000, true, 44.0),
            cpu_event(65_000, true, 52.0),
            pause_event(66_000),
            cpu_event(70_000, true, 99.0),
            pause_event(75_000),
            cpu_event(76_000, false, 0.0),
        ],
        steps: Vec::new(),
        blocked_external_effects: Vec::new(),
    }
}

#[test]
fn sanitizer_strips_paths_output_ids_permissions_and_live_data() {
    let dirty = json!({
        "version": 1,
        "plugin_id": "local.tide",
        "dir": "/home/alice/.config/kylver/extensions/local.tide",
        "manifest_path": "/home/alice/manifest.toml",
        "output_id": "DP-1",
        "output": "eDP-1",
        "permissions": { "uptime": "granted" },
        "grants": ["ipc.call:play-pause"],
        "live_data": { "ssid": "SecretWifi" },
        "note": "loaded from /home/alice/widget",
        "monitor_hint": "HDMI-A-1",
        "bounds": [0.0, 0.0, 320.0, 320.0],
        "events": [],
    });

    assert!(validate_sanitized_trace_json(&dirty).is_err());

    let clean = sanitize_trace_json(&dirty);
    validate_sanitized_trace_json(&clean).expect("clean trace passes validation");
    assert!(clean.get("dir").is_none());
    assert!(clean.get("manifest_path").is_none());
    assert!(clean.get("output_id").is_none());
    assert!(clean.get("output").is_none());
    assert!(clean.get("permissions").is_none());
    assert!(clean.get("grants").is_none());
    assert!(clean.get("live_data").is_none());
    assert_eq!(
        clean.get("note").and_then(|v| v.as_str()),
        Some("[redacted]")
    );
    assert_eq!(
        clean.get("monitor_hint").and_then(|v| v.as_str()),
        Some("[redacted]")
    );
    assert_eq!(
        clean.get("plugin_id").and_then(|v| v.as_str()),
        Some("local.tide")
    );
}

#[test]
fn sanitizer_redacts_extended_paths_and_embedded_output_ids() {
    let samples = [
        "/Users/bob/Desktop/widget",
        "/proc/1234/environ",
        "/sys/class/backlight",
        "/nix/store/abc-kylver",
        "~/.config/kylver",
        r"C:\Users\bob\widget",
        "E:/projects/kylver",
        "disconnected DP-1",
        "dp-1",
        "output hdmi-a-2 ready",
    ];
    for sample in samples {
        assert!(
            kylver_shell_harness::desktop_trace::contains_sensitive_string(sample),
            "expected `{sample}` to be detected as sensitive"
        );
    }
    for clean in ["local.tide", "18:42:56", "Calm colors", "100%"] {
        assert!(
            !kylver_shell_harness::desktop_trace::contains_sensitive_string(clean),
            "expected `{clean}` to be allowed"
        );
    }
}
