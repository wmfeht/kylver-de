// SPDX-License-Identifier: MIT

use std::os::unix::net::UnixListener;
use std::thread;

use kylver_protocol::ipc::{
    CompositorSnapshot, ControlRequest, ControlResponse, read_request, write_response,
};
use kylver_services::ServicePaths;
use kylver_settings::host::{ExtensionHealth, LiveSettingsHost, NotificationsRuntimeStatus};

use super::*;

const CONFIG_MSG: &str = "Kylver Shell is disabled in configuration. Re-enable [shell] enabled = true to use built-in shell controls.";
const CLI_MSG: &str = "Kylver Shell is disabled for this session (--no-shell). Restart without --no-shell to use built-in shell controls.";
const ENV_MSG: &str = "Kylver Shell is disabled for this session (KYLVER_NO_SHELL). Unset KYLVER_NO_SHELL and restart to use built-in shell controls.";

const ALL_BANNER_KEYS: &[&str] = &[
    "settings-shell-disabled-banner",
    "extensions-shell-disabled-banner",
    "displays-selected-brightness-shell-disabled",
    "displays-brightness-shell-disabled",
    "audio-shell-disabled-banner",
    "network-shell-disabled-banner",
    "bluetooth-shell-disabled-banner",
    "power-shell-disabled-banner",
    "system-shell-disabled-banner",
];

const LOCAL_AND_COMPOSITOR_PAGES: &[SettingsPage] = &[
    SettingsPage::Appearance,
    SettingsPage::WindowStyles,
    SettingsPage::Windows,
    SettingsPage::Keybinds,
    SettingsPage::Input,
    SettingsPage::Startup,
];

fn open_page_with_shell(
    page: SettingsPage,
    mode: Option<&str>,
    reason: Option<&str>,
) -> (Arc<InMemorySettingsHost>, Panel) {
    let host = Arc::new(InMemorySettingsHost::new());
    host.set_shell_ownership(mode.map(str::to_owned), reason.map(str::to_owned));
    let state = SettingsState::new(host.clone(), page);
    let rt = CpuPanelRuntime::new(
        "org.kylver.Settings.test",
        state,
        view,
        (SETTINGS_WIDTH, SETTINGS_HEIGHT),
        1.0,
    )
    .expect("create GPU-free CpuPanelRuntime");
    (host, rt)
}

fn visible_texts(rt: &Panel) -> Vec<String> {
    rt.runtime()
        .elements()
        .into_iter()
        .filter(|el| !el.exiting)
        .filter_map(|el| el.text)
        .collect()
}

fn has_key(rt: &Panel, key: &str) -> bool {
    rt.runtime()
        .elements()
        .iter()
        .any(|el| !el.exiting && el.key.as_deref() == Some(key))
}

fn count_key(rt: &Panel, key: &str) -> usize {
    rt.runtime()
        .elements()
        .iter()
        .filter(|el| !el.exiting && el.key.as_deref() == Some(key))
        .count()
}

fn assert_no_disabled_shell_banner(rt: &Panel, context: &str) {
    for key in ALL_BANNER_KEYS {
        assert!(
            !has_key(rt, key),
            "{context}: unexpected disabled-shell banner key `{key}`"
        );
    }
    let texts = visible_texts(rt);
    assert!(
        !texts.iter().any(|t| t.contains("Kylver Shell is disabled")),
        "{context}: unexpected disabled-shell banner text"
    );
}

#[test]
fn disabled_shell_banner_renders_on_top_level_shell_pages() {
    for page in [
        SettingsPage::Bar,
        SettingsPage::Launcher,
        SettingsPage::Notifications,
        SettingsPage::AppSync,
    ] {
        let (_host, mut rt) = open_page_with_shell(page, Some("disabled"), Some("config"));
        step_expect_frame(&mut rt, &format!("{page:?} disabled shell"));
        assert!(
            has_key(&rt, "settings-shell-disabled-banner"),
            "{page:?}: expected settings-shell-disabled-banner"
        );
        assert!(
            visible_texts(&rt).iter().any(|t| t == CONFIG_MSG),
            "{page:?}: expected config disabled-shell message"
        );
    }

    let (_host, mut rt) =
        open_page_with_shell(SettingsPage::Extensions, Some("disabled"), Some("config"));
    step_expect_frame(&mut rt, "extensions disabled shell");
    assert!(has_key(&rt, "extensions-shell-disabled-banner"));
    assert!(!has_key(&rt, "settings-shell-disabled-banner"));
    assert!(visible_texts(&rt).iter().any(|t| t == CONFIG_MSG));
}

#[test]
fn notifications_header_pill_reflects_disabled_shell_and_external_owner() {
    let (host, mut rt) = open_page_with_shell(
        SettingsPage::Notifications,
        Some("disabled"),
        Some("config"),
    );
    host.set_notifications_status(NotificationsRuntimeStatus {
        dbus_owned: false,
        owner_name: None,
        ..NotificationsRuntimeStatus::default()
    });
    let _ = rt.update_state(|state, _| {
        state.refresh_from_host();
        true
    });
    step_expect_frame(&mut rt, "notifications disabled without external owner");
    assert!(
        visible_texts(&rt)
            .iter()
            .any(|t| t == "Kylver Shell disabled")
    );

    host.set_notifications_status(NotificationsRuntimeStatus {
        dbus_owned: false,
        owner_name: Some("mako".to_owned()),
        ..NotificationsRuntimeStatus::default()
    });
    let _ = rt.update_state(|state, _| {
        state.refresh_from_host();
        true
    });
    step_expect_frame(&mut rt, "notifications disabled with mako owner");
    assert!(
        visible_texts(&rt)
            .iter()
            .any(|t| t == "Standby (held by mako)")
    );
}

#[test]
fn disabled_shell_banner_adapts_to_cli_flag_and_env_var_reasons() {
    for (reason, expected) in [
        (Some("cli_flag"), CLI_MSG),
        (Some("env_var"), ENV_MSG),
        (Some("config"), CONFIG_MSG),
        (None, CONFIG_MSG),
    ] {
        let (_host, mut rt) = open_page_with_shell(SettingsPage::Bar, Some("disabled"), reason);
        step_expect_frame(&mut rt, &format!("bar disabled reason {reason:?}"));
        assert!(has_key(&rt, "settings-shell-disabled-banner"));
        assert!(
            visible_texts(&rt).iter().any(|t| t == expected),
            "reason {reason:?}: expected `{expected}`"
        );
    }
}

#[test]
fn disabled_shell_covers_audio_network_and_bluetooth_service_sections() {
    let (_host, mut rt) =
        open_page_with_shell(SettingsPage::Audio, Some("disabled"), Some("config"));
    step_expect_frame(&mut rt, "audio available disabled shell");
    assert!(has_key(&rt, "audio-shell-disabled-banner"));
    assert!(has_key(&rt, "settings-row-audio-system-bell-mode"));

    let _ = rt.update_state(|state, _| {
        state.audio.available = false;
        true
    });
    step_expect_frame(&mut rt, "audio unavailable disabled shell");
    assert!(has_key(&rt, "audio-shell-disabled-banner"));
    assert!(!has_key(&rt, "audio-retry-btn"));
    assert!(has_key(&rt, "settings-row-audio-system-bell-mode"));

    let (_host, mut rt) =
        open_page_with_shell(SettingsPage::Network, Some("disabled"), Some("config"));
    step_expect_frame(&mut rt, "network available disabled shell");
    assert!(has_key(&rt, "network-shell-disabled-banner"));
    let _ = rt.update_state(|state, _| {
        state.network.snapshot.available = false;
        true
    });
    step_expect_frame(&mut rt, "network unavailable disabled shell");
    assert!(has_key(&rt, "network-shell-disabled-banner"));
    assert!(!has_key(&rt, "network-unavailable-card"));

    let (_host, mut rt) =
        open_page_with_shell(SettingsPage::Bluetooth, Some("disabled"), Some("config"));
    step_expect_frame(&mut rt, "bluetooth available disabled shell");
    assert!(has_key(&rt, "bluetooth-shell-disabled-banner"));
    let _ = rt.update_state(|state, _| {
        state.bluetooth.available = false;
        true
    });
    step_expect_frame(&mut rt, "bluetooth unavailable disabled shell");
    assert!(has_key(&rt, "bluetooth-shell-disabled-banner"));
    assert!(!has_key(&rt, "bluetooth-unavailable-title"));
}

#[test]
fn disabled_shell_covers_power_section_once_without_flagging_local_lock_search() {
    let (host, mut rt) =
        open_page_with_shell(SettingsPage::PowerLock, Some("disabled"), Some("config"));
    step_expect_frame(&mut rt, "power lock disabled shell");
    assert_eq!(count_key(&rt, "power-shell-disabled-banner"), 1);

    let mut filtered_rt = CpuPanelRuntime::new(
        "org.kylver.Settings.power.test",
        SettingsState::new(host, SettingsPage::PowerLock),
        |state: &SettingsState, _cx: &mut rune::Cx<SettingsState>| {
            let mut layer = Vec::new();
            rune::col()
                .w_full()
                .children(pages::power_lock::build(state, &mut layer))
        },
        (SETTINGS_WIDTH, SETTINGS_HEIGHT),
        1.0,
    )
    .expect("create filtered power lock runtime");
    let _ = filtered_rt.update_state(|state, _| {
        state.power_lock.power.power_profiles.available = false;
        state.search_query.replace_text("Power profile");
        true
    });
    step_expect_frame(
        &mut filtered_rt,
        "power profile filtered while shell disabled",
    );
    assert_eq!(count_key(&filtered_rt, "power-shell-disabled-banner"), 1);
    assert!(
        visible_texts(&filtered_rt)
            .iter()
            .any(|t| t == "Shell disabled")
    );

    let _ = filtered_rt.update_state(|state, _| {
        state.search_query.replace_text("clock");
        true
    });
    step_expect_frame(
        &mut filtered_rt,
        "lock screen clock filtered while shell disabled",
    );
    assert_no_disabled_shell_banner(&filtered_rt, "lock screen local filter");
}

#[test]
fn disabled_shell_scopes_displays_notice_to_external_brightness_controls() {
    let (_host, mut rt) =
        open_page_with_shell(SettingsPage::Displays, Some("disabled"), Some("config"));
    let _ = rt.update_state(|state, _| {
        state.displays.ddc_brightness.clear();
        state.select_display("eDP-1");
        true
    });
    step_expect_frame(&mut rt, "displays internal selected with external peer");
    assert!(!has_key(&rt, "settings-shell-disabled-banner"));
    assert!(!has_key(&rt, "displays-selected-brightness-shell-disabled"));
    assert!(has_key(&rt, "displays-brightness-shell-disabled"));
    assert!(has_key(&rt, "settings-row-displays-mode"));

    let _ = rt.update_state(|state, _| {
        state.select_display("DP-1");
        true
    });
    step_expect_frame(&mut rt, "displays external selected with empty ddc cache");
    assert!(!has_key(&rt, "settings-shell-disabled-banner"));
    assert!(has_key(&rt, "displays-selected-brightness-shell-disabled"));
    assert!(!has_key(&rt, "displays-brightness-shell-disabled"));
    let texts = visible_texts(&rt);
    assert!(texts.iter().any(|t| t == "Shell disabled"));
    assert!(
        !texts
            .iter()
            .any(|t| t == "DDC/CI unavailable on this display")
    );
    assert!(has_key(&rt, "settings-row-displays-mode"));
    assert!(has_key(&rt, "settings-row-displays-scale-presets"));
}

#[test]
fn disabled_shell_updates_system_live_health_diagnostics_without_false_warning() {
    let (_host, mut rt) =
        open_page_with_shell(SettingsPage::System, Some("disabled"), Some("config"));
    let _ = rt.update_state(|state, _| {
        for ext in &mut state.extensions {
            ext.health = ExtensionHealth::Configured;
        }
        true
    });
    step_expect_frame(&mut rt, "system disabled shell diagnostics");
    assert!(!has_key(&rt, "settings-shell-disabled-banner"));
    assert!(has_key(&rt, "system-shell-disabled-banner"));
    assert!(has_key(&rt, "about-identity-card"));
    assert!(has_key(&rt, "settings-row-system-preferred-editor"));
    let texts = visible_texts(&rt);
    assert!(texts.iter().any(|t| t == "Shell disabled"));
    assert!(texts.iter().any(|t| t == "Shell: Disabled"));
    assert!(!texts.iter().any(|t| t == "Shell unavailable"));
    assert!(!texts.iter().any(|t| t == "Shell: Unavailable"));
}

#[test]
fn local_and_compositor_pages_and_global_search_stay_banner_free() {
    for &page in LOCAL_AND_COMPOSITOR_PAGES {
        let (_host, mut rt) = open_page_with_shell(page, Some("disabled"), Some("config"));
        step_expect_frame(&mut rt, &format!("{page:?} local disabled shell"));
        assert_no_disabled_shell_banner(&rt, &format!("{page:?}"));
    }

    let (_host, mut rt) = open_page_with_shell(SettingsPage::Bar, Some("disabled"), Some("config"));
    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("xyzzy");
        true
    });
    step_expect_frame(&mut rt, "global search from bar while shell disabled");
    assert_no_disabled_shell_banner(&rt, "global search from bar");
}

#[test]
fn enabled_shell_modes_never_render_disabled_shell_banner() {
    let pages = [
        SettingsPage::Bar,
        SettingsPage::Launcher,
        SettingsPage::Notifications,
        SettingsPage::Extensions,
        SettingsPage::AppSync,
        SettingsPage::Displays,
        SettingsPage::Audio,
        SettingsPage::Network,
        SettingsPage::Bluetooth,
        SettingsPage::PowerLock,
        SettingsPage::System,
    ];
    for mode in [None, Some("compositor-owned"), Some("external-systemd")] {
        for page in pages {
            let (_host, mut rt) = open_page_with_shell(page, mode, None);
            step_expect_frame(&mut rt, &format!("{page:?} mode {mode:?}"));
            assert_no_disabled_shell_banner(&rt, &format!("{page:?} mode {mode:?}"));
        }
    }
}

#[test]
fn live_settings_host_propagates_shell_ownership_from_compositor_snapshot() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let sock_path = tmp.path().join("kylver-test.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind mock socket");
    let server = thread::spawn(move || {
        let snapshot = CompositorSnapshot {
            shell_ownership_mode: Some("disabled".to_owned()),
            shell_disable_reason: Some("cli_flag".to_owned()),
            ..CompositorSnapshot::default()
        };
        let status_json = serde_json::to_value(snapshot).expect("serialize snapshot");
        for _ in 0..4 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let req = read_request(&stream).expect("read request");
            let resp = match req {
                ControlRequest::Status => ControlResponse::ok_data("status", status_json.clone()),
                _ => ControlResponse::err("kylver-shell is disabled"),
            };
            write_response(&mut stream, &resp).expect("write response");
        }
    });

    let paths = ServicePaths {
        shell_config: Some(tmp.path().join("shell.toml")),
        ..ServicePaths::default()
    };
    let host = LiveSettingsHost::with_service_paths(paths, None, sock_path, None);
    let diag = host.diagnostics();
    let _ = server.join();

    assert!(diag.is_shell_disabled());
    assert_eq!(diag.shell_ownership_mode.as_deref(), Some("disabled"));
    assert_eq!(diag.shell_disable_reason.as_deref(), Some("cli_flag"));
    assert_eq!(diag.shell_disabled_message(), Some(CLI_MSG));
}
