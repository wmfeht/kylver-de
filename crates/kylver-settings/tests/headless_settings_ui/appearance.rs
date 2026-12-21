// SPDX-License-Identifier: MIT

use super::*;
use kylver_tokens::{ThemeTone, TypeOverride, WallpaperFit};

#[test]
fn shell_theme_variant_is_live_per_preset_and_independent_of_app_sync() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Appearance, (MIN_WIDTH, MIN_HEIGHT));
    let _ = rt.update_state(|s, tx| {
        s.set_theme_preset("kylver-dark", tx);
        s.set_sync_global_tone(ThemeTone::Lighter);
        s.search_query.replace_text("theme variant");
        true
    });
    let original = host.theme_snapshot();
    assert!(rt.inspect_state(|s| s.page_matches_search(SettingsPage::Appearance)));
    step_expect_frame(&mut rt, "filtered variants");
    for (idx, tone) in ThemeTone::ALL.into_iter().enumerate().skip(1) {
        click_control(
            &mut rt,
            &format!("appearance-theme-variant-{idx}"),
            "variant",
        );
        let expected = kylver_kit::KylverLook::from_tokens(&original.tokens.with_tone(tone));
        rt.inspect_state(|s| {
            assert_eq!(s.look.bg_base, expected.bg_base);
            assert_eq!(s.look.text_base, expected.text_base);
            assert_eq!(s.sync_global_tone, ThemeTone::Lighter);
            assert_eq!(s.theme_snapshot, original);
        });
    }
    let contrast = rt.inspect_state(|s| s.look.bg_base);
    let _ = rt.update_state(|s, tx| {
        s.set_theme_preset("kylver-light", tx);
        assert_eq!(
            s.look.bg_base,
            kylver_kit::KylverLook::from_tokens(&s.theme_snapshot.tokens).bg_base
        );
        s.set_theme_preset("kylver-dark", tx);
        true
    });
    assert_eq!(rt.inspect_state(|s| s.look.bg_base), contrast);
    step_expect_frame(&mut rt, "restored variant");
    click_control(&mut rt, "appearance-theme-variant-0", "default");
    assert_eq!(
        rt.inspect_state(|s| s.look.bg_base),
        kylver_kit::KylverLook::from_tokens(&original.tokens).bg_base
    );
}

#[test]
fn appearance_live_theme_switch_updates_look_colors_polarity_roundness_and_fonts() {
    let (host, mut rt) = open_page(SettingsPage::Appearance);

    let initial_bg = rt.inspect_state(|s| s.look.bg_base);
    assert!(!rt.inspect_state(|s| s.look.is_light));

    // Switch to light preset -> polarity & bg_base update live immediately.
    let _ = rt.update_state(|state, tx| {
        state.set_theme_preset("kylver-light", tx);
        true
    });
    assert!(rt.inspect_state(|s| s.look.is_light));
    assert_ne!(rt.inspect_state(|s| s.look.bg_base), initial_bg);

    // Switch to custom theme (`everforest`) -> dark polarity + custom accent.
    let _ = rt.update_state(|state, tx| {
        state.set_theme_preset("everforest", tx);
        true
    });
    assert!(!rt.inspect_state(|s| s.look.is_light));
    assert_eq!(
        rt.inspect_state(|s| s.theme_snapshot.active_preset.clone()),
        "everforest"
    );

    // Patch roundness to 0% -> square corners (`look.round(10.0) == 0.0`).
    let _ = rt.update_state(|state, _| {
        state.patch_theme(ThemeOverride {
            roundness: Some(0.0),
            typography: Some(TypeOverride {
                sans: Some("IBM Plex Sans".to_owned()),
                mono: Some("FiraCode Nerd Font".to_owned()),
                base_size: Some(14.0),
            }),
            ..ThemeOverride::default()
        });
        true
    });
    assert_eq!(rt.inspect_state(|s| s.look.round(10.0)), 0.0);
    assert_custom_typography(&mut rt);

    // Wallpaper fit, picker, clear, and decoration switch.
    let _ = rt.update_state(|state, _| {
        state.set_wallpaper_fit(WallpaperFit::Contain);
        state.open_wallpaper_picker();
        state.clear_wallpaper();
        state.set_decoration("kylver.neon");
        true
    });
    assert_eq!(host.wallpaper_picker_opened(), 1);
    assert_eq!(
        rt.inspect_state(|s| s.theme_snapshot.tokens.wallpaper_fit),
        WallpaperFit::Contain
    );
    assert_eq!(
        rt.inspect_state(|s| s.theme_snapshot.tokens.decoration.clone()),
        "kylver.neon"
    );

    // Reset theme overrides restores preset defaults while keeping active preset.
    let _ = rt.update_state(|state, tx| {
        state.reset_theme_overrides(tx);
        true
    });
    assert_eq!(
        rt.inspect_state(|s| s.theme_snapshot.active_preset.clone()),
        "everforest"
    );
    assert!((rt.inspect_state(|s| s.look.roundness) - 1.0).abs() < 1e-4);
}

fn assert_custom_typography(rt: &mut Panel) {
    assert_eq!(
        rt.inspect_state(|s| s.look.families.sans.clone()),
        "IBM Plex Sans"
    );
    assert_eq!(
        rt.inspect_state(|s| s.look.families.mono.clone()),
        "FiraCode Nerd Font"
    );
    assert!((rt.inspect_state(|s| s.look.base_font_size) - 14.0).abs() < 1e-4);
}

#[test]
fn system_theme_edit_copies_into_user_themes_dir_without_overwriting() {
    let (host, mut state) = page_state(SettingsPage::Appearance);

    state.open_theme_in_editor(std::path::Path::new(
        "/usr/share/kylver/themes/everforest.toml",
    ));
    assert!(state.save_error.is_none());
    assert!(
        state
            .status_banner
            .as_deref()
            .is_some_and(|msg| msg.contains("Created user theme override"))
    );
    assert_eq!(
        host.recorded_editor_opens(),
        vec![kylver_services::EditorTarget::File(
            std::path::PathBuf::from("/virtual/config/kylver/themes/everforest.toml")
        )]
    );

    // Also exercise the real filesystem copy-on-edit helper in an isolated TempDir.
    let dir = tempfile::TempDir::new().expect("tempdir");
    let sys_dir = dir.path().join("sys/themes");
    let user_dir = dir.path().join("user/themes");
    std::fs::create_dir_all(&sys_dir).expect("create sys dir");
    let sys_file = sys_dir.join("nord.toml");
    std::fs::write(&sys_file, "preset = \"kylver-dark\"\n").expect("write sys theme");

    let (copied, created) =
        kylver_settings::copy_theme_file_on_edit(&sys_file, &user_dir).expect("copy");
    assert!(created);
    assert_eq!(copied, user_dir.join("nord.toml"));

    std::fs::write(
        &copied,
        "preset = \"kylver-dark\"\n[surface]\naccent = \"#88c0d0\"\n",
    )
    .expect("modify user copy");
    let (reused, created_again) =
        kylver_settings::copy_theme_file_on_edit(&sys_file, &user_dir).expect("reuse");
    assert!(!created_again);
    assert_eq!(reused, copied);
    assert!(
        std::fs::read_to_string(&reused)
            .expect("read preserved override")
            .contains("#88c0d0")
    );
}

#[test]
fn decoration_inheritance_toggles_persist_and_sync_across_appearance_and_bar_pages() {
    let (host, mut rt) = open_page(SettingsPage::Appearance);
    let _ = step_expect_frame(&mut rt, "initial appearance frame");

    // Defaults are opt-in (`false`) for backwards compatibility.
    assert!(!rt.inspect_state(|s| s.theme_snapshot.tokens.effects.shell_inherit_decorations));
    assert!(!rt.inspect_state(|s| s.theme_snapshot.tokens.effects.bar_decoration_effects));

    // 1. Toggle "Apply decorations to shell surfaces" (#92) on Appearance page.
    click_control(
        &mut rt,
        "settings-switch-shell-inherit-decorations",
        "shell inherit",
    );
    assert!(
        rt.inspect_state(|s| s.theme_snapshot.tokens.effects.shell_inherit_decorations),
        "toggling shell-inherit-decorations must persist and update state live"
    );
    assert!(
        host.theme_snapshot()
            .tokens
            .effects
            .shell_inherit_decorations
    );

    // 2. Toggle "Apply decoration shadow & glow to bar" (#63) on Appearance page.
    click_control(
        &mut rt,
        "settings-switch-appearance-bar-decoration-effects",
        "appearance bar deco",
    );
    assert!(
        rt.inspect_state(|s| s.theme_snapshot.tokens.effects.bar_decoration_effects),
        "toggling appearance-bar-decoration-effects must persist and update state live"
    );
    assert!(host.theme_snapshot().tokens.effects.bar_decoration_effects);

    // 3. Switch to Bar page and verify "Inherit decoration shadow & glow" reflects the same state
    //    and toggles back to false cleanly.
    click_control(&mut rt, "settings-nav-bar", "bar nav");
    assert!(rt.inspect_state(|s| s.theme_snapshot.tokens.effects.bar_decoration_effects));

    click_control(
        &mut rt,
        "settings-switch-bar-decoration-effects",
        "bar deco",
    );
    assert!(
        !rt.inspect_state(|s| s.theme_snapshot.tokens.effects.bar_decoration_effects),
        "toggling bar-decoration-effects on Bar page must persist false"
    );
    assert!(!host.theme_snapshot().tokens.effects.bar_decoration_effects);
    // Shell surface inheritance (#92) remains independently enabled!
    assert!(
        host.theme_snapshot()
            .tokens
            .effects
            .shell_inherit_decorations
    );
}

#[test]
fn appearance_window_spacing_controls_update_persist_search_and_render_cleanly() {
    let (host, mut rt) = open_page(SettingsPage::Appearance);
    let _ = step_expect_frame(&mut rt, "appearance initial window spacing");

    // 1. Default values match core defaults (inner=10 px, outer=12 px).
    rt.inspect_state(|s| {
        assert_gap_control(&s.window_inner_gap, 10.0);
        assert_gap_control(&s.window_outer_gap, 12.0);
    });
    search_window_gaps(&mut rt);

    let _ = rt.update_state(|state, tx| {
        state.search_query.text.clear();
        apply_gaps(state, 0.0, 0.0, tx);
        true
    });
    step_expect_frame(&mut rt, "gapless 0 px applied");
    assert_gap_sliders(&mut rt, 0, 0);
    assert_eq!(
        host.theme_snapshot().tokens.space.inner_gap_px(),
        0,
        "gapless inner gap must propagate to host theme snapshot"
    );
    assert_eq!(
        host.theme_snapshot().tokens.space.outer_gap_px(),
        0,
        "gapless outer gap must propagate to host theme snapshot"
    );

    for (input, expected, context) in [
        ((16.0, 24.0), (16, 24), "custom gaps 16/24"),
        ((-10.0, 128.0), (0, 64), "clamped gaps 0/64"),
    ] {
        let _ = rt.update_state(|state, tx| {
            apply_gaps(state, input.0, input.1, tx);
            true
        });
        step_expect_frame(&mut rt, context);
        assert_gap_sliders(&mut rt, expected.0, expected.1);
        assert_eq!(
            host.theme_snapshot().tokens.space.inner_gap_px(),
            expected.0
        );
        assert_eq!(
            host.theme_snapshot().tokens.space.outer_gap_px(),
            expected.1
        );
    }

    let _ = rt.update_state(|state, tx| {
        state.reset_theme_overrides(tx);
        true
    });
    step_expect_frame(&mut rt, "reset window gaps");
    assert_gap_sliders(&mut rt, 10, 12);
    assert!(
        rt.runtime().live_only_warnings().is_empty(),
        "window spacing UI must produce zero live_only_warnings: {:?}",
        rt.runtime().live_only_warnings()
    );
    round_trip_gaps_on_disk();
}

fn assert_gap_control(control: &kylver_settings::controls::SliderFieldState, expected: f64) {
    assert_eq!(control.slider.value(), expected);
    assert_eq!(control.field.value(), expected);
}

fn apply_gaps(state: &mut SettingsState, inner: f64, outer: f64, tx: &mut rune::Tx) {
    pages::appearance::apply_window_inner_gap(state, inner, tx);
    pages::appearance::apply_window_outer_gap(state, outer, tx);
}

fn assert_gap_sliders(rt: &mut Panel, inner: i32, outer: i32) {
    assert_eq!(
        rt.inspect_state(|s| s.window_inner_gap.slider.value()),
        f64::from(inner)
    );
    assert_eq!(
        rt.inspect_state(|s| s.window_outer_gap.slider.value()),
        f64::from(outer)
    );
}

fn search_window_gaps(rt: &mut Panel) {
    for query in ["gap", "spacing", "gapless"] {
        let _ = rt.update_state(|state, _| {
            state.search_query.text = query.to_owned();
            true
        });
        assert!(
            rt.inspect_state(|s| s.page_matches_search(SettingsPage::Appearance)),
            "Appearance page must match search query `{query}`"
        );
        step_expect_frame(rt, &format!("search `{query}`"));
        assert!(
            rt.runtime().find("appearance-window-inner-gap").is_some(),
            "search `{query}` must render appearance-window-inner-gap"
        );
        assert!(
            rt.runtime().find("appearance-window-outer-gap").is_some(),
            "search `{query}` must render appearance-window-outer-gap"
        );
    }
}

fn round_trip_gaps_on_disk() {
    use kylver_tokens::{SpaceOverride, ThemeStore};
    let tmp = tempfile::tempdir().expect("tempdir");
    let theme_path = tmp.path().join("theme.toml");
    let store = ThemeStore::load_from_paths(None, Some(theme_path.clone()));
    store
        .persist_user_override(&ThemeOverride {
            space: Some(SpaceOverride {
                inner_gap: Some(0.0),
                outer_gap: Some(22.0),
                ..SpaceOverride::default()
            }),
            ..ThemeOverride::default()
        })
        .expect("persist gaps to theme.toml");
    let reloaded = ThemeStore::load_from_paths(None, Some(theme_path));
    assert_eq!(reloaded.snapshot().tokens.space.inner_gap_px(), 0);
    assert_eq!(reloaded.snapshot().tokens.space.outer_gap_px(), 22);
}

#[test]
fn appearance_wallpaper_mode_and_target_selector_switch_modes() {
    let (_host, mut rt) = open_page(SettingsPage::Appearance);
    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("wallpaper");
        true
    });
    step_expect_frame(&mut rt, "wallpaper controls");
    assert_eq!(
        rt.inspect_state(|s| s.theme_snapshot.wallpaper_config.mode),
        kylver_tokens::WallpaperMode::Same
    );

    click_control(&mut rt, "appearance-wallpaper-mode-1", "Per Monitor mode");
    assert_eq!(
        rt.inspect_state(|s| s.theme_snapshot.wallpaper_config.mode),
        kylver_tokens::WallpaperMode::PerMonitor
    );
    click_control(&mut rt, "appearance-wallpaper-target-1", "Select output");
    assert!(rt.inspect_state(|s| s.wallpaper_target_output.is_some()));

    click_control(&mut rt, "appearance-wallpaper-mode-2", "Span mode");
    assert_eq!(
        rt.inspect_state(|s| s.theme_snapshot.wallpaper_config.mode),
        kylver_tokens::WallpaperMode::Span
    );
}

#[test]
fn live_settings_host_wallpaper_fit_and_clear_target_span_and_per_monitor_entries() {
    use kylver_services::ServicePaths;
    use kylver_settings::host::{KylverSettingsHost, LiveSettingsHost};
    use kylver_tokens::{MonitorSelector, ThemeStore, WallpaperMode, WallpaperState};

    let tmp = tempfile::tempdir().expect("tempdir");
    let theme_path = tmp.path().join("theme.toml");
    let state_path = tmp.path().join("wallpapers.toml");
    std::fs::write(&theme_path, "preset = \"nord\"\n").expect("write theme.toml");

    let store = ThemeStore::load_from_paths_full(
        None,
        Some(theme_path.clone()),
        Vec::new(),
        Some(state_path.clone()),
        Vec::new(),
    );
    store
        .persist_user_wallpaper_mode("nord", WallpaperMode::PerMonitor)
        .expect("mode");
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

    let paths = ServicePaths {
        user_theme: Some(theme_path),
        state_dir: Some(tmp.path().to_path_buf()),
        ..ServicePaths::offline()
    };
    let host = LiveSettingsHost::with_service_paths(
        paths,
        None,
        tmp.path().join("nonexistent.sock"),
        None,
    );

    host.set_wallpaper_fit(WallpaperMode::Span, None, WallpaperFit::Stretch)
        .expect("span fit");
    let after_span = WallpaperState::load_from_file(&state_path);
    let entry = after_span.get("nord").expect("entry");
    assert_eq!(entry.path, "/wp/default.png");
    assert_eq!(entry.fit, WallpaperFit::Cover);
    assert_eq!(
        entry.span_image(),
        Some(("/wp/span.png", WallpaperFit::Stretch))
    );

    host.set_wallpaper_fit(
        WallpaperMode::PerMonitor,
        Some("DP-1"),
        WallpaperFit::Contain,
    )
    .expect("dp1 fit");
    let after_dp1 = WallpaperState::load_from_file(&state_path);
    let entry = after_dp1.get("nord").expect("entry");
    assert_eq!(entry.path, "/wp/default.png");
    assert_eq!(entry.outputs[0].path, "/wp/dp1.png");
    assert_eq!(entry.outputs[0].fit, WallpaperFit::Contain);

    host.set_wallpaper_fit(
        WallpaperMode::PerMonitor,
        Some("DP-2"),
        WallpaperFit::Center,
    )
    .expect("dp2 fallback fit");
    let after_dp2 = WallpaperState::load_from_file(&state_path);
    let entry = after_dp2.get("nord").expect("entry");
    assert_eq!(entry.outputs.len(), 1);
    assert_eq!(entry.fit, WallpaperFit::Center);

    host.clear_wallpaper().expect("clear default");
    let after_clear = WallpaperState::load_from_file(&state_path);
    let entry = after_clear.get("nord").expect("entry preserved");
    assert_eq!(entry.mode, WallpaperMode::PerMonitor);
    assert!(entry.path.is_empty());
    assert_eq!(entry.outputs.len(), 1);
    assert_eq!(
        entry.span_image(),
        Some(("/wp/span.png", WallpaperFit::Stretch))
    );
}

#[test]
fn live_settings_host_span_fit_inheriting_default_reloads_theme_without_materializing_span() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    use kylver_protocol::ipc::{ControlRequest, ControlResponse, ThemeCommand};
    use kylver_services::ServicePaths;
    use kylver_settings::host::{KylverSettingsHost, LiveSettingsHost};
    use kylver_tokens::{ThemeStore, WallpaperMode, WallpaperState};

    let tmp = tempfile::tempdir().expect("tempdir");
    let theme_path = tmp.path().join("theme.toml");
    let state_path = tmp.path().join("wallpapers.toml");
    let sock_path = tmp.path().join("control.sock");
    std::fs::write(&theme_path, "preset = \"nord\"\n").expect("write theme.toml");

    let store = ThemeStore::load_from_paths_full(
        None,
        Some(theme_path.clone()),
        Vec::new(),
        Some(state_path.clone()),
        Vec::new(),
    );
    store
        .persist_user_wallpaper_mode("nord", WallpaperMode::Span)
        .expect("mode");
    store
        .persist_user_wallpaper("nord", Some("/wp/default.png"), Some(WallpaperFit::Cover))
        .expect("default");

    let listener = UnixListener::bind(&sock_path).expect("bind mock ipc socket");
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept client");
        let mut line = String::new();
        BufReader::new(stream.try_clone().expect("clone"))
            .read_line(&mut line)
            .expect("read request");
        let req: ControlRequest = serde_json::from_str(line.trim()).expect("parse request");
        let resp = serde_json::to_string(&ControlResponse::ok("reloaded")).expect("serialize");
        stream.write_all(resp.as_bytes()).expect("write resp");
        stream.write_all(b"\n").expect("write newline");
        req
    });

    let paths = ServicePaths {
        user_theme: Some(theme_path),
        state_dir: Some(tmp.path().to_path_buf()),
        ..ServicePaths::offline()
    };
    let host = LiveSettingsHost::with_service_paths(paths, None, sock_path, None);

    host.set_wallpaper_fit(WallpaperMode::Span, None, WallpaperFit::Contain)
        .expect("span fit inheriting default");

    let received = server.join().expect("ipc server thread");
    assert!(
        matches!(
            received,
            ControlRequest::Theme {
                command: ThemeCommand::Reload
            }
        ),
        "expected ThemeCommand::Reload, got {received:?}"
    );

    let after = WallpaperState::load_from_file(&state_path);
    let entry = after.get("nord").expect("entry");
    assert_eq!(entry.path, "/wp/default.png");
    assert_eq!(entry.fit, WallpaperFit::Contain);
    assert!(entry.span.is_none());
}
