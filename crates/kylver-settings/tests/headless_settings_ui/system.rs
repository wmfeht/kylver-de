// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::{AutostartSource, NewAutostartSpec};
use kylver_settings::{
    ExtensionHealth, ReloadAllReport, ReloadSubsystem, ResetGroup, ResetSelection,
    SingleInstanceServer, SubsystemReloadOutcome, try_focus_existing_at,
};

#[test]
fn single_instance_socket_round_trip_in_tempdir() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let sock = dir.path().join("kylver-settings.sock");
    let (server, rx) = SingleInstanceServer::bind_at(sock.clone()).expect("bind");
    let worker = std::thread::spawn(move || {
        let mut pages = Vec::new();
        let mut ev_loop: calloop::EventLoop<Vec<Option<String>>> =
            calloop::EventLoop::try_new().expect("event loop");
        ev_loop
            .handle()
            .insert_source(rx, |ev, _, out| {
                if let calloop::channel::Event::Msg(pending) = ev {
                    out.push(pending.request.page.clone());
                    pending.acknowledge(Ok(()));
                }
            })
            .expect("insert channel");
        for _ in 0..20 {
            let _ = ev_loop.dispatch(std::time::Duration::from_millis(15), &mut pages);
            if pages.len() >= 2 {
                break;
            }
        }
        pages
    });
    assert!(try_focus_existing_at(&sock, Some("appearance")));
    assert!(try_focus_existing_at(&sock, None));
    assert_eq!(
        worker.join().expect("ack worker"),
        vec![Some("appearance".to_owned()), None]
    );
    drop(server);
    assert!(!try_focus_existing_at(&sock, Some("appearance")));
}

#[test]
fn system_page_idle_editor_ipc_portal_and_no_display_monitor_controls() {
    let (_host, mut rt) = open_page(SettingsPage::System);

    // Explicitly verify NO display/monitor configuration exists on the System page.
    for forbidden in [
        "monitor",
        "display",
        "resolution",
        "refresh rate",
        "rotation",
    ] {
        assert!(
            !pages::system::SEARCH_KEYWORDS.contains(forbidden),
            "System page must not expose display/monitor keyword `{forbidden}`"
        );
        let _ = rt.update_state(|state, _| {
            state.search_query.replace_text(forbidden);
            true
        });
        assert!(
            !rt.inspect_state(|s| s.page_matches_search(SettingsPage::System)),
            "System page must not match display/monitor query `{forbidden}`"
        );
    }
    let _ = rt.update_state(|state, _| {
        state.search_query.clear();
        true
    });

    // Stay awake, screensaver & lock timeouts, preferred editor, IPC & portal sync.
    let _ = rt.update_state(|state, tx| {
        assert!(!state.diagnostics.stay_awake);
        state.set_stay_awake(true);
        assert!(state.diagnostics.stay_awake);
        state.set_stay_awake(false);
        assert!(!state.diagnostics.stay_awake);

        state.set_screensaver_timeout_secs(120);
        assert_eq!(state.shell_config.idle.screensaver_secs, 120);
        state.set_screensaver_timeout_secs(9_999);
        assert_eq!(state.shell_config.idle.screensaver_secs, 3600);
        state.set_screensaver_timeout_secs(0);
        assert_eq!(state.shell_config.idle.screensaver_secs, 0);

        state.set_lock_timeout_secs(600);
        assert_eq!(state.shell_config.idle.lock_secs, 600);
        state.set_lock_timeout_secs(99_999);
        assert_eq!(state.shell_config.idle.lock_secs, 7200);

        check_editor_fallback(state);
        assert!(state.diagnostics.compositor_connected);
        assert!(!state.diagnostics.portal_is_light);
        state.set_theme_preset("kylver-light", tx);
        assert!(state.diagnostics.portal_is_light);
        true
    });

    let commit = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("step_frame on System")
        .expect("System frame commit");
    assert!(commit.instance_count > 10);
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);
}

fn check_editor_fallback(state: &mut SettingsState) {
    state.set_preferred_editor(Some("  zed --wait  ".to_owned()));
    assert_eq!(
        state.shell_config.general.editor.as_deref(),
        Some("zed --wait")
    );
    assert_eq!(state.diagnostics.detected_editor, "zed --wait");

    state.set_preferred_editor(Some("   ".to_owned()));
    assert_eq!(state.shell_config.general.editor, None);
    assert_eq!(state.diagnostics.detected_editor, "nvim (foot)");

    state.set_preferred_terminal(Some("  ghostty --gtk-single-instance=false  ".to_owned()));
    assert_eq!(
        state.shell_config.general.terminal.as_deref(),
        Some("ghostty --gtk-single-instance=false")
    );
    assert_eq!(
        state.diagnostics.detected_terminal,
        "ghostty --gtk-single-instance=false"
    );
    assert_eq!(
        state.diagnostics.detected_editor,
        "nvim (ghostty --gtk-single-instance=false)"
    );

    state.set_preferred_terminal(Some("   ".to_owned()));
    assert_eq!(state.shell_config.general.terminal, None);
    assert_eq!(state.diagnostics.detected_terminal, "foot");
    assert_eq!(state.diagnostics.detected_editor, "nvim (foot)");
}

#[test]
fn about_page_diagnostics_paths_reload_all_and_two_step_reset_confirmation() {
    let (host, mut rt) = open_page(SettingsPage::System);

    // 1. Extension health counts & path editor handoff.
    let (active, disabled, errors) = rt.inspect_state(|s| {
        let mut a = 0usize;
        let mut d = 0usize;
        let mut e = 0usize;
        for ext in &s.extensions {
            match &ext.health {
                ExtensionHealth::Active => a += 1,
                ExtensionHealth::Configured => {}
                ExtensionHealth::Disabled => d += 1,
                ExtensionHealth::Error(_) => e += 1,
            }
        }
        (a, d, e)
    });
    assert!(active >= 8);
    assert_eq!(disabled, 0);
    assert_eq!(errors, 1);

    let _ = rt.update_state(|state, _| {
        let theme_path = state.diagnostics.theme_path.clone();
        let ext_dir = state.diagnostics.extensions_dir.clone();
        state.open_in_editor(&EditorTarget::File(theme_path));
        state.open_in_editor(&EditorTarget::Directory(ext_dir));
        state.reload_all();
        true
    });
    assert_eq!(host.reload_all_calls(), 1);
    assert_eq!(host.recorded_editor_opens().len(), 2);

    verify_reset_checklist_disarm_and_empty(&host, &mut rt);
    verify_reset_checklist_selection_executes(&host, &mut rt);
}

#[test]
fn about_page_offline_extensions_and_partial_reload_retry() {
    let (host, mut rt) = open_page(SettingsPage::System);

    verify_offline_configured_badges(&mut rt);
    verify_partial_reload_report_and_retry(&host, &mut rt);
}

fn verify_offline_configured_badges(rt: &mut Panel) {
    let _ = rt.update_state(|state, _| {
        for ext in &mut state.extensions {
            if ext.health == ExtensionHealth::Active {
                ext.health = ExtensionHealth::Configured;
            }
        }
        true
    });
    let _ = step_expect_frame(rt, "about offline configured extensions");
    assert_rendered_text(rt, "Shell unavailable");
    assert_rendered_text(rt, "Shell: Unavailable");
    assert!(
        rendered_texts(rt)
            .iter()
            .any(|t| t.ends_with(" configured")),
        "missing configured count badge"
    );
}

fn verify_partial_reload_report_and_retry(host: &Arc<InMemorySettingsHost>, rt: &mut Panel) {
    let partial = ReloadAllReport {
        outcomes: vec![
            SubsystemReloadOutcome::ok(ReloadSubsystem::Compositor),
            SubsystemReloadOutcome::unreachable(
                ReloadSubsystem::Shell,
                "kylver-shell is not connected",
            ),
            SubsystemReloadOutcome::ok(ReloadSubsystem::Workflows),
            SubsystemReloadOutcome::ok(ReloadSubsystem::Input),
            SubsystemReloadOutcome::ok(ReloadSubsystem::Theme),
        ],
    };
    host.set_reload_all_report(Some(partial));
    let _ = rt.update_state(|state, _| {
        state.reload_all();
        true
    });
    assert_eq!(host.reload_all_calls(), 1);
    assert!(rt.inspect_state(|s| {
        s.status_banner.is_none()
            && s.save_error
                .as_deref()
                .is_some_and(|e| e.contains("4/5") && e.contains("shell"))
            && s.last_reload_report
                .as_ref()
                .is_some_and(ReloadAllReport::has_failures)
    }));
    let _ = step_expect_frame(rt, "about partial reload report with retry");

    assert_rendered_text(rt, "Retry");
    assert_rendered_text(rt, "Shell: Unreachable");
    assert_rendered_text(rt, "Compositor: OK");
    assert!(
        has_element_key(rt, "about-reload-retry"),
        "missing about-reload-retry element"
    );

    host.set_reload_all_report(None);
    let _ = rt.update_state(|state, _| {
        state.reload_all();
        true
    });
    assert_eq!(host.reload_all_calls(), 2);
    assert!(rt.inspect_state(|s| {
        s.save_error.is_none()
            && s.status_banner
                .as_deref()
                .is_some_and(|b| b.contains("compositor") && b.contains("theme"))
            && s.last_reload_report
                .as_ref()
                .is_some_and(|r| !r.has_failures())
    }));
    let _ = step_expect_frame(rt, "about after retry succeeds");
    assert!(
        !has_element_key(rt, "about-reload-retry"),
        "retry button should hide once reload succeeds"
    );
}

fn has_element_key(rt: &Panel, key: &str) -> bool {
    rt.runtime()
        .elements()
        .iter()
        .any(|el| !el.exiting && el.key.as_deref() == Some(key))
}

fn rendered_texts(rt: &Panel) -> Vec<String> {
    rt.runtime()
        .elements()
        .into_iter()
        .filter(|el| !el.exiting)
        .filter_map(|el| el.text)
        .collect()
}

fn assert_rendered_text(rt: &Panel, expected: &str) {
    let texts = rendered_texts(rt);
    assert!(
        texts.iter().any(|text| text == expected),
        "expected rendered text `{expected}`, got: {texts:?}"
    );
}

fn verify_reset_checklist_disarm_and_empty(host: &Arc<InMemorySettingsHost>, rt: &mut Panel) {
    let _ = rt.update_state(|state, _| {
        state.set_keybind("window_close", "Mod+Q");
        state.set_layout("kylver.scroll");
        state.confirm_reset_all_defaults();
        true
    });
    assert!(host.reset_selected_calls().is_empty());

    let _ = rt.update_state(|state, _| {
        state.arm_reset_all();
        true
    });
    assert!(rt.inspect_state(|s| s.confirm_reset_all));
    assert_eq!(
        rt.inspect_state(|s| s.reset_selection),
        ResetSelection {
            theme_overrides: true,
            shell: true,
            keybinds: true,
            layouts: false,
        }
    );
    assert!(host.reset_selected_calls().is_empty());

    let commit = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("step_frame on About armed reset")
        .expect("About armed frame commit");
    assert!(commit.instance_count > 10);
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);

    let _ = rt.update_state(|state, _| {
        state.cancel_reset_all();
        true
    });
    assert!(!rt.inspect_state(|s| s.confirm_reset_all));
    assert!(host.reset_selected_calls().is_empty());

    let _ = rt.update_state(|state, _| {
        state.arm_reset_all();
        for group in [
            ResetGroup::ThemeOverrides,
            ResetGroup::Shell,
            ResetGroup::Keybinds,
        ] {
            state.toggle_reset_group(group);
        }
        assert!(!state.reset_selection.any_selected());
        state.confirm_reset_all_defaults();
        true
    });
    assert!(rt.inspect_state(|s| s.confirm_reset_all));
    assert!(host.reset_selected_calls().is_empty());
}

fn verify_reset_checklist_selection_executes(host: &Arc<InMemorySettingsHost>, rt: &mut Panel) {
    let _ = rt.update_state(|state, _| {
        state.arm_reset_all();
        state.confirm_reset_all_defaults();
        true
    });
    assert!(!rt.inspect_state(|s| s.confirm_reset_all));
    assert_eq!(host.reset_selected_calls(), vec![ResetSelection::default()]);
    assert!(rt.inspect_state(|s| s.keybinds.iter().all(|kb| !kb.overridden)));
    assert_eq!(
        rt.inspect_state(|s| s.diagnostics.active_layout.clone()),
        "kylver.scroll"
    );
    assert!(rt.inspect_state(|s| {
        s.status_banner
            .as_deref()
            .is_some_and(|b| b.contains("backup saved to") && !b.contains("layouts.toml"))
    }));

    let layouts_only = ResetSelection {
        theme_overrides: false,
        shell: false,
        keybinds: false,
        layouts: true,
    };
    let _ = rt.update_state(|state, _| {
        state.arm_reset_all();
        state.set_reset_group(ResetGroup::ThemeOverrides, false);
        state.set_reset_group(ResetGroup::Shell, false);
        state.set_reset_group(ResetGroup::Keybinds, false);
        state.set_reset_group(ResetGroup::Layouts, true);
        state.confirm_reset_all_defaults();
        true
    });
    assert_eq!(
        host.reset_selected_calls(),
        vec![ResetSelection::default(), layouts_only]
    );
    assert_eq!(
        rt.inspect_state(|s| s.diagnostics.active_layout.clone()),
        "kylver.master"
    );
    assert!(rt.inspect_state(|s| {
        s.status_banner
            .as_deref()
            .is_some_and(|b| b.contains("layouts.toml") && b.contains("backup saved to"))
    }));
}

#[test]
fn power_lock_page_profiles_charge_limit_four_stage_idle_and_lock_appearance() {
    let (host, mut rt) = open_page(SettingsPage::PowerLock);
    let _ = step_expect_frame(&mut rt, "power_lock initial");

    // 1. Switch power profile to `performance` and set charge limit to 80%.
    let _ = rt.update_state(|state, _| {
        state.power_set_profile("performance");
        state.power_set_charge_limit(false, 75);
        state.power_set_charge_limit(true, 80);
        true
    });
    let power = host.load_power_lock();
    assert_eq!(power.power.power_profiles.active_profile, "performance");
    assert!(power.charge_limit_enabled);
    assert_eq!(power.charge_limit_pct, 80);
    let _ = step_expect_frame(&mut rt, "power_lock after profile and charge limit");

    // 2. Update 4-stage idle pipeline (`dim=120`, `dpms=180`, `lock=240`, `suspend=600`).
    let _ = rt.update_state(|state, _| {
        state.set_screensaver_timeout_secs(120);
        state.set_dpms_timeout_secs(180);
        state.set_lock_timeout_secs(240);
        state.set_suspend_timeout_secs(600);
        true
    });
    let idle = host.shell_config().idle;
    assert_eq!(idle.screensaver_secs, 120);
    assert_eq!(idle.dpms_secs, 180);
    assert_lock_and_suspend_times(&idle);
    let _ = step_expect_frame(&mut rt, "power_lock after 4-stage idle update");

    // 3. Toggle lock screen appearance flags (`show_clock`, `show_media_widget`, `blur_wallpaper`)
    //    plus stay-awake inhibitor.
    let (init_clock, init_media, init_blur) = rt.inspect_state(|s| {
        (
            s.shell_config.lock.show_clock,
            s.shell_config.lock.show_media_widget,
            s.shell_config.lock.blur_wallpaper,
        )
    });
    let _ = rt.update_state(|state, _| {
        state.update_shell_config(|cfg| {
            cfg.lock.show_clock = !init_clock;
            cfg.lock.show_media_widget = !init_media;
            cfg.lock.blur_wallpaper = !init_blur;
        });
        state.power_set_stay_awake(true);
        true
    });
    assert_lock_appearance(
        &host.shell_config().lock,
        !init_clock,
        !init_media,
        !init_blur,
    );
    assert!(host.load_power_lock().stay_awake);
    let _ = step_expect_frame(&mut rt, "power_lock after lock appearance flags");
}

fn assert_lock_and_suspend_times(idle: &kylver_services::IdleConfig) {
    assert_eq!(idle.lock_secs, 240);
    assert_eq!(idle.suspend_secs, 600);
}

fn assert_lock_appearance(
    lock: &kylver_services::LockConfig,
    clock: bool,
    media: bool,
    blur: bool,
) {
    assert_eq!(lock.show_clock, clock);
    assert_eq!(lock.show_media_widget, media);
    assert_eq!(lock.blur_wallpaper, blur);
}

#[test]
fn startup_page_system_override_reenable_add_custom_and_delete_user_app() {
    let (host, mut rt) = open_page(SettingsPage::Startup);
    let _ = step_expect_frame(&mut rt, "startup initial");

    // 1. Toggle System autostart (`polkit-agent`) off -> becomes SystemOverridden, enabled == false.
    let _ = rt.update_state(|state, _| {
        state.set_autostart_enabled("polkit-agent", false);
        true
    });
    let disabled_polkit = host
        .list_autostart()
        .into_iter()
        .find(|e| e.id == "polkit-agent")
        .expect("polkit-agent entry");
    assert_eq!(disabled_polkit.source, AutostartSource::SystemOverridden);
    assert!(!disabled_polkit.enabled);
    let _ = step_expect_frame(&mut rt, "startup after system override disable");

    // 2. Re-enable `polkit-agent` -> enabled == true.
    let _ = rt.update_state(|state, _| {
        state.set_autostart_enabled("polkit-agent", true);
        true
    });
    let reenabled_polkit = host
        .list_autostart()
        .into_iter()
        .find(|e| e.id == "polkit-agent")
        .expect("polkit-agent entry");
    assert_eq!(reenabled_polkit.source, AutostartSource::System);
    assert!(reenabled_polkit.enabled);
    let _ = step_expect_frame(&mut rt, "startup after system re-enable");

    // 3. Open inline Add form, render it, and create a custom User startup application.
    let _ = rt.update_state(|state, _| {
        state.open_startup_add_form();
        true
    });
    assert!(rt.inspect_state(|s| s.startup.add_open));
    let _ = step_expect_frame(&mut rt, "startup add form open");

    let mut created = false;
    let _ = rt.update_state(|state, _| {
        created = state.create_autostart(&NewAutostartSpec {
            name: "Kylver Notes".to_owned(),
            exec: "kylver-notes --tray".to_owned(),
            comment: "Launch notes in background".to_owned(),
            icon: String::new(),
            terminal: false,
        });
        true
    });
    assert!(created);
    assert!(!rt.inspect_state(|s| s.startup.add_open));
    let user_entry = host
        .list_autostart()
        .into_iter()
        .find(|e| e.name == "Kylver Notes")
        .expect("created user startup app");
    assert_eq!(user_entry.source, AutostartSource::User);
    assert!(user_entry.enabled);
    let created_id = user_entry.id;
    let _ = step_expect_frame(&mut rt, "startup after adding custom app");

    // 4. Delete the user startup app and verify removal & clean redraw.
    let _ = rt.update_state(|state, _| {
        state.remove_autostart(&created_id);
        true
    });
    assert!(!host.list_autostart().iter().any(|e| e.id == created_id));
    let _ = step_expect_frame(&mut rt, "startup after deleting user app");
}
