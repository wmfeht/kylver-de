// SPDX-License-Identifier: MIT

use std::path::{Path, PathBuf};
use std::time::Duration;

use kylver_core::ChromeMode;
use kylver_plugin_preview::cli::{CliConfig, parse_cli};
use kylver_plugin_preview::detect::{DetectedKind, detect_plugin};
use kylver_plugin_preview::headless::run_headless;
use kylver_plugin_preview::host::{PreviewApp, PreviewBackend};
use kylver_plugin_preview::overlay::{
    apply_overlay_to_hub, auto_detect_overlay_path, deep_merge_json, load_overlay,
    parse_overlay_file, parse_overlay_value,
};
use kylver_plugin_preview::state::{
    PreviewAction, PreviewChromeState, PreviewEffect, PreviewUiState, update,
};
use kylver_plugin_preview::watcher::{PreviewWatcher, WatchEvent};
use kylver_services::{BarBackgroundMode, ServiceHub};
use kylver_shell_core::BarEdge;
use kylver_shell_harness::fixtures::{FixtureProfile, apply_fixture};
use kylver_tokens::ThemeTone;
use serde_json::{Value, json};
use tempfile::TempDir;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn bundled_ext(id: &str) -> PathBuf {
    repo_root().join("extensions").join(id)
}

fn bundled_decoration(name: &str) -> PathBuf {
    repo_root().join("decorations").join(name)
}

fn assert_valid_png(path: &Path) {
    let bytes = std::fs::read(path).expect("read rendered PNG");
    assert!(
        bytes.len() > 256,
        "PNG unexpectedly small: {} bytes",
        bytes.len()
    );
    assert!(
        bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "file is not a valid PNG"
    );
    let img = image::load_from_memory(&bytes).expect("decode PNG");
    assert!(img.width() > 0 && img.height() > 0);
}

#[test]
fn auto_detects_extension_and_decoration_and_rejects_invalid_dirs() {
    let ext = detect_plugin(&bundled_ext("kylver.audio")).expect("detect audio extension");
    assert_eq!(ext.kind, DetectedKind::ShellExtension);
    assert_eq!(ext.id, "kylver.audio");
    assert!(ext.entry_path.is_file());

    let deco = detect_plugin(&bundled_decoration("left")).expect("detect left decoration");
    assert_eq!(deco.kind, DetectedKind::ChromeDecoration);
    assert_eq!(deco.id, "kylver.left");
    assert!(deco.entry_path.is_file());

    let tmp = TempDir::new().expect("tempdir");
    assert!(detect_plugin(&tmp.path().join("missing")).is_err());
    assert!(detect_plugin(tmp.path()).is_err());

    let bad_file = tmp.path().join("not-a-dir");
    std::fs::write(&bad_file, "hi").expect("write file");
    assert!(detect_plugin(&bad_file).is_err());

    let bad_toml = tmp.path().join("bad-toml");
    std::fs::create_dir_all(&bad_toml).expect("mkdir");
    std::fs::write(bad_toml.join("manifest.toml"), "id = [broken").expect("write bad toml");
    assert!(detect_plugin(&bad_toml).is_err());

    let layout_dir = tmp.path().join("layout");
    std::fs::create_dir_all(&layout_dir).expect("mkdir");
    std::fs::write(
        layout_dir.join("manifest.toml"),
        "id = \"test.layout\"\nname = \"Layout\"\nkind = \"layout\"\nentry = \"layout.luau\"\n",
    )
    .expect("write layout manifest");
    let err = detect_plugin(&layout_dir).expect_err("layout should be rejected");
    assert!(err.to_string().contains("unsupported plugin kind"));
}

#[test]
fn deep_merge_overlay_json_and_toml_and_error_handling() {
    let mut base = json!({
        "pipewire": {
            "available": true,
            "sinks": [{"id": 1, "name": "old"}],
            "nested": {"a": 1, "b": 2}
        }
    });
    let patch = json!({
        "pipewire": {
            "sinks": [{"id": 9, "name": "new"}],
            "nested": {"b": 99, "c": 3}
        }
    });
    deep_merge_json(&mut base, &patch);
    assert_eq!(base["pipewire"]["available"], true);
    assert_eq!(base["pipewire"]["nested"], json!({"a": 1, "b": 99, "c": 3}));
    assert_eq!(base["pipewire"]["sinks"], json!([{"id": 9, "name": "new"}]));

    let tmp = TempDir::new().expect("tempdir");
    let json_path = tmp.path().join("preview.json");
    std::fs::write(
        &json_path,
        r#"{
            "fixture": "minimal",
            "clock": { "time_short": "23:59" },
            "events": [{ "name": "Pulse", "topic": "audio.changed", "payload": { "muted": true } }]
        }"#,
    )
    .expect("write preview.json");
    assert_eq!(
        auto_detect_overlay_path(tmp.path()),
        Some(json_path.clone())
    );
    let ov = load_overlay(tmp.path(), None)
        .expect("load auto json")
        .expect("overlay present");
    assert_eq!(ov.fixture, Some(FixtureProfile::Minimal));
    assert_eq!(ov.events.len(), 1);
    assert_eq!(ov.events[0].name, "Pulse");

    let hub = ServiceHub::offline();
    apply_fixture(&hub, FixtureProfile::Minimal, (1280.0, 800.0), 1.0);
    let applied = apply_overlay_to_hub(&hub, &ov).expect("apply overlay");
    assert_eq!(applied, vec!["clock".to_owned()]);
    assert_eq!(hub.snapshot().clock.time_short, "23:59");
    assert_eq!(hub.snapshot().clock.date_iso, "2026-12-10");

    let toml_path = tmp.path().join("custom.toml");
    std::fs::write(
        &toml_path,
        r#"
[chrome]
title = "Custom Chrome Title"
chrome_mode = "tab_strip"
width = 820.0
height = 360.0

[[events]]
name = "Notify"
topic = "notifications.added"
payload = { title = "Hello" }
"#,
    )
    .expect("write custom.toml");
    let explicit = load_overlay(tmp.path(), Some(&toml_path))
        .expect("load explicit toml")
        .expect("present");
    assert_eq!(
        explicit
            .chrome
            .as_ref()
            .and_then(|c| c.parsed_chrome_mode()),
        Some(ChromeMode::TabStrip)
    );
    assert_eq!(explicit.events[0].topic, "notifications.added");

    assert!(load_overlay(tmp.path(), Some(&tmp.path().join("nope.json"))).is_err());

    let bad_json = tmp.path().join("bad.json");
    std::fs::write(&bad_json, "{not-json").expect("write bad json");
    assert!(parse_overlay_file(&bad_json).is_err());

    let bad_toml = tmp.path().join("bad.toml");
    std::fs::write(&bad_toml, "[broken").expect("write bad toml");
    assert!(parse_overlay_file(&bad_toml).is_err());

    assert!(parse_overlay_value(json!({ "unknown_slice": {} }), None).is_err());
    assert!(
        parse_overlay_value(json!({ "events": [{ "name": "", "topic": "x" }] }), None).is_err()
    );
}

#[test]
fn state_reducer_handles_shared_extension_and_chrome_actions() {
    let mut ui = PreviewUiState::new(
        DetectedKind::ShellExtension,
        "test.ext".to_owned(),
        "Test Ext".to_owned(),
    );
    let effects = update(&mut ui, PreviewAction::SetPreset("tokyo-night".to_owned()));
    assert_eq!(
        effects,
        vec![PreviewEffect::ApplyTheme {
            preset: "tokyo-night",
            tone: ThemeTone::Default
        }]
    );

    let _ = update(&mut ui, PreviewAction::ToggleLightDark);
    assert_eq!(ui.active_preset(), "kylver-light");
    let _ = update(&mut ui, PreviewAction::ToggleLightDark);
    assert_eq!(ui.active_preset(), "tokyo-night");

    let _ = update(&mut ui, PreviewAction::CycleTone);
    assert_eq!(ui.tone, ThemeTone::Darker);
    let _ = update(&mut ui, PreviewAction::SetEdge(BarEdge::Bottom));
    assert_eq!(ui.edge, BarEdge::Bottom);
    let _ = update(&mut ui, PreviewAction::ToggleFloating);
    assert!(ui.floating);
    let _ = update(
        &mut ui,
        PreviewAction::SetBarBackground(BarBackgroundMode::Opaque),
    );
    assert_eq!(ui.bar_background, BarBackgroundMode::Opaque);

    let _ = update(&mut ui, PreviewAction::TogglePanel);
    assert!(ui.panel_open && !ui.modal_open);
    let _ = update(&mut ui, PreviewAction::ToggleModal);
    assert!(ui.modal_open && !ui.panel_open);

    let _ = update(&mut ui, PreviewAction::SetChromeMode(ChromeMode::TabStrip));
    assert_eq!(ui.chrome_mode, ChromeMode::TabStrip);
    let _ = update(
        &mut ui,
        PreviewAction::SetChromeState(PreviewChromeState::Urgent),
    );
    assert_eq!(ui.chrome_state, PreviewChromeState::Urgent);
    let _ = update(&mut ui, PreviewAction::SetTabCount(5));
    assert_eq!(ui.tab_count, 5);
    let _ = update(&mut ui, PreviewAction::ToggleHitOverlay);
    assert!(!ui.show_hit_overlay);
}

#[test]
fn headless_snap_and_tree_for_shell_extension() {
    let tmp = TempDir::new().expect("tempdir");
    let snap = tmp.path().join("ext.png");
    let tree = tmp.path().join("ext.json");
    let data = tmp.path().join("overlay.json");
    std::fs::write(
        &data,
        r#"{
            "pipewire": { "sinks": [{ "id": 40, "name": "demo", "description": "Demo Output", "volume": 0.7, "volume_pct": 70, "muted": false, "is_default": true, "state": "running" }] },
            "events": [{ "name": "Ping", "topic": "audio.updated", "payload": {} }]
        }"#,
    )
    .expect("write overlay");

    let args = vec![
        bundled_ext("kylver.audio").to_string_lossy().into_owned(),
        "--fixture".to_owned(),
        "rich".to_owned(),
        "--data".to_owned(),
        data.to_string_lossy().into_owned(),
        "--open-panel".to_owned(),
        "--embedded-fonts".to_owned(),
        "--size".to_owned(),
        "1280x800".to_owned(),
        "--snap".to_owned(),
        snap.to_string_lossy().into_owned(),
        "--tree".to_owned(),
        tree.to_string_lossy().into_owned(),
        "--settle".to_owned(),
    ];
    let cli = parse_cli(args).expect("parse cli").expect("config");
    run_headless(&cli).expect("run headless extension preview");

    assert_valid_png(&snap);
    let tree_json: Value =
        serde_json::from_slice(&std::fs::read(&tree).expect("read tree")).expect("parse tree");
    assert_eq!(tree_json["kylver_preview"]["plugin"]["kind"], "extension");
    assert_eq!(tree_json["kylver_preview"]["plugin"]["id"], "kylver.audio");
    assert_eq!(
        tree_json["kylver_preview"]["state"]["synthetic_events"],
        json!(["Ping"])
    );
    let elements = tree_json["elements"].as_array().expect("elements array");
    assert!(elements.iter().any(|e| e["key"] == "preview-toolbar"));
    assert!(elements.iter().any(|e| e["key"] == "preview-bar-layer"));
}

#[test]
fn headless_snap_tree_and_script_for_chrome_decoration() {
    let tmp = TempDir::new().expect("tempdir");
    let snap = tmp.path().join("chrome.png");
    let tree = tmp.path().join("chrome.json");
    let script = tmp.path().join("script.json");
    std::fs::write(
        &script,
        r#"[
            { "op": "click_key", "key": "toolbar-chrome-mode" },
            { "op": "move", "x": 360.0, "y": 240.0 }
        ]"#,
    )
    .expect("write script");

    let args = vec![
        bundled_decoration("left").to_string_lossy().into_owned(),
        "--chrome-mode".to_owned(),
        "titlebar".to_owned(),
        "--chrome-state".to_owned(),
        "urgent".to_owned(),
        "--tabs".to_owned(),
        "5".to_owned(),
        "--embedded-fonts".to_owned(),
        "--size".to_owned(),
        "1280x800".to_owned(),
        "--script".to_owned(),
        script.to_string_lossy().into_owned(),
        "--snap".to_owned(),
        snap.to_string_lossy().into_owned(),
        "--tree".to_owned(),
        tree.to_string_lossy().into_owned(),
    ];
    let cli = parse_cli(args).expect("parse cli").expect("config");
    run_headless(&cli).expect("run headless chrome preview");

    assert_valid_png(&snap);
    let tree_json: Value =
        serde_json::from_slice(&std::fs::read(&tree).expect("read tree")).expect("parse tree");
    assert_eq!(tree_json["kylver_preview"]["plugin"]["kind"], "decoration");
    assert_eq!(tree_json["kylver_preview"]["plugin"]["id"], "kylver.left");
    // Script clicked toolbar-chrome-mode once, advancing Titlebar -> TabStrip.
    assert_eq!(
        tree_json["kylver_preview"]["mode"]["chrome_mode"],
        "TabStrip"
    );
    assert!(
        tree_json["kylver_preview"]["mode"]["rule_count"]
            .as_u64()
            .unwrap_or(0)
            > 0
    );
    assert!(
        !tree_json["kylver_preview"]["mode"]["hit_zones"]
            .as_array()
            .expect("hit_zones")
            .is_empty()
    );
    let elements = tree_json["elements"].as_array().expect("elements array");
    assert!(elements.iter().any(|e| e["key"] == "preview-toolbar"));
    assert!(elements.iter().any(|e| e["key"] == "preview-chrome-window"));
}

#[test]
fn hot_reload_surfaces_inline_luau_diagnostics_and_recovers() {
    let tmp = TempDir::new().expect("tempdir");
    let deco_dir = tmp.path().join("my-deco");
    std::fs::create_dir_all(&deco_dir).expect("mkdir");
    std::fs::write(
        deco_dir.join("manifest.toml"),
        "id = \"test.deco\"\nname = \"Test Deco\"\nversion = \"0.1.0\"\nkind = \"decoration\"\nentry = \"decoration.luau\"\n",
    )
    .expect("write manifest");
    let valid_deco = r#"return { rules = {} }"#;
    let entry = deco_dir.join("decoration.luau");
    std::fs::write(&entry, valid_deco).expect("write valid deco");

    let cli = CliConfig {
        plugin_path: deco_dir.clone(),
        embedded_fonts: true,
        ..CliConfig::default()
    };
    let mut app = PreviewApp::from_cli(&cli).expect("init chrome preview");
    assert!(app.ui.diagnostic.is_none());

    let mut watcher = PreviewWatcher::new(&deco_dir, std::iter::empty()).expect("watcher");
    std::thread::sleep(Duration::from_millis(120));
    std::fs::write(&entry, "return { broken syntax !!!").expect("write broken deco");
    std::thread::sleep(Duration::from_millis(120));
    assert!(matches!(watcher.poll(), Some(WatchEvent::Reload(_))));

    app.reload_all();
    let diag = app
        .ui
        .diagnostic
        .as_ref()
        .expect("inline diagnostic expected");
    assert!(diag.stale, "should retain last valid compiled rules");
    assert!(!diag.message.is_empty());

    std::fs::write(&entry, valid_deco).expect("restore valid deco");
    app.reload_all();
    assert!(app.ui.diagnostic.is_none(), "error should clear after fix");
    assert!(matches!(app.backend, PreviewBackend::Chrome(_)));
}

#[test]
fn hot_reload_extension_captures_inline_error_and_recovers() {
    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("my-ext");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        "id = \"test.ext\"\nname = \"Test Ext\"\nversion = \"0.1.0\"\nentry = \"init.luau\"\nkinds = [\"bar\"]\ncapabilities = [\"ui\"]\n",
    )
    .expect("write manifest");
    let entry = ext_dir.join("init.luau");
    std::fs::write(
        &entry,
        "local M = {}\nfunction M.render_bar(_ctx)\n  return ui.text(\"ok\")\nend\nreturn M\n",
    )
    .expect("write valid ext");

    let cli = CliConfig {
        plugin_path: ext_dir.clone(),
        embedded_fonts: true,
        ..CliConfig::default()
    };
    let mut app = PreviewApp::from_cli(&cli).expect("init ext preview");
    assert!(app.ui.diagnostic.is_none());

    std::fs::write(&entry, "local M = { broken syntax").expect("write broken ext");
    app.reload_all();
    assert!(
        app.ui.diagnostic.is_some(),
        "syntax error must surface inline"
    );

    std::fs::write(
        &entry,
        "local M = {}\nfunction M.render_bar(_ctx)\n  return ui.text(\"fixed\")\nend\nreturn M\n",
    )
    .expect("restore valid ext");
    app.reload_all();
    assert!(
        app.ui.diagnostic.is_none(),
        "diagnostic should clear after recovery"
    );
}

#[test]
fn view_source_uses_theme_tokens_without_hardcoded_hex_colors() {
    let src = include_str!("../src/view.rs");
    for (idx, line) in src.lines().enumerate() {
        let has_hex = line
            .as_bytes()
            .windows(7)
            .any(|w| w[0] == b'#' && w[1..].iter().all(u8::is_ascii_hexdigit));
        assert!(
            !has_hex,
            "hardcoded hex color in view.rs:{}: {line}",
            idx + 1
        );
    }
}

#[test]
fn extension_preview_sandboxes_xdg_and_blocks_fs_and_network_stats() {
    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("sandbox-ext");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        "id = \"test.sandbox\"\nname = \"Sandbox\"\nversion = \"0.1.0\"\nentry = \"init.luau\"\nkinds = [\"bar\"]\ncapabilities = [\"ui\", \"fs\", \"network\"]\n",
    )
    .expect("write manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        "local M = {}\nfunction M.render_bar(_ctx)\n  return ui.text(\"ok\")\nend\nreturn M\n",
    )
    .expect("write init.luau");

    let cli = CliConfig {
        plugin_path: ext_dir,
        embedded_fonts: true,
        ..CliConfig::default()
    };
    let app = PreviewApp::from_cli(&cli).expect("init app");
    let PreviewBackend::Extension(ext) = app.backend else {
        panic!("expected extension backend");
    };
    use kylver_luau::{HostBridge, ServiceDomain};
    let xdg = ext.bridge.xdg_paths().expect("xdg_paths");
    assert!(xdg.home.starts_with("/nonexistent/"));
    let secret = tmp.path().join("secret.txt");
    std::fs::write(&secret, "private").expect("write secret");
    let s = secret.to_string_lossy().into_owned();
    assert!(ext.bridge.fs_read("test.sandbox", &s).is_err());
    assert!(
        ext.bridge
            .fs_write_atomic("test.sandbox", &s, b"x")
            .is_err()
    );
    assert!(ext.bridge.fs_exists("test.sandbox", &s).is_err());
    assert!(
        ext.bridge
            .service_call(
                "test.sandbox",
                ServiceDomain::Network,
                "stats",
                json!({ "iface": "lo" })
            )
            .is_err()
    );
}

#[test]
fn overlay_non_setter_and_config_are_not_reapplied_every_poll_tick() {
    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("tick-ext");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        "id = \"test.tick\"\nname = \"Tick\"\nversion = \"0.1.0\"\nentry = \"init.luau\"\nkinds = [\"bar\"]\ncapabilities = [\"ui\"]\n",
    )
    .expect("write manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        "local M = {}\nfunction M.render_bar(_ctx)\n  return ui.text(\"ok\")\nend\nreturn M\n",
    )
    .expect("write init.luau");
    let overlay_path = ext_dir.join("preview.json");
    std::fs::write(
        &overlay_path,
        r#"{
            "idle": { "stay_awake": true },
            "config": { "bar": { "floating": true } },
            "theme": { "tone": "darker" }
        }"#,
    )
    .expect("write overlay");

    let cli = CliConfig {
        plugin_path: ext_dir,
        embedded_fonts: true,
        ..CliConfig::default()
    };
    let mut app = PreviewApp::from_cli(&cli).expect("init app");
    let (stay_awake, floating) = match &app.backend {
        PreviewBackend::Extension(ext) => {
            let snap = ext.hub.snapshot();
            (snap.idle.stay_awake, snap.config.bar.floating)
        }
        PreviewBackend::Chrome(_) | PreviewBackend::Desktop(_) => panic!("expected extension"),
    };
    assert!(stay_awake);
    assert!(floating);
    let _ = app.poll_tick(0.05);
    if let PreviewBackend::Extension(ext) = &mut app.backend {
        ext.hub.patch_snapshot_slices(|s| {
            s.idle.stay_awake = false;
            vec![kylver_services::ServiceSlice::Idle]
        });
        let mut cfg = ext.hub.snapshot().config;
        cfg.bar.floating = false;
        ext.hub.set_config(cfg);
    }
    let _ = app.poll_tick(0.08);
    let rev_before = match &app.backend {
        PreviewBackend::Extension(ext) => ext.hub.snapshot().revision,
        PreviewBackend::Chrome(_) | PreviewBackend::Desktop(_) => panic!("expected extension"),
    };

    assert!(!app.poll_tick(0.1));
    assert!(!app.poll_tick(0.2));
    let (rev_after, stay_after, float_after) = match &app.backend {
        PreviewBackend::Extension(ext) => {
            let snap = ext.hub.snapshot();
            (
                snap.revision,
                snap.idle.stay_awake,
                snap.config.bar.floating,
            )
        }
        PreviewBackend::Chrome(_) | PreviewBackend::Desktop(_) => panic!("expected extension"),
    };
    assert_eq!(rev_before, rev_after);
    assert!(!stay_after);
    assert!(!float_after);
}

#[test]
fn initial_overlay_error_surfaces_and_reload_clears_deleted_overlay_and_renamed_id() {
    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("lifecycle-ext");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        "id = \"test.old\"\nname = \"Old\"\nversion = \"0.1.0\"\nentry = \"init.luau\"\nkinds = [\"bar\"]\ncapabilities = [\"ui\"]\n",
    )
    .expect("write manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        "local M = {}\nfunction M.render_bar(_ctx)\n  return ui.text(\"ok\")\nend\nreturn M\n",
    )
    .expect("write init.luau");
    let overlay_path = ext_dir.join("preview.json");
    std::fs::write(
        &overlay_path,
        r#"{ "theme": { "preset": "does-not-exist" }, "events": [{ "name": "Go", "topic": "x", "payload": {} }] }"#,
    )
    .expect("write bad overlay");

    let cli = CliConfig {
        plugin_path: ext_dir.clone(),
        embedded_fonts: true,
        ..CliConfig::default()
    };
    let mut app = PreviewApp::from_cli(&cli).expect("init app");
    assert!(app.ui.diagnostic.is_some());
    assert_eq!(app.ui.synthetic_events.len(), 1);

    std::fs::remove_file(&overlay_path).expect("delete overlay");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        "id = \"test.new\"\nname = \"New\"\nversion = \"0.1.0\"\nentry = \"init.luau\"\nkinds = [\"bar\"]\ncapabilities = [\"ui\"]\n",
    )
    .expect("rename ext id");
    app.reload_all();
    assert!(app.overlay_path.is_none());
    assert!(app.ui.synthetic_events.is_empty());
    assert!(app.ui.diagnostic.is_none());
    let PreviewBackend::Extension(ext) = app.backend else {
        panic!("expected extension");
    };
    assert_eq!(ext.ext_id(), "test.new");
    let ids: Vec<String> = ext
        .extensions
        .lock()
        .expect("lock")
        .list_extensions()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(ids, vec!["test.new".to_owned()]);
}

#[test]
fn overlay_guards_depth_non_object_snapshot_symlinks_and_connector_replacement() {
    let mut deep = json!(1);
    for _ in 0..40 {
        deep = json!({ "a": deep });
    }
    assert!(parse_overlay_value(deep, None).is_err());
    assert!(parse_overlay_value(json!({ "snapshot": "bad" }), None).is_err());

    let tmp = TempDir::new().expect("tempdir");
    let real = tmp.path().join("real.json");
    std::fs::write(&real, "{}").expect("write real");
    let link = tmp.path().join("preview.json");
    std::os::unix::fs::symlink(&real, &link).expect("symlink");
    assert!(auto_detect_overlay_path(tmp.path()).is_none());
    assert!(parse_overlay_file(&link).is_err());

    let hub = ServiceHub::offline();
    hub.monitors()
        .set_connector_info(kylver_services::DisplayBrightnessInfo::unavailable(
            "HDMI-1",
        ));
    let ov = parse_overlay_value(
        json!({
            "brightness_by_connector": {
                "DP-2": {
                    "connector": "",
                    "available": true,
                    "percent": 55,
                    "backend": { "kind": "unavailable" }
                }
            }
        }),
        None,
    )
    .expect("parse connector overlay");
    let _ = apply_overlay_to_hub(&hub, &ov).expect("apply overlay");
    let map = hub.snapshot().brightness_by_connector;
    assert!(!map.contains_key("HDMI-1"));
    assert!(map.contains_key("DP-2"));
}

#[test]
fn cli_rejects_conflicting_panel_modal_oversized_size_and_accepts_separator() {
    assert!(
        parse_cli(vec![
            "plugin".to_owned(),
            "--open-panel".to_owned(),
            "--open-modal".to_owned(),
        ])
        .is_err()
    );
    assert!(
        parse_cli(vec![
            "plugin".to_owned(),
            "--size".to_owned(),
            "99999x800".to_owned(),
        ])
        .is_err()
    );
    let parsed = parse_cli(vec!["--".to_owned(), "-weird-dir".to_owned()])
        .expect("parse with --")
        .expect("config");
    assert_eq!(parsed.plugin_path, PathBuf::from("-weird-dir"));
}

#[test]
fn script_rejects_nan_wait_and_propagates_unknown_action() {
    let tmp = TempDir::new().expect("tempdir");
    let nan_script = tmp.path().join("nan.json");
    std::fs::write(&nan_script, r#"[{ "op": "wait", "secs": -1.0 }]"#).expect("write");
    let nan_cli = CliConfig {
        plugin_path: bundled_decoration("left"),
        embedded_fonts: true,
        headless: kylver_plugin_preview::cli::HeadlessOptions {
            script: Some(nan_script),
            ..Default::default()
        },
        ..CliConfig::default()
    };
    assert!(run_headless(&nan_cli).is_err());

    let bad_action = tmp.path().join("bad.json");
    std::fs::write(&bad_action, r#"[{ "op": "action", "name": "no_such_op" }]"#).expect("write");
    let bad_cli = CliConfig {
        plugin_path: bundled_decoration("left"),
        embedded_fonts: true,
        headless: kylver_plugin_preview::cli::HeadlessOptions {
            script: Some(bad_action),
            ..Default::default()
        },
        ..CliConfig::default()
    };
    assert!(run_headless(&bad_cli).is_err());
}

#[test]
fn watcher_retains_debounced_paths_and_updates_extra_file() {
    let tmp = TempDir::new().expect("tempdir");
    let dir = tmp.path().join("ext");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let entry = dir.join("init.luau");
    std::fs::write(&entry, "return {}").expect("write entry");
    let extra_dir = tmp.path().join("extra");
    std::fs::create_dir_all(&extra_dir).expect("mkdir extra");
    let extra = extra_dir.join("data.json");
    std::fs::write(&extra, "{}").expect("write extra");

    let mut watcher = PreviewWatcher::new(&dir, vec![extra.clone()]).expect("watcher");
    std::thread::sleep(Duration::from_millis(120));
    std::fs::write(&entry, "return { a = 1 }").expect("touch entry");
    assert!(matches!(watcher.poll(), Some(WatchEvent::Reload(_))));

    std::fs::write(&extra, "{\"a\":1}").expect("touch extra immediately");
    assert!(watcher.poll().is_none());
    std::thread::sleep(Duration::from_millis(120));
    match watcher.poll() {
        Some(WatchEvent::Reload(paths)) => assert!(paths.contains(&extra)),
        other => panic!("expected retained reload including extra, got {other:?}"),
    }

    watcher.update_extra_file(&dir, Some(extra.clone()));
    std::thread::sleep(Duration::from_millis(120));
    std::fs::write(&extra, "{\"a\":2}").expect("touch extra after update");
    std::thread::sleep(Duration::from_millis(120));
    assert!(matches!(watcher.poll(), Some(WatchEvent::Reload(_))));
}

#[test]
fn chrome_hover_client_area_preserves_toolbar_state_and_default_active_tab_focused() {
    let tmp = TempDir::new().expect("tempdir");
    let deco_dir = tmp.path().join("deco");
    std::fs::create_dir_all(&deco_dir).expect("mkdir");
    std::fs::write(
        deco_dir.join("manifest.toml"),
        "id = \"test.deco\"\nname = \"Deco\"\nversion = \"0.1.0\"\nkind = \"decoration\"\nentry = \"decoration.luau\"\n",
    )
    .expect("write manifest");
    std::fs::write(deco_dir.join("decoration.luau"), "return { rules = {} }").expect("write");
    let ov = parse_overlay_value(
        json!({ "chrome": { "chrome_mode": "tab_strip", "tabs": [{ "title": "One" }] } }),
        None,
    )
    .expect("overlay");
    let host = kylver_plugin_preview::chrome::ChromePreviewHost::new(deco_dir, ov.chrome);
    let mut ui = PreviewUiState::new(
        DetectedKind::ChromeDecoration,
        "test.deco".to_owned(),
        "Deco".to_owned(),
    );
    ui.chrome_mode = ChromeMode::TabStrip;
    ui.chrome_state = PreviewChromeState::HoverClose;
    ui.pointer_hit_zone = Some(kylver_ssd::SsdHitZone::ClientArea);
    let tokens = kylver_tokens::SemanticTokens::dark_default();
    let snap = host.build_snapshot(&ui, &tokens, (1280.0, 720.0));
    assert_eq!(
        snap.spec.hovered_zone,
        Some(kylver_ssd::SsdHitZone::ButtonClose)
    );
    assert!(snap.spec.tabs[0].active);
    assert!(snap.spec.tabs[0].focused);
}

#[test]
fn overlay_parse_errors_survive_poll_tick_and_override_stale_semantic_errors() {
    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("parse-err-ext");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        "id = \"test.parse\"\nname = \"Parse\"\nversion = \"0.1.0\"\nentry = \"init.luau\"\nkinds = [\"bar\"]\ncapabilities = [\"ui\"]\n",
    )
    .expect("write manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        "local M = {}\nfunction M.render_bar(_ctx)\n  return ui.text(\"ok\")\nend\nreturn M\n",
    )
    .expect("write init.luau");

    let overlay_path = ext_dir.join("preview.json");
    std::fs::write(&overlay_path, "{broken").expect("write malformed overlay");

    let cli = CliConfig {
        plugin_path: ext_dir.clone(),
        embedded_fonts: true,
        ..CliConfig::default()
    };
    let mut app = PreviewApp::from_cli(&cli).expect("init app with malformed auto overlay");
    let startup_diag = app
        .ui
        .diagnostic
        .clone()
        .expect("startup overlay parse error expected");
    assert_eq!(startup_diag.kind, "Overlay error");

    let _ = app.poll_tick(0.05);
    let _ = app.poll_tick(0.10);
    assert_eq!(app.ui.diagnostic.as_ref(), Some(&startup_diag));

    std::fs::write(&overlay_path, "{}").expect("fix overlay");
    app.reload_all();
    let _ = app.poll_tick(0.15);
    assert!(app.ui.diagnostic.is_none());

    std::fs::write(
        &overlay_path,
        r#"{ "theme": { "preset": "does-not-exist" } }"#,
    )
    .expect("write semantic overlay error");
    let mut semantic_app = PreviewApp::from_cli(&cli).expect("init app with semantic error");
    let semantic_diag = semantic_app
        .ui
        .diagnostic
        .clone()
        .expect("semantic overlay error expected");
    assert!(semantic_diag.message.contains("does-not-exist"));

    std::fs::write(&overlay_path, "{broken").expect("break overlay syntax");
    semantic_app.reload_all();
    let reload_diag = semantic_app
        .ui
        .diagnostic
        .clone()
        .expect("reload parse error expected");
    assert_eq!(reload_diag.kind, "Overlay error");
    assert!(reload_diag.stale);
    assert!(!reload_diag.message.contains("does-not-exist"));

    let _ = semantic_app.poll_tick(0.05);
    assert_eq!(semantic_app.ui.diagnostic.as_ref(), Some(&reload_diag));

    std::fs::write(&overlay_path, "{}").expect("fix overlay again");
    semantic_app.reload_all();
    assert!(semantic_app.ui.diagnostic.is_none());
}
