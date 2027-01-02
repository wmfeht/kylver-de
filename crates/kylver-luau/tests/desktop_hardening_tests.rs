// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::fs;

use kylver_luau::desktop::{
    DesktopClock, DesktopContext, DesktopModuleBundle, DesktopThemeSnapshot, DesktopValue,
    DesktopWidgetInstance, QueuedEvent, SceneTrackState, validate_scene,
};
use kylver_luau::{ExtensionManifest, LuauError, compute_package_digest};
use kylver_tokens::{SemanticTokens, ThemeSnapshot};

fn test_ctx(unix_s: i64, time: &str) -> DesktopContext {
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

fn scene_with(child: DesktopValue) -> DesktopValue {
    DesktopValue::Record(BTreeMap::from([
        ("kind".into(), DesktopValue::String("scene".into())),
        ("key".into(), DesktopValue::String("root".into())),
        (
            "box".into(),
            DesktopValue::Array(vec![
                DesktopValue::Number(0.0),
                DesktopValue::Number(0.0),
                DesktopValue::Number(100.0),
                DesktopValue::Number(100.0),
            ]),
        ),
        ("children".into(), DesktopValue::Array(vec![child])),
    ]))
}

fn image_node(asset: &str) -> DesktopValue {
    DesktopValue::Record(BTreeMap::from([
        ("kind".into(), DesktopValue::String("image".into())),
        ("key".into(), DesktopValue::String("img".into())),
        ("asset".into(), DesktopValue::String(asset.into())),
        (
            "box".into(),
            DesktopValue::Array(vec![
                DesktopValue::Number(0.0),
                DesktopValue::Number(0.0),
                DesktopValue::Number(10.0),
                DesktopValue::Number(10.0),
            ]),
        ),
    ]))
}

#[test]
fn permissionless_mount_fails_closed_for_effects_and_services() {
    let src_effect = r#"
local function init() return {}, { { kind = "ipc.call", key = "c", rule = "any", tag = "Done" } } end
local function subscriptions() return {} end
local function update(m) return m, {} end
local function view() return { kind = "scene", key = "root", box = { 0, 0, 10, 10 }, children = {} } end
return { init = init, subscriptions = subscriptions, update = update, view = view }
"#;
    let b1 = DesktopModuleBundle::compile_from_source("test.fc1", src_effect).expect("compile");
    assert!(DesktopWidgetInstance::mount("fc1", b1, test_ctx(0, "0"), 0).is_err());

    let src_svc = r#"
local function init() return {}, {} end
local function subscriptions() return { { kind = "service", key = "cpu", source = "system.cpu", tag = "Cpu" } } end
local function update(m) return m, {} end
local function view() return { kind = "scene", key = "root", box = { 0, 0, 10, 10 }, children = {} } end
return { init = init, subscriptions = subscriptions, update = update, view = view }
"#;
    let b2 = DesktopModuleBundle::compile_from_source("test.fc2", src_svc).expect("compile");
    assert!(DesktopWidgetInstance::mount("fc2", b2, test_ctx(0, "0"), 0).is_err());
}

#[test]
fn pcall_cannot_bypass_interrupt_deadline() {
    let src = r#"
local function init()
    pcall(function() while true do end end)
    return { escaped = true }, {}
end
local function subscriptions() return {} end
local function update(m) return m, {} end
local function view() return { kind = "scene", key = "root", box = { 0, 0, 10, 10 }, children = {} } end
return { init = init, subscriptions = subscriptions, update = update, view = view }
"#;
    let bundle = DesktopModuleBundle::compile_from_source("test.pcall", src).expect("compile");
    assert!(matches!(
        bundle.eval_init(&test_ctx(0, "0").to_value()),
        Err(LuauError::InterruptTimeout { .. })
    ));
}

#[test]
fn rejects_jpeg_webp_bombs_and_active_svg_content() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("pkg");
    fs::create_dir_all(&root).expect("mkdir");

    let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08];
    jpg.extend_from_slice(&4096u16.to_be_bytes());
    jpg.extend_from_slice(&4096u16.to_be_bytes());
    jpg.extend_from_slice(&[0x03, 0x01, 0x11, 0x00]);
    fs::write(root.join("bomb.jpg"), &jpg).expect("jpg");

    let mut webp = Vec::from(&b"RIFF\x16\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00\x00\x00\x00\x00"[..]);
    webp.extend_from_slice(&[0xFF, 0x0F, 0x00, 0xFF, 0x0F, 0x00]);
    fs::write(root.join("bomb.webp"), &webp).expect("webp");

    fs::write(
        root.join("bad_script.svg"),
        "<svg><script>alert(1)</script></svg>",
    )
    .expect("svg1");
    fs::write(
        root.join("bad_href.svg"),
        "<svg><image href=\"https://evil.example/x.png\"/></svg>",
    )
    .expect("svg2");
    fs::write(
        root.join("bad_href_ws.svg"),
        "<svg><image href = \"https://evil.example/x.png\"/></svg>",
    )
    .expect("svg3");
    fs::write(
        root.join("bad_url.svg"),
        "<svg><rect style=\"fill:url(https://evil.example/p)\"/></svg>",
    )
    .expect("svg4");
    fs::write(
        root.join("bad_onclick.svg"),
        "<svg><rect onclick=\"alert(1)\"/></svg>",
    )
    .expect("svg5");

    for name in [
        "bomb.jpg",
        "bomb.webp",
        "bad_script.svg",
        "bad_href.svg",
        "bad_href_ws.svg",
        "bad_url.svg",
        "bad_onclick.svg",
    ] {
        assert!(
            validate_scene(&scene_with(image_node(name)), Some(&root)).is_err(),
            "expected '{name}' to be rejected"
        );
    }
}

const ATOMIC_TIMER_SCRIPT: &str = r#"
local function init()
    return { ok = true }, { { kind = "after", key = "shot", delay_ms = 500, tag = "Shot" } }
end
local function subscriptions(m)
    if m.too_many then
        return {
            { kind = "every", key = "t1", interval_ms = 1000, tag = "T" },
            { kind = "every", key = "t2", interval_ms = 1000, tag = "T" },
            { kind = "every", key = "t3", interval_ms = 1000, tag = "T" },
            { kind = "every", key = "t4", interval_ms = 1000, tag = "T" },
            { kind = "every", key = "t5", interval_ms = 1000, tag = "T" },
            { kind = "every", key = "t6", interval_ms = 1000, tag = "T" },
            { kind = "every", key = "t7", interval_ms = 1000, tag = "T" },
            { kind = "every", key = "t8", interval_ms = 1000, tag = "T" },
        }
    end
    return {
        { kind = "every", key = "poll", interval_ms = 1000, tag = "Poll" },
        { kind = "wall_clock", key = "clk", step_ms = 1000, tag = "Clk" },
    }
end
local function update(m, msg)
    if msg.tag == "Poll" then return { too_many = true }, {} end
    if msg.tag == "Clk" then error("fail clock") end
    return m, {}
end
local function view() return { kind = "scene", key = "root", box = { 0, 0, 10, 10 }, children = {} } end
return { init = init, subscriptions = subscriptions, update = update, view = view }
"#;

#[test]
fn combined_live_timer_limit_and_atomic_rollback_on_failed_update() {
    let bundle = DesktopModuleBundle::compile_from_source("test.atomic", ATOMIC_TIMER_SCRIPT)
        .expect("compile");
    let (mut inst, _) =
        DesktopWidgetInstance::mount("a1", bundle, test_ctx(10, "00:00:10"), 0).expect("mount");

    let poll_rev = inst.subscriptions().get("poll").expect("poll").revision;
    let due_before = inst.subscriptions().get("poll").expect("poll").next_due_ms;
    assert!(
        inst.dispatch_event(
            QueuedEvent::EveryTick {
                key: "poll".into(),
                revision: poll_rev,
                now_ms: 2_500
            },
            2_500,
        )
        .is_err()
    );
    assert_eq!(
        inst.subscriptions().get("poll").expect("poll").next_due_ms,
        due_before
    );

    let clk_rev = inst.subscriptions().get("clk").expect("clk").revision;
    let bad_clock = DesktopClock {
        unix_s: 99,
        time: "00:01:39".into(),
        weekday: "Fri".into(),
        date: "1 Jan".into(),
        timezone: Some("UTC".into()),
    };
    assert!(
        inst.dispatch_event(
            QueuedEvent::WallClockTick {
                key: "clk".into(),
                revision: clk_rev,
                clock: bad_clock
            },
            2_600,
        )
        .is_err()
    );
    assert_eq!(inst.context().clock.unix_s, 10);
}

#[test]
fn svg_implicit_segments_empty_tables_props_kind_and_delay() {
    let huge_d = format!("M{}", vec!["0 0"; 8_200].join(" "));
    let path_node = DesktopValue::Record(BTreeMap::from([
        ("kind".into(), DesktopValue::String("path".into())),
        ("key".into(), DesktopValue::String("p".into())),
        ("d".into(), DesktopValue::String(huge_d)),
    ]));
    assert!(validate_scene(&scene_with(path_node), None).is_err());

    let src = r##"
local function init() return { op = 0.0 }, {} end
local function subscriptions()
    return { { kind = "pointer", key = "pt", node = "b", events = {}, tag = "P" } }
end
local function update(m) return { op = 1.0 }, {} end
local function view(m)
    local b = desktop.button({ key = "b", kind = "rect", box = { 0, 0, 40, 30 }, label = "Hi", on_activate = { tag = "Go" } })
    assert(b.kind == "button", "props.kind must not override constructor")
    return {
        kind = "scene", key = "root", box = { 0, 0, 100, 100 },
        children = {
            b,
            { kind = "rect", key = "r", box = { 0, 0, 10, 10 }, opacity = m.op,
              stroke = { color = "#ffffff", width = 1, dash = {} },
              tween = { fields = { "opacity" }, ms = 1000, delay_ms = 200, ease = "linear" } },
        },
    }
end
return { init = init, subscriptions = subscriptions, update = update, view = view }
"##;
    let bundle = DesktopModuleBundle::compile_from_source("test.misc", src).expect("compile");
    let (mut inst, _) =
        DesktopWidgetInstance::mount("m1", bundle, test_ctx(0, "0"), 0).expect("mount");
    let mut tracks = SceneTrackState::default();
    tracks.sync_scene(inst.scene(), 0, false);
    inst.dispatch_event(
        QueuedEvent::Activate {
            node_key: "b".into(),
            tag: "Go".into(),
        },
        100,
    )
    .expect("activate");
    tracks.sync_scene(inst.scene(), 100, false);
    assert!((tracks.sample_opacity("r", 250, false).expect("delay") - 0.0).abs() < 1e-4);
    assert!((tracks.sample_opacity("r", 800, false).expect("mid") - 0.5).abs() < 1e-3);
}

#[test]
fn manifest_rejects_dot_and_double_slash_program_and_nul_ipc_arg() {
    let base = r#"
id = "local.p"
name = "P"
version = "1.0.0"
kinds = ["desktop"]
capabilities = ["ui", "process", "ipc"]
[desktop]
api = 1
preferred_size = [100, 100]
min_size = [50, 50]
[[permissions.process.run]]
id = "u"
program = "/usr/bin/./uptime"
trigger = "activate"
min_interval_ms = 100
timeout_ms = 500
max_output_bytes = 1024
[[permissions.ipc.call]]
id = "c"
target = "kylver.media"
action = "play-pause"
trigger = "activate"
min_interval_ms = 100
timeout_ms = 500
"#;
    assert!(ExtensionManifest::from_toml_str(base, std::path::Path::new("m.toml")).is_err());
    let dbl = base.replace("/usr/bin/./uptime", "/usr/bin//uptime");
    assert!(ExtensionManifest::from_toml_str(&dbl, std::path::Path::new("m.toml")).is_err());
    let nul_arg = base
        .replace("/usr/bin/./uptime", "/usr/bin/uptime")
        .replace(
            "action = \"play-pause\"",
            "action = \"play-pause\"\nargs = [\"a\\u0000b\"]",
        );
    assert!(ExtensionManifest::from_toml_str(&nul_arg, std::path::Path::new("m.toml")).is_err());
}

#[test]
fn change_binding_cannot_overwrite_tag_or_mismatch_include() {
    let slider = DesktopValue::Record(BTreeMap::from([
        ("kind".into(), DesktopValue::String("slider".into())),
        ("key".into(), DesktopValue::String("s".into())),
        ("label".into(), DesktopValue::String("Vol".into())),
        ("min".into(), DesktopValue::Number(0.0)),
        ("max".into(), DesktopValue::Number(1.0)),
        ("value".into(), DesktopValue::Number(0.5)),
        (
            "box".into(),
            DesktopValue::Array(vec![
                DesktopValue::Number(0.0),
                DesktopValue::Number(0.0),
                DesktopValue::Number(50.0),
                DesktopValue::Number(20.0),
            ]),
        ),
        (
            "on_change".into(),
            DesktopValue::Record(BTreeMap::from([
                ("tag".into(), DesktopValue::String("Vol".into())),
                ("include".into(), DesktopValue::String("tag".into())),
            ])),
        ),
    ]));
    assert!(validate_scene(&scene_with(slider), None).is_err());

    let src = r#"
local function init() return { calls = 0 }, {} end
local function subscriptions() return {} end
local function update(m) return { calls = m.calls + 1 }, {} end
local function view()
    return {
        kind = "scene", key = "root", box = { 0, 0, 100, 100 },
        children = {
            { kind = "slider", key = "s", label = "Vol", min = 0, max = 1, value = 0.5,
              box = { 0, 0, 50, 20 }, on_change = { tag = "Vol", include = "gain" } },
        },
    }
end
return { init = init, subscriptions = subscriptions, update = update, view = view }
"#;
    let bundle = DesktopModuleBundle::compile_from_source("test.chg", src).expect("compile");
    let (mut inst, _) =
        DesktopWidgetInstance::mount("c1", bundle, test_ctx(0, "0"), 0).expect("mount");
    inst.dispatch_event(
        QueuedEvent::Change {
            node_key: "s".into(),
            tag: "Vol".into(),
            include: Some("tag".into()),
            value: DesktopValue::String("Evil".into()),
        },
        10,
    )
    .expect("ignored");
    assert_eq!(
        inst.model()
            .as_record()
            .and_then(|m| m.get("calls"))
            .and_then(DesktopValue::as_f64),
        Some(0.0)
    );
}

#[cfg(unix)]
#[test]
fn rejects_symlink_to_device_and_non_utf8_filename() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let pkg = dir.path().join("pkg");
    fs::create_dir_all(&pkg).expect("mkdir");
    fs::write(pkg.join("manifest.toml"), "id='a'").expect("m");
    fs::write(pkg.join("init.luau"), "return {}").expect("i");
    let bad_name = OsStr::from_bytes(b"bad\xff.luau");
    fs::write(pkg.join(bad_name), "return {}").expect("non-utf8");
    assert!(compute_package_digest(&pkg).is_err());

    let pkg2 = dir.path().join("pkg2");
    fs::create_dir_all(&pkg2).expect("mkdir2");
    fs::write(pkg2.join("manifest.toml"), "id='a'").expect("m2");
    fs::write(pkg2.join("init.luau"), "return {}").expect("i2");
    std::os::unix::fs::symlink("/dev/null", pkg2.join("dev.luau")).expect("sym dev");
    assert!(compute_package_digest(&pkg2).is_err());
    assert!(DesktopModuleBundle::compile_from_dir("t", &pkg2, "init.luau").is_err());

    let pkg3 = dir.path().join("pkg3");
    fs::create_dir_all(&pkg3).expect("mkdir3");
    fs::write(pkg3.join("manifest.toml"), "id='a'").expect("m3");
    fs::write(pkg3.join("init.luau"), "return {}").expect("i3");
    let fifo = pkg3.join("pipe");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("mkfifo");
    assert!(status.success());
    std::os::unix::fs::symlink(&fifo, pkg3.join("pipe.luau")).expect("sym fifo");
    assert!(compute_package_digest(&pkg3).is_err());
    assert!(DesktopModuleBundle::compile_from_dir("t3", &pkg3, "init.luau").is_err());
}

const ONESHOT_SWAP_SCRIPT: &str = r#"
local function init()
    return { shots = 0, last = "" }, { { kind = "after", key = "s1", delay_ms = 100, tag = "Old" } }
end
local function subscriptions()
    return {
        { kind = "every", key = "t1", interval_ms = 1000, tag = "T" },
        { kind = "every", key = "t2", interval_ms = 1000, tag = "T" },
        { kind = "every", key = "t3", interval_ms = 1000, tag = "T" },
        { kind = "every", key = "t4", interval_ms = 1000, tag = "T" },
        { kind = "every", key = "t5", interval_ms = 1000, tag = "T" },
        { kind = "every", key = "t6", interval_ms = 1000, tag = "T" },
        { kind = "every", key = "t7", interval_ms = 1000, tag = "T" },
    }
end
local function update(m, msg)
    if msg.tag == "Swap" then
        return m, {
            { kind = "after", key = "s2", delay_ms = 200, tag = "New" },
            { kind = "cancel", key = "s1" },
        }
    elseif msg.tag == "Rearm" then
        return m, { { kind = "after", key = "s2", delay_ms = 200, tag = "Replaced" } }
    end
    return { shots = m.shots + 1, last = msg.tag }, {}
end
local function view()
    return {
        kind = "scene", key = "root", box = { 0, 0, 100, 100 },
        children = {
            { kind = "button", key = "swap", box = { 0, 0, 40, 20 }, label = "Swap", on_activate = { tag = "Swap" } },
            { kind = "button", key = "rearm", box = { 0, 25, 40, 20 }, label = "Rearm", on_activate = { tag = "Rearm" } },
        },
    }
end
return { init = init, subscriptions = subscriptions, update = update, view = view }
"#;

#[test]
fn stale_one_shot_rejected_and_paired_after_cancel_at_limit_succeeds() {
    let bundle = DesktopModuleBundle::compile_from_source("test.oneshot", ONESHOT_SWAP_SCRIPT)
        .expect("compile");
    let (mut inst, _) =
        DesktopWidgetInstance::mount("os1", bundle, test_ctx(0, "0"), 0).expect("mount");
    assert_eq!(inst.live_timer_count(), 8);

    // Swap while all 8 timer slots are occupied (After s2 listed before Cancel s1).
    inst.dispatch_event(
        QueuedEvent::Activate {
            node_key: "swap".into(),
            tag: "Swap".into(),
        },
        50,
    )
    .expect("swap at limit");
    assert!(inst.one_shots().contains_key("s2"));
    assert!(!inst.one_shots().contains_key("s1"));
    assert_eq!(inst.live_timer_count(), 8);

    // Fire s2, then replace it via Rearm before delivering the old OneShot event.
    let fired_old = inst.fire_due_one_shots(300);
    assert_eq!(fired_old.len(), 1);
    inst.dispatch_event(
        QueuedEvent::Activate {
            node_key: "rearm".into(),
            tag: "Rearm".into(),
        },
        310,
    )
    .expect("rearm");
    inst.dispatch_event(fired_old[0].clone(), 320)
        .expect("stale ignored");
    assert_eq!(
        inst.model()
            .as_record()
            .and_then(|m| m.get("shots"))
            .and_then(DesktopValue::as_f64),
        Some(0.0)
    );
}

const ONESHOT_LIFECYCLE_SCRIPT: &str = r#"
local function init()
    return { shots = 0, seq = 0, last = "" }, { { kind = "after", key = "s1", delay_ms = 50, tag = "Go" } }
end
local function subscriptions() return {} end
local function update(m, msg)
    if msg.tag == "Cancel" then
        return m, { { kind = "cancel", key = "s1" } }
    elseif msg.tag == "AfterThenCancel" then
        return m, { { kind = "after", key = "x", delay_ms = 100, tag = "X" }, { kind = "cancel", key = "x" } }
    elseif msg.tag == "CancelThenAfter" then
        return m, { { kind = "cancel", key = "x" }, { kind = "after", key = "x", delay_ms = 100, tag = "X2" } }
    elseif msg.tag == "ArmFail" then
        return m, { { kind = "after", key = "f", delay_ms = 50, tag = "Fail" } }
    elseif msg.tag == "Fail" then
        error("boom")
    elseif msg.tag == "ArmMany" then
        return { shots = m.shots, seq = m.seq + 1, last = m.last },
               { { kind = "after", key = "k" .. tostring(m.seq), delay_ms = 50, tag = "Go" } }
    end
    return { shots = m.shots + 1, seq = m.seq, last = msg.tag }, {}
end
local function view()
    local btns = {
        { kind = "button", key = "cancel", box = { 0, 0, 20, 20 }, label = "C", on_activate = { tag = "Cancel" } },
        { kind = "button", key = "ac", box = { 20, 0, 20, 20 }, label = "AC", on_activate = { tag = "AfterThenCancel" } },
        { kind = "button", key = "ca", box = { 40, 0, 20, 20 }, label = "CA", on_activate = { tag = "CancelThenAfter" } },
        { kind = "button", key = "af", box = { 60, 0, 20, 20 }, label = "AF", on_activate = { tag = "ArmFail" } },
        { kind = "button", key = "am", box = { 80, 0, 20, 20 }, label = "AM", on_activate = { tag = "ArmMany" } },
    }
    return { kind = "scene", key = "root", box = { 0, 0, 100, 100 }, children = btns }
end
return { init = init, subscriptions = subscriptions, update = update, view = view }
"#;

fn activate(inst: &mut DesktopWidgetInstance, key: &str, tag: &str, now_ms: u64) {
    inst.dispatch_event(
        QueuedEvent::Activate {
            node_key: key.into(),
            tag: tag.into(),
        },
        now_ms,
    )
    .expect("activate");
}

fn shots_count(inst: &DesktopWidgetInstance) -> Option<f64> {
    inst.model()
        .as_record()
        .and_then(|m| m.get("shots"))
        .and_then(DesktopValue::as_f64)
}

#[test]
fn one_shot_once_cancel_reload_and_last_write_wins() {
    let b =
        DesktopModuleBundle::compile_from_source("test.os2", ONESHOT_LIFECYCLE_SCRIPT).expect("c");
    let (mut inst, _) =
        DesktopWidgetInstance::mount("o2", b.clone(), test_ctx(0, "0"), 0).expect("m");

    let fired = inst.fire_due_one_shots(60);
    assert_eq!(fired.len(), 1);
    inst.dispatch_event(fired[0].clone(), 65).expect("once");
    inst.dispatch_event(fired[0].clone(), 66)
        .expect("dup ignored");
    assert_eq!(shots_count(&inst), Some(1.0));
    assert_eq!(inst.dispatched_one_shot_count(), 0);

    activate(&mut inst, "ca", "CancelThenAfter", 70);
    let rev1 = inst.one_shots().get("x").expect("x").revision;
    activate(&mut inst, "ca", "CancelThenAfter", 71);
    assert!(inst.one_shots().get("x").expect("x").revision > rev1);
    activate(&mut inst, "ac", "AfterThenCancel", 72);
    assert!(!inst.one_shots().contains_key("x"));

    activate(&mut inst, "ca", "CancelThenAfter", 75);
    let fired_c = inst.fire_due_one_shots(200);
    activate(&mut inst, "cancel", "Cancel", 205);
    inst.reload_candidate(b, None, 210).expect("reload");
    inst.dispatch_event(fired_c[0].clone(), 220)
        .expect("old gen ignored");
    assert_eq!(shots_count(&inst), Some(0.0));
}

#[test]
fn cancel_invalidates_already_dispatched_one_shot() {
    let b = DesktopModuleBundle::compile_from_source("test.os_cancel", ONESHOT_LIFECYCLE_SCRIPT)
        .expect("c");
    let (mut inst, _) = DesktopWidgetInstance::mount("oc", b, test_ctx(0, "0"), 0).expect("m");
    let fired = inst.fire_due_one_shots(60);
    assert_eq!(inst.dispatched_one_shot_count(), 1);
    activate(&mut inst, "cancel", "Cancel", 65);
    assert_eq!(inst.dispatched_one_shot_count(), 0);
    inst.dispatch_event(fired[0].clone(), 70)
        .expect("canceled ignored");
    assert_eq!(shots_count(&inst), Some(0.0));
}

#[test]
fn one_shot_retry_drain_drop_eviction_and_cap() {
    let b =
        DesktopModuleBundle::compile_from_source("test.os3", ONESHOT_LIFECYCLE_SCRIPT).expect("c");
    let (mut inst, _) = DesktopWidgetInstance::mount("o3", b, test_ctx(0, "0"), 0).expect("m");

    activate(&mut inst, "cancel", "Cancel", 5);
    activate(&mut inst, "af", "ArmFail", 10);
    let fail_ev = inst.fire_due_one_shots(100).pop().expect("fail ev");
    assert!(inst.dispatch_event(fail_ev.clone(), 110).is_err());
    assert_eq!(inst.dispatched_one_shot_count(), 1);
    inst.enqueue(fail_ev).expect("re-enqueue");
    assert!(inst.drain_next(120).expect("drained").is_err());
    assert_eq!(inst.dispatched_one_shot_count(), 0);

    let mut fired = Vec::new();
    for i in 0..40u64 {
        activate(&mut inst, "am", "ArmMany", 200 + i * 10);
        fired.extend(inst.fire_due_one_shots(300 + i * 10));
        assert!(inst.dispatched_one_shot_count() <= 32);
    }
    assert_eq!(inst.dispatched_one_shot_count(), 32);
    let evicted = [fired[0].clone(), fired[7].clone()];
    for ev in evicted {
        inst.dispatch_event(ev, 700).expect("evicted ignored");
    }
    assert_eq!(shots_count(&inst), Some(0.0));
    inst.dispatch_event(fired[8].clone(), 710).expect("k8 ok");
    inst.dispatch_event(fired[10].clone(), 720).expect("k10 ok");
    assert_eq!(shots_count(&inst), Some(2.0));
}

#[test]
fn evicted_one_shot_clears_dispatched_entry() {
    let b =
        DesktopModuleBundle::compile_from_source("test.os4", ONESHOT_LIFECYCLE_SCRIPT).expect("c");
    let (mut inst, _) = DesktopWidgetInstance::mount("o4", b, test_ctx(0, "0"), 0).expect("m");
    let shot = inst.fire_due_one_shots(60).pop().expect("shot");
    inst.enqueue(shot).expect("enqueue shot");
    assert_eq!(inst.dispatched_one_shot_count(), 1);
    for _ in 0..31 {
        inst.enqueue(QueuedEvent::Activate {
            node_key: "cancel".into(),
            tag: "Cancel".into(),
        })
        .expect("fill queue");
    }
    inst.enqueue(QueuedEvent::PointerDiscrete {
        key: "p".into(),
        revision: 1,
        kind: "release",
        x: 0.0,
        y: 0.0,
    })
    .expect("release evicts shot");
    assert_eq!(inst.dispatched_one_shot_count(), 0);
}
