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
