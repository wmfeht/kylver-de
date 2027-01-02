// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::fs;

use kylver_luau::desktop::{
    DesktopClock, DesktopContext, DesktopModuleBundle, DesktopThemeSnapshot, DesktopValue,
    DesktopWidgetInstance, QueuedEvent, validate_scene,
};
use kylver_tokens::{SemanticTokens, ThemeSnapshot};

const LIFE_SCRIPT: &str = r#"
local function init()
    return { ticks = 0, missed = -1, fired = 0, ctx_events = 0 },
           { { kind = "after", key = "hide", delay_ms = 500, tag = "Hide" } }
end
local function subscriptions()
    return {
        { kind = "every", key = "poll", interval_ms = 1000, tag = "Poll" },
        { kind = "context_changed", key = "theme", fields = { "theme" }, tag = "ThemeChanged" },
    }
end
local function update(m, msg)
    if msg.tag == "Poll" then
        return { ticks = m.ticks + 1, missed = msg.missed, fired = m.fired, ctx_events = m.ctx_events }, {}
    elseif msg.tag == "Hide" then
        return { ticks = m.ticks, missed = m.missed, fired = m.fired + 1, ctx_events = m.ctx_events }, {}
    elseif msg.tag == "ThemeChanged" then
        return { ticks = m.ticks, missed = m.missed, fired = m.fired, ctx_events = m.ctx_events + 1 }, {}
    elseif msg.tag == "Boom" then
        error("kaboom")
    end
    return m, {}
end
local function view()
    return {
        kind = "scene", key = "root", box = { 0, 0, 100, 100 },
        children = {
            { kind = "button", key = "boom", box = { 0, 0, 40, 30 }, label = "Boom", on_activate = { tag = "Boom" } },
        },
    }
end
return { init = init, subscriptions = subscriptions, update = update, view = view }
"#;

fn test_context(unix_s: i64, time: &str) -> DesktopContext {
    let snap = ThemeSnapshot {
        tokens: SemanticTokens::dark_default(),
        revision: 1,
        active_preset: "everfjord".to_owned(),
        wallpaper_config: Default::default(),
    };
    DesktopContext {
        clock: DesktopClock {
            unix_s,
            time: time.to_owned(),
            weekday: "Fri".to_owned(),
            date: "1 Jan".to_owned(),
            timezone: Some("UTC".to_owned()),
        },
        theme: DesktopThemeSnapshot::from_snapshot(&snap),
        settings: BTreeMap::new(),
        bounds: [0.0, 0.0, 100.0, 100.0],
        scale: 1.0,
        locale: "en-US".to_owned(),
        permissions: BTreeMap::new(),
        snapshots: BTreeMap::new(),
    }
}

fn scene_with_children(children: Vec<DesktopValue>) -> DesktopValue {
    DesktopValue::Record(BTreeMap::from([
        ("kind".to_owned(), DesktopValue::String("scene".to_owned())),
        ("key".to_owned(), DesktopValue::String("root".to_owned())),
        ("box".to_owned(), box4(100.0, 100.0)),
        ("children".to_owned(), DesktopValue::Array(children)),
    ]))
}

fn box4(w: f64, h: f64) -> DesktopValue {
    DesktopValue::Array(vec![
        DesktopValue::Number(0.0),
        DesktopValue::Number(0.0),
        DesktopValue::Number(w),
        DesktopValue::Number(h),
    ])
}

fn button_node(key: &str, tf: Option<DesktopValue>) -> DesktopValue {
    let mut map = BTreeMap::from([
        ("kind".to_owned(), DesktopValue::String("button".to_owned())),
        ("key".to_owned(), DesktopValue::String(key.to_owned())),
        ("label".to_owned(), DesktopValue::String("Btn".to_owned())),
        ("box".to_owned(), box4(40.0, 30.0)),
    ]);
    if let Some(t) = tf {
        map.insert("transform".to_owned(), t);
    }
    DesktopValue::Record(map)
}

fn model_num(inst: &DesktopWidgetInstance, key: &str) -> Option<f64> {
    inst.model()
        .as_record()
        .and_then(|m| m.get(key))
        .and_then(DesktopValue::as_f64)
}

#[test]
fn scene_rejects_interactive_under_animated_transform_and_conflicts() {
    let anim_src = r#"
local function init() return {}, {} end
local function subscriptions() return {} end
local function update(m) return m, {} end
local function view()
    return desktop.scene({
        key = "root", box = { 0, 0, 200, 200 },
        children = { desktop.group({
            key = "spin", tween = { fields = { "transform.rotate_deg" }, ms = 500 },
            children = { desktop.button({ key = "b", box = { 10, 10, 80, 40 }, label = "Bad" }) },
        }) },
    })
end
return { init = init, subscriptions = subscriptions, update = update, view = view }
"#;
    let bundle = DesktopModuleBundle::compile_from_source("test.anim", anim_src).expect("compile");
    assert!(DesktopWidgetInstance::mount("bad", bundle, test_context(0, "0"), 0).is_err());

    let kf = |offset, value| {
        DesktopValue::Record(BTreeMap::from([
            ("offset".to_owned(), DesktopValue::Number(offset)),
            ("value".to_owned(), DesktopValue::Number(value)),
        ]))
    };
    let conflict = DesktopValue::Record(BTreeMap::from([
        ("kind".to_owned(), DesktopValue::String("rect".to_owned())),
        ("key".to_owned(), DesktopValue::String("r".to_owned())),
        ("box".to_owned(), box4(10.0, 10.0)),
        (
            "tween".to_owned(),
            DesktopValue::Record(BTreeMap::from([
                (
                    "fields".to_owned(),
                    DesktopValue::Array(vec![DesktopValue::String("opacity".to_owned())]),
                ),
                ("ms".to_owned(), DesktopValue::Number(200.0)),
            ])),
        ),
        (
            "loop".to_owned(),
            DesktopValue::Record(BTreeMap::from([
                ("key".to_owned(), DesktopValue::String("lp".to_owned())),
                (
                    "field".to_owned(),
                    DesktopValue::String("opacity".to_owned()),
                ),
                ("period_ms".to_owned(), DesktopValue::Number(1000.0)),
                ("rest".to_owned(), DesktopValue::Number(0.5)),
                (
                    "keyframes".to_owned(),
                    DesktopValue::Array(vec![kf(0.0, 0.2), kf(1.0, 0.8)]),
                ),
            ])),
        ),
    ]));
    assert!(validate_scene(&scene_with_children(vec![conflict]), None).is_err());
}

#[test]
fn scene_rejects_rotated_control_duplicate_keys_and_bad_assets() {
    assert!(
        validate_scene(
            &scene_with_children(vec![button_node("dup", None), button_node("dup", None)]),
            None
        )
        .is_err()
    );
    let rot = DesktopValue::Record(BTreeMap::from([(
        "rotate_deg".to_owned(),
        DesktopValue::Number(15.0),
    )]));
    assert!(
        validate_scene(
            &scene_with_children(vec![button_node("rot", Some(rot))]),
            None
        )
        .is_err()
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("pkg");
    fs::create_dir_all(&root).expect("mkdir");
    let mut bad_png = Vec::from(&b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR"[..]);
    bad_png.extend_from_slice(&4096u32.to_be_bytes());
    bad_png.extend_from_slice(&4096u32.to_be_bytes());
    fs::write(root.join("huge.png"), &bad_png).expect("huge png");

    let img = |asset: &str| {
        DesktopValue::Record(BTreeMap::from([
            ("kind".to_owned(), DesktopValue::String("image".to_owned())),
            ("key".to_owned(), DesktopValue::String("img".to_owned())),
            ("asset".to_owned(), DesktopValue::String(asset.to_owned())),
            ("box".to_owned(), box4(10.0, 10.0)),
        ]))
    };
    assert!(validate_scene(&scene_with_children(vec![img("huge.png")]), Some(&root)).is_err());
    assert!(validate_scene(&scene_with_children(vec![img("bad.gif")]), Some(&root)).is_err());
    assert!(
        validate_scene(
            &scene_with_children(vec![img("../escape.png")]),
            Some(&root)
        )
        .is_err()
    );
}

#[test]
fn local_require_works_and_rejects_escapes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pkg = dir.path().join("pkg");
    let outside = dir.path().join("outside.luau");
    fs::create_dir_all(&pkg).expect("mkdir");
    fs::write(&outside, "return { secret = 1 }\n").expect("outside");
    fs::write(pkg.join("helper.luau"), "return { value = 42 }\n").expect("helper");
    fs::write(
        pkg.join("init.luau"),
        r#"
local h = require("helper")
local function init()
    assert(not pcall(function() return require("../outside") end))
    assert(not pcall(function() return require("/etc/passwd") end))
    return { v = h.value }, {}
end
local function subscriptions() return {} end
local function update(m) return m, {} end
local function view()
    return {
        kind = "scene", key = "root", box = { 0, 0, 100, 100 },
        children = {
            { kind = "button", key = "boom", box = { 0, 0, 40, 30 }, label = "Boom", on_activate = { tag = "Boom" } },
        },
    }
end
return { init = init, subscriptions = subscriptions, update = update, view = view }
"#,
    )
    .expect("init");
    let bundle =
        DesktopModuleBundle::compile_from_dir("test.req", &pkg, "init.luau").expect("compile");
    let (inst, _) =
        DesktopWidgetInstance::mount("r1", bundle, test_context(0, "0"), 0).expect("mount");
    assert_eq!(model_num(&inst, "v"), Some(42.0));

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, pkg.join("link.luau")).expect("symlink");
        assert!(DesktopModuleBundle::compile_from_dir("test.sym", &pkg, "init.luau").is_err());
    }
}

#[test]
fn every_missed_count_context_refresh_and_visibility() {
    let bundle =
        DesktopModuleBundle::compile_from_source("test.life", LIFE_SCRIPT).expect("compile");
    let (mut inst, _) =
        DesktopWidgetInstance::mount("l1", bundle, test_context(0, "00:00:00"), 0).expect("mount");

    let poll_rev = inst.subscriptions().get("poll").expect("poll").revision;
    let orig_anchor = inst.subscriptions().get("poll").expect("poll").anchor_ms;
    inst.dispatch_event(
        QueuedEvent::EveryTick {
            key: "poll".to_owned(),
            revision: poll_rev,
            now_ms: 3_400,
        },
        3_400,
    )
    .expect("every tick");
    assert_eq!(model_num(&inst, "missed"), Some(2.0));
    assert_eq!(
        inst.subscriptions().get("poll").expect("poll").next_due_ms,
        4_000
    );

    let mut next_ctx = test_context(4, "00:00:04");
    next_ctx.theme.revision = "2".to_owned();
    inst.dispatch_event(
        QueuedEvent::ContextRefresh {
            context: Box::new(next_ctx),
        },
        3_500,
    )
    .expect("refresh");
    assert_eq!(
        inst.subscriptions().get("poll").expect("poll").anchor_ms,
        orig_anchor
    );
    assert_eq!(model_num(&inst, "ctx_events"), Some(1.0));

    inst.set_visible(false, 3_600, None);
    inst.set_visible(true, 4_000, None);
    assert!(inst.take_snap_pending());
    assert!(inst.one_shots().is_empty());
    assert!(inst.drain_next(4_000).expect("queued one-shot").is_ok());
    assert_eq!(model_num(&inst, "fired"), Some(1.0));
}

#[test]
fn reload_atomic_swap_and_quarantine_after_three_faults() {
    let bundle =
        DesktopModuleBundle::compile_from_source("test.life", LIFE_SCRIPT).expect("compile");
    let (mut inst, _) =
        DesktopWidgetInstance::mount("l2", bundle, test_context(0, "00:00:00"), 0).expect("mount");

    let bad = DesktopModuleBundle::compile_from_source("test.life", "return {}").expect("bad");
    assert!(inst.reload_candidate(bad, None, 100).is_err());
    assert_eq!(inst.generation(), 1);

    let good = DesktopModuleBundle::compile_from_source("test.life", LIFE_SCRIPT).expect("good");
    assert_eq!(
        inst.reload_candidate(good, None, 200)
            .expect("ok")
            .generation,
        2
    );

    for i in 0..3u64 {
        let _ = inst.dispatch_event(
            QueuedEvent::Activate {
                node_key: "boom".to_owned(),
                tag: "Boom".to_owned(),
            },
            1_000 + i * 100,
        );
    }
    assert!(inst.is_quarantined());
}

const FRAME_PTR_SCRIPT: &str = r#"
local function init() return { frames = 0, last_dt = -1 }, {} end
local function subscriptions()
    return {
        { kind = "frames", key = "anim", max_hz = 60, purpose = "decorative", tag = "Frame" },
        { kind = "pointer", key = "ptr", node = "btn", events = { "move", "enter", "leave" }, tag = "Ptr" },
    }
end
local function update(m, msg)
    if msg.tag == "Frame" then
        return { frames = m.frames + 1, last_dt = msg.dt_ms }, {}
    end
    return m, {}
end
local function view()
    return {
        kind = "scene", key = "root", box = { 0, 0, 100, 100 },
        children = { { kind = "button", key = "btn", box = { 0, 0, 50, 30 }, label = "Ok" } },
    }
end
return { init = init, subscriptions = subscriptions, update = update, view = view }
"#;

#[test]
fn frame_clamping_and_decorative_gate() {
    let bundle =
        DesktopModuleBundle::compile_from_source("test.frame", FRAME_PTR_SCRIPT).expect("compile");
    let (mut inst, _) =
        DesktopWidgetInstance::mount("fr1", bundle, test_context(0, "0"), 0).expect("mount");
    let rev = inst.subscriptions().get("anim").expect("anim").revision;

    inst.dispatch_event(
        QueuedEvent::FrameSample {
            key: "anim".into(),
            revision: rev,
            now_ms: 100,
        },
        100,
    )
    .expect("first");
    assert_eq!(model_num(&inst, "last_dt"), Some(0.0));
    inst.dispatch_event(
        QueuedEvent::FrameSample {
            key: "anim".into(),
            revision: rev,
            now_ms: 500,
        },
        500,
    )
    .expect("clamped");
    assert_eq!(model_num(&inst, "last_dt"), Some(50.0));

    let mut reduced = test_context(1, "1");
    reduced.theme.motion.animations_enabled = false;
    reduced.theme.revision = "rm".to_owned();
    inst.dispatch_event(
        QueuedEvent::ContextRefresh {
            context: Box::new(reduced),
        },
        600,
    )
    .expect("reduced");
    inst.dispatch_event(
        QueuedEvent::FrameSample {
            key: "anim".into(),
            revision: rev,
            now_ms: 700,
        },
        700,
    )
    .expect("gated");
    assert_eq!(model_num(&inst, "frames"), Some(2.0));
}

#[test]
fn queue_coalescing_preserves_discrete_releases() {
    let bundle =
        DesktopModuleBundle::compile_from_source("test.frame", FRAME_PTR_SCRIPT).expect("compile");
    let (mut inst, _) =
        DesktopWidgetInstance::mount("fr2", bundle, test_context(0, "0"), 0).expect("mount");
    let ptr_rev = inst.subscriptions().get("ptr").expect("ptr").revision;
    for i in 0..50 {
        inst.enqueue(QueuedEvent::PointerMove {
            key: "ptr".into(),
            revision: ptr_rev,
            x: i as f32,
            y: 0.0,
        })
        .expect("coalesce");
    }
    assert_eq!(inst.queued_len(), 1);
    inst.enqueue(QueuedEvent::PointerDiscrete {
        key: "ptr".into(),
        revision: ptr_rev,
        kind: "release",
        x: 5.0,
        y: 5.0,
    })
    .expect("release");
    assert_eq!(inst.queued_len(), 2);
}
