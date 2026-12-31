// SPDX-License-Identifier: MIT

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::JoinHandle;

use kylver_protocol::ipc::{
    ControlRequest, ControlResponse, OutputSummary, ThemeCommand, WallpaperCommand,
};
use kylver_services::ServicePaths;
use kylver_settings::host::{KylverSettingsHost, LiveSettingsHost};
use kylver_tokens::{
    MonitorSelector, OutputWallpaperEntry, ThemeStore, ThemeWallpaperSelection, WallpaperFit,
    WallpaperMode, WallpaperState,
};
use rune::ElementInfo;
use tempfile::TempDir;

use super::*;

struct WallpaperFixture {
    _tmp: TempDir,
    state_path: PathBuf,
    sock_path: PathBuf,
    host: LiveSettingsHost,
}

struct ExpectedOutput<'a> {
    connector: &'a str,
    path: &'a str,
    fit: WallpaperFit,
}

struct ExpectedSet<'a> {
    path: &'a str,
    fit: &'a str,
    output: Option<&'a str>,
    mode: Option<&'a str>,
}

fn setup_fixture(mode: WallpaperMode, with_images: bool, use_sock: bool) -> WallpaperFixture {
    let tmp = tempfile::tempdir().expect("tempdir");
    let theme_path = tmp.path().join("theme.toml");
    let state_path = tmp.path().join("wallpapers.toml");
    let sock_path = tmp.path().join(if use_sock {
        "control.sock"
    } else {
        "none.sock"
    });
    std::fs::write(&theme_path, "preset = \"nord\"\n").expect("write theme.toml");

    let store = ThemeStore::load_from_paths_full(
        None,
        Some(theme_path.clone()),
        Vec::new(),
        Some(state_path.clone()),
        Vec::new(),
    );
    store
        .persist_user_wallpaper_mode("nord", mode)
        .expect("mode");
    if with_images {
        seed_fixture_wallpapers(&store);
    }

    let paths = ServicePaths {
        user_theme: Some(theme_path),
        state_dir: Some(tmp.path().to_path_buf()),
        ..ServicePaths::offline()
    };
    let host = LiveSettingsHost::with_service_paths(paths, None, sock_path.clone(), None);
    WallpaperFixture {
        _tmp: tmp,
        state_path,
        sock_path,
        host,
    }
}

fn seed_fixture_wallpapers(store: &ThemeStore) {
    store
        .persist_user_wallpaper("nord", Some("/wp/default.png"), Some(WallpaperFit::Cover))
        .expect("default");
    store
        .persist_user_span_wallpaper("nord", Some("/wp/span.png"), Some(WallpaperFit::Cover))
        .expect("span");
    store
        .persist_user_output_wallpaper(
            "nord",
            MonitorSelector::by_connector("DP-1"),
            Some("/wp/dp1.png"),
            Some(WallpaperFit::Cover),
        )
        .expect("dp1");
}

fn spawn_mock_ipc(sock_path: &PathBuf, count: usize) -> JoinHandle<Vec<ControlRequest>> {
    let status_payload = json!({
        "outputs": [
            { "name": "DP-1", "path": "/wp/dp1.png", "fit": "cover", "source": "override" },
            { "name": "DP-2", "path": "/wp/default.png", "fit": "cover", "source": "fallback" },
            { "name": "DP-3", "path": null, "fit": "cover", "source": "fallback" },
            { "name": "HDMI-A-1", "path": "/wp/default.png", "fit": "cover", "source": "mirror", "mirror_of": "DP-2" },
            { "name": "DP-4", "path": "/wp/span.png", "fit": "cover", "source": "span" }
        ]
    });
    let listener = UnixListener::bind(sock_path).expect("bind mock ipc socket");
    std::thread::spawn(move || {
        let mut received = Vec::new();
        for _ in 0..count {
            let (mut stream, _) = listener.accept().expect("accept client");
            let mut line = String::new();
            BufReader::new(stream.try_clone().expect("clone"))
                .read_line(&mut line)
                .expect("read request");
            let req: ControlRequest = serde_json::from_str(line.trim()).expect("parse request");
            let resp = match &req {
                ControlRequest::Wallpaper {
                    command: WallpaperCommand::Get,
                } => ControlResponse::ok_data("status", status_payload.clone()),
                _ => ControlResponse::ok("applied"),
            };
            received.push(req);
            let encoded = serde_json::to_string(&resp).expect("serialize");
            stream.write_all(encoded.as_bytes()).expect("write resp");
            stream.write_all(b"\n").expect("write newline");
        }
        received
    })
}

fn load_entry(fx: &WallpaperFixture) -> ThemeWallpaperSelection {
    WallpaperState::load_from_file(&fx.state_path)
        .get("nord")
        .cloned()
        .expect("nord entry")
}

fn output_entry<'a>(
    entry: &'a ThemeWallpaperSelection,
    connector: &str,
) -> Option<&'a OutputWallpaperEntry> {
    entry
        .outputs
        .iter()
        .find(|o| o.monitor.connector_name.as_deref() == Some(connector))
}

fn assert_output(entry: &ThemeWallpaperSelection, expected: ExpectedOutput<'_>) {
    let found = output_entry(entry, expected.connector).expect("expected output entry");
    assert_eq!(
        (found.path.as_str(), found.fit),
        (expected.path, expected.fit)
    );
}

fn assert_wallpaper_set(req: &ControlRequest, expected: ExpectedSet<'_>) {
    match req {
        ControlRequest::Wallpaper {
            command:
                WallpaperCommand::Set {
                    path,
                    fit,
                    output,
                    mode,
                },
        } => {
            assert_eq!(
                (
                    path.as_str(),
                    fit.as_deref(),
                    output.as_deref(),
                    mode.as_deref(),
                ),
                (
                    expected.path,
                    Some(expected.fit),
                    expected.output,
                    expected.mode,
                )
            );
        }
        other => panic!("expected WallpaperCommand::Set, got {other:?}"),
    }
}

fn live_elements(rt: &Panel) -> Vec<ElementInfo> {
    rt.runtime()
        .elements()
        .into_iter()
        .filter(|el| !el.exiting)
        .collect()
}

fn find_key<'a>(elements: &'a [ElementInfo], key: &str) -> &'a ElementInfo {
    elements
        .iter()
        .find(|el| el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element `{key}`"))
}

fn has_text(elements: &[ElementInfo], needle: &str) -> bool {
    elements.iter().any(|e| e.text.as_deref() == Some(needle))
}

fn make_output(spec: ExpectedOutput<'_>, source: &str) -> OutputSummary {
    OutputSummary {
        name: spec.connector.to_owned(),
        enabled: true,
        wallpaper: Some(spec.path.to_owned()),
        wallpaper_fit: Some(spec.fit),
        wallpaper_source: Some(source.to_owned()),
        ..OutputSummary::default()
    }
}

fn setup_per_monitor_ui() -> (Arc<InMemorySettingsHost>, Panel) {
    let (host, mut rt) = open_page(SettingsPage::Appearance);
    let outputs = [
        (
            ExpectedOutput {
                connector: "eDP-1",
                path: "/wp/shared.png",
                fit: WallpaperFit::Cover,
            },
            "fallback",
        ),
        (
            ExpectedOutput {
                connector: "DP-1",
                path: "/wp/dp1.png",
                fit: WallpaperFit::Stretch,
            },
            "override",
        ),
        (
            ExpectedOutput {
                connector: "DP-2",
                path: "/wp/shared.png",
                fit: WallpaperFit::Cover,
            },
            "fallback",
        ),
    ];
    for (spec, source) in outputs {
        host.upsert_display_output(make_output(spec, source));
    }
    host.set_wallpaper_config(ThemeWallpaperSelection {
        mode: WallpaperMode::PerMonitor,
        path: "/wp/shared.png".to_owned(),
        fit: WallpaperFit::Cover,
        cleared: false,
        span: None,
        lockscreen: None,
        outputs: vec![OutputWallpaperEntry {
            monitor: MonitorSelector::by_connector("DP-1"),
            path: "/wp/dp1.png".to_owned(),
            fit: WallpaperFit::Stretch,
        }],
    });
    let _ = rt.update_state(|s, _| {
        s.refresh_from_host();
        s.search_query.replace_text("wallpaper");
        true
    });
    assert!(rt.inspect_state(|s| s.page_matches_search(SettingsPage::Appearance)));
    let _ = rt.update_state(|s, _| {
        s.search_query.clear();
        true
    });
    step_expect_frame(&mut rt, "per monitor default");
    (host, rt)
}

fn assert_inheriting_controls(els: &[ElementInfo]) {
    assert!(has_text(els, "Uses default"));
    assert_eq!(
        find_key(els, "appearance-wallpaper-customize")
            .label
            .as_deref(),
        Some("Customize this display")
    );
    assert!(
        els.iter()
            .all(|e| e.key.as_deref() != Some("appearance-wallpaper-fit-0"))
    );
    assert!(find_key(els, "appearance-wallpaper-clear").disabled);
}

#[test]
fn live_settings_host_offline_per_monitor_preserves_default_and_peers() {
    let fx = setup_fixture(WallpaperMode::PerMonitor, true, false);
    fx.host
        .set_wallpaper_fit(
            WallpaperMode::PerMonitor,
            Some("DP-1"),
            WallpaperFit::Contain,
        )
        .expect("dp1 fit");
    fx.host
        .set_wallpaper_fit(
            WallpaperMode::PerMonitor,
            Some("DP-2"),
            WallpaperFit::Center,
        )
        .expect("dp2 override fit");

    let entry = load_entry(&fx);
    assert_eq!(
        (entry.path.as_str(), entry.fit, entry.outputs.len()),
        ("/wp/default.png", WallpaperFit::Cover, 2)
    );
    assert_output(
        &entry,
        ExpectedOutput {
            connector: "DP-1",
            path: "/wp/dp1.png",
            fit: WallpaperFit::Contain,
        },
    );
    assert_output(
        &entry,
        ExpectedOutput {
            connector: "DP-2",
            path: "/wp/default.png",
            fit: WallpaperFit::Center,
        },
    );
    assert!(output_entry(&entry, "DP-3").is_none());
}

fn assert_entry_state(
    fx: &WallpaperFixture,
    expected_fit: WallpaperFit,
    expected_span_fit: WallpaperFit,
) {
    let entry = load_entry(fx);
    assert_eq!(
        (
            entry.path.as_str(),
            entry.fit,
            entry.outputs.len(),
            entry.span_image(),
        ),
        (
            "/wp/default.png",
            expected_fit,
            1,
            Some(("/wp/span.png", expected_span_fit)),
        )
    );
    assert_output(
        &entry,
        ExpectedOutput {
            connector: "DP-1",
            path: "/wp/dp1.png",
            fit: WallpaperFit::Cover,
        },
    );
}

#[test]
fn live_settings_host_offline_span_default_same_and_clear_preserve_overrides() {
    let fx = setup_fixture(WallpaperMode::PerMonitor, true, false);
    fx.host
        .set_wallpaper_fit(WallpaperMode::Span, None, WallpaperFit::Stretch)
        .expect("span fit");
    assert_entry_state(&fx, WallpaperFit::Cover, WallpaperFit::Stretch);

    fx.host
        .set_wallpaper_fit(WallpaperMode::PerMonitor, None, WallpaperFit::Stretch)
        .expect("explicit default fit");
    assert_entry_state(&fx, WallpaperFit::Stretch, WallpaperFit::Stretch);

    fx.host
        .set_wallpaper_fit(WallpaperMode::Same, None, WallpaperFit::Contain)
        .expect("same mode fit");
    assert_entry_state(&fx, WallpaperFit::Contain, WallpaperFit::Stretch);

    fx.host.clear_wallpaper().expect("clear default");
    let after_clear = load_entry(&fx);
    assert_eq!(
        (
            after_clear.mode,
            after_clear.path.is_empty(),
            after_clear.outputs.len(),
        ),
        (WallpaperMode::PerMonitor, true, 1)
    );
}

#[test]
fn live_settings_host_offline_missing_image_preserves_default() {
    let fx = setup_fixture(WallpaperMode::PerMonitor, false, false);
    assert!(
        fx.host
            .set_wallpaper_fit(
                WallpaperMode::PerMonitor,
                Some("DP-2"),
                WallpaperFit::Center,
            )
            .is_err()
    );
    let entry = load_entry(&fx);
    assert_eq!((entry.fit, entry.outputs.len()), (WallpaperFit::Cover, 0));
}

#[test]
fn appearance_per_monitor_uses_default_and_customize_preserves_other_displays() {
    let (host, mut rt) = setup_per_monitor_ui();
    let els = live_elements(&rt);
    assert_eq!(
        find_key(&els, "appearance-wallpaper-target-0")
            .label
            .as_deref(),
        Some("Default")
    );
    assert!(has_text(&els, "Shared default"));

    click_control(&mut rt, "appearance-wallpaper-fit-1", "default Contain");
    let outputs = host.load_displays().outputs;
    assert_eq!(
        (
            host.theme_snapshot().wallpaper_config.fit,
            outputs[0].wallpaper_fit,
            outputs[1].wallpaper_fit,
            outputs[2].wallpaper_fit,
        ),
        (
            WallpaperFit::Contain,
            Some(WallpaperFit::Contain),
            Some(WallpaperFit::Stretch),
            Some(WallpaperFit::Contain),
        )
    );

    click_control(&mut rt, "appearance-wallpaper-target-1", "select eDP-1");
    assert_inheriting_controls(&live_elements(&rt));

    click_control(&mut rt, "appearance-wallpaper-customize", "customize eDP-1");
    let els = live_elements(&rt);
    assert!(has_text(&els, "Custom override"));
    assert!(!find_key(&els, "appearance-wallpaper-clear").disabled);

    let _ = rt.update_state(|_, tx| {
        tx.scroll_into_view_in("settings-page-scroll", "appearance-wallpaper-fit-3");
        true
    });
    rt.runtime_mut().settle_all();
    rt.mark_dirty();
    step_expect_frame(&mut rt, "scroll wallpaper fit into view");
    click_control(&mut rt, "appearance-wallpaper-fit-3", "eDP-1 Center");
    assert_after_edp_customize(&host);

    let _ = rt.update_state(|_, tx| {
        tx.scroll_into_view_in("settings-page-scroll", "appearance-wallpaper-clear");
        true
    });
    rt.runtime_mut().settle_all();
    rt.mark_dirty();
    step_expect_frame(&mut rt, "scroll wallpaper clear into view");
    click_control(&mut rt, "appearance-wallpaper-clear", "revert eDP-1");
    assert!(has_text(&live_elements(&rt), "Uses default"));
    assert_eq!(host.theme_snapshot().wallpaper_config.outputs.len(), 1);
}

fn assert_after_edp_customize(host: &InMemorySettingsHost) {
    let snap = host.theme_snapshot();
    assert_eq!(
        (
            snap.wallpaper_config.path.as_str(),
            snap.wallpaper_config.fit,
        ),
        ("/wp/shared.png", WallpaperFit::Contain)
    );
    assert_output(
        &snap.wallpaper_config,
        ExpectedOutput {
            connector: "eDP-1",
            path: "/wp/shared.png",
            fit: WallpaperFit::Center,
        },
    );
    assert_output(
        &snap.wallpaper_config,
        ExpectedOutput {
            connector: "DP-1",
            path: "/wp/dp1.png",
            fit: WallpaperFit::Stretch,
        },
    );
    let outputs = host.load_displays().outputs;
    assert_eq!(
        (
            outputs[2].wallpaper_source.as_deref(),
            outputs[2].wallpaper_fit,
        ),
        (Some("fallback"), Some(WallpaperFit::Contain))
    );
}

#[test]
fn live_settings_host_ipc_sets_named_monitor_targets() {
    let fx = setup_fixture(WallpaperMode::PerMonitor, true, true);
    let server = spawn_mock_ipc(&fx.sock_path, 4);

    fx.host
        .set_wallpaper_fit(
            WallpaperMode::PerMonitor,
            Some("DP-2"),
            WallpaperFit::Center,
        )
        .expect("inheriting output creates override");
    fx.host
        .set_wallpaper_fit(
            WallpaperMode::PerMonitor,
            Some("DP-1"),
            WallpaperFit::Contain,
        )
        .expect("overridden output updates override");

    let received = server.join().expect("ipc server thread");
    assert_wallpaper_set(
        &received[1],
        ExpectedSet {
            path: "/wp/default.png",
            fit: "center",
            output: Some("DP-2"),
            mode: None,
        },
    );
    assert_wallpaper_set(
        &received[3],
        ExpectedSet {
            path: "/wp/dp1.png",
            fit: "contain",
            output: Some("DP-1"),
            mode: None,
        },
    );
    assert_eq!(load_entry(&fx).fit, WallpaperFit::Cover);
}

#[test]
fn live_settings_host_ipc_sets_default_same_and_span_targets() {
    let fx = setup_fixture(WallpaperMode::PerMonitor, true, true);
    let server = spawn_mock_ipc(&fx.sock_path, 3);

    fx.host
        .set_wallpaper_fit(WallpaperMode::PerMonitor, None, WallpaperFit::Stretch)
        .expect("explicit default");
    assert_entry_state(&fx, WallpaperFit::Stretch, WallpaperFit::Cover);

    fx.host
        .set_wallpaper_fit(WallpaperMode::Same, None, WallpaperFit::Contain)
        .expect("same mode");
    assert_entry_state(&fx, WallpaperFit::Contain, WallpaperFit::Cover);

    fx.host
        .set_wallpaper_fit(WallpaperMode::Span, None, WallpaperFit::Center)
        .expect("span mode");
    assert_entry_state(&fx, WallpaperFit::Contain, WallpaperFit::Center);

    let received = server.join().expect("ipc server thread");
    assert!(matches!(
        &received[0],
        ControlRequest::Theme {
            command: ThemeCommand::Reload
        }
    ));
    assert!(matches!(
        &received[1],
        ControlRequest::Theme {
            command: ThemeCommand::Reload
        }
    ));
    assert_wallpaper_set(
        &received[2],
        ExpectedSet {
            path: "/wp/span.png",
            fit: "center",
            output: None,
            mode: Some("span"),
        },
    );
}

#[test]
fn live_settings_host_ipc_rejects_invalid_targets() {
    let fx = setup_fixture(WallpaperMode::PerMonitor, true, true);
    let server = spawn_mock_ipc(&fx.sock_path, 4);

    for bad_target in ["DP-3", "HDMI-A-1", "DP-9", "DP-4"] {
        assert!(
            fx.host
                .set_wallpaper_fit(
                    WallpaperMode::PerMonitor,
                    Some(bad_target),
                    WallpaperFit::Center,
                )
                .is_err(),
            "expected error for {bad_target}"
        );
    }

    let received = server.join().expect("ipc server thread");
    assert_eq!(received.len(), 4);
    assert_eq!(load_entry(&fx).fit, WallpaperFit::Cover);
}

#[test]
fn live_settings_host_span_fit_inheriting_default_reloads_theme_without_materializing_span() {
    let fx = setup_fixture(WallpaperMode::Span, false, true);
    let store = ThemeStore::load_from_paths_full(
        None,
        Some(fx._tmp.path().join("theme.toml")),
        Vec::new(),
        Some(fx.state_path.clone()),
        Vec::new(),
    );
    store
        .persist_user_wallpaper("nord", Some("/wp/default.png"), Some(WallpaperFit::Cover))
        .expect("default");

    let server = spawn_mock_ipc(&fx.sock_path, 1);
    fx.host
        .set_wallpaper_fit(WallpaperMode::Span, None, WallpaperFit::Contain)
        .expect("span fit inheriting default");

    let received = server.join().expect("ipc server thread");
    assert!(matches!(
        &received[0],
        ControlRequest::Theme {
            command: ThemeCommand::Reload
        }
    ));
    let entry = load_entry(&fx);
    assert_eq!(
        (entry.path.as_str(), entry.fit, entry.span.is_none()),
        ("/wp/default.png", WallpaperFit::Contain, true)
    );
}
