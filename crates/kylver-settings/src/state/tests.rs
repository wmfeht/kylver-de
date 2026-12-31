// SPDX-License-Identifier: MIT

mod config_banner;
mod glass_spec;
mod lockscreen_keys;
mod page_scroll;

use std::sync::Arc;

use kylver_services::{LidCloseAction, PowerButtonAction, ShellConfig};
use tempfile::TempDir;

use crate::host::{InMemorySettingsHost, KylverSettingsHost};
use crate::pages;
use crate::state::{
    DisplayRevertPending, NAV_ENTRIES, NAV_GROUPS, NavSection, SettingsPage, SettingsState,
};

#[test]
fn system_idle_and_lock_setters_clamp_persist_and_round_trip_shell_toml() {
    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = host;
    let mut state = SettingsState::new(trait_host, SettingsPage::System);

    state.set_screensaver_timeout_secs(120);
    state.set_dim_percent(35);
    state.set_dpms_timeout_secs(240);
    state.set_lock_timeout_secs(360);
    state.set_suspend_timeout_secs(1800);
    state.set_suspend_on_battery_only(false);
    state.set_lock_on_sleep(false);
    state.set_lock_on_vt_return(true);
    state.set_allow_media_keys_on_lock(false);
    state.set_lid_close_action(LidCloseAction::DisableInternalPanel);
    state.set_power_button_action(PowerButtonAction::Lock);

    assert_idle_display(&state);
    assert_idle_suspend(&state);
    assert_lock_policy(&state);
    assert_power_actions(&state);

    // Verify clamping bounds for dim_percent (5%..=80%) and timeouts.
    state.set_dim_percent(1);
    assert_eq!(state.shell_config.idle.dim_percent, 5);
    state.set_dim_percent(99);
    assert_eq!(state.shell_config.idle.dim_percent, 80);
    state.set_dim_percent(25);
    state.set_dpms_timeout_secs(100_000);
    assert_eq!(state.shell_config.idle.dpms_secs, 86_400);
    state.set_suspend_timeout_secs(100_000);
    assert_eq!(state.shell_config.idle.suspend_secs, 86_400);
    state.set_dpms_timeout_secs(300);
    state.set_suspend_timeout_secs(900);

    assert_shell_round_trip(&state);

    // System & Diagnostics builds cleanly both unfiltered and for targeted search queries.
    let full_sections = pages::system::build(&state);
    assert_eq!(full_sections.len(), 11);
    for needle in [
        "extensions",
        "editor",
        "reload",
        "ipc",
        "portal",
        "wayland",
        "hdr.toml",
        "reset",
    ] {
        assert!(
            pages::system::matches_search(&state, needle),
            "System page search must match `{needle}`"
        );
        state.search_query = rune::TextEdit::new(needle.to_owned());
        let filtered = pages::system::build(&state);
        assert!(
            !filtered.is_empty(),
            "System page filtered build for `{needle}` must produce visible controls"
        );
    }
    for power_needle in [
        "dpms",
        "suspend",
        "battery",
        "brightness",
        "lid",
        "power button",
    ] {
        assert!(
            pages::power_lock::matches_search(&state, power_needle),
            "Power page search must match `{power_needle}`"
        );
    }
}

#[test]
fn keybinds_page_renders_hardware_overlays_and_persists_lockscreen_policy() {
    use kylver_luau::{KeybindCategory, KeybindOverrides, LockscreenKeybindPolicy};

    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = host;
    let mut state = SettingsState::new(trait_host, SettingsPage::Keybinds);

    // Defaults allow hardware keys on lock screen and expose all 5 categories.
    assert!(state.lockscreen_keybind_policy.is_default());
    for category in KeybindCategory::ALL {
        assert!(
            state.keybinds.iter().any(|kb| kb.category == category),
            "Keybinds state must include entries for {category:?}"
        );
    }

    // Toggle off each lock-screen hardware key group independently.
    state.set_lockscreen_audio_keys_allowed(false);
    state.set_lockscreen_media_keys_allowed(false);
    state.set_lockscreen_brightness_keys_allowed(false);
    assert_eq!(
        state.lockscreen_keybind_policy,
        LockscreenKeybindPolicy {
            allow_audio_keys: false,
            allow_media_keys: false,
            allow_brightness_keys: false,
        }
    );

    // Verify keybinds.toml atomic persistence round-trip via LiveSettingsHost.
    let tmp = TempDir::new().expect("tempdir");
    let kb_path = tmp.path().join("config/keybinds.toml");
    let live_host = crate::host::LiveSettingsHost::with_service_paths(
        kylver_services::ServicePaths::in_dir(tmp.path()),
        Some(kb_path.clone()),
        tmp.path().join("missing.sock"),
        None,
    );
    live_host
        .set_lockscreen_keybind_policy(LockscreenKeybindPolicy {
            allow_audio_keys: false,
            allow_media_keys: false,
            allow_brightness_keys: false,
        })
        .expect("persist lockscreen policy");
    let reloaded = KeybindOverrides::load_from_path(&kb_path).expect("reload keybinds.toml");
    assert!(!reloaded.lockscreen.allow_audio_keys);
    assert!(!reloaded.lockscreen.allow_media_keys);
    assert!(!reloaded.lockscreen.allow_brightness_keys);

    // Reset restores defaults.
    state.reset_all_keybinds();
    assert!(state.lockscreen_keybind_policy.is_default());
    assert!(state.universal_copy_paste_policy.is_default());

    state.set_universal_copy_paste_enabled(true);
    assert!(state.universal_copy_paste_policy.enabled);
    live_host
        .set_universal_copy_paste_policy(kylver_luau::UniversalCopyPastePolicy {
            enabled: true,
            terminals: vec![kylver_tokens::hdr::MatchPattern::Exact(
                "my-term".to_owned(),
            )],
            exclusions: vec![kylver_tokens::hdr::MatchPattern::Glob("vm-*".to_owned())],
        })
        .expect("persist universal_copy_paste policy");
    let reloaded = KeybindOverrides::load_from_path(&kb_path).expect("reload keybinds.toml");
    assert!(reloaded.universal_copy_paste.enabled);
    assert_eq!(reloaded.universal_copy_paste.terminals.len(), 1);
    assert_eq!(reloaded.universal_copy_paste.exclusions.len(), 1);

    state.reset_all_keybinds();
    assert!(state.universal_copy_paste_policy.is_default());

    assert_keybind_search(&mut state);
}

#[test]
fn settings_page_parse_covers_all_fifteen_pages_and_aliases() {
    for &(slug, expected) in PAGE_ALIASES {
        let want =
            if expected == SettingsPage::Updates && !kylver_tokens::updates::updater_enabled() {
                None
            } else {
                Some(expected)
            };
        assert_eq!(
            SettingsPage::parse(slug),
            want,
            "slug `{slug}` must parse to {want:?}"
        );
        assert_eq!(
            SettingsPage::parse(&format!("  {slug}  ")),
            want,
            "padded slug `{slug}` must parse cleanly"
        );
    }

    // Every canonical key round-trips cleanly.
    for page in SettingsPage::ALL {
        let want = if page == SettingsPage::Updates && !kylver_tokens::updates::updater_enabled() {
            None
        } else {
            Some(page)
        };
        assert_eq!(SettingsPage::parse(page.key()), want);
    }
    assert_eq!(SettingsPage::parse("nonexistent-page"), None);

    assert_nav_counts();
    assert_section_order();

    let grouped_pages: Vec<SettingsPage> = NAV_GROUPS
        .iter()
        .flat_map(|g| g.entries.iter().map(|e| e.page))
        .collect();
    assert_eq!(grouped_pages, SettingsPage::ALL.to_vec());
    let flat_pages: Vec<SettingsPage> = NAV_ENTRIES.iter().map(|e| e.page).collect();
    assert_eq!(flat_pages, SettingsPage::ALL.to_vec());
}

#[test]
fn display_revert_countdown_auto_reverts_at_zero_and_supports_keep() {
    use std::time::{Duration, Instant};

    use crate::state::DISPLAY_REVERT_TIMEOUT_SECS;

    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = host;
    let mut state = SettingsState::new(trait_host, SettingsPage::Displays);

    let connector = state
        .selected_display_connector
        .clone()
        .expect("fixture must have at least one display");
    let original_scale = display_scale(&state, &connector, "original display");
    let new_scale = if original_scale == 180 { 150 } else { 180 };

    state.update_display_draft(&connector, |out| out.scale_120 = new_scale);
    assert!(state.display_draft_has_changes());
    state.apply_display_draft();

    assert!(state.display_revert_pending.is_some());
    assert_eq!(pending(&state).remaining_secs, DISPLAY_REVERT_TIMEOUT_SECS);
    assert_eq!(
        display_scale(&state, &connector, "applied display"),
        new_scale
    );

    // Advance 5 seconds -> 10 seconds remaining, not yet reverted.
    let t0 = pending(&state).last_tick;
    assert_countdown_tick(&mut state, t0 + Duration::from_secs(5), 10);

    // Advance remaining 10 seconds -> reaches 0s and auto-reverts back to original_scale.
    assert_auto_revert(&mut state, t0);
    assert_eq!(
        display_scale(&state, &connector, "reverted display"),
        original_scale
    );

    // Apply again and explicitly keep changes -> clears pending without reverting.
    state.update_display_draft(&connector, |out| out.scale_120 = new_scale);
    state.apply_display_draft();
    assert!(state.display_revert_pending.is_some());
    state.keep_display_changes();
    assert!(state.display_revert_pending.is_none());
    assert!(!state.tick_display_revert_countdown(Instant::now() + Duration::from_secs(30)));
    assert_eq!(display_scale(&state, &connector, "kept display"), new_scale);
}

#[test]
fn reload_for_change_handles_input_monitors_and_autostart() {
    use crate::watcher::ConfigChange;

    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
    let mut state = SettingsState::new(trait_host, SettingsPage::Input);

    // Mutate host directly and verify selective reload updates cached snapshots.
    let mut cfg = host.load_input_config().config;
    cfg.keyboard.layout = "us,de".to_owned();
    host.save_input_config(&cfg).expect("save input");
    state.reload_for_change(ConfigChange::Input);
    assert_eq!(state.input_config.config.keyboard.layout, "us,de");

    let mut nl = host.load_displays().night_light;
    nl.enabled = true;
    nl.mode = "manual".to_owned();
    nl.target_night_kelvin = 3600;
    let _ = host.set_night_light(&nl).expect("set night light");
    state.reload_for_change(ConfigChange::Monitors);
    assert!(state.displays.night_light.enabled);
    assert_eq!(state.displays.night_light.target_night_kelvin, 3600);

    let created = host
        .create_autostart(&kylver_services::NewAutostartSpec {
            name: "Test Watcher App".to_owned(),
            exec: "/usr/bin/true".to_owned(),
            comment: "Test".to_owned(),
            icon: String::new(),
            terminal: false,
        })
        .expect("create autostart");
    state.reload_for_change(ConfigChange::Autostart);
    assert!(
        state
            .autostart_entries
            .iter()
            .any(|e| e.id == created.id && e.name == "Test Watcher App")
    );
}

#[test]
fn reapply_during_display_revert_preserves_confirmed_baseline_and_ticks_without_drift() {
    use std::time::Duration;

    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = host;
    let mut state = SettingsState::new(trait_host, SettingsPage::Displays);

    let connector = state
        .selected_display_connector
        .clone()
        .expect("fixture must have at least one display");
    let scale_a = display_scale(&state, &connector, "confirmed display A");
    let scale_b = if scale_a == 150 { 180 } else { 150 };
    let scale_c = if scale_a == 240 { 210 } else { 240 };

    // Apply unconfirmed layout B (A -> B).
    state.update_display_draft(&connector, |out| out.scale_120 = scale_b);
    state.apply_display_draft();
    assert_eq!(display_scale(&state, &connector, "display B"), scale_b);

    // Before confirming B, apply a second unconfirmed layout C (B -> C).
    // The pending revert baseline must STILL be confirmed layout A, not B.
    state.update_display_draft(&connector, |out| out.scale_120 = scale_c);
    state.apply_display_draft();
    assert_eq!(display_scale(&state, &connector, "display C"), scale_c);

    // Verify sub-second ticks (e.g. 120ms frame loop / 600ms hops) do not lose remainder.
    let t0 = pending(&state).last_tick;
    assert!(!state.tick_display_revert_countdown(t0 + Duration::from_millis(600)));
    // 1.2s total -> decrements by 1s, preserving the 200ms remainder on `last_tick`.
    assert_countdown_tick(&mut state, t0 + Duration::from_millis(1200), 14);
    // 2.0s total (only 800ms after 1.2s, but 1000ms after t0+1s) -> decrements to 13s cleanly!
    assert_countdown_tick(&mut state, t0 + Duration::from_millis(2000), 13);

    // Reverting restores the original confirmed baseline A, NOT intermediate unconfirmed B.
    assert_auto_revert(&mut state, t0);
    assert_eq!(
        display_scale(&state, &connector, "reverted to confirmed A"),
        scale_a
    );
}

#[test]
fn switching_wifi_ssid_and_navigating_away_clears_all_plaintext_drafts_and_drag_state() {
    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = host;
    let mut state = SettingsState::new(trait_host, SettingsPage::Network);

    // Open passphrase for SSID A and stage plaintext draft text.
    state.open_wifi_passphrase("HomeNet");
    state.wifi_passphrase_draft = "super-secret-a".to_owned();
    state.draft_edits.insert(
        "wifi-passphrase-HomeNet".to_owned(),
        rune::TextEdit::new("super-secret-a"),
    );

    // Switching to SSID B must purge SSID A's plaintext passphrase immediately.
    state.open_wifi_passphrase("Office5G");
    assert_eq!(
        state.wifi_passphrase_target_ssid.as_deref(),
        Some("Office5G")
    );
    assert!(state.wifi_passphrase_draft.is_empty());
    assert!(
        !state
            .draft_edits
            .keys()
            .any(|k| k.starts_with("wifi-passphrase-")),
        "switching SSIDs must leave zero previous wifi-passphrase-* entries in draft_edits"
    );

    // Stage SSID B passphrase, Startup form drafts, and an active monitor canvas drag.
    state.wifi_passphrase_draft = "super-secret-b".to_owned();
    state.draft_edits.insert(
        "wifi-passphrase-Office5G".to_owned(),
        rune::TextEdit::new("super-secret-b"),
    );
    state.open_startup_add_form();
    state.startup.draft_name = "MyApp".to_owned();
    state
        .draft_edits
        .insert("startup-name".to_owned(), rune::TextEdit::new("MyApp"));
    state.draft_edits.insert(
        "startup-exec".to_owned(),
        rune::TextEdit::new("/usr/bin/myapp"),
    );
    state
        .draft_edits
        .insert("startup-comment".to_owned(), rune::TextEdit::new("desc"));
    state.display_canvas_state.dragging_name = Some("DP-1".to_owned());
    state.display_canvas_state.drag_preview_logical = Some((1920, 0));

    // Navigating away clears wifi plaintext drafts and drag state while preserving startup drafts.
    state.navigate_to(SettingsPage::Appearance);
    assert_forms_closed(&state);
    assert!(state.display_canvas_state.dragging_name.is_none());
    assert!(state.display_canvas_state.drag_preview_logical.is_none());
    assert!(
        !state
            .draft_edits
            .keys()
            .any(|k| k.starts_with("wifi-passphrase-")),
        "navigate_to must purge all wifi-passphrase-* entries from draft_edits"
    );
    assert!(state.startup.add_open && state.startup.draft_name == "MyApp");
}

fn assert_idle_display(state: &SettingsState) {
    assert_eq!(state.shell_config.idle.screensaver_secs, 120);
    assert_eq!(state.shell_config.idle.dim_percent, 35);
    assert_eq!(state.shell_config.idle.dpms_secs, 240);
}

fn assert_idle_suspend(state: &SettingsState) {
    assert_eq!(state.shell_config.idle.lock_secs, 360);
    assert_eq!(state.shell_config.idle.suspend_secs, 1800);
    assert!(!state.shell_config.idle.suspend_on_battery_only);
}

fn assert_lock_policy(state: &SettingsState) {
    assert!(!state.shell_config.lock.lock_on_sleep);
    assert!(state.shell_config.lock.lock_on_vt_return);
    assert!(!state.shell_config.lock.allow_media_keys);
}

fn assert_power_actions(state: &SettingsState) {
    assert_eq!(
        state.shell_config.lock.lid_close_action,
        LidCloseAction::DisableInternalPanel
    );
    assert_eq!(
        state.shell_config.lock.power_button_action,
        PowerButtonAction::Lock
    );
}

fn assert_shell_round_trip(state: &SettingsState) {
    // Atomic shell.toml save + reload round-trip preserves every idle & lock field.
    let tmp = TempDir::new().expect("tempdir");
    let cfg_path = tmp.path().join("shell.toml");
    state
        .shell_config
        .save_atomic(&cfg_path)
        .expect("atomic save shell.toml");
    let reloaded = ShellConfig::load_from_path(&cfg_path).expect("reload shell.toml");
    assert_eq!(reloaded.idle, state.shell_config.idle);
    assert_eq!(reloaded.lock, state.shell_config.lock);
}

fn assert_keybind_search(state: &mut SettingsState) {
    // Keybinds page renders cleanly both unfiltered and for hardware/overlay search queries.
    let full = pages::keybinds::build(state);
    assert!(
        full.len() >= 10,
        "expected all 5 categories + advanced workflows + reset action"
    );
    for needle in [
        "volume",
        "brightness",
        "media",
        "mute",
        "lock",
        "clipboard",
        "emoji",
        "theme",
        "power",
        "dnd",
        "cheatsheet",
    ] {
        assert!(
            pages::keybinds::matches_search(state, needle),
            "Keybinds page search must match `{needle}`"
        );
        state.search_query = rune::TextEdit::new(needle.to_owned());
        let filtered = pages::keybinds::build(state);
        assert!(
            !filtered.is_empty(),
            "Keybinds page filtered build for `{needle}` must render matching controls"
        );
    }
}

fn assert_nav_counts() {
    // NAV_GROUPS, NAV_ENTRIES, and SettingsPage::ALL stay 1:1 synchronized across all 18 pages.
    assert_eq!(SettingsPage::ALL.len(), 18);
    assert_eq!(NAV_ENTRIES.len(), 18);
    assert_eq!(NAV_GROUPS.len(), 4);
}

fn assert_section_order() {
    assert_eq!(NAV_GROUPS[0].section, NavSection::Personalization);
    assert_eq!(NAV_GROUPS[1].section, NavSection::Workspace);
    assert_eq!(NAV_GROUPS[2].section, NavSection::Devices);
    assert_eq!(NAV_GROUPS[3].section, NavSection::System);
}

fn assert_forms_closed(state: &SettingsState) {
    assert!(state.wifi_passphrase_target_ssid.is_none());
    assert!(state.wifi_passphrase_draft.is_empty());
}

const PAGE_ALIASES: &[(&str, SettingsPage)] = &[
    ("appearance", SettingsPage::Appearance),
    ("THEME", SettingsPage::Appearance),
    ("style", SettingsPage::Appearance),
    ("themes", SettingsPage::Appearance),
    ("app-sync", SettingsPage::AppSync),
    ("appsync", SettingsPage::AppSync),
    ("sync", SettingsPage::AppSync),
    ("theme-sync", SettingsPage::AppSync),
    ("tone", SettingsPage::AppSync),
    ("bar", SettingsPage::Bar),
    ("panel", SettingsPage::Bar),
    ("zones", SettingsPage::Bar),
    ("launcher", SettingsPage::Launcher),
    ("startmenu", SettingsPage::Launcher),
    ("menu", SettingsPage::Launcher),
    ("pins", SettingsPage::Launcher),
    ("notifications", SettingsPage::Notifications),
    ("notif", SettingsPage::Notifications),
    ("toasts", SettingsPage::Notifications),
    ("dnd", SettingsPage::Notifications),
    ("window-styles", SettingsPage::WindowStyles),
    ("windowstyles", SettingsPage::WindowStyles),
    ("window-style", SettingsPage::WindowStyles),
    ("styles", SettingsPage::WindowStyles),
    ("borders", SettingsPage::WindowStyles),
    ("windows", SettingsPage::Windows),
    ("windows-workspaces", SettingsPage::Windows),
    ("workspaces", SettingsPage::Windows),
    ("tiling", SettingsPage::Windows),
    ("layouts", SettingsPage::Windows),
    ("layout", SettingsPage::Windows),
    ("gaps", SettingsPage::Windows),
    ("keybinds", SettingsPage::Keybinds),
    ("shortcuts", SettingsPage::Keybinds),
    ("hotkeys", SettingsPage::Keybinds),
    ("extensions", SettingsPage::Extensions),
    ("widgets", SettingsPage::Extensions),
    ("luau", SettingsPage::Extensions),
    ("displays", SettingsPage::Displays),
    ("display", SettingsPage::Displays),
    ("monitors", SettingsPage::Displays),
    ("monitor", SettingsPage::Displays),
    ("night-light", SettingsPage::Displays),
    ("input", SettingsPage::Input),
    ("keyboard", SettingsPage::Input),
    ("mouse", SettingsPage::Input),
    ("touchpad", SettingsPage::Input),
    ("cursor", SettingsPage::Input),
    ("audio", SettingsPage::Audio),
    ("sound", SettingsPage::Audio),
    ("volume", SettingsPage::Audio),
    ("mic", SettingsPage::Audio),
    ("pipewire", SettingsPage::Audio),
    ("network", SettingsPage::Network),
    ("wifi", SettingsPage::Network),
    ("ethernet", SettingsPage::Network),
    ("vpn", SettingsPage::Network),
    ("bluetooth", SettingsPage::Bluetooth),
    ("bt", SettingsPage::Bluetooth),
    ("power-lock", SettingsPage::PowerLock),
    ("power", SettingsPage::PowerLock),
    ("battery", SettingsPage::PowerLock),
    ("idle", SettingsPage::PowerLock),
    ("lock", SettingsPage::PowerLock),
    ("lockscreen", SettingsPage::PowerLock),
    ("startup", SettingsPage::Startup),
    ("autostart", SettingsPage::Startup),
    ("updates", SettingsPage::Updates),
    ("update", SettingsPage::Updates),
    ("upgrade", SettingsPage::Updates),
    ("system", SettingsPage::System),
    ("integrations", SettingsPage::System),
    ("editor", SettingsPage::System),
    ("ipc", SettingsPage::System),
    ("about", SettingsPage::System),
    ("diagnostics", SettingsPage::System),
    ("info", SettingsPage::System),
];

fn display_scale(state: &SettingsState, connector: &str, context: &str) -> u32 {
    state
        .displays
        .outputs
        .iter()
        .find(|o| o.name == connector)
        .expect(context)
        .scale_120
}
fn pending(state: &SettingsState) -> &DisplayRevertPending {
    state.display_revert_pending.as_ref().expect("pending")
}
fn assert_countdown_tick(state: &mut SettingsState, now: std::time::Instant, remaining: u8) {
    assert!(state.tick_display_revert_countdown(now));
    assert_eq!(pending(state).remaining_secs, remaining);
}
fn assert_auto_revert(state: &mut SettingsState, t0: std::time::Instant) {
    assert!(state.tick_display_revert_countdown(t0 + std::time::Duration::from_secs(15)));
    assert!(state.display_revert_pending.is_none());
}

fn make_bar_runtime(
    host: Arc<InMemorySettingsHost>,
) -> kylver_shell_core::CpuPanelRuntime<SettingsState> {
    let state = SettingsState::new(host as Arc<dyn KylverSettingsHost>, SettingsPage::Bar);
    kylver_shell_core::CpuPanelRuntime::new(
        crate::APP_ID,
        state,
        crate::view::view,
        (crate::SETTINGS_WIDTH, crate::SETTINGS_HEIGHT),
        1.0,
    )
    .expect("bar runtime")
}

fn step_and_count(rt: &mut kylver_shell_core::CpuPanelRuntime<SettingsState>) -> u32 {
    let commit = rt
        .step_frame(0.0, kylver_protocol::shm_ring::PanelGlassSpec::default())
        .expect("step frame")
        .expect("frame commit");
    let count = commit.instance_count;
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    count
}

#[test]
fn config_error_blocks_ui_writes_renders_recovery_banner_and_handles_actions() {
    use std::path::PathBuf;

    use crate::host::{ConfigFileKind, ConfigFileStatus};

    let mut healthy_rt = make_bar_runtime(Arc::new(InMemorySettingsHost::new()));
    let healthy_count = step_and_count(&mut healthy_rt);

    let host = Arc::new(InMemorySettingsHost::new());
    let path = PathBuf::from("/virtual/config/kylver/shell.toml");
    host.set_config_file_status(
        ConfigFileKind::Shell,
        ConfigFileStatus::ParseError {
            path: path.clone(),
            message: "unclosed table header".to_owned(),
        },
    );
    let mut error_rt = make_bar_runtime(Arc::clone(&host));
    let error_count = step_and_count(&mut error_rt);
    assert!(error_count > 10, "expected rendered banner ({error_count})");
    assert_ne!(
        error_count, healthy_count,
        "expected recovery banner to change rendered frame"
    );

    error_rt.update_state(|s, _| {
        let orig_floating = s.shell_config.bar.floating;
        s.update_shell_config(|cfg| cfg.bar.floating = !orig_floating);
        assert_eq!(s.shell_config.bar.floating, orig_floating);
        assert!(
            s.save_error
                .as_deref()
                .is_some_and(|e| e.contains("shell.toml"))
        );

        s.open_config_file(ConfigFileKind::Shell);
        assert_eq!(
            host.recorded_editor_opens(),
            vec![kylver_services::EditorTarget::File(path)]
        );
        host.set_config_file_status(ConfigFileKind::Shell, ConfigFileStatus::Ok);
        s.retry_config_file(ConfigFileKind::Shell);
        assert!(!s.config_health.shell.is_error());
        assert!(s.save_error.is_none());
        true
    });

    error_rt.update_state(|s, _| {
        host.set_config_file_status(
            ConfigFileKind::Keybinds,
            ConfigFileStatus::ParseError {
                path: PathBuf::from("/virtual/config/kylver/keybinds.toml"),
                message: "bad toml".to_owned(),
            },
        );
        s.refresh_from_host();
        s.navigate_to(SettingsPage::Keybinds);
        s.set_resize_step_px(48);
        assert!(
            s.save_error
                .as_deref()
                .is_some_and(|e| e.contains("keybinds.toml"))
        );
        s.backup_and_reset_config(ConfigFileKind::Keybinds);
        assert_eq!(host.backup_reset_calls(), vec![ConfigFileKind::Keybinds]);
        assert!(!s.config_health.keybinds.is_error());
        true
    });
}
