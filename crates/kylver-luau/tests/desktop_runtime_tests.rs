// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_luau::LuauError;
use kylver_luau::desktop::{
    DesktopClock, DesktopContext, DesktopModuleBundle, DesktopThemeSnapshot, DesktopValue,
    DesktopWidgetInstance, MAX_VALUE_DEPTH, QueuedEvent, SceneTrackState, decode_luau_value,
};
use kylver_tokens::{SemanticTokens, ThemeSnapshot};
use mlua::Lua;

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

fn test_context(unix_s: i64, time: &str) -> DesktopContext {
    let mut tokens = SemanticTokens::dark_default();
    tokens.typography.sans = "FiraCode Nerd Font".to_owned();
    tokens.typography.mono = "FiraCode Nerd Font".to_owned();
    tokens.typography.base_size = 12.0;
    tokens.motion.animations_enabled = true;
    let snap = ThemeSnapshot {
        tokens,
        revision: 1,
        active_preset: "everfjord".to_owned(),
        wallpaper_config: Default::default(),
    };
    let settings = BTreeMap::from([("intensity".to_owned(), DesktopValue::Number(1.0))]);
    DesktopContext {
        clock: DesktopClock {
            unix_s,
            time: time.to_owned(),
            weekday: "Fri".to_owned(),
            date: "1 Jan".to_owned(),
            timezone: Some("UTC".to_owned()),
        },
        theme: DesktopThemeSnapshot::from_snapshot(&snap),
        settings,
        bounds: [0.0, 0.0, 320.0, 320.0],
        scale: 1.0,
        locale: "en-US".to_owned(),
        permissions: BTreeMap::new(),
        snapshots: BTreeMap::new(),
    }
}

struct TideReplay {
    models: Vec<DesktopValue>,
    center_1450: (f32, f32),
    fade_deadline: u64,
    opacity_4400: f32,
    opacity_7400: f32,
    timers: usize,
}

fn send_tick(inst: &mut DesktopWidgetInstance, tracks: &mut SceneTrackState, sec: u64) {
    let now_ms = sec * 1_000;
    let time_str = if sec < 4 {
        format!("18:42:{}", 56 + sec)
    } else {
        format!("18:43:{:02}", sec - 4)
    };
    let revision = inst.subscriptions().get("seconds").expect("timer").revision;
    let clock = DesktopClock {
        unix_s: BASE_UNIX + sec as i64,
        time: time_str,
        weekday: "Fri".to_owned(),
        date: "1 Jan".to_owned(),
        timezone: Some("UTC".to_owned()),
    };
    inst.dispatch_event(
        QueuedEvent::WallClockTick {
            key: "seconds".to_owned(),
            revision,
            clock,
        },
        now_ms,
    )
    .expect("tick");
    tracks.sync_scene(inst.scene(), now_ms, false);
}

fn toggle_at(inst: &mut DesktopWidgetInstance, tracks: &mut SceneTrackState, now_ms: u64) {
    inst.dispatch_event(
        QueuedEvent::Activate {
            node_key: "mode".to_owned(),
            tag: "Toggle".to_owned(),
        },
        now_ms,
    )
    .expect("toggle");
    tracks.sync_scene(inst.scene(), now_ms, false);
}

fn run_tide_replay() -> TideReplay {
    let bundle =
        DesktopModuleBundle::compile_from_source("local.tide", TIDE_SCRIPT).expect("compile");
    let (mut inst, _) =
        DesktopWidgetInstance::mount("tide-1", bundle, test_context(BASE_UNIX, "18:42:56"), 0)
            .expect("mount");
    let mut tracks = SceneTrackState::default();
    tracks.sync_scene(inst.scene(), 0, false);

    let mut replay = TideReplay {
        models: vec![inst.model().clone()],
        center_1450: (0.0, 0.0),
        fade_deadline: 0,
        opacity_4400: 0.0,
        opacity_7400: 0.0,
        timers: 0,
    };
    for sec in 1..=10u64 {
        send_tick(&mut inst, &mut tracks, sec);
        replay.models.push(inst.model().clone());
        match sec {
            1 => {
                let p = tracks
                    .meshes
                    .get("sea")
                    .expect("sea")
                    .sample(1_450, false)
                    .point(1, 1);
                replay.center_1450 = (p.x, p.y);
            }
            3 => {
                toggle_at(&mut inst, &mut tracks, 3_500);
                replay.models.push(inst.model().clone());
            }
            4 => {
                replay.fade_deadline = tracks.opacity.get("sea").expect("opacity").deadline_ms();
                replay.opacity_4400 = tracks.sample_opacity("sea", 4_400, false).expect("op 4.4s");
            }
            6 => {
                toggle_at(&mut inst, &mut tracks, 6_500);
                replay.models.push(inst.model().clone());
            }
            7 => {
                replay.opacity_7400 = tracks.sample_opacity("sea", 7_400, false).expect("op 7.4s");
            }
            _ => {}
        }
    }
    replay.timers = inst.live_timer_count();
    replay
}

#[test]
fn tide_clock_replay_matches_spec_and_is_deterministic() {
    let r1 = run_tide_replay();
    let r2 = run_tide_replay();

    assert_eq!(r1.models, r2.models);
    assert_eq!(r1.center_1450, r2.center_1450);
    assert_eq!(r1.fade_deadline, r2.fade_deadline);
    assert_eq!(r1.opacity_4400, r2.opacity_4400);
    assert_eq!(r1.opacity_7400, r2.opacity_7400);
    assert_eq!(r1.timers, 1);

    assert!((r1.center_1450.0 - 0.6536).abs() < 0.002);
    assert!((r1.center_1450.1 - 0.5636).abs() < 0.002);
    assert_eq!(r1.fade_deadline, 4_400);
    assert!((r1.opacity_4400 - 0.35).abs() < 0.001);
    assert!((r1.opacity_7400 - 1.0).abs() < 0.001);
}

#[test]
fn stateful_module_upvalue_cannot_leak_across_turns() {
    let src = r##"
local leaked = 0
local function init() leaked += 1; return { count = leaked }, {} end
local function subscriptions() return {} end
local function update() leaked += 1; return { count = leaked }, {} end
local function view(m)
    return {
        kind = "scene", key = "root", box = { 0, 0, 100, 100 },
        children = {
            { kind = "text", key = "t", x = 10, y = 10, text = tostring(m.count), color = "#ffffff" },
            { kind = "button", key = "b", box = { 0, 0, 40, 30 }, label = "Bump", on_activate = { tag = "Bump" } },
        },
    }
end
return { init = init, subscriptions = subscriptions, update = update, view = view }
"##;
    let bundle = DesktopModuleBundle::compile_from_source("test.stateful", src).expect("compile");
    let (mut inst, _) =
        DesktopWidgetInstance::mount("s1", bundle, test_context(0, "00:00:00"), 0).expect("mount");
    inst.dispatch_event(
        QueuedEvent::Activate {
            node_key: "b".to_owned(),
            tag: "Bump".to_owned(),
        },
        10,
    )
    .expect("update");
    assert_eq!(
        inst.model()
            .as_record()
            .and_then(|m| m.get("count"))
            .and_then(DesktopValue::as_f64),
        Some(1.0)
    );
}

#[test]
fn theme_and_model_are_recursively_frozen_and_forbidden_globals_absent() {
    let src = r##"
local function init(ctx)
    assert(os == nil and io == nil and coroutine == nil and debug == nil and shell == nil)
    assert(math.random == nil and math.randomseed == nil)
    local ok = pcall(function() ctx.theme.text.accent = "#000000" end)
    assert(not ok, "ctx.theme must be frozen")
    return { ok = true }, {}
end
local function subscriptions() return {} end
local function update(m, _, ctx)
    local ok_m = pcall(function() m.ok = false end)
    local ok_t = pcall(function() ctx.theme.text.accent = "#000000" end)
    assert(not ok_m and not ok_t)
    return m, {}
end
local function view()
    return desktop.scene({
        key = "root", box = { 0, 0, 100, 100 },
        children = { desktop.button({ key = "b", box = { 0, 0, 50, 30 }, label = "Hi", on_activate = { tag = "Ping" } }) },
    })
end
return { init = init, subscriptions = subscriptions, update = update, view = view }
"##;
    let bundle = DesktopModuleBundle::compile_from_source("test.sandbox", src).expect("compile");
    let (mut inst, _) =
        DesktopWidgetInstance::mount("f1", bundle, test_context(0, "00:00:00"), 0).expect("mount");
    inst.dispatch_event(
        QueuedEvent::Activate {
            node_key: "b".to_owned(),
            tag: "Ping".to_owned(),
        },
        10,
    )
    .expect("update");
}

#[test]
fn value_decoder_rejects_cycles_metatables_mixed_tables_nan_and_depth() {
    let lua = Lua::new();
    let cyc = lua.create_table().expect("tbl");
    cyc.set("self", cyc.clone()).expect("set");
    assert!(decode_luau_value(mlua::Value::Table(cyc), 1024, "m").is_err());

    let mt_tbl = lua.create_table().expect("tbl");
    let _ = mt_tbl.set_metatable(Some(lua.create_table().expect("mt")));
    assert!(decode_luau_value(mlua::Value::Table(mt_tbl), 1024, "m").is_err());

    let mixed = lua.create_table().expect("tbl");
    mixed.set(1, "a").expect("set");
    mixed.set("k", "b").expect("set");
    assert!(decode_luau_value(mlua::Value::Table(mixed), 1024, "m").is_err());

    assert!(decode_luau_value(mlua::Value::Number(f64::NAN), 1024, "m").is_err());
    assert!(decode_luau_value(mlua::Value::Number(f64::INFINITY), 1024, "m").is_err());

    let mut deep = lua.create_table().expect("root");
    for _ in 0..=MAX_VALUE_DEPTH {
        let next = lua.create_table().expect("inner");
        next.set("c", deep).expect("wrap");
        deep = next;
    }
    assert!(decode_luau_value(mlua::Value::Table(deep), 65_536, "m").is_err());
}

#[test]
fn interrupt_guard_halts_infinite_loop() {
    let src = r#"
local function init() while true do end end
return { init = init, subscriptions = function() return {} end, update = function(m) return m, {} end, view = function() return {} end }
"#;
    let bundle = DesktopModuleBundle::compile_from_source("test.loop", src).expect("compile");
    assert!(matches!(
        bundle.eval_init(&test_context(0, "0").to_value()),
        Err(LuauError::InterruptTimeout { .. })
    ));
}
