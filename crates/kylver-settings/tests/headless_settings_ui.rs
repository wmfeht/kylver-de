//! Isolated headless unit & rendering tests for `kylver-settings` driven by
//! [`InMemorySettingsHost`] and GPU-free [`CpuPanelRuntime`].

use std::sync::Arc;

use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::{
    BarBackgroundMode, BarPosition, BarZone, LauncherLayout, NotificationAnchor,
    NotificationsConfig, PinnedLayout,
};
use kylver_settings::{
    InMemorySettingsHost, KylverSettingsHost, SETTINGS_HEIGHT, SETTINGS_WIDTH, SettingsPage,
    SettingsState, SingleInstanceServer, try_focus_existing_at, view,
};
use kylver_shell_core::CpuPanelRuntime;
use kylver_tokens::{ThemeOverride, TypeOverride, WallpaperFit};
use rune::FontSmoothing;

fn make_runtime(
    host: Arc<InMemorySettingsHost>,
    page: SettingsPage,
) -> CpuPanelRuntime<SettingsState> {
    let trait_host: Arc<dyn KylverSettingsHost> = host;
    let state = SettingsState::new(trait_host, page);
    CpuPanelRuntime::new(
        "org.kylver.Settings.test",
        state,
        view,
        (SETTINGS_WIDTH, SETTINGS_HEIGHT),
        1.0,
    )
    .expect("create GPU-free CpuPanelRuntime")
}

#[test]
fn renders_pages_one_through_four_cpu_only_with_instances_and_r8_atlas() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::Appearance);
    assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

    for page in [
        SettingsPage::Appearance,
        SettingsPage::Bar,
        SettingsPage::Launcher,
        SettingsPage::Notifications,
    ] {
        let _ = rt.update_state(|state, _| {
            state.navigate_to(page);
            true
        });
        let glass = rt.inspect_state(|s| s.glass_spec());
        let commit = rt
            .step_frame(0.016, glass)
            .expect("step_frame must succeed")
            .expect("dirty page must emit FrameCommitMeta");

        assert!(
            commit.instance_count > 10,
            "page {page:?} must render non-empty Rune instances, got {}",
            commit.instance_count
        );
        assert!(
            rt.max_seen_atlas_row() > 0,
            "page {page:?} must populate R8 CPU glyph atlas rows"
        );
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    }

    // Verify PanelGlassSpec reflects transparency settings cleanly.
    let glass_active = rt.inspect_state(|s| s.glass_spec());
    assert!(glass_active.blur_px > 0);
    assert!(glass_active.opacity_u8 < 255);

    let _ = rt.update_state(|state, _| {
        state.set_transparency_enabled(false);
        true
    });
    assert_eq!(
        rt.inspect_state(|s| s.glass_spec()),
        PanelGlassSpec::default()
    );
}

#[test]
fn cross_page_search_filtering_and_match_detection() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::Appearance);

    // Search for a notification-specific muted app ("Discord").
    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("discord");
        true
    });
    let (matches_notif, matches_appearance, matching) = rt.inspect_state(|s| {
        (
            s.page_matches_search(SettingsPage::Notifications),
            s.page_matches_search(SettingsPage::Appearance),
            s.matching_pages(),
        )
    });
    assert!(matches_notif, "Discord must match Notifications page");
    assert!(
        !matches_appearance,
        "Discord must not match Appearance page"
    );
    assert_eq!(matching, vec![SettingsPage::Notifications]);

    // Rendering Appearance while searching for "discord" exercises the cross-page empty hint.
    let commit = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("step_frame")
        .expect("empty-search hint must render");
    assert!(commit.instance_count > 5);
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);

    // Search for "frosted" matches Appearance.
    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("frosted");
        true
    });
    assert!(rt.inspect_state(|s| s.page_matches_search(SettingsPage::Appearance)));

    // Search for a pinned item ("Firefox") matches Launcher.
    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("firefox");
        true
    });
    assert!(rt.inspect_state(|s| s.page_matches_search(SettingsPage::Launcher)));

    // Search for a bar widget ("kylver.audio") matches Bar and Extensions.
    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("kylver.audio");
        true
    });
    assert!(rt.inspect_state(|s| s.page_matches_search(SettingsPage::Bar)));
    assert!(rt.inspect_state(|s| s.page_matches_search(SettingsPage::Extensions)));
}

#[test]
fn appearance_live_theme_switch_updates_look_colors_polarity_roundness_and_fonts() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::Appearance);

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
    assert_eq!(
        rt.inspect_state(|s| s.look.families.sans.clone()),
        "IBM Plex Sans"
    );
    assert_eq!(
        rt.inspect_state(|s| s.look.families.mono.clone()),
        "FiraCode Nerd Font"
    );
    assert!((rt.inspect_state(|s| s.look.base_font_size) - 14.0).abs() < 1e-4);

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

#[test]
fn bar_five_zone_add_move_reorder_remove_and_duplicate_prevention() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(
        Arc::clone(&host) as Arc<dyn KylverSettingsHost>,
        SettingsPage::Bar,
    );

    // Edge position & background mode.
    state.set_bar_position(BarPosition::Bottom);
    state.set_bar_background(BarBackgroundMode::Glassy);
    assert_eq!(state.shell_config.bar.position, BarPosition::Bottom);
    assert_eq!(state.shell_config.bar.background, BarBackgroundMode::Glassy);

    // Add unplaced widget (`kylver.perf`) to CenterBegin.
    assert!(state.add_widget_to_zone(BarZone::CenterBegin, "kylver.perf"));
    assert_eq!(
        state.effective_bar_layout().zone(BarZone::CenterBegin),
        &["kylver.perf".to_owned()]
    );

    // Duplicate prevention across ALL 5 zones.
    assert!(
        !state.add_widget_to_zone(BarZone::Left, "kylver.perf"),
        "already-placed widget must not be added twice"
    );
    assert!(
        !state.add_widget_to_zone(BarZone::Center, "   "),
        "blank widget ID must be rejected"
    );

    // Move `kylver.perf` from CenterBegin to Left (after `kylver.workspaces`).
    assert!(state.move_widget_to_zone("kylver.perf", BarZone::Left));
    assert!(
        state
            .effective_bar_layout()
            .zone(BarZone::CenterBegin)
            .is_empty()
    );
    assert_eq!(
        state.effective_bar_layout().zone(BarZone::Left),
        &["kylver.workspaces".to_owned(), "kylver.perf".to_owned()]
    );

    // Reorder `kylver.perf` up inside Left -> now index 0.
    assert!(state.move_widget_in_zone(BarZone::Left, "kylver.perf", -1));
    assert_eq!(
        state.effective_bar_layout().zone(BarZone::Left),
        &["kylver.perf".to_owned(), "kylver.workspaces".to_owned()]
    );

    // Remove `kylver.perf` from Left.
    assert!(state.remove_widget_from_zone(BarZone::Left, "kylver.perf"));
    assert_eq!(
        state.effective_bar_layout().zone(BarZone::Left),
        &["kylver.workspaces".to_owned()]
    );
    assert_eq!(state.effective_bar_layout().contains("kylver.perf"), None);
}

#[test]
fn launcher_layout_pinned_unpinning_and_inset_toggles() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(
        Arc::clone(&host) as Arc<dyn KylverSettingsHost>,
        SettingsPage::Launcher,
    );

    state.set_launcher_layout(LauncherLayout::Omacast);
    state.set_pinned_layout(PinnedLayout::List);
    state.update_shell_config(|cfg| {
        cfg.launcher.show_open_windows = false;
        cfg.launcher.max_recent = 20;
        cfg.launcher.top_inset_auto = false;
        cfg.launcher.top_inset_px = 48.0;
    });

    assert_eq!(state.shell_config.launcher.layout, LauncherLayout::Omacast);
    assert_eq!(
        state.shell_config.launcher.pinned_layout,
        PinnedLayout::List
    );
    assert!(!state.shell_config.launcher.show_open_windows);
    assert_eq!(state.shell_config.launcher.max_recent, 20);
    assert!(!state.shell_config.launcher.top_inset_auto);
    assert!((state.shell_config.launcher.top_inset_px - 48.0).abs() < 1e-4);

    assert_eq!(state.pinned_items.len(), 2);
    state.unpin_launcher_item("apps.foot");
    assert_eq!(state.pinned_items.len(), 1);
    assert_eq!(state.pinned_items[0].id, "apps.firefox");

    state.reload_launcher();
    assert_eq!(host.launcher_reloads(), 1);
}

#[test]
fn notifications_anchor_timeout_clamping_dnd_and_muted_app_removal() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(
        Arc::clone(&host) as Arc<dyn KylverSettingsHost>,
        SettingsPage::Notifications,
    );

    // Out-of-bounds timeouts, width, max_visible, history_limit clamp cleanly.
    let mut next = NotificationsConfig {
        anchor: NotificationAnchor::BottomLeft,
        group_by_app: false,
        max_visible: 99,
        width: 900,
        default_timeout_ms: 999_000,
        low_timeout_ms: 100,
        history_limit: 5,
        muted_apps: vec!["Discord".to_owned(), "Slack".to_owned()],
        ..NotificationsConfig::default()
    };
    state.set_notifications_config(next.clone());

    let cfg = &state.shell_config.notifications;
    assert_eq!(cfg.anchor, NotificationAnchor::BottomLeft);
    assert!(!cfg.group_by_app);
    assert_eq!(cfg.max_visible, 8);
    assert_eq!(cfg.width, 440);
    assert_eq!(cfg.default_timeout_ms, 30_000);
    assert_eq!(cfg.low_timeout_ms, 1_000);
    assert_eq!(cfg.history_limit, 20);

    // DND toggle and test notification.
    assert!(!state.diagnostics.notifications_status.dnd);
    state.set_dnd(true);
    assert!(state.diagnostics.notifications_status.dnd);
    state.send_test_notification();
    assert_eq!(host.test_notifications_sent(), 1);

    // Remove muted app pill (case-insensitive).
    state.remove_muted_notification_app("discord");
    assert_eq!(state.shell_config.notifications.muted_apps, vec!["Slack"]);

    // Verify reset restores notification defaults.
    next.muted_apps.clear();
    state.reset_defaults(Some("notifications"));
    assert_eq!(
        state.shell_config.notifications.anchor,
        NotificationAnchor::TopRight
    );
    assert!(state.shell_config.notifications.muted_apps.is_empty());
}

#[test]
fn single_instance_socket_round_trip_in_tempdir() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let sock = dir.path().join("kylver-settings.sock");
    let (server, _rx) = SingleInstanceServer::bind_at(sock.clone()).expect("bind");
    assert!(try_focus_existing_at(&sock, Some("appearance")));
    assert!(try_focus_existing_at(&sock, None));
    drop(server);
    assert!(!try_focus_existing_at(&sock, Some("appearance")));
}

#[test]
fn system_theme_edit_copies_into_user_themes_dir_without_overwriting() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(host.clone(), SettingsPage::Appearance);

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
