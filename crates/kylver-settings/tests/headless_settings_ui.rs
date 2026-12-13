//! Isolated headless unit & rendering tests for `kylver-settings` driven by
//! [`InMemorySettingsHost`] and GPU-free [`CpuPanelRuntime`].

use std::sync::Arc;

use kylver_luau::{
    DEFAULT_RESIZE_STEP_PX, KeybindCategory, MAX_RESIZE_STEP_PX, MIN_RESIZE_STEP_PX,
    SettingFieldKind, SettingFieldSchema,
};
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::{
    BarBackgroundMode, BarPosition, BarZone, EditorTarget, LauncherLayout, NotificationAnchor,
    NotificationsConfig, PinnedLayout,
};
use kylver_settings::{
    ExtensionHealth, ExtensionSettingsDescriptor, InMemorySettingsHost, KylverSettingsHost,
    SETTINGS_HEIGHT, SETTINGS_WIDTH, SettingsPage, SettingsState, SingleInstanceServer,
    dispatch_pointer_button, key_event_to_chord, pages, reconcile_post_frame_recording,
    try_focus_existing_at, view,
};
use kylver_shell_core::CpuPanelRuntime;
use kylver_tokens::{ThemeOverride, TypeOverride, WallpaperFit};
use rune::{FontSmoothing, Key, KeyEvent, Mods, PointerButton};
use serde_json::json;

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

    for page in SettingsPage::ALL {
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

    // Pages 5-8 cross-page search coverage.
    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("keybinds.luau");
        true
    });
    assert!(rt.inspect_state(|s| s.page_matches_search(SettingsPage::Keybinds)));

    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("world clocks");
        true
    });
    assert!(rt.inspect_state(|s| s.page_matches_search(SettingsPage::Extensions)));

    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("screensaver");
        true
    });
    assert!(rt.inspect_state(|s| s.page_matches_search(SettingsPage::System)));

    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("smithay");
        true
    });
    assert!(rt.inspect_state(|s| s.page_matches_search(SettingsPage::About)));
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

    // Add unplaced widget (`kylver.perf`) to CenterBegin (after default `kylver.media`).
    assert!(state.add_widget_to_zone(BarZone::CenterBegin, "kylver.perf"));
    assert_eq!(
        state.effective_bar_layout().zone(BarZone::CenterBegin),
        &["kylver.media".to_owned(), "kylver.perf".to_owned()]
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
    assert_eq!(
        state.effective_bar_layout().zone(BarZone::CenterBegin),
        &["kylver.media".to_owned()]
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

#[test]
fn keybinds_page_recording_conflicts_resize_step_reset_and_luau_handoff() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::Keybinds);

    // All 3 keybind categories are populated.
    let categories_present = rt.inspect_state(|s| {
        KeybindCategory::ALL
            .iter()
            .all(|cat| s.keybinds.iter().any(|kb| kb.category == *cat))
    });
    assert!(
        categories_present,
        "all 3 keybind categories must be present"
    );

    // Helper chord conversion sanity checks.
    let mod_d = KeyEvent {
        key: Key::Text("d".to_owned()),
        mods: Mods {
            logo: true,
            ..Mods::default()
        },
    };
    assert_eq!(key_event_to_chord(&mod_d).as_deref(), Some("Mod+D"));
    let lock_only = KeyEvent {
        key: Key::CapsLock,
        mods: Mods::default(),
    };
    assert_eq!(key_event_to_chord(&lock_only), None);

    // 1. Start recording on `launcher_toggle`, then press Escape -> cancels without closing!
    let _ = rt.update_state(|state, tx| {
        state.start_recording_keybind("launcher_toggle");
        assert_eq!(state.recording_keybind.as_deref(), Some("launcher_toggle"));
        let consumed = state.handle_key(&KeyEvent::from(Key::Escape), tx);
        assert!(consumed);
        true
    });
    assert!(rt.inspect_state(|s| s.recording_keybind.is_none()));
    assert!(
        !rt.inspect_state(|s| s.should_close),
        "Escape during keybind recording must NOT close the Settings window"
    );

    // 2. Start recording again: lock/modifier-only key waits without finishing recording.
    let _ = rt.update_state(|state, tx| {
        state.start_recording_keybind("launcher_toggle");
        let consumed = state.handle_key(&lock_only, tx);
        assert!(consumed);
        true
    });
    assert_eq!(
        rt.inspect_state(|s| s.recording_keybind.clone()),
        Some("launcher_toggle".to_owned())
    );

    // Render while recording to ensure "Press keys..." state renders cleanly.
    let commit = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("step_frame while recording")
        .expect("recording frame commit");
    assert!(commit.instance_count > 10);
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);

    // 3. Pressing Mod+D commits the new chord and clears recording.
    let _ = rt.update_state(|state, tx| {
        assert!(state.handle_key(&mod_d, tx));
        true
    });
    assert!(rt.inspect_state(|s| s.recording_keybind.is_none()));
    let launcher_kb = rt
        .inspect_state(|s| {
            s.keybinds
                .iter()
                .find(|kb| kb.id == "launcher_toggle")
                .cloned()
        })
        .expect("launcher_toggle keybind");
    assert_eq!(launcher_kb.current_chord, "Mod+D");
    assert!(launcher_kb.overridden);
    assert!(launcher_kb.conflict_with.is_empty());

    // 4. Binding a duplicate chord (`Mod+Return`, used by `terminal_open`) surfaces conflicts.
    let mod_enter = KeyEvent {
        key: Key::Enter,
        mods: Mods {
            logo: true,
            ..Mods::default()
        },
    };
    let _ = rt.update_state(|state, tx| {
        state.start_recording_keybind("launcher_toggle");
        assert!(state.handle_key(&mod_enter, tx));
        true
    });
    let (launcher_conflicts, terminal_conflicts, banner) = rt.inspect_state(|s| {
        let l = s
            .keybinds
            .iter()
            .find(|kb| kb.id == "launcher_toggle")
            .expect("launcher")
            .conflict_with
            .clone();
        let t = s
            .keybinds
            .iter()
            .find(|kb| kb.id == "terminal_open")
            .expect("terminal")
            .conflict_with
            .clone();
        (l, t, s.status_banner.clone())
    });
    assert_eq!(launcher_conflicts, vec!["terminal_open"]);
    assert_eq!(terminal_conflicts, vec!["launcher_toggle"]);
    assert!(
        banner
            .as_deref()
            .is_some_and(|b| b.contains("conflicts with")),
        "conflict banner must explain colliding action, got {banner:?}"
    );

    // Render with conflict badges active.
    let commit = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("step_frame with conflicts")
        .expect("conflict frame commit");
    assert!(commit.instance_count > 10);
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);

    // 5. Per-row reset restores default chord and clears conflicts.
    let _ = rt.update_state(|state, _| {
        state.reset_keybind("launcher_toggle");
        true
    });
    let reset_kb = rt
        .inspect_state(|s| {
            s.keybinds
                .iter()
                .find(|kb| kb.id == "launcher_toggle")
                .cloned()
        })
        .expect("launcher_toggle");
    assert_eq!(reset_kb.current_chord, "Mod+Space");
    assert!(!reset_kb.overridden);
    assert!(reset_kb.conflict_with.is_empty());

    // 6. Resize step clamping & reset-all keybinds.
    let _ = rt.update_state(|state, _| {
        state.set_keybind("window_close", "Mod+Q");
        state.set_resize_step_px(500);
        assert_eq!(state.resize_step_px, MAX_RESIZE_STEP_PX);
        state.set_resize_step_px(4);
        assert_eq!(state.resize_step_px, MIN_RESIZE_STEP_PX);
        state.set_resize_step_px(96);
        assert_eq!(state.resize_step_px, 96);
        state.reset_all_keybinds();
        true
    });
    assert_eq!(
        rt.inspect_state(|s| s.resize_step_px),
        DEFAULT_RESIZE_STEP_PX
    );
    assert!(rt.inspect_state(|s| s.keybinds.iter().all(|kb| !kb.overridden)));

    // 7. Opening keybinds.luau and reloading workflows.
    let _ = rt.update_state(|state, _| {
        let wf = state
            .luau_configs
            .iter()
            .find(|c| c.id == "kylver.keybinds")
            .expect("kylver.keybinds luau config")
            .target
            .clone();
        state.open_in_editor(&wf);
        state.reload_workflows();
        true
    });
    assert_eq!(host.workflow_reloads(), 1);
    assert!(matches!(
        host.recorded_editor_opens().last(),
        Some(EditorTarget::BundledPlugin { entry_file, .. }) if entry_file == "keybinds.luau"
    ));
}

#[test]
fn extensions_page_scripts_toggles_traceback_schema_mutations_and_editor_handoff() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::Extensions);

    // 1. Layout & decoration switching, reload, and editor handoff.
    let _ = rt.update_state(|state, _| {
        state.set_layout("kylver.dwindle");
        state.set_decoration("kylver.minimal");
        state.reload_decorations();
        let layout_target = state
            .luau_configs
            .iter()
            .find(|c| c.id == "kylver.dwindle")
            .expect("dwindle layout config")
            .target
            .clone();
        state.open_in_editor(&layout_target);
        let deco_target = state
            .decorations
            .iter()
            .find(|d| d.id == "kylver.minimal")
            .expect("minimal decoration")
            .editor_target
            .clone();
        state.open_in_editor(&deco_target);
        true
    });
    assert_eq!(
        rt.inspect_state(|s| s.diagnostics.active_layout.clone()),
        "kylver.dwindle"
    );
    assert_eq!(
        rt.inspect_state(|s| s.diagnostics.active_decoration.clone()),
        "kylver.minimal"
    );
    assert_eq!(host.decoration_reloads(), 1);
    assert_eq!(host.recorded_editor_opens().len(), 2);

    // 2. Enable/disable toggle, reload extension, and Luau error traceback toggle.
    let _ = rt.update_state(|state, _| {
        state.set_extension_enabled("kylver.perf", false);
        state.reload_extension("kylver.clock");
        state.toggle_extension_traceback("kylver.broken");
        state.select_extension("kylver.clock");
        true
    });
    let perf = rt
        .inspect_state(|s| s.extensions.iter().find(|e| e.id == "kylver.perf").cloned())
        .expect("kylver.perf");
    assert!(!perf.enabled);
    assert_eq!(perf.health, ExtensionHealth::Disabled);
    assert_eq!(host.reloaded_extensions(), vec!["kylver.clock"]);
    assert!(rt.inspect_state(|s| s.expanded_tracebacks.contains("kylver.broken")));

    // 3. Mutate all declarative schema types on `kylver.clock`: Bool, Int, Float, Enum, String, StringList.
    let _ = rt.update_state(|state, _| {
        state.update_extension_setting("kylver.clock", "show_seconds", json!(true));
        state.update_extension_setting("kylver.clock", "refresh_interval", json!(15));
        state.update_extension_setting("kylver.clock", "scale", json!(1.5));
        state.update_extension_setting("kylver.clock", "format", json!("12h"));
        state.update_extension_setting("kylver.clock", "timezone", json!("Asia/Tokyo"));
        state.update_extension_setting("kylver.clock", "custom_prefix", json!("LOC "));
        state.add_extension_string_list_item("kylver.clock", "world_clocks", "Berlin");
        state.remove_extension_string_list_item("kylver.clock", "world_clocks", 1);
        let clock = state
            .extensions
            .iter()
            .find(|e| e.id == "kylver.clock")
            .expect("kylver.clock")
            .clone();
        let target = pages::extensions::extension_editor_target(state, &clock);
        state.open_in_editor(&target);
        true
    });

    let clock = rt
        .inspect_state(|s| {
            s.extensions
                .iter()
                .find(|e| e.id == "kylver.clock")
                .cloned()
        })
        .expect("kylver.clock");
    assert_eq!(clock.values["show_seconds"], json!(true));
    assert_eq!(clock.values["refresh_interval"], json!(15));
    assert_eq!(clock.values["scale"], json!(1.5));
    assert_eq!(clock.values["format"], json!("12h"));
    assert_eq!(clock.values["timezone"], json!("Asia/Tokyo"));
    assert_eq!(clock.values["custom_prefix"], json!("LOC "));
    assert_eq!(clock.values["world_clocks"], json!(["UTC", "Berlin"]));
    assert!(matches!(
        host.recorded_editor_opens().last(),
        Some(EditorTarget::BundledPlugin { entry_file, .. }) if entry_file == "init.luau"
    ));

    // Render Extensions page with expanded traceback + rich schema controls cleanly.
    let commit = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("step_frame on Extensions")
        .expect("Extensions frame commit");
    assert!(commit.instance_count > 20);
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);
}

#[test]
fn system_page_idle_editor_ipc_portal_and_no_display_monitor_controls() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::System);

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

        state.set_preferred_editor(Some("  zed --wait  ".to_owned()));
        assert_eq!(
            state.shell_config.general.editor.as_deref(),
            Some("zed --wait")
        );
        assert_eq!(state.diagnostics.detected_editor, "zed --wait");

        state.set_preferred_editor(Some("   ".to_owned()));
        assert_eq!(state.shell_config.general.editor, None);
        assert_eq!(state.diagnostics.detected_editor, "nvim (foot)");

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

#[test]
fn about_page_diagnostics_paths_reload_all_and_two_step_reset_confirmation() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::About);

    // 1. Extension health counts & path editor handoff.
    let (active, disabled, errors) = rt.inspect_state(|s| {
        let mut a = 0usize;
        let mut d = 0usize;
        let mut e = 0usize;
        for ext in &s.extensions {
            match &ext.health {
                ExtensionHealth::Active => a += 1,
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

    // 2. Two-step Reset Defaults confirmation:
    //    - Confirming while disarmed is a no-op.
    //    - Arming sets confirm_reset_all without resetting yet.
    //    - Cancel disarms without resetting.
    //    - Arm + Confirm resets all defaults and disarms.
    let _ = rt.update_state(|state, _| {
        state.set_keybind("window_close", "Mod+Q");
        state.confirm_reset_all_defaults();
        true
    });
    assert!(host.reset_defaults_calls().is_empty());

    let _ = rt.update_state(|state, _| {
        state.arm_reset_all();
        true
    });
    assert!(rt.inspect_state(|s| s.confirm_reset_all));
    assert!(host.reset_defaults_calls().is_empty());

    // Render armed confirmation state ("Confirm Reset" + "Cancel").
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
    assert!(host.reset_defaults_calls().is_empty());

    let _ = rt.update_state(|state, _| {
        state.arm_reset_all();
        state.confirm_reset_all_defaults();
        true
    });
    assert!(!rt.inspect_state(|s| s.confirm_reset_all));
    assert_eq!(host.reset_defaults_calls(), vec![None]);
    assert!(rt.inspect_state(|s| s.keybinds.iter().all(|kb| !kb.overridden)));
}

#[test]
fn keybind_recording_handles_wayland_ctrl_cmd_modifiers_rejects_bare_text_and_yields_to_text_focus()
{
    // Wayland sets `cmd: ctrl` alongside `ctrl: true`; `Ctrl+<key>` must NOT become `Mod+Ctrl+<key>`.
    let ctrl_d = KeyEvent {
        key: Key::Command('d'),
        mods: Mods {
            ctrl: true,
            cmd: true,
            ..Mods::default()
        },
    };
    assert_eq!(key_event_to_chord(&ctrl_d).as_deref(), Some("Ctrl+D"));

    let ctrl_shift_d = KeyEvent {
        key: Key::Command('d'),
        mods: Mods {
            ctrl: true,
            cmd: true,
            shift: true,
            ..Mods::default()
        },
    };
    assert_eq!(
        key_event_to_chord(&ctrl_shift_d).as_deref(),
        Some("Ctrl+Shift+D")
    );

    let alt_d = KeyEvent {
        key: Key::Text("d".to_owned()),
        mods: Mods {
            alt: true,
            ..Mods::default()
        },
    };
    assert_eq!(key_event_to_chord(&alt_d).as_deref(), Some("Mod+D"));

    let super_shift_1 = KeyEvent {
        key: Key::Text("!".to_owned()),
        mods: Mods {
            logo: true,
            shift: true,
            ..Mods::default()
        },
    };
    assert_eq!(
        key_event_to_chord(&super_shift_1).as_deref(),
        Some("Mod+Shift+1")
    );

    // Special keys: arrows, function keys, Backspace, Print.
    assert_eq!(
        key_event_to_chord(&KeyEvent {
            key: Key::Left,
            mods: Mods {
                logo: true,
                ..Mods::default()
            },
        })
        .as_deref(),
        Some("Mod+Left")
    );
    assert_eq!(
        key_event_to_chord(&KeyEvent::from(Key::Function(5))).as_deref(),
        Some("F5")
    );
    assert_eq!(
        key_event_to_chord(&KeyEvent {
            key: Key::Backspace,
            mods: Mods {
                logo: true,
                ..Mods::default()
            },
        })
        .as_deref(),
        Some("Mod+BackSpace")
    );
    assert_eq!(
        key_event_to_chord(&KeyEvent::from(Key::PrintScreen)).as_deref(),
        Some("Print")
    );

    // Bare printable characters (even with Shift only) must be rejected.
    let bare_f = KeyEvent::from(Key::Text("f".to_owned()));
    let bare_space = KeyEvent::from(Key::Text(" ".to_owned()));
    let shift_a = KeyEvent {
        key: Key::Text("A".to_owned()),
        mods: Mods {
            shift: true,
            ..Mods::default()
        },
    };
    assert_eq!(key_event_to_chord(&bare_f), None);
    assert_eq!(key_event_to_chord(&bare_space), None);
    assert_eq!(key_event_to_chord(&shift_a), None);

    // Verify interactive recording behavior in SettingsState via CpuPanelRuntime.
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::Keybinds);

    // 1. Bare printable key during recording shows guidance banner and does not overwrite chord.
    let _ = rt.update_state(|state, tx| {
        state.start_recording_keybind("launcher_toggle");
        assert!(state.handle_key(&bare_f, tx));
        true
    });
    assert_eq!(
        rt.inspect_state(|s| s.recording_keybind.as_deref().map(str::to_owned)),
        Some("launcher_toggle".to_owned())
    );
    assert!(rt.inspect_state(|s| {
        s.status_banner
            .as_deref()
            .is_some_and(|b| b.contains("Mod") && b.contains("Ctrl"))
    }));
    assert_eq!(
        rt.inspect_state(|s| {
            s.keybinds
                .iter()
                .find(|kb| kb.id == "launcher_toggle")
                .expect("launcher_toggle")
                .current_chord
                .clone()
        }),
        "Mod+Space"
    );

    // 2. Wayland Ctrl+D commits "Ctrl+D" (not "Mod+Ctrl+D").
    let _ = rt.update_state(|state, tx| {
        assert!(state.handle_key(&ctrl_d, tx));
        true
    });
    assert_eq!(
        rt.inspect_state(|s| {
            s.keybinds
                .iter()
                .find(|kb| kb.id == "launcher_toggle")
                .expect("launcher_toggle")
                .current_chord
                .clone()
        }),
        "Ctrl+D"
    );

    // 3. Focusing a text input (such as global search) cancels recording and does not hijack keys.
    let _ = rt.update_state(|state, tx| {
        state.start_recording_keybind("window_close");
        state.search_query.focused = true;
        let consumed = state.handle_key(&ctrl_d, tx);
        assert!(
            !consumed,
            "focused text input must cancel recording and pass key through"
        );
        assert!(state.recording_keybind.is_none());
        true
    });

    // 4. `poll()` also clears recording if a text input gains focus.
    let _ = rt.update_state(|state, tx| {
        state.start_recording_keybind("window_close");
        state.search_query.focused = true;
        assert!(state.poll(tx));
        assert!(state.recording_keybind.is_none());
        true
    });
}

#[test]
fn extensions_pathological_numeric_schema_bounds_render_without_panicking() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::Extensions);

    let _ = rt.update_state(|state, _| {
        state.extensions.push(ExtensionSettingsDescriptor {
            id: "test.pathological".to_owned(),
            name: "Pathological Bounds".to_owned(),
            version: "0.1.0".to_owned(),
            description: "Tests defensive numeric schema bounds".to_owned(),
            enabled: true,
            is_bar_widget: false,
            health: ExtensionHealth::Active,
            settings_schema: vec![
                SettingFieldSchema {
                    key: "inverted_int".to_owned(),
                    label: "Inverted Int".to_owned(),
                    description: None,
                    section: None,
                    kind: SettingFieldKind::Int {
                        min: Some(100),
                        max: Some(10),
                        step: Some(0),
                        unit: None,
                    },
                },
                SettingFieldSchema {
                    key: "high_min_int".to_owned(),
                    label: "High Min Int".to_owned(),
                    description: None,
                    section: None,
                    kind: SettingFieldKind::Int {
                        min: Some(20_000),
                        max: None,
                        step: Some(-5),
                        unit: None,
                    },
                },
                SettingFieldSchema {
                    key: "low_max_int".to_owned(),
                    label: "Low Max Int".to_owned(),
                    description: None,
                    section: None,
                    kind: SettingFieldKind::Int {
                        min: None,
                        max: Some(-20_000),
                        step: None,
                        unit: None,
                    },
                },
                SettingFieldSchema {
                    key: "nan_float".to_owned(),
                    label: "NaN Float".to_owned(),
                    description: None,
                    section: None,
                    kind: SettingFieldKind::Float {
                        min: Some(f64::NAN),
                        max: Some(f64::INFINITY),
                        step: Some(0.0),
                        unit: None,
                    },
                },
                SettingFieldSchema {
                    key: "inverted_float".to_owned(),
                    label: "Inverted Float".to_owned(),
                    description: None,
                    section: None,
                    kind: SettingFieldKind::Float {
                        min: Some(50.0),
                        max: Some(10.0),
                        step: Some(-1.0),
                        unit: None,
                    },
                },
            ],
            values: json!({
                "inverted_int": 50,
                "high_min_int": 25_000,
                "low_max_int": -25_000,
                "nan_float": 1.0,
                "inverted_float": 25.0,
            }),
            bundled_dir: None,
            user_dir: None,
            entry_file: "init.luau".to_owned(),
        });
        state.select_extension("test.pathological");
        true
    });

    let commit = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("step_frame must not panic on pathological bounds")
        .expect("frame commit");
    assert!(commit.instance_count > 10);
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);
}

#[test]
fn pages_five_through_eight_search_keywords_always_render_matching_sections() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(
        Arc::clone(&host) as Arc<dyn KylverSettingsHost>,
        SettingsPage::Keybinds,
    );

    // Every keyword in SEARCH_KEYWORDS for Pages 5-8 must produce non-empty build() output.
    let cases: &[(SettingsPage, &str)] = &[
        (SettingsPage::Keybinds, pages::keybinds::SEARCH_KEYWORDS),
        (SettingsPage::Extensions, pages::extensions::SEARCH_KEYWORDS),
        (SettingsPage::System, pages::system::SEARCH_KEYWORDS),
        (SettingsPage::About, pages::about::SEARCH_KEYWORDS),
    ];

    for &(page, keywords) in cases {
        for word in keywords.split_whitespace() {
            state.navigate_to(page);
            state.search_query.replace_text(word);
            assert!(
                state.page_matches_search(page),
                "page {page:?} must report match for its own keyword `{word}`"
            );
            let mut menu_layer = Vec::new();
            let built = match page {
                SettingsPage::Keybinds => pages::keybinds::build(&state),
                SettingsPage::Extensions => pages::extensions::build(&state, &mut menu_layer),
                SettingsPage::System => pages::system::build(&state),
                SettingsPage::About => pages::about::build(&state),
                _ => unreachable!(),
            };
            assert!(
                !built.is_empty(),
                "page {page:?} build() must not return empty for keyword `{word}`"
            );
        }
    }

    // Searching a schema field on a NON-selected extension (`kylver.clock` while `kylver.workspaces`
    // is selected) must surface `kylver.clock`'s settings section cleanly.
    state.navigate_to(SettingsPage::Extensions);
    state.select_extension("kylver.workspaces");
    state.search_query.replace_text("world clocks");
    assert!(state.page_matches_search(SettingsPage::Extensions));
    let mut menu_layer = Vec::new();
    let built = pages::extensions::build(&state, &mut menu_layer);
    // Expect both INSTALLED SHELL EXTENSIONS (heading + card) AND CLOCK SETTINGS (heading + card).
    assert!(
        built.len() >= 4,
        "searching a non-selected extension's schema field must render its settings section, got {} elements",
        built.len()
    );
}

#[test]
fn pointer_click_toggles_switches_and_cancels_keybind_recording() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::Keybinds);

    let step = |rt: &mut CpuPanelRuntime<SettingsState>| {
        if let Some(commit) = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("step_frame")
        {
            rt.on_frame_done(commit.slot_idx, commit.frame_seq);
            let _ = reconcile_post_frame_recording(rt);
        }
    };
    let click = |rt: &mut CpuPanelRuntime<SettingsState>, x: f32, y: f32| {
        rt.pointer_move(x, y);
        dispatch_pointer_button(rt, x, y, PointerButton::Primary, true);
        dispatch_pointer_button(rt, x, y, PointerButton::Primary, false);
        step(rt);
    };

    step(&mut rt);

    // Discover the exact hit y-coordinates for the first two keybind capture buttons along the
    // right-hand capture column (x = 815.0 in the 960x720 viewport).
    let capture_x = 815.0_f32;
    let mut first_btn: Option<(String, f32)> = None;
    let mut second_btn: Option<(String, f32)> = None;
    for y_step in (90..360).step_by(12) {
        let y = y_step as f32;
        let _ = rt.update_state(|s, _| {
            s.cancel_recording_keybind();
            true
        });
        step(&mut rt);
        click(&mut rt, capture_x, y);
        if let Some(hit_id) = rt.inspect_state(|s| s.recording_keybind.clone()) {
            match (&first_btn, &second_btn) {
                (None, _) => first_btn = Some((hit_id, y)),
                (Some((first_id, _)), None) if *first_id != hit_id => {
                    second_btn = Some((hit_id, y));
                    break;
                }
                _ => {}
            }
        }
    }

    let (first_id, first_y) = first_btn.expect("must hit first keybind capture button");
    let (second_id, second_y) = second_btn.expect("must hit second keybind capture button");
    assert_ne!(first_id, second_id);

    // Reset recording state cleanly before exercising all 3 pointer interaction cases.
    let _ = rt.update_state(|s, _| {
        s.cancel_recording_keybind();
        true
    });
    step(&mut rt);

    // Click first capture button -> starts recording `first_id`.
    click(&mut rt, capture_x, first_y);
    assert_eq!(
        rt.inspect_state(|s| s.recording_keybind.clone()),
        Some(first_id.clone())
    );

    // (a) Clicking the active capture button again toggles recording OFF (must NOT restart on mouse-up).
    click(&mut rt, capture_x, first_y);
    assert_eq!(
        rt.inspect_state(|s| s.recording_keybind.clone()),
        None,
        "clicking active capture button must toggle recording off"
    );

    // (b) Re-arm on `first_id`, then click `second_id` -> switches recording directly to `second_id`.
    click(&mut rt, capture_x, first_y);
    assert_eq!(
        rt.inspect_state(|s| s.recording_keybind.clone()),
        Some(first_id)
    );
    click(&mut rt, capture_x, second_y);
    assert_eq!(
        rt.inspect_state(|s| s.recording_keybind.clone()),
        Some(second_id),
        "clicking a different capture button must switch recording to the new action"
    );

    // (c) Clicking outside any capture button (topbar empty area) cancels recording.
    click(&mut rt, 320.0, 20.0);
    assert_eq!(
        rt.inspect_state(|s| s.recording_keybind.clone()),
        None,
        "clicking outside any capture button must cancel recording"
    );

    // (d) Clicking into the left-rail search text input cancels recording on press/frame and
    //     focuses `search_query`.
    click(&mut rt, capture_x, first_y);
    assert!(rt.inspect_state(|s| s.recording_keybind.is_some()));
    rt.pointer_move(125.0, 68.0);
    dispatch_pointer_button(&mut rt, 125.0, 68.0, PointerButton::Primary, true);
    step(&mut rt);
    assert!(
        rt.inspect_state(|s| s.search_query.focused),
        "clicking left-rail search box must focus search_query"
    );
    assert_eq!(
        rt.inspect_state(|s| s.recording_keybind.clone()),
        None,
        "clicking into Search input must cancel active keybind recording"
    );
    dispatch_pointer_button(&mut rt, 125.0, 68.0, PointerButton::Primary, false);
    step(&mut rt);
}
