// SPDX-License-Identifier: MIT

use std::fs;
use std::path::Path;

use kylver_luau::desktop::{DesktopModuleBundle, DesktopValue};
use kylver_plugin_preview::cli::CliConfig;
use kylver_plugin_preview::desktop::{
    DEFAULT_DESKTOP_UNIX_S, DesktopPreviewHost, DesktopPreviewInit, MeshTileCache, MeshTileRequest,
    PermissionOutcome, clamp_physical_dim,
};
use kylver_plugin_preview::detect::{DetectedKind, detect_plugin};
use kylver_plugin_preview::headless::run_headless;
use kylver_shell_harness::desktop_trace::{
    DesktopTrace, replay_desktop_trace, validate_sanitized_trace_json,
};
use kylver_tokens::SemanticTokens;
use tempfile::TempDir;

const TIDE_MANIFEST: &str = r#"
id = "local.tide"
name = "Tide"
version = "1.0.0"
entry = "init.luau"
kinds = ["desktop"]
capabilities = ["ui", "clock", "timer", "config"]

[desktop]
api = 1
preferred_size = [320, 320]
min_size = [200, 200]
aspect = "preserve"

[defaults]
intensity = 1.0
"#;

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
            { kind = "text", key = "time", x = 160, y = 158, align = "center",
              text = m.clock.time, font = font.mono, size = 66 * font.font_scale,
              color = theme.text.strong, tabular = true },
            { kind = "button", key = "mode", box = { 76, 76, 168, 168 },
              label = "Calm colors", pressed = m.calm, on_activate = { tag = "Toggle" } },
        },
    }
end

return { init = init, subscriptions = subscriptions, update = update, view = view }
"##;

const STATUS_MANIFEST: &str = r#"
id = "local.status-sim"
name = "Status Sim"
version = "1.0.0"
entry = "init.luau"
kinds = ["desktop"]
capabilities = ["ui", "timer", "process"]

[desktop]
api = 1
preferred_size = [320, 128]
min_size = [240, 96]

[[permissions.process.run]]
id = "uptime"
program = "/usr/bin/uptime"
args = ["--pretty"]
trigger = "timer"
timer_key = "refresh"
min_interval_ms = 60000
timeout_ms = 1000
max_output_bytes = 4096
reason = "Simulated uptime readout."
"#;

const STATUS_SCRIPT: &str = r##"
local function init(_ctx)
    return { runs = 0 }, {}
end

local function subscriptions(_m, _ctx)
    return { { kind = "every", key = "refresh", interval_ms = 60000, tag = "Refresh" } }
end

local function update(m, msg, _ctx)
    if msg.tag == "Refresh" then
        return { runs = m.runs + 1 }, {
            { kind = "process.run", rule = "uptime", key = "sample", tag = "UptimeResult" }
        }
    end
    return m, {}
end

local function view(m, ctx)
    return {
        kind = "scene", key = "root", box = { 0, 0, 320, 128 },
        children = {
            { kind = "rect", key = "bg", box = { 0, 0, 320, 128 }, radius = 8, fill = ctx.theme.surface.base },
            { kind = "text", key = "label", x = 16, y = 24, text = "Runs: " .. tostring(m.runs), size = 14, color = ctx.theme.text.strong },
            { kind = "button", key = "run-btn", box = { 16, 48, 96, 32 }, label = "Refresh", on_activate = { tag = "Refresh" } },
        },
    }
end

return { init = init, subscriptions = subscriptions, update = update, view = view }
"##;

fn write_plugin(dir: &Path, manifest: &str, script: &str) {
    fs::write(dir.join("manifest.toml"), manifest).expect("write manifest");
    fs::write(dir.join("init.luau"), script).expect("write script");
}

#[test]
fn detects_desktop_manifest_and_exports_replayable_trace() {
    let tmp = TempDir::new().expect("tempdir");
    write_plugin(tmp.path(), TIDE_MANIFEST, TIDE_SCRIPT);

    let detected = detect_plugin(tmp.path()).expect("detect");
    assert_eq!(detected.kind, DetectedKind::DesktopWidget);
    assert_eq!(detected.id, "local.tide");

    let mut host = DesktopPreviewHost::new(DesktopPreviewInit {
        plugin_dir: tmp.path().to_path_buf(),
        plugin_id: detected.id.clone(),
        tokens: SemanticTokens::dark_default(),
        active_preset: "kylver-dark".to_owned(),
        scale: 1.0,
    });
    assert!(host.diagnostic().is_none());
    assert_eq!(host.current_unix_s(), DEFAULT_DESKTOP_UNIX_S);

    assert!(host.step_one_message().expect("step 1"));
    host.advance_time_ms(450).expect("advance 450ms");
    host.advance_time_ms(2_050).expect("advance to 3.5s");
    host.activate_node("mode", Some("Toggle"))
        .expect("activate");
    host.set_frozen(true);
    assert!(host.is_frozen());
    host.set_frozen(false);

    let trace_json = host.export_sanitized_trace().expect("export trace");
    validate_sanitized_trace_json(&trace_json).expect("trace is sanitized");

    let trace: DesktopTrace = serde_json::from_value(trace_json).expect("parse trace");
    assert_eq!(trace.plugin_id, "local.tide");
    assert!(!trace.steps.is_empty());

    let bundle =
        DesktopModuleBundle::compile_from_source("local.tide", TIDE_SCRIPT).expect("bundle");
    let report = replay_desktop_trace(bundle, &trace).expect("replay exported trace");
    assert!(report.blocked_external_effects.is_empty());
    assert_eq!(report.final_live_timers, 1);
}

#[test]
fn headless_mode_renders_desktop_widget_with_overlays_and_trace() {
    let tmp = TempDir::new().expect("tempdir");
    let plugin_dir = tmp.path().join("tide");
    fs::create_dir_all(&plugin_dir).expect("mkdir");
    write_plugin(&plugin_dir, TIDE_MANIFEST, TIDE_SCRIPT);

    let snap_path = tmp.path().join("tide.png");
    let tree_path = tmp.path().join("tide-tree.json");
    let trace_path = tmp.path().join("tide-trace.json");
    let script_path = tmp.path().join("script.json");
    fs::write(
        &script_path,
        r#"[
            {"op": "step"},
            {"op": "activate", "node": "mode", "tag": "Toggle"},
            {"op": "advance", "ms": 900}
        ]"#,
    )
    .expect("write script");

    let cfg = CliConfig {
        plugin_path: plugin_dir,
        viewport_size: (960.0, 600.0),
        scale: 1.0,
        embedded_fonts: true,
        desktop_show_hit_regions: true,
        desktop_show_mesh_points: true,
        trace_out: Some(trace_path.clone()),
        headless: kylver_plugin_preview::cli::HeadlessOptions {
            snap: Some(snap_path.clone()),
            tree: Some(tree_path.clone()),
            script: Some(script_path),
            ..Default::default()
        },
        ..Default::default()
    };

    run_headless(&cfg).expect("run headless desktop preview");
    assert!(snap_path.is_file());
    assert!(fs::metadata(&snap_path).expect("meta").len() > 0);
    let tree: serde_json::Value =
        serde_json::from_slice(&fs::read(&tree_path).expect("read tree")).expect("parse tree");
    assert_eq!(tree["kylver_preview"]["plugin"]["kind"], "desktop");
    assert_eq!(tree["kylver_preview"]["mode"]["raster_count"], 1);

    let trace: serde_json::Value =
        serde_json::from_slice(&fs::read(&trace_path).expect("read trace")).expect("parse trace");
    validate_sanitized_trace_json(&trace).expect("exported trace sanitized");
}

#[test]
fn offline_preview_never_executes_process_effects_and_simulates_permissions() {
    let tmp = TempDir::new().expect("tempdir");
    write_plugin(tmp.path(), STATUS_MANIFEST, STATUS_SCRIPT);

    let mut host = DesktopPreviewHost::new(DesktopPreviewInit {
        plugin_dir: tmp.path().to_path_buf(),
        plugin_id: "local.status-sim".to_owned(),
        tokens: SemanticTokens::dark_default(),
        active_preset: "kylver-dark".to_owned(),
        scale: 1.0,
    });
    assert!(host.diagnostic().is_none());
    assert_eq!(
        host.fixture.permissions.get("uptime").copied(),
        Some(PermissionOutcome::Pending)
    );
    host.cycle_permission("uptime");
    assert_eq!(
        host.fixture.permissions.get("uptime").copied(),
        Some(PermissionOutcome::Granted)
    );

    host.activate_node("run-btn", Some("Refresh"))
        .expect("activate");
    let telemetry = host.telemetry_json();
    let blocked = telemetry["blocked_external_effects"]
        .as_array()
        .expect("blocked array");
    assert_eq!(blocked.len(), 1);
    assert_eq!(blocked[0], "process.run:sample:uptime");

    let trace = host.export_sanitized_trace().expect("export");
    validate_sanitized_trace_json(&trace).expect("sanitized");
    assert_eq!(
        host.instance()
            .expect("instance")
            .model()
            .as_record()
            .expect("record")
            .get("runs"),
        Some(&DesktopValue::Number(1.0))
    );
}

#[test]
fn mesh_tile_cache_bounds_dimensions_and_reuses_identical_tiles() {
    assert_eq!(clamp_physical_dim(320.0, 1.0), 320);
    assert_eq!(clamp_physical_dim(320.0, 2.0), 512);
    assert_eq!(clamp_physical_dim(0.0, 1.0), 1);

    let cache = MeshTileCache::new();
    let pts = vec![
        kylver_core::desktop_widgets::mesh::MeshPoint::new(
            0.0,
            0.0,
            kylver_core::desktop_widgets::color::Rgba::from_rgba8([255, 0, 0, 255]),
        ),
        kylver_core::desktop_widgets::mesh::MeshPoint::new(
            1.0,
            0.0,
            kylver_core::desktop_widgets::color::Rgba::from_rgba8([0, 255, 0, 255]),
        ),
        kylver_core::desktop_widgets::mesh::MeshPoint::new(
            0.0,
            1.0,
            kylver_core::desktop_widgets::color::Rgba::from_rgba8([0, 0, 255, 255]),
        ),
        kylver_core::desktop_widgets::mesh::MeshPoint::new(
            1.0,
            1.0,
            kylver_core::desktop_widgets::color::Rgba::from_rgba8([255, 255, 255, 255]),
        ),
    ];
    let grid = kylver_core::desktop_widgets::mesh::MeshGrid::new(2, 2, pts).expect("grid");

    let req = MeshTileRequest {
        grid: &grid,
        logical_size: (64.0, 64.0),
        scale: 1.0,
        opacity: 1.0,
        circle_mask: true,
    };
    assert!(cache.get_or_rasterize(req).is_some());
    assert!(cache.get_or_rasterize(req).is_some());
    assert_eq!(cache.raster_count(), 1);
}

#[test]
fn step_one_message_and_advance_time_follow_aligned_deadlines() {
    let tmp = TempDir::new().expect("tempdir");
    write_plugin(tmp.path(), TIDE_MANIFEST, TIDE_SCRIPT);

    let mut host = DesktopPreviewHost::new(DesktopPreviewInit {
        plugin_dir: tmp.path().to_path_buf(),
        plugin_id: "local.tide".to_owned(),
        tokens: SemanticTokens::dark_default(),
        active_preset: "kylver-dark".to_owned(),
        scale: 1.0,
    });

    assert_eq!(host.next_due_ms(), Some(1_000));
    host.step_one_message().expect("step 1");
    assert_eq!(host.now_ms(), 1_000);
    assert_eq!(host.next_due_ms(), Some(1_900));
    host.step_one_message().expect("step 2");
    assert_eq!(host.now_ms(), 1_900);
    assert_eq!(host.next_due_ms(), Some(2_000));
    host.step_one_message().expect("step 3");
    assert_eq!(host.now_ms(), 2_000);

    let ticks_before = host
        .timeline()
        .iter()
        .filter(|s| s.event_kind == "wall_clock_tick")
        .count();
    host.advance_time_ms(0).expect("zero advance");
    assert_eq!(host.now_ms(), 2_000);
    host.advance_time_ms(450).expect("sub-step advance");
    assert_eq!(host.now_ms(), 2_450);
    let ticks_after_sub = host
        .timeline()
        .iter()
        .filter(|s| s.event_kind == "wall_clock_tick")
        .count();
    assert_eq!(ticks_before, ticks_after_sub);

    host.advance_time_ms(3_000).expect("multi-step advance");
    assert_eq!(host.now_ms(), 5_450);
    let last = host.timeline().last().expect("last step");
    assert_eq!(last.event_kind, "wall_clock_tick");
    assert_eq!(last.skipped_samples, 2);
}

const TIMERS_MANIFEST: &str = r#"
id = "local.timers"
name = "Timers"
version = "1.0.0"
entry = "init.luau"
kinds = ["desktop"]
capabilities = ["ui", "timer", "config"]

[desktop]
api = 1
preferred_size = [240, 120]
min_size = [200, 100]

[defaults]
intensity = 0.8
"#;

const TIMERS_SCRIPT: &str = r##"
local function init(_ctx)
    return { every_count = 0, shots = 0 }, { { kind = "after", key = "boot", delay_ms = 500, tag = "Boot" } }
end
local function subscriptions(_m, _ctx)
    return { { kind = "every", key = "poll", interval_ms = 1000, tag = "Poll" } }
end
local function update(m, msg, _ctx)
    if msg.tag == "Boot" then
        return { every_count = m.every_count, shots = m.shots + 1 }, {}
    elseif msg.tag == "Poll" then
        return { every_count = m.every_count + 1, shots = m.shots }, {}
    end
    return m, {}
end
local function view(m, ctx)
    return {
        kind = "scene", key = "root", box = { 0, 0, 240, 120 },
        children = {
            { kind = "text", key = "t", x = 10, y = 10, text = tostring(m.every_count) .. ":" .. tostring(m.shots), color = ctx.theme.text.strong },
        },
    }
end
return { init = init, subscriptions = subscriptions, update = update, view = view }
"##;

#[test]
fn advance_time_fires_every_and_one_shot_timers_and_reload_preserves_fixture() {
    let tmp = TempDir::new().expect("tempdir");
    write_plugin(tmp.path(), TIMERS_MANIFEST, TIMERS_SCRIPT);

    let mut host = DesktopPreviewHost::new(DesktopPreviewInit {
        plugin_dir: tmp.path().to_path_buf(),
        plugin_id: "local.timers".to_owned(),
        tokens: SemanticTokens::dark_default(),
        active_preset: "kylver-dark".to_owned(),
        scale: 1.0,
    });
    assert_eq!(host.next_due_ms(), Some(500));
    host.advance_time_ms(500).expect("fire one-shot");
    let rec = host
        .instance()
        .expect("inst")
        .model()
        .as_record()
        .expect("rec");
    assert_eq!(rec.get("shots"), Some(&DesktopValue::Number(1.0)));
    assert_eq!(rec.get("every_count"), Some(&DesktopValue::Number(0.0)));

    host.advance_time_ms(600).expect("fire every");
    let rec = host
        .instance()
        .expect("inst")
        .model()
        .as_record()
        .expect("rec");
    assert_eq!(rec.get("every_count"), Some(&DesktopValue::Number(1.0)));

    host.set_wallpaper(kylver_plugin_preview::desktop::WallpaperBackdrop::Checker);
    host.fixture
        .settings
        .insert("intensity".to_owned(), DesktopValue::Number(0.4));
    let (diag, _msg) = host.reload(true);
    assert!(diag.is_none());
    assert_eq!(
        host.fixture.wallpaper,
        kylver_plugin_preview::desktop::WallpaperBackdrop::Checker
    );
    assert_eq!(
        host.fixture.settings.get("intensity"),
        Some(&DesktopValue::Number(0.4))
    );
}

#[test]
fn cli_rejects_unknown_wallpaper_and_helpers_build_real_shapes() {
    let err = kylver_plugin_preview::cli::parse_cli(vec![
        "/tmp/fake-plugin".to_owned(),
        "--wallpaper".to_owned(),
        "bogus".to_owned(),
    ]);
    assert!(err.is_err());

    let _checker = kylver_plugin_preview::desktop::scene_view::checker_shape(64.0, 64.0);
    let _poly = kylver_plugin_preview::desktop::scene_view::polyline_shape(
        100.0,
        100.0,
        &[[0.0, 10.0], [50.0, 20.0], [100.0, 5.0]],
        (rune::Color::srgba_u8(120, 200, 255, 255), 2.0),
    );
}
