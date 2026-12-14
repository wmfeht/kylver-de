//! Isolated headless unit & rendering tests for `kylver-settings` driven by
//! [`InMemorySettingsHost`] and GPU-free [`CpuPanelRuntime`].

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kylver_luau::{
    DEFAULT_RESIZE_STEP_PX, KeybindCategory, MAX_RESIZE_STEP_PX, MIN_RESIZE_STEP_PX,
    SettingFieldKind, SettingFieldSchema,
};
use kylver_protocol::ipc::{SyncTargetMode, SyncTargetState, SyncToneOverride};
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::{
    AutostartSource, BarBackgroundMode, BarPosition, BarZone, EditorTarget, LauncherLayout,
    MicPeakSnapshot, NewAutostartSpec, NotificationAnchor, NotificationsConfig, PinnedLayout,
};
use kylver_settings::{
    ConfigChange, DISPLAY_REVERT_TIMEOUT_SECS, ExtensionHealth, ExtensionSettingsDescriptor,
    InMemorySettingsHost, KylverSettingsHost, LogicalMonitorRect, MIN_HEIGHT, MIN_WIDTH,
    NAV_GROUPS, NightLightSettings, SETTINGS_HEIGHT, SETTINGS_WIDTH, SchemaFormTarget,
    SettingsPage, SettingsState, SingleInstanceServer, dispatch_pointer_button, key_event_to_chord,
    pages, reconcile_post_frame_recording, snap_monitor_position, state::is_safe_sync_target_id,
    try_focus_existing_at, view,
};
use kylver_shell_core::CpuPanelRuntime;
use kylver_tokens::{AccelProfile, ThemeOverride, ThemeTone, TypeOverride, WallpaperFit};
use rune::{FontSmoothing, Key, KeyEvent, Mods, PointerButton};
use serde_json::json;

fn make_runtime_with_size(
    host: Arc<InMemorySettingsHost>,
    page: SettingsPage,
    size: (f32, f32),
) -> CpuPanelRuntime<SettingsState> {
    let trait_host: Arc<dyn KylverSettingsHost> = host;
    let state = SettingsState::new(trait_host, page);
    CpuPanelRuntime::new("org.kylver.Settings.test", state, view, size, 1.0)
        .expect("create GPU-free CpuPanelRuntime")
}

fn make_runtime(
    host: Arc<InMemorySettingsHost>,
    page: SettingsPage,
) -> CpuPanelRuntime<SettingsState> {
    make_runtime_with_size(host, page, (SETTINGS_WIDTH, SETTINGS_HEIGHT))
}

fn step_expect_frame(rt: &mut CpuPanelRuntime<SettingsState>, context: &str) -> u32 {
    let glass = rt.inspect_state(|s| s.glass_spec());
    let commit = rt
        .step_frame(0.016, glass)
        .unwrap_or_else(|err| panic!("{context}: step_frame failed: {err}"))
        .unwrap_or_else(|| panic!("{context}: dirty state must emit FrameCommitMeta"));
    assert!(
        commit.instance_count > 10,
        "{context}: expected > 10 Rune instances, got {}",
        commit.instance_count
    );
    assert!(
        rt.max_seen_atlas_row() > 0,
        "{context}: must populate R8 CPU glyph atlas rows"
    );
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    commit.instance_count
}

#[test]
fn renders_all_fifteen_pages_cpu_only_with_instances_and_r8_atlas() {
    assert_eq!(SettingsPage::ALL.len(), 16);
    assert_eq!(NAV_GROUPS.len(), 4);

    let viewports = [
        ("standard-960x720", (SETTINGS_WIDTH, SETTINGS_HEIGHT)),
        ("compact-760x520", (MIN_WIDTH, MIN_HEIGHT)),
    ];
    let presets = ["kylver-dark", "kylver-light"];
    let roundness_values = [0.0_f32, 1.0_f32];

    for (vp_label, size) in viewports {
        let host = Arc::new(InMemorySettingsHost::new());
        let mut rt = make_runtime_with_size(Arc::clone(&host), SettingsPage::Appearance, size);
        assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

        for preset in presets {
            for roundness in roundness_values {
                let _ = rt.update_state(|state, tx| {
                    state.set_theme_preset(preset, tx);
                    state.patch_theme(ThemeOverride {
                        roundness: Some(roundness),
                        ..ThemeOverride::default()
                    });
                    true
                });

                for page in SettingsPage::ALL {
                    let _ = rt.update_state(|state, _| {
                        state.navigate_to(page);
                        true
                    });
                    let ctx = format!("{vp_label}/{preset}/round={roundness}/{page:?}");
                    let _ = step_expect_frame(&mut rt, &ctx);

                    assert!(
                        rt.runtime().find("settings-rail-scroll").is_some(),
                        "{ctx}: scrollable left rail must be mounted"
                    );
                    assert!(
                        rt.runtime()
                            .find(&format!("settings-nav-{}", page.key()))
                            .is_some(),
                        "{ctx}: nav entry for {page:?} must remain reachable in left rail"
                    );
                }
            }
        }
    }

    // Verify PanelGlassSpec reflects transparency settings cleanly.
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::Appearance);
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

#[test]
fn cross_page_search_matches_and_renders_all_seven_new_pages() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::Appearance);

    let cases: &[(&str, SettingsPage)] = &[
        ("touchpad", SettingsPage::Input),
        ("night light", SettingsPage::Displays),
        ("wireguard", SettingsPage::Network),
        ("headset", SettingsPage::Bluetooth),
        ("microphone", SettingsPage::Audio),
        ("charge limit", SettingsPage::PowerLock),
        ("dpms", SettingsPage::PowerLock),
        ("autostart", SettingsPage::Startup),
    ];

    for &(query, expected_page) in cases {
        let _ = rt.update_state(|state, _| {
            state.search_query.replace_text(query);
            state.navigate_to(expected_page);
            true
        });

        let (matched, matching_pages) =
            rt.inspect_state(|s| (s.page_matches_search(expected_page), s.matching_pages()));
        assert!(
            matched,
            "query `{query}` must match expected page {expected_page:?}"
        );
        assert!(
            matching_pages.contains(&expected_page),
            "matching_pages() for `{query}` must include {expected_page:?}, got {matching_pages:?}"
        );

        let ctx = format!("search `{query}` on {expected_page:?}");
        let _ = step_expect_frame(&mut rt, &ctx);
        assert!(
            rt.runtime().find("settings-empty-search").is_none(),
            "{ctx}: matching page must render actual controls rather than empty search hint"
        );
    }
}

#[test]
fn input_page_xkb_layouts_pointer_profile_touchpad_dwt_and_cursor_size() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::Input);
    let _ = step_expect_frame(&mut rt, "input initial");

    // 1. Add XKB layout `fr` to default `us,de` -> `us,de,fr`.
    let _ = rt.update_state(|state, _| {
        state.update_input_config(|cfg| {
            cfg.keyboard.layout = "us,de,fr".to_owned();
            cfg.keyboard.variant = ",,".to_owned();
        });
        true
    });
    assert_eq!(host.load_input_config().config.keyboard.layout, "us,de,fr");
    let _ = step_expect_frame(&mut rt, "input after add layout");

    // 2. Reorder XKB layouts (`us,de,fr` -> `us,fr,de`).
    let _ = rt.update_state(|state, _| {
        state.update_input_config(|cfg| {
            cfg.keyboard.layout = "us,fr,de".to_owned();
        });
        true
    });
    assert_eq!(host.load_input_config().config.keyboard.layout, "us,fr,de");
    let _ = step_expect_frame(&mut rt, "input after reorder layout");

    // 3. Remove XKB layout `de` -> `us,fr`.
    let _ = rt.update_state(|state, _| {
        state.update_input_config(|cfg| {
            cfg.keyboard.layout = "us,fr".to_owned();
            cfg.keyboard.variant = ",".to_owned();
        });
        true
    });
    assert_eq!(host.load_input_config().config.keyboard.layout, "us,fr");
    let _ = step_expect_frame(&mut rt, "input after remove layout");

    // 4. Toggle flat mouse profile, toggle touchpad DWT off -> on, and change cursor size.
    let initial_dwt = rt.inspect_state(|s| s.input_config.config.touchpad.dwt);
    let _ = rt.update_state(|state, _| {
        state.update_input_config(|cfg| {
            cfg.pointer.accel_profile = AccelProfile::Flat;
            cfg.touchpad.dwt = !initial_dwt;
            cfg.cursor.size = Some(32);
        });
        true
    });
    let persisted = host.load_input_config().config;
    assert_eq!(persisted.pointer.accel_profile, AccelProfile::Flat);
    assert_eq!(persisted.touchpad.dwt, !initial_dwt);
    assert_eq!(persisted.cursor.size, Some(32));
    let _ = step_expect_frame(&mut rt, "input after pointer/touchpad/cursor updates");

    // Toggle touchpad DWT back to verify bidirectional persistence & clean redraw.
    let _ = rt.update_state(|state, _| {
        state.update_input_config(|cfg| {
            cfg.touchpad.dwt = initial_dwt;
        });
        true
    });
    assert_eq!(host.load_input_config().config.touchpad.dwt, initial_dwt);
    let _ = step_expect_frame(&mut rt, "input after restoring touchpad dwt");
}

#[test]
fn displays_page_arrangement_snap_apply_revert_keep_night_light_and_backlight() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::Displays);
    let _ = step_expect_frame(&mut rt, "displays initial");

    // Establish a 100% scale (scale_120 = 120) baseline on DP-1 so staging 150% (scale_120 = 180)
    // plus 90-degree rotation exercises a real scale + rotation delta through apply/revert/keep.
    let _ = rt.update_state(|state, _| {
        state.select_display("DP-1");
        state.update_display_draft("DP-1", |out| {
            out.scale_120 = 120;
            out.transform = 0;
        });
        state.apply_display_draft();
        state.keep_display_changes();
        true
    });
    assert_eq!(
        rt.inspect_state(|s| s.selected_display_draft().map(|o| o.name.clone())),
        Some("DP-1".to_owned())
    );
    let _ = step_expect_frame(&mut rt, "displays baseline");

    // 1. Snap DP-1 position cleanly against eDP-1's bottom-left edge using snap_monitor_position.
    let (snapped_x, snapped_y, expected_y) = rt.inspect_state(|s| {
        let edp = s
            .display_draft_outputs
            .iter()
            .find(|o| o.name == "eDP-1")
            .expect("eDP-1 output");
        let dp = s
            .display_draft_outputs
            .iter()
            .find(|o| o.name == "DP-1")
            .expect("DP-1 output");
        let edp_rect = LogicalMonitorRect::from_output(edp);
        let mut dragged = LogicalMonitorRect::from_output(dp);
        dragged.x = 10;
        dragged.y = edp_rect.height + 12;
        let (sx, sy) = snap_monitor_position(&dragged, std::slice::from_ref(&edp_rect));
        (sx, sy, edp_rect.height)
    });
    assert_eq!((snapped_x, snapped_y), (0, expected_y));

    // 2. Stage snapped position + scale 150% (scale_120 = 180) + rotation 90° (transform = 1).
    let _ = rt.update_state(|state, _| {
        state.update_display_draft("DP-1", |out| {
            out.x = snapped_x;
            out.y = snapped_y;
            out.scale_120 = 180;
            out.transform = 1;
        });
        assert!(state.display_draft_has_changes());
        state.apply_display_draft();
        true
    });

    // Verify 15s revert safety banner is active and mounted in Rune tree.
    assert_eq!(
        rt.inspect_state(|s| s.display_revert_pending.as_ref().map(|p| p.remaining_secs)),
        Some(DISPLAY_REVERT_TIMEOUT_SECS)
    );
    let _ = step_expect_frame(&mut rt, "displays with 15s revert banner");
    assert!(rt.runtime().find("displays-revert-safety-banner").is_some());
    assert!(rt.runtime().find("displays-revert-keep").is_some());
    assert!(rt.runtime().find("displays-revert-now").is_some());

    // 3. Flow A — "Revert Now" restores previous DP-1 baseline (scale 100%, transform 0) and hides banner.
    let _ = rt.update_state(|state, _| {
        state.revert_display_changes();
        true
    });
    assert!(rt.inspect_state(|s| s.display_revert_pending.is_none()));
    let reverted_dp = host
        .load_displays()
        .outputs
        .into_iter()
        .find(|o| o.name == "DP-1")
        .expect("DP-1 after revert");
    assert_eq!(reverted_dp.scale_120, 120);
    assert_eq!(reverted_dp.transform, 0);
    let _ = step_expect_frame(&mut rt, "displays after revert now");
    assert!(rt.runtime().find("displays-revert-safety-banner").is_none());

    // 4. Flow B — Re-stage scale 150% + rotation 90° + snapped position, apply, tick countdown,
    //    then confirm "Keep Changes".
    let _ = rt.update_state(|state, _| {
        state.update_display_draft("DP-1", |out| {
            out.x = snapped_x;
            out.y = snapped_y;
            out.scale_120 = 180;
            out.transform = 1;
        });
        state.apply_display_draft();
        true
    });
    let _ = step_expect_frame(&mut rt, "displays re-armed revert banner");
    let _ = rt.update_state(|state, _| {
        let future = Instant::now() + Duration::from_secs(3);
        assert!(state.tick_display_revert_countdown(future));
        true
    });
    assert_eq!(
        rt.inspect_state(|s| s.display_revert_pending.as_ref().map(|p| p.remaining_secs)),
        Some(DISPLAY_REVERT_TIMEOUT_SECS - 3)
    );
    let _ = step_expect_frame(&mut rt, "displays countdown ticked");

    let _ = rt.update_state(|state, _| {
        state.keep_display_changes();
        true
    });
    assert!(rt.inspect_state(|s| s.display_revert_pending.is_none()));
    let kept_dp = host
        .load_displays()
        .outputs
        .into_iter()
        .find(|o| o.name == "DP-1")
        .expect("DP-1 after keep");
    assert_eq!(kept_dp.x, snapped_x);
    assert_eq!(kept_dp.y, snapped_y);
    assert_eq!(kept_dp.scale_120, 180);
    assert_eq!(kept_dp.transform, 1);
    let _ = step_expect_frame(&mut rt, "displays after keep changes");
    assert!(rt.runtime().find("displays-revert-safety-banner").is_none());

    // 5. Adjust Night Light Kelvin (3800 K) and backlight brightness (65%).
    let _ = rt.update_state(|state, _| {
        let mut nl: NightLightSettings = state.displays.night_light.clone();
        nl.enabled = true;
        nl.mode = "manual".to_owned();
        nl.target_night_kelvin = 3800;
        state.set_night_light(nl);
        state.set_display_backlight(65);
        true
    });
    let disp = host.load_displays();
    assert_eq!(disp.night_light.target_night_kelvin, 3800);
    assert_eq!(disp.night_light.effective_kelvin, 3800);
    assert_eq!(disp.backlight.percent, 65);
    let _ = step_expect_frame(&mut rt, "displays after night light and backlight");
}

#[test]
fn displays_page_surfaces_and_applies_high_refresh_modes() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::Displays);
    let _ = step_expect_frame(&mut rt, "displays high-refresh initial");

    // Select DP-1 (4K native with 240, 144, 120, 60 Hz modes).
    let _ = rt.update_state(|state, _| {
        state.select_display("DP-1");
        true
    });
    let _ = step_expect_frame(&mut rt, "displays high-refresh DP-1 selected");

    assert_eq!(
        rt.inspect_state(|s| s.selected_display_draft().map(|o| o.refresh_mhz)),
        Some(240_000)
    );
    assert!(rt.runtime().find("settings-row-displays-mode").is_some());
    assert!(
        rt.runtime()
            .find("settings-row-displays-refresh-rate")
            .is_some()
    );
    for idx in 0..4 {
        assert!(
            rt.runtime()
                .find(&format!("displays-refresh-rate-DP-1-{idx}"))
                .is_some(),
            "expected native refresh pill {idx} on DP-1"
        );
    }

    // Switch DP-1 from 240 Hz -> 144 Hz, apply, verify revert banner, then revert back to 240 Hz.
    let _ = rt.update_state(|state, _| {
        state.update_display_draft("DP-1", |out| out.refresh_mhz = 144_000);
        assert!(state.display_draft_has_changes());
        state.apply_display_draft();
        true
    });
    let applied_144 = host
        .load_displays()
        .outputs
        .into_iter()
        .find(|o| o.name == "DP-1")
        .expect("DP-1 at 144 Hz");
    assert_eq!(applied_144.refresh_mhz, 144_000);
    let _ = step_expect_frame(&mut rt, "displays DP-1 applied 144 Hz");
    assert!(rt.runtime().find("displays-revert-safety-banner").is_some());

    let _ = rt.update_state(|state, _| {
        state.revert_display_changes();
        true
    });
    let reverted_240 = host
        .load_displays()
        .outputs
        .into_iter()
        .find(|o| o.name == "DP-1")
        .expect("DP-1 reverted to 240 Hz");
    assert_eq!(reverted_240.refresh_mhz, 240_000);

    // Switch resolution to 2560x1440 @ 144 Hz, confirm only the 2 refresh pills for 1440p appear,
    // apply and keep changes cleanly.
    let _ = rt.update_state(|state, _| {
        state.update_display_draft("DP-1", |out| {
            out.width = 2560;
            out.height = 1440;
            out.refresh_mhz = 144_000;
        });
        state.apply_display_draft();
        state.keep_display_changes();
        true
    });
    let _ = step_expect_frame(&mut rt, "displays DP-1 switched to 1440p@144Hz");
    assert!(rt.runtime().find("displays-refresh-rate-DP-1-0").is_some());
    assert!(rt.runtime().find("displays-refresh-rate-DP-1-1").is_some());
    assert!(rt.runtime().find("displays-refresh-rate-DP-1-2").is_none());

    let kept_1440p = host
        .load_displays()
        .outputs
        .into_iter()
        .find(|o| o.name == "DP-1")
        .expect("DP-1 kept at 1440p@144Hz");
    assert_eq!(
        (kept_1440p.width, kept_1440p.height, kept_1440p.refresh_mhz),
        (2560, 1440, 144_000)
    );
}

#[test]
fn displays_page_vrr_control_handles_capable_and_unsupported_outputs() {
    use kylver_protocol::ipc::VrrMode;

    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::Displays);
    let _ = step_expect_frame(&mut rt, "displays VRR initial (eDP-1 unsupported)");

    // Default selected output is eDP-1 (vrr_capable = false): row is present with Unsupported
    // status and no interactive segment buttons.
    assert!(rt.runtime().find("settings-row-displays-vrr").is_some());
    assert!(rt.runtime().find("displays-vrr-eDP-1-0").is_none());
    assert!(
        rt.runtime().live_only_warnings().is_empty(),
        "unexpected live_only_warnings on unsupported VRR display: {:?}",
        rt.runtime().live_only_warnings()
    );

    // Selecting DP-1 (vrr_capable = true) exposes all 3 VRR mode segments (Off / Fullscreen only / Always on).
    let _ = rt.update_state(|state, _| {
        state.select_display("DP-1");
        true
    });
    let _ = step_expect_frame(&mut rt, "displays VRR DP-1 selected");
    assert!(rt.runtime().find("settings-row-displays-vrr").is_some());
    for idx in 0..3 {
        assert!(
            rt.runtime()
                .find(&format!("displays-vrr-DP-1-{idx}"))
                .is_some(),
            "expected VRR segment {idx} on capable DP-1"
        );
    }

    // Switch DP-1 to Fullscreen only, verify draft dirty state, apply, and verify host state.
    let _ = rt.update_state(|state, _| {
        state.update_display_draft("DP-1", |out| out.vrr = VrrMode::FullscreenOnly);
        assert!(state.display_draft_has_changes());
        state.apply_display_draft();
        true
    });
    let dp1_fs = host
        .load_displays()
        .outputs
        .into_iter()
        .find(|o| o.name == "DP-1")
        .expect("DP-1 in FullscreenOnly");
    assert_eq!(dp1_fs.vrr, VrrMode::FullscreenOnly);
    assert!(!dp1_fs.vrr_active);
    let _ = step_expect_frame(&mut rt, "displays VRR DP-1 FullscreenOnly applied");
    assert!(rt.runtime().find("displays-revert-safety-banner").is_some());

    // Switch DP-1 to Always on, apply & keep, and verify vrr_active becomes true without spurious
    // draft dirty state.
    let _ = rt.update_state(|state, _| {
        state.update_display_draft("DP-1", |out| out.vrr = VrrMode::On);
        state.apply_display_draft();
        state.keep_display_changes();
        assert!(!state.display_draft_has_changes());
        true
    });
    let dp1_on = host
        .load_displays()
        .outputs
        .into_iter()
        .find(|o| o.name == "DP-1")
        .expect("DP-1 in On");
    assert_eq!(dp1_on.vrr, VrrMode::On);
    assert!(dp1_on.vrr_active);
    let _ = step_expect_frame(&mut rt, "displays VRR DP-1 On kept");
    assert!(rt.runtime().find("displays-revert-safety-banner").is_none());

    // Runtime-only vrr_active telemetry changes must NOT falsely flag display_draft_has_changes().
    let _ = rt.update_state(|state, _| {
        if let Some(dp) = state.displays.outputs.iter_mut().find(|o| o.name == "DP-1") {
            dp.vrr_active = false;
        }
        assert!(!state.display_draft_has_changes());
        true
    });

    assert!(
        rt.runtime().live_only_warnings().is_empty(),
        "unexpected live_only_warnings after VRR interactions: {:?}",
        rt.runtime().live_only_warnings()
    );
}

#[test]
fn network_page_wifi_toggle_secured_connect_forget_and_wireguard_vpn() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::Network);
    let _ = step_expect_frame(&mut rt, "network initial");

    // 1. Toggle Wi-Fi radio off -> clears active SSID and renders cleanly.
    let _ = rt.update_state(|state, _| {
        state.network_set_wifi(false);
        true
    });
    let net_off = host.load_network();
    assert!(!net_off.snapshot.wireless_enabled);
    assert!(net_off.snapshot.active_ssid.is_none());
    let _ = step_expect_frame(&mut rt, "network wifi off");

    // 2. Toggle Wi-Fi radio back on, scan, open inline passphrase prompt, and connect to secured AP.
    let _ = rt.update_state(|state, _| {
        state.network_set_wifi(true);
        state.network_scan();
        state.open_wifi_passphrase("Studio-Guest");
        true
    });
    assert_eq!(host.network_scans(), 1);
    assert_eq!(
        rt.inspect_state(|s| s.wifi_passphrase_target_ssid.clone()),
        Some("Studio-Guest".to_owned())
    );
    let _ = step_expect_frame(&mut rt, "network passphrase prompt open");

    let _ = rt.update_state(|state, _| {
        state.network_connect("Studio-Guest", Some("kylver-secret-pass"));
        true
    });
    assert!(rt.inspect_state(|s| s.wifi_passphrase_target_ssid.is_none()));
    let net_connected = host.load_network();
    assert!(net_connected.snapshot.wireless_enabled);
    assert_eq!(
        net_connected.snapshot.active_ssid.as_deref(),
        Some("Studio-Guest")
    );
    assert!(
        net_connected
            .saved_profiles
            .iter()
            .any(|p| p.name == "Studio-Guest")
    );
    let _ = step_expect_frame(&mut rt, "network connected to Studio-Guest");

    // 3. Forget saved network `Studio-Guest`.
    let _ = rt.update_state(|state, _| {
        state.network_forget("Studio-Guest");
        true
    });
    let net_forgotten = host.load_network();
    assert!(
        !net_forgotten
            .saved_profiles
            .iter()
            .any(|p| p.name == "Studio-Guest")
    );
    assert!(net_forgotten.snapshot.active_ssid.is_none());
    let _ = step_expect_frame(&mut rt, "network after forget");

    // 4. Toggle WireGuard VPN on and off.
    let _ = rt.update_state(|state, _| {
        state.network_vpn_toggle("wg-work-0001", true);
        true
    });
    let net_vpn_on = host.load_network();
    assert_eq!(
        net_vpn_on.snapshot.active_vpn.as_deref(),
        Some("Work WireGuard")
    );
    assert!(
        net_vpn_on
            .snapshot
            .vpns
            .iter()
            .any(|v| v.uuid == "wg-work-0001" && v.active)
    );
    let _ = step_expect_frame(&mut rt, "network wireguard vpn active");

    let _ = rt.update_state(|state, _| {
        state.network_vpn_toggle("wg-work-0001", false);
        true
    });
    assert!(host.load_network().snapshot.active_vpn.is_none());
    let _ = step_expect_frame(&mut rt, "network wireguard vpn inactive");
}

#[test]
fn bluetooth_page_adapter_scan_connect_trust_two_step_remove_and_pair() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::Bluetooth);
    let _ = step_expect_frame(&mut rt, "bluetooth initial");

    // 1. Toggle adapter power off -> on, enable discoverable, and start scan.
    let _ = rt.update_state(|state, _| {
        state.bluetooth_set_powered(false);
        true
    });
    assert!(!host.load_bluetooth().adapters[0].powered);
    let _ = step_expect_frame(&mut rt, "bluetooth powered off");

    let _ = rt.update_state(|state, _| {
        state.bluetooth_set_powered(true);
        state.bluetooth_set_discoverable(true);
        state.bluetooth_set_discovery(true);
        true
    });
    let bt_adapter = host.load_bluetooth().adapters[0].clone();
    assert!(bt_adapter.powered);
    assert!(bt_adapter.discoverable);
    assert!(bt_adapter.discovering);
    let _ = step_expect_frame(&mut rt, "bluetooth discoverable and scanning");

    // 2. Connect & trust paired device (`MX Master 3S`, `11:22:33:44:55:02`).
    let _ = rt.update_state(|state, _| {
        state.bluetooth_connect("11:22:33:44:55:02");
        state.bluetooth_set_trusted("11:22:33:44:55:02", false);
        true
    });
    let mx = host
        .load_bluetooth()
        .devices
        .into_iter()
        .find(|d| d.address == "11:22:33:44:55:02")
        .expect("MX Master 3S");
    assert!(mx.connected);
    assert!(!mx.trusted);
    let _ = step_expect_frame(&mut rt, "bluetooth connected and untrusted");

    let _ = rt.update_state(|state, _| {
        state.bluetooth_set_trusted("11:22:33:44:55:02", true);
        true
    });
    assert!(
        host.load_bluetooth()
            .devices
            .iter()
            .any(|d| d.address == "11:22:33:44:55:02" && d.trusted)
    );
    let _ = step_expect_frame(&mut rt, "bluetooth trusted");

    // 3. Two-step remove: arm -> render confirm -> cancel -> re-arm -> confirm removal.
    let _ = rt.update_state(|state, _| {
        state.arm_bluetooth_remove("11:22:33:44:55:02");
        true
    });
    assert_eq!(
        rt.inspect_state(|s| s.bluetooth_remove_confirm_addr.clone()),
        Some("11:22:33:44:55:02".to_owned())
    );
    let _ = step_expect_frame(&mut rt, "bluetooth two-step remove armed");

    let _ = rt.update_state(|state, _| {
        state.cancel_bluetooth_remove();
        true
    });
    assert!(rt.inspect_state(|s| s.bluetooth_remove_confirm_addr.is_none()));
    assert!(
        host.load_bluetooth()
            .devices
            .iter()
            .any(|d| d.address == "11:22:33:44:55:02")
    );
    let _ = step_expect_frame(&mut rt, "bluetooth two-step remove cancelled");

    let _ = rt.update_state(|state, _| {
        state.arm_bluetooth_remove("11:22:33:44:55:02");
        state.bluetooth_remove("11:22:33:44:55:02");
        true
    });
    assert!(rt.inspect_state(|s| s.bluetooth_remove_confirm_addr.is_none()));
    assert!(
        !host
            .load_bluetooth()
            .devices
            .iter()
            .any(|d| d.address == "11:22:33:44:55:02")
    );
    let _ = step_expect_frame(&mut rt, "bluetooth after remove");

    // 4. Pair nearby device (`Keychron Q1 Pro`, `11:22:33:44:55:03`).
    let _ = rt.update_state(|state, _| {
        state.bluetooth_pair("11:22:33:44:55:03");
        true
    });
    assert!(
        host.load_bluetooth()
            .devices
            .iter()
            .any(|d| d.address == "11:22:33:44:55:03" && d.paired)
    );
    let _ = step_expect_frame(&mut rt, "bluetooth after pairing nearby device");
}

#[test]
fn audio_page_sinks_sources_overboost_mute_streams_and_live_mic_peak_meter() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::Audio);
    let _ = step_expect_frame(&mut rt, "audio initial");

    // 1. Switch default sink (42 -> 43) and default source (52 -> 53).
    let _ = rt.update_state(|state, _| {
        state.audio_set_default_sink(43);
        state.audio_set_default_source(53);
        true
    });
    let audio = host.load_audio();
    assert_eq!(audio.default_sink_id, Some(43));
    assert_eq!(audio.default_source_id, Some(53));
    let _ = step_expect_frame(&mut rt, "audio after sink/source switch");

    // 2. Set output volume to 125% (1.25 over-boost) and toggle mute.
    let _ = rt.update_state(|state, _| {
        state.audio_set_volume(43, 1.25);
        state.audio_set_muted(43, true);
        true
    });
    let sink43 = host
        .load_audio()
        .sinks
        .into_iter()
        .find(|s| s.id == 43)
        .expect("sink 43");
    assert_eq!(sink43.volume_pct, 125);
    assert!(sink43.muted);
    let _ = step_expect_frame(&mut rt, "audio 125% muted");

    let _ = rt.update_state(|state, _| {
        state.audio_set_muted(43, false);
        true
    });
    assert!(
        !host
            .load_audio()
            .sinks
            .iter()
            .find(|s| s.id == 43)
            .expect("sink 43")
            .muted
    );

    // 3. Adjust per-app stream volume & mute and trigger test sound.
    let _ = rt.update_state(|state, _| {
        state.audio_set_stream_volume(61, 0.45);
        state.audio_set_stream_muted(62, true);
        state.audio_test_sound();
        true
    });
    let audio_streams = host.load_audio().streams;
    assert_eq!(
        audio_streams
            .iter()
            .find(|s| s.id == 61)
            .expect("stream 61")
            .volume_pct,
        45
    );
    assert!(
        audio_streams
            .iter()
            .find(|s| s.id == 62)
            .expect("stream 62")
            .muted
    );
    assert_eq!(host.audio_test_sounds(), 1);
    let _ = step_expect_frame(&mut rt, "audio after per-app streams");

    // 4. Update live MicPeakSnapshot (clipping -> nominal -> idle) and verify laid-out meter geometry.
    let find_layout_width = |rt: &CpuPanelRuntime<SettingsState>, key: &str| -> Option<f32> {
        rt.runtime()
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
            .map(|e| e.target[2])
    };

    let _ = rt.update_state(|state, _| {
        state.audio.mic_peak = MicPeakSnapshot {
            active: true,
            dbfs: -3.0,
            normalized: 0.95,
            node_id: Some(71),
            recorder_app: Some("OBS Studio".to_owned()),
        };
        true
    });
    let _ = step_expect_frame(&mut rt, "audio mic peak clipping");
    let clipping_track_w = find_layout_width(&rt, "audio-mic-meter")
        .expect("clipping audio-mic-meter track must be laid out");
    assert!(
        clipping_track_w > 100.0,
        "expected clipping audio-mic-meter track width > 100.0, got {clipping_track_w}"
    );
    let clipping_fill_w = find_layout_width(&rt, "audio-mic-meter-fill")
        .expect("clipping audio-mic-meter-fill bar must be laid out");

    let _ = rt.update_state(|state, _| {
        state.audio.mic_peak = MicPeakSnapshot {
            active: true,
            dbfs: -30.0,
            normalized: 0.50,
            node_id: Some(71),
            recorder_app: Some("OBS Studio".to_owned()),
        };
        true
    });
    let _ = step_expect_frame(&mut rt, "audio mic peak nominal");
    let nominal_track_w = find_layout_width(&rt, "audio-mic-meter")
        .expect("nominal audio-mic-meter track must be laid out");
    assert!(
        nominal_track_w > 100.0,
        "expected nominal audio-mic-meter track width > 100.0, got {nominal_track_w}"
    );
    let nominal_fill_w = find_layout_width(&rt, "audio-mic-meter-fill")
        .expect("nominal audio-mic-meter-fill bar must be laid out");
    assert!(
        clipping_fill_w > nominal_fill_w && nominal_fill_w > 0.0,
        "expected clipping fill width ({clipping_fill_w}) > nominal fill width ({nominal_fill_w}) > 0.0"
    );

    let _ = rt.update_state(|state, _| {
        state.audio.mic_peak = MicPeakSnapshot::default();
        true
    });
    let _ = step_expect_frame(&mut rt, "audio mic peak idle");
    let idle_track_w = find_layout_width(&rt, "audio-mic-meter")
        .expect("idle audio-mic-meter track must remain laid out");
    assert!(
        idle_track_w > 100.0,
        "expected idle audio-mic-meter track width > 100.0, got {idle_track_w}"
    );
    assert!(
        find_layout_width(&rt, "audio-mic-meter-fill").is_none()
            && rt.runtime().find("audio-mic-meter-fill").is_none(),
        "idle MicPeakSnapshot must omit live audio-mic-meter-fill"
    );
}

#[test]
fn power_lock_page_profiles_charge_limit_four_stage_idle_and_lock_appearance() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::PowerLock);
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
    assert_eq!(idle.lock_secs, 240);
    assert_eq!(idle.suspend_secs, 600);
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
    let lock_cfg = host.shell_config().lock;
    assert_eq!(lock_cfg.show_clock, !init_clock);
    assert_eq!(lock_cfg.show_media_widget, !init_media);
    assert_eq!(lock_cfg.blur_wallpaper, !init_blur);
    assert!(host.load_power_lock().stay_awake);
    let _ = step_expect_frame(&mut rt, "power_lock after lock appearance flags");
}

#[test]
fn startup_page_system_override_reenable_add_custom_and_delete_user_app() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::Startup);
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
    assert!(rt.inspect_state(|s| s.startup_add_open));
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
    assert!(!rt.inspect_state(|s| s.startup_add_open));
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

#[test]
fn launcher_page_enhanced_providers_safety_and_clear_command_history() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::Launcher);
    let _ = step_expect_frame(&mut rt, "launcher initial");

    let _ = rt.update_state(|state, _| {
        state.update_shell_config(|cfg| {
            cfg.launcher.enable_calculator = false;
            cfg.launcher.enable_command_runner = false;
            cfg.launcher.confirm_power_actions = false;
        });
        state.clear_command_history();
        true
    });

    let cfg = host.shell_config().launcher;
    assert!(!cfg.enable_calculator);
    assert!(!cfg.enable_command_runner);
    assert!(!cfg.confirm_power_actions);
    assert_eq!(host.command_history_clears(), 1);
    let _ = step_expect_frame(&mut rt, "launcher after enhanced provider updates");
}

#[test]
fn app_sync_page_renders_across_dark_and_light_themes_and_global_tones() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::Appearance);

    // Navigate to AppSync from sidebar state and verify dark + light rendering across all 4 tones.
    let _ = rt.update_state(|state, _| {
        state.navigate_to(SettingsPage::AppSync);
        true
    });
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::AppSync);

    for preset in ["kylver-dark", "kylver-light"] {
        let _ = rt.update_state(|state, tx| {
            state.set_theme_preset(preset, tx);
            true
        });

        let default_swatches = rt.inspect_state(|s| {
            pages::app_sync::tone_preview_swatches(&s.theme_snapshot.tokens, ThemeTone::Default)
        });

        for tone in ThemeTone::ALL {
            let _ = rt.update_state(|state, _| {
                state.set_sync_global_tone(tone);
                true
            });
            assert_eq!(rt.inspect_state(|s| s.sync_global_tone), tone);

            let current_swatches = rt.inspect_state(|s| {
                pages::app_sync::tone_preview_swatches(&s.theme_snapshot.tokens, s.sync_global_tone)
            });
            if tone != ThemeTone::Default {
                assert_ne!(
                    current_swatches, default_swatches,
                    "{preset}/{tone:?}: live 5-swatch preview must reflect OKLab tone shift"
                );
            }

            let ctx = format!("app-sync/{preset}/{tone:?}");
            let _ = step_expect_frame(&mut rt, &ctx);
            assert!(
                rt.runtime().find("app-sync-tone-swatches").is_some(),
                "{ctx}: 5-swatch tone preview strip must be mounted"
            );
            for slug in ["base", "raised", "border", "text", "accent"] {
                assert!(
                    rt.runtime()
                        .find(&format!("app-sync-swatch-{slug}"))
                        .is_some(),
                    "{ctx}: swatch `{slug}` must be mounted"
                );
            }
        }
    }

    // Master sync enabled + auto-sync toggles update cleanly and redraw without panics.
    let _ = rt.update_state(|state, _| {
        state.set_sync_auto(false);
        state.set_sync_enabled(false);
        true
    });
    assert!(!rt.inspect_state(|s| s.sync_auto));
    assert!(!rt.inspect_state(|s| s.sync_enabled));
    let _ = step_expect_frame(&mut rt, "app-sync disabled state");

    let _ = rt.update_state(|state, _| {
        state.set_sync_enabled(true);
        state.set_sync_auto(true);
        true
    });
    assert!(rt.inspect_state(|s| s.sync_enabled));
    assert!(rt.inspect_state(|s| s.sync_auto));
    let _ = step_expect_frame(&mut rt, "app-sync re-enabled state");
}

#[test]
fn app_sync_schema_mutations_mode_tone_preview_conflict_revert_and_customize() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::AppSync);
    let _ = step_expect_frame(&mut rt, "app-sync initial");

    // 1. Select `kylver.kitty` and mutate all RuneShell [[settings_schema]] fields via SettingsState.
    let _ = rt.update_state(|state, _| {
        state.select_sync_target("kylver.kitty");
        state.update_sync_target_setting("kylver.kitty", "sync_font", json!(false));
        state.update_sync_target_setting("kylver.kitty", "opacity_override", json!(0.85));
        state.update_sync_target_setting("kylver.kitty", "font_size_delta", json!(2));
        state.update_sync_target_setting("kylver.kitty", "palette_style", json!("muted"));
        state.add_sync_target_string_list_item("kylver.kitty", "extra_includes", "local.conf");
        state.add_sync_target_string_list_item("kylver.kitty", "extra_includes", "extra.conf");
        state.remove_sync_target_string_list_item("kylver.kitty", "extra_includes", 0);
        true
    });

    let kitty = rt
        .inspect_state(|s| {
            s.sync_targets
                .iter()
                .find(|t| t.id == "kylver.kitty")
                .cloned()
        })
        .expect("kylver.kitty fixture");
    assert_eq!(kitty.resolved_settings["sync_font"], json!(false));
    assert_eq!(kitty.resolved_settings["opacity_override"], json!(0.85));
    assert_eq!(kitty.resolved_settings["font_size_delta"], json!(2));
    assert_eq!(kitty.resolved_settings["palette_style"], json!("muted"));
    assert_eq!(
        kitty.resolved_settings["extra_includes"],
        json!(["extra.conf"])
    );
    assert!(!kitty.user_settings.is_empty());
    let _ = step_expect_frame(&mut rt, "app-sync kitty schema mutated");

    // 2. Reset settings back to manifest defaults.
    let _ = rt.update_state(|state, _| {
        state.reset_sync_target_settings("kylver.kitty");
        true
    });
    let kitty_reset = rt
        .inspect_state(|s| {
            s.sync_targets
                .iter()
                .find(|t| t.id == "kylver.kitty")
                .cloned()
        })
        .expect("kylver.kitty after reset");
    assert!(kitty_reset.user_settings.is_empty());
    assert_eq!(kitty_reset.resolved_settings["sync_font"], json!(true));
    assert_eq!(
        kitty_reset.resolved_settings["palette_style"],
        json!("semantic")
    );
    let _ = step_expect_frame(&mut rt, "app-sync kitty settings reset");

    // 3. Toggle per-target mode (`Auto` -> `Disabled` -> `Enabled` -> `Auto`) and tone override.
    let _ = rt.update_state(|state, _| {
        state.set_sync_target_mode("kylver.kitty", SyncTargetMode::Disabled);
        state.set_sync_target_tone("kylver.kitty", SyncToneOverride::Contrast);
        true
    });
    let kitty_mod = rt
        .inspect_state(|s| {
            s.sync_targets
                .iter()
                .find(|t| t.id == "kylver.kitty")
                .cloned()
        })
        .expect("kylver.kitty mode/tone");
    assert_eq!(kitty_mod.mode, SyncTargetMode::Disabled);
    assert_eq!(kitty_mod.status, SyncTargetState::Disabled);
    assert_eq!(kitty_mod.tone_override, Some(ThemeTone::Contrast));
    assert_eq!(kitty_mod.effective_tone, ThemeTone::Contrast);

    let _ = rt.update_state(|state, _| {
        state.set_sync_target_mode("kylver.kitty", SyncTargetMode::Auto);
        state.set_sync_target_tone("kylver.kitty", SyncToneOverride::Inherit);
        true
    });
    let kitty_restored = rt
        .inspect_state(|s| {
            s.sync_targets
                .iter()
                .find(|t| t.id == "kylver.kitty")
                .cloned()
        })
        .expect("kylver.kitty restored");
    assert_eq!(kitty_restored.mode, SyncTargetMode::Auto);
    assert_eq!(kitty_restored.tone_override, None);

    // 4. Open dry-run diff preview, render panel, and dismiss with Escape (without closing app!).
    let _ = rt.update_state(|state, _| {
        state.preview_sync_target(Some("kylver.kitty".to_owned()));
        true
    });
    assert!(rt.inspect_state(|s| s.sync_preview_modal_open));
    assert!(rt.inspect_state(|s| {
        s.sync_preview
            .as_ref()
            .is_some_and(|rep| rep.targets.len() == 1 && rep.targets[0].target_id == "kylver.kitty")
    }));
    let _ = step_expect_frame(&mut rt, "app-sync preview modal open");
    assert!(
        rt.runtime().find("app-sync-preview-panel").is_some(),
        "preview panel must be mounted while open"
    );

    let _ = rt.update_state(|state, tx| {
        assert!(state.handle_key(&KeyEvent::from(Key::Escape), tx));
        true
    });
    assert!(!rt.inspect_state(|s| s.sync_preview_modal_open));
    assert!(
        !rt.inspect_state(|s| s.should_close),
        "Escape while diff preview is open must close preview, not Settings window"
    );
    let _ = step_expect_frame(&mut rt, "app-sync preview closed via Escape");

    // Preview All + explicit close_sync_preview().
    let _ = rt.update_state(|state, _| {
        state.preview_sync_target(None);
        true
    });
    let _ = step_expect_frame(&mut rt, "app-sync preview all open");
    let _ = rt.update_state(|state, _| {
        state.close_sync_preview();
        true
    });
    assert!(!rt.inspect_state(|s| s.sync_preview_modal_open));

    // 5. Conflict handling on `kylver.ghostty`: normal sync pauses, Force Overwrite resolves it.
    let _ = rt.update_state(|state, _| {
        state.select_sync_target("kylver.ghostty");
        true
    });
    let _ = step_expect_frame(&mut rt, "app-sync ghostty conflict selected");
    assert!(
        rt.runtime()
            .find("app-sync-conflict-banner-kylver.ghostty")
            .is_some(),
        "conflict banner must render for conflicting target"
    );
    assert!(
        rt.runtime().find("app-sync-force-kylver.ghostty").is_some(),
        "Force Overwrite action must render when target has conflicts"
    );

    let _ = rt.update_state(|state, _| {
        state.run_sync_now(Some("kylver.ghostty".to_owned()), false);
        true
    });
    assert_eq!(
        rt.inspect_state(|s| {
            s.sync_targets
                .iter()
                .find(|t| t.id == "kylver.ghostty")
                .map(|t| t.status)
        }),
        Some(SyncTargetState::Conflict)
    );

    let _ = rt.update_state(|state, _| {
        state.run_sync_now(Some("kylver.ghostty".to_owned()), true);
        true
    });
    assert_eq!(
        rt.inspect_state(|s| {
            s.sync_targets
                .iter()
                .find(|t| t.id == "kylver.ghostty")
                .map(|t| t.status)
        }),
        Some(SyncTargetState::Ok)
    );
    let _ = step_expect_frame(&mut rt, "app-sync ghostty force-resolved");

    // 6. Revert target + Customize Reducer (bundled copy-on-edit) + ConfigChange::Sync hot-reload.
    let _ = rt.update_state(|state, _| {
        state.revert_sync_target("kylver.kitty");
        state.customize_sync_reducer("kylver.kitty");
        state.reload_for_change(ConfigChange::Sync);
        true
    });
    assert_eq!(host.sync_revert_calls(), vec!["kylver.kitty".to_owned()]);
    assert!(matches!(
        host.recorded_editor_opens().last(),
        Some(EditorTarget::BundledPlugin { entry_file, .. }) if entry_file == "sync.luau"
    ));
    assert!(host.sync_reload_calls() >= 2);

    // Search matching across App Sync keywords & target names.
    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("ghostty");
        true
    });
    assert!(rt.inspect_state(|s| s.page_matches_search(SettingsPage::AppSync)));
    let _ = step_expect_frame(&mut rt, "app-sync filtered search");
}

#[test]
fn app_sync_rejects_path_traversal_ids_in_customize_sync_reducer() {
    for bad_id in [
        "..",
        ".",
        "../escape",
        "a/b",
        "a\\b",
        "",
        "foo..bar",
        "x\0y",
    ] {
        assert!(
            !is_safe_sync_target_id(bad_id),
            "expected `{bad_id}` to be rejected as unsafe sync target id"
        );
    }
    for good_id in ["kylver.kitty", "my-app_1", "zed"] {
        assert!(
            is_safe_sync_target_id(good_id),
            "expected `{good_id}` to be accepted as safe sync target id"
        );
    }

    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::AppSync);
    let _ = step_expect_frame(&mut rt, "app-sync initial before traversal checks");

    // Inject a corrupted descriptor with id ".." to prove the guard blocks even a matching entry.
    let _ = rt.update_state(|state, _| {
        if let Some(mut bogus) = state.sync_targets.first().cloned() {
            bogus.id = "..".to_owned();
            state.sync_targets.push(bogus);
        }
        state.customize_sync_reducer("..");
        true
    });
    assert!(
        host.recorded_editor_opens().is_empty(),
        "customize_sync_reducer(\"..\") must never open an editor"
    );
    assert!(
        rt.inspect_state(|s| s.save_error.is_some()),
        "customize_sync_reducer(\"..\") must record an error"
    );
    assert!(
        rt.inspect_state(|s| s.sync_feedback.is_none() && s.status_banner.is_none()),
        "error must not duplicate into sync_feedback or status_banner"
    );

    let _ = rt.update_state(|state, _| {
        state.customize_sync_reducer(".");
        true
    });
    assert!(
        host.recorded_editor_opens().is_empty(),
        "customize_sync_reducer(\".\") must never open an editor"
    );
    assert!(rt.inspect_state(|s| s.save_error.is_some()));
}

#[test]
fn schema_form_object_list_on_sync_target_routes_through_customize_sync_reducer() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(
        Arc::clone(&host) as Arc<dyn KylverSettingsHost>,
        SettingsPage::AppSync,
    );

    let reloads_before = host.sync_reload_calls();
    let target = SchemaFormTarget::SyncTarget("kylver.kitty".to_owned());
    // Pass an explicit generic File target to prove `SyncTarget` ignores it and routes via
    // `customize_sync_reducer` (copying bundled plugin & reloading plugins).
    let decoy = EditorTarget::File(PathBuf::from("/tmp/should-not-open.toml"));
    target.open_object_list_editor(&mut state, Some(&decoy));

    assert_eq!(
        host.sync_reload_calls(),
        reloads_before + 1,
        "ObjectList editor on SyncTarget must trigger plugin reload via customize_sync_reducer"
    );
    assert!(
        matches!(
            host.recorded_editor_opens().last(),
            Some(EditorTarget::BundledPlugin { entry_file, .. }) if entry_file == "sync.luau"
        ),
        "ObjectList editor on SyncTarget must open sync.luau via customize_sync_reducer, got {:?}",
        host.recorded_editor_opens()
    );
}

#[test]
fn app_sync_renders_single_banner_without_duplicates_and_skips_reload_on_sync_config() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::AppSync);
    let _ = step_expect_frame(&mut rt, "app-sync initial banner check");

    // 1. Trigger an App Sync error: only `settings-error-banner` should mount (no duplicate
    //    `app-sync-feedback-banner` or `settings-status-banner`).
    let _ = rt.update_state(|state, _| {
        state.revert_sync_target("does.not.exist");
        true
    });
    assert!(rt.inspect_state(|s| s.save_error.is_some()));
    assert!(rt.inspect_state(|s| s.sync_feedback.is_none()));
    assert!(rt.inspect_state(|s| s.status_banner.is_none()));
    let _ = step_expect_frame(&mut rt, "app-sync error banner");
    assert!(rt.runtime().find("settings-error-banner").is_some());
    assert!(rt.runtime().find("app-sync-feedback-banner").is_none());
    assert!(rt.runtime().find("settings-status-banner").is_none());

    // 2. Trigger an App Sync success: only `app-sync-feedback-banner` should mount (no duplicate
    //    `settings-status-banner`, and previous error is cleared).
    let _ = rt.update_state(|state, _| {
        state.run_sync_now(Some("kylver.kitty".to_owned()), false);
        true
    });
    assert!(rt.inspect_state(|s| s.save_error.is_none()));
    assert!(rt.inspect_state(|s| s.status_banner.is_none()));
    assert!(rt.inspect_state(|s| s.sync_feedback.is_some()));
    let _ = step_expect_frame(&mut rt, "app-sync success banner");
    assert!(rt.runtime().find("app-sync-feedback-banner").is_some());
    assert!(rt.runtime().find("settings-status-banner").is_none());
    assert!(rt.runtime().find("settings-error-banner").is_none());

    // 3. `ConfigChange::SyncConfig` refreshes state without redundantly invoking
    //    `sync_reload_plugins`, while `ConfigChange::Sync` (plugin dir change) DOES reload.
    let reloads_before = host.sync_reload_calls();
    let _ = rt.update_state(|state, _| {
        state.reload_for_change(ConfigChange::SyncConfig);
        true
    });
    assert_eq!(
        host.sync_reload_calls(),
        reloads_before,
        "ConfigChange::SyncConfig must not redundantly reload plugins"
    );
    let _ = rt.update_state(|state, _| {
        state.reload_for_change(ConfigChange::Sync);
        true
    });
    assert_eq!(
        host.sync_reload_calls(),
        reloads_before + 1,
        "ConfigChange::Sync must reload sync plugins"
    );
}

#[test]
fn app_sync_summary_counts_do_not_double_count_force_enabled_undetected_targets() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(
        Arc::clone(&host) as Arc<dyn KylverSettingsHost>,
        SettingsPage::AppSync,
    );

    let (active_before, not_detected_before, conflicts_before) =
        pages::app_sync::summarize_sync_targets(&state.sync_targets);
    // Initial fixture has 4 active targets (gtk, kitty, ghostty, btop), 1 undetected inactive
    // (zed), 1 disabled (neovim), and 1 conflict (ghostty).
    assert_eq!(active_before, 4);
    assert_eq!(not_detected_before, 1);
    assert_eq!(conflicts_before, 1);
    assert!(active_before + not_detected_before <= state.sync_targets.len());

    // Force-enable undetected `kylver.zed`: it becomes active, so `active` increases by 1 and
    // `not_detected` decreases by 1 rather than double-counting it in both buckets.
    state.set_sync_target_mode("kylver.zed", SyncTargetMode::Enabled);
    let zed = state
        .sync_targets
        .iter()
        .find(|t| t.id == "kylver.zed")
        .expect("kylver.zed fixture");
    assert!(!zed.detected);
    assert!(zed.active);

    let (active_after, not_detected_after, conflicts_after) =
        pages::app_sync::summarize_sync_targets(&state.sync_targets);
    assert_eq!(active_after, active_before + 1);
    assert_eq!(not_detected_after, not_detected_before - 1);
    assert_eq!(conflicts_after, conflicts_before);
    assert!(active_after + not_detected_after <= state.sync_targets.len());
}

#[test]
fn bar_widget_drag_and_drop_headless_pointer_end_to_end() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(
        Arc::clone(&host) as Arc<dyn KylverSettingsHost>,
        SettingsPage::Bar,
    );
    state.update_shell_config(|cfg| {
        cfg.bar.layout = Some(kylver_services::BarLayoutConfig {
            left: vec!["kylver.workspaces".to_owned(), "kylver.media".to_owned()],
            center_begin: Vec::new(),
            center: vec!["kylver.clock".to_owned()],
            center_end: Vec::new(),
            right: vec![
                "kylver.tray".to_owned(),
                "kylver.audio".to_owned(),
                "kylver.power".to_owned(),
            ],
        });
    });

    // Tall viewport so placement, behavior, and all 5 bar zone cards are simultaneously visible.
    let mut rt = CpuPanelRuntime::new(
        kylver_settings::APP_ID,
        state,
        view,
        (SETTINGS_WIDTH, 2400.0),
        1.0,
    )
    .expect("create tall Bar CpuPanelRuntime");
    rt.runtime_mut().on_key =
        Some(|s: &mut SettingsState, ev: &KeyEvent, tx: &mut rune::Tx| s.handle_key(ev, tx));

    // Initial layout frame lays out elements and queues `on_layout_tx`; the follow-up frame drains
    // those layout callbacks to populate `viewport_rect`, `zone_rects`, and `row_rects`.
    let _ = step_expect_frame(&mut rt, "bar dnd initial layout frame");
    if rt.needs_frame() {
        let _ = step_expect_frame(&mut rt, "bar dnd drain on_layout_tx frame");
    }
    assert!(
        rt.inspect_state(|s| s.bar_widget_drag.viewport_rect.is_some()),
        "scroll viewport rect must be recorded"
    );
    for zone in BarZone::ALL {
        assert!(
            rt.inspect_state(|s| {
                s.bar_widget_drag.zone_rects[kylver_settings::BarWidgetDragState::zone_index(zone)]
                    .is_some()
            }),
            "zone card rect for {zone:?} must be recorded via on_layout_tx"
        );
    }

    // 1. Intra-zone drag-and-drop: drag `kylver.tray` (Right[0]) below `kylver.power` (Right[2]).
    let (start_x, start_y) = rt
        .runtime()
        .find("bar-widget-drag-kylver.tray")
        .expect("tray drag handle");
    let power_row = rt
        .inspect_state(|s| s.bar_widget_drag.row_rect(BarZone::Right, "kylver.power"))
        .expect("power row rect");
    let drop_x = power_row[0] + 60.0;
    let drop_y = power_row[1] + power_row[3] - 4.0;

    dispatch_pointer_button(&mut rt, start_x, start_y, PointerButton::Primary, true);
    let _ = step_expect_frame(&mut rt, "bar dnd intra down");
    rt.pointer_move(drop_x, drop_y);
    let _ = step_expect_frame(&mut rt, "bar dnd intra move");

    assert!(
        rt.inspect_state(|s| s.bar_widget_drag.is_dragging()),
        "pointer drag past threshold must enter active dragging state"
    );
    assert!(
        rt.runtime().find("bar-widget-drag-ghost").is_some(),
        "floating ghost overlay must render while dragging"
    );
    assert!(
        rt.runtime().find("bar-drop-indicator-bottom").is_some(),
        "bottom insertion indicator must render when dropping after last row"
    );

    dispatch_pointer_button(&mut rt, drop_x, drop_y, PointerButton::Primary, false);
    let _ = step_expect_frame(&mut rt, "bar dnd intra drop");
    assert!(!rt.inspect_state(|s| s.bar_widget_drag.is_active()));
    assert!(rt.runtime().find("bar-widget-drag-ghost").is_none());
    assert_eq!(
        host.shell_config()
            .bar
            .layout
            .expect("persisted layout")
            .zone(BarZone::Right),
        &[
            "kylver.audio".to_owned(),
            "kylver.power".to_owned(),
            "kylver.tray".to_owned(),
        ]
    );

    // 2. Cross-zone drag-and-drop into an EMPTY zone: drag `kylver.media` (Left[1]) into `CenterBegin`.
    let (m_x, m_y) = rt
        .runtime()
        .find("bar-widget-drag-kylver.media")
        .expect("media drag handle");
    let (cb_x, cb_y) = rt
        .runtime()
        .find("bar-zone-card-center_begin")
        .expect("empty center_begin card");

    dispatch_pointer_button(&mut rt, m_x, m_y, PointerButton::Primary, true);
    let _ = step_expect_frame(&mut rt, "bar dnd empty down");
    rt.pointer_move(cb_x, cb_y);
    let _ = step_expect_frame(&mut rt, "bar dnd empty move");
    assert!(
        rt.runtime()
            .find("bar-zone-empty-drop-center_begin")
            .is_some(),
        "hovered empty zone must render highlighted empty-drop target cue"
    );
    dispatch_pointer_button(&mut rt, cb_x, cb_y, PointerButton::Primary, false);
    let _ = step_expect_frame(&mut rt, "bar dnd empty drop");

    let after_empty_drop = host
        .shell_config()
        .bar
        .layout
        .expect("persisted layout after empty zone drop");
    assert_eq!(
        after_empty_drop.zone(BarZone::Left),
        &["kylver.workspaces".to_owned()]
    );
    assert_eq!(
        after_empty_drop.zone(BarZone::CenterBegin),
        &["kylver.media".to_owned()]
    );

    // 3. Escape key cancels an active drag cleanly without closing Settings or changing layout.
    let (c_x, c_y) = rt
        .runtime()
        .find("bar-widget-drag-kylver.clock")
        .expect("clock drag handle");
    let (ce_x, ce_y) = rt
        .runtime()
        .find("bar-zone-card-center_end")
        .expect("center_end card");

    dispatch_pointer_button(&mut rt, c_x, c_y, PointerButton::Primary, true);
    let _ = step_expect_frame(&mut rt, "bar dnd esc down");
    rt.pointer_move(ce_x, ce_y);
    let _ = step_expect_frame(&mut rt, "bar dnd esc move");
    assert!(rt.inspect_state(|s| s.bar_widget_drag.is_dragging()));

    let _ = rt.key_event(
        KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        },
        true,
        false,
    );
    let _ = step_expect_frame(&mut rt, "bar dnd esc cancel");
    assert!(!rt.inspect_state(|s| s.bar_widget_drag.is_active()));
    assert!(
        !rt.inspect_state(|s| s.should_close),
        "Escape during drag must not close Settings"
    );
    // Releasing mouse after Escape cancel must remain a no-op.
    dispatch_pointer_button(&mut rt, ce_x, ce_y, PointerButton::Primary, false);
    if let Ok(Some(commit)) = rt.step_frame(0.016, PanelGlassSpec::default()) {
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    }
    assert_eq!(
        host.shell_config().bar.layout.expect("layout after esc"),
        after_empty_drop
    );

    // 4. Right-click cancels an active drag cleanly without mutating layout.
    let (c_x, c_y) = rt
        .runtime()
        .find("bar-widget-drag-kylver.clock")
        .expect("clock drag handle before rclick");
    let (ce_x, ce_y) = rt
        .runtime()
        .find("bar-zone-card-center_end")
        .expect("center_end card before rclick");
    dispatch_pointer_button(&mut rt, c_x, c_y, PointerButton::Primary, true);
    let _ = step_expect_frame(&mut rt, "bar dnd rclick down");
    assert!(rt.inspect_state(|s| s.bar_widget_drag.is_active()));
    rt.pointer_move(ce_x, ce_y);
    let _ = step_expect_frame(&mut rt, "bar dnd rclick move");
    assert!(rt.inspect_state(|s| s.bar_widget_drag.is_dragging()));
    dispatch_pointer_button(&mut rt, ce_x, ce_y, PointerButton::Secondary, true);
    let _ = step_expect_frame(&mut rt, "bar dnd rclick cancel");
    assert!(!rt.inspect_state(|s| s.bar_widget_drag.is_active()));
    dispatch_pointer_button(&mut rt, ce_x, ce_y, PointerButton::Primary, false);
    if let Ok(Some(commit)) = rt.step_frame(0.016, PanelGlassSpec::default()) {
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    }
    assert_eq!(
        host.shell_config().bar.layout.expect("layout after rclick"),
        after_empty_drop
    );

    // 5. Releasing outside any valid drop zone (over left navigation rail at x = 80.0) cancels cleanly.
    let (c_x, c_y) = rt
        .runtime()
        .find("bar-widget-drag-kylver.clock")
        .expect("clock drag handle before invalid drop");
    dispatch_pointer_button(&mut rt, c_x, c_y, PointerButton::Primary, true);
    let _ = step_expect_frame(&mut rt, "bar dnd invalid down");
    rt.pointer_move(80.0, 200.0);
    let _ = step_expect_frame(&mut rt, "bar dnd invalid move");
    assert!(rt.inspect_state(|s| s.bar_widget_drag.is_dragging()));
    assert!(
        rt.inspect_state(|s| {
            s.bar_widget_drag
                .active
                .as_ref()
                .and_then(|a| a.drop_target)
                .is_none()
        }),
        "pointer over left rail must not match any bar zone"
    );
    dispatch_pointer_button(&mut rt, 80.0, 200.0, PointerButton::Primary, false);
    let _ = step_expect_frame(&mut rt, "bar dnd invalid release");
    assert!(!rt.inspect_state(|s| s.bar_widget_drag.is_active()));
    assert_eq!(
        host.shell_config()
            .bar
            .layout
            .expect("layout after invalid drop"),
        after_empty_drop
    );

    // 6. Accessible fallback buttons (down button on Right[0] `kylver.audio`) still click cleanly
    //    without triggering drag-and-drop.
    let (bx, by) = rt
        .runtime()
        .find("bar-zone-right-0-down")
        .expect("right-0 down button");
    dispatch_pointer_button(&mut rt, bx, by, PointerButton::Primary, true);
    let _ = step_expect_frame(&mut rt, "bar fallback btn down");
    assert!(
        !rt.inspect_state(|s| s.bar_widget_drag.is_active()),
        "clicking fallback button must not start widget drag"
    );
    dispatch_pointer_button(&mut rt, bx, by, PointerButton::Primary, false);
    let _ = step_expect_frame(&mut rt, "bar fallback btn up");
    assert_eq!(
        host.shell_config()
            .bar
            .layout
            .expect("layout after fallback button")
            .zone(BarZone::Right),
        &[
            "kylver.power".to_owned(),
            "kylver.audio".to_owned(),
            "kylver.tray".to_owned(),
        ]
    );
    assert!(
        rt.runtime().live_only_warnings().is_empty(),
        "on_layout_tx live_only must produce zero stale-view warnings: {:?}",
        rt.runtime().live_only_warnings()
    );
}

#[test]
fn bar_widget_drag_survives_same_page_nav_click_and_bar_reset() {
    let host = Arc::new(InMemorySettingsHost::new());
    let state = SettingsState::new(
        Arc::clone(&host) as Arc<dyn KylverSettingsHost>,
        SettingsPage::Bar,
    );

    let mut rt = CpuPanelRuntime::new(
        kylver_settings::APP_ID,
        state,
        view,
        (SETTINGS_WIDTH, 2400.0),
        1.0,
    )
    .expect("create tall Bar CpuPanelRuntime");

    // Initial layout + drain on_layout_tx.
    let _ = step_expect_frame(&mut rt, "bar reset/nav initial frame");
    if rt.needs_frame() {
        let _ = step_expect_frame(&mut rt, "bar reset/nav drain layout frame");
    }

    // 1. Click "Bar" in the left navigation rail while ALREADY on SettingsPage::Bar.
    let (nav_x, nav_y) = rt
        .runtime()
        .find("settings-nav-bar")
        .expect("Bar nav button");
    dispatch_pointer_button(&mut rt, nav_x, nav_y, PointerButton::Primary, true);
    let _ = step_expect_frame(&mut rt, "same-page bar nav down");
    dispatch_pointer_button(&mut rt, nav_x, nav_y, PointerButton::Primary, false);
    let _ = step_expect_frame(&mut rt, "same-page bar nav up");

    // All 5 zone rects must remain populated without needing scroll/resize/page-switch.
    for zone in BarZone::ALL {
        assert!(
            rt.inspect_state(|s| {
                s.bar_widget_drag.zone_rects[kylver_settings::BarWidgetDragState::zone_index(zone)]
                    .is_some()
            }),
            "zone rect for {zone:?} must survive same-page navigate_to(Bar)"
        );
    }

    // Drag `kylver.media` (CenterBegin[0]) into `Left` immediately after same-page nav click.
    let (m_x, m_y) = rt
        .runtime()
        .find("bar-widget-drag-kylver.media")
        .expect("media drag handle after same-page nav");
    let (l_x, l_y) = rt
        .runtime()
        .find("bar-zone-card-left")
        .expect("left zone card after same-page nav");
    dispatch_pointer_button(&mut rt, m_x, m_y, PointerButton::Primary, true);
    let _ = step_expect_frame(&mut rt, "post-nav drag down");
    rt.pointer_move(l_x, l_y);
    let _ = step_expect_frame(&mut rt, "post-nav drag move");
    assert!(rt.inspect_state(|s| s.bar_widget_drag.is_dragging()));
    dispatch_pointer_button(&mut rt, l_x, l_y, PointerButton::Primary, false);
    let _ = step_expect_frame(&mut rt, "post-nav drag drop");
    if rt.needs_frame() {
        let _ = step_expect_frame(&mut rt, "post-nav drain layout frame");
    }
    assert_eq!(
        host.shell_config()
            .bar
            .layout
            .expect("layout after post-nav drop")
            .contains("kylver.media"),
        Some(BarZone::Left)
    );

    // 2. Click "Reset bar layout to defaults" (`bar-layout-reset`).
    let (reset_x, reset_y) = rt
        .runtime()
        .find("bar-layout-reset")
        .expect("bar-layout-reset button");
    dispatch_pointer_button(&mut rt, reset_x, reset_y, PointerButton::Primary, true);
    let _ = step_expect_frame(&mut rt, "bar reset down");
    dispatch_pointer_button(&mut rt, reset_x, reset_y, PointerButton::Primary, false);
    let _ = step_expect_frame(&mut rt, "bar reset up");
    if rt.needs_frame() {
        let _ = step_expect_frame(&mut rt, "bar reset drain layout frame");
    }

    // All 5 zone rects must still be valid right after reset, even for zones that didn't move.
    for zone in BarZone::ALL {
        assert!(
            rt.inspect_state(|s| {
                s.bar_widget_drag.zone_rects[kylver_settings::BarWidgetDragState::zone_index(zone)]
                    .is_some()
            }),
            "zone rect for {zone:?} must remain valid after bar-layout-reset"
        );
    }

    // Immediately drag `kylver.clock` (Center[0]) into `Left` after clicking reset.
    let (c_x, c_y) = rt
        .runtime()
        .find("bar-widget-drag-kylver.clock")
        .expect("clock drag handle after reset");
    let (l_x, l_y) = rt
        .runtime()
        .find("bar-zone-card-left")
        .expect("left zone card after reset");
    dispatch_pointer_button(&mut rt, c_x, c_y, PointerButton::Primary, true);
    let _ = step_expect_frame(&mut rt, "post-reset drag down");
    rt.pointer_move(l_x, l_y);
    let _ = step_expect_frame(&mut rt, "post-reset drag move");
    assert!(rt.inspect_state(|s| s.bar_widget_drag.is_dragging()));
    dispatch_pointer_button(&mut rt, l_x, l_y, PointerButton::Primary, false);
    let _ = step_expect_frame(&mut rt, "post-reset drag drop");

    assert_eq!(
        host.shell_config()
            .bar
            .layout
            .expect("layout after post-reset drop")
            .contains("kylver.clock"),
        Some(BarZone::Left)
    );
    assert!(
        rt.runtime().live_only_warnings().is_empty(),
        "live_only must produce zero stale-view warnings: {:?}",
        rt.runtime().live_only_warnings()
    );
}

#[test]
fn decoration_inheritance_toggles_persist_and_sync_across_appearance_and_bar_pages() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::Appearance);
    let _ = step_expect_frame(&mut rt, "initial appearance frame");

    // Defaults are opt-in (`false`) for backwards compatibility.
    assert!(!rt.inspect_state(|s| s.theme_snapshot.tokens.effects.shell_inherit_decorations));
    assert!(!rt.inspect_state(|s| s.theme_snapshot.tokens.effects.bar_decoration_effects));

    // 1. Toggle "Apply decorations to shell surfaces" (#92) on Appearance page.
    let (shell_x, shell_y) = rt
        .runtime()
        .find("settings-switch-shell-inherit-decorations")
        .expect("shell-inherit-decorations switch must render on Appearance");
    dispatch_pointer_button(&mut rt, shell_x, shell_y, PointerButton::Primary, true);
    let _ = step_expect_frame(&mut rt, "shell inherit down");
    dispatch_pointer_button(&mut rt, shell_x, shell_y, PointerButton::Primary, false);
    let _ = step_expect_frame(&mut rt, "shell inherit up");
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
    let (bar_app_x, bar_app_y) = rt
        .runtime()
        .find("settings-switch-appearance-bar-decoration-effects")
        .expect("appearance-bar-decoration-effects switch must render on Appearance");
    dispatch_pointer_button(&mut rt, bar_app_x, bar_app_y, PointerButton::Primary, true);
    let _ = step_expect_frame(&mut rt, "appearance bar deco down");
    dispatch_pointer_button(&mut rt, bar_app_x, bar_app_y, PointerButton::Primary, false);
    let _ = step_expect_frame(&mut rt, "appearance bar deco up");
    assert!(
        rt.inspect_state(|s| s.theme_snapshot.tokens.effects.bar_decoration_effects),
        "toggling appearance-bar-decoration-effects must persist and update state live"
    );
    assert!(host.theme_snapshot().tokens.effects.bar_decoration_effects);

    // 3. Switch to Bar page and verify "Inherit decoration shadow & glow" reflects the same state
    //    and toggles back to false cleanly.
    let (nav_x, nav_y) = rt
        .runtime()
        .find("settings-nav-bar")
        .expect("Bar nav button");
    dispatch_pointer_button(&mut rt, nav_x, nav_y, PointerButton::Primary, true);
    let _ = step_expect_frame(&mut rt, "bar nav down");
    dispatch_pointer_button(&mut rt, nav_x, nav_y, PointerButton::Primary, false);
    let _ = step_expect_frame(&mut rt, "switch to bar page");
    assert!(rt.inspect_state(|s| s.theme_snapshot.tokens.effects.bar_decoration_effects));

    let (bar_x, bar_y) = rt
        .runtime()
        .find("settings-switch-bar-decoration-effects")
        .expect("bar-decoration-effects switch must render on Bar page");
    dispatch_pointer_button(&mut rt, bar_x, bar_y, PointerButton::Primary, true);
    let _ = step_expect_frame(&mut rt, "bar deco down");
    dispatch_pointer_button(&mut rt, bar_x, bar_y, PointerButton::Primary, false);
    let _ = step_expect_frame(&mut rt, "bar deco up");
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
    use kylver_tokens::{SpaceOverride, ThemeStore};

    let host = Arc::new(InMemorySettingsHost::new());
    let mut rt = make_runtime(Arc::clone(&host), SettingsPage::Appearance);
    let _ = step_expect_frame(&mut rt, "appearance initial window spacing");

    // 1. Default values match core defaults (inner=10 px, outer=12 px).
    assert_eq!(
        rt.inspect_state(|s| s.window_inner_gap.slider.value()),
        10.0
    );
    assert_eq!(rt.inspect_state(|s| s.window_inner_gap.field.value()), 10.0);
    assert_eq!(
        rt.inspect_state(|s| s.window_outer_gap.slider.value()),
        12.0
    );
    assert_eq!(rt.inspect_state(|s| s.window_outer_gap.field.value()), 12.0);

    // 2. Search filtering finds Window Spacing controls cleanly for "gap" and "spacing".
    for query in ["gap", "spacing", "gapless"] {
        let _ = rt.update_state(|state, _| {
            state.search_query.text = query.to_owned();
            true
        });
        assert!(
            rt.inspect_state(|s| s.page_matches_search(SettingsPage::Appearance)),
            "Appearance page must match search query `{query}`"
        );
        let _ = step_expect_frame(&mut rt, &format!("search `{query}`"));
        assert!(
            rt.runtime().find("appearance-window-inner-gap").is_some(),
            "search `{query}` must render appearance-window-inner-gap"
        );
        assert!(
            rt.runtime().find("appearance-window-outer-gap").is_some(),
            "search `{query}` must render appearance-window-outer-gap"
        );
    }

    // Clear search and test live updates (gapless 0 px, custom values, and clamping).
    let _ = rt.update_state(|state, tx| {
        state.search_query.text.clear();
        pages::appearance::apply_window_inner_gap(state, 0.0, tx);
        pages::appearance::apply_window_outer_gap(state, 0.0, tx);
        true
    });
    let _ = step_expect_frame(&mut rt, "gapless 0 px applied");
    assert_eq!(rt.inspect_state(|s| s.window_inner_gap.slider.value()), 0.0);
    assert_eq!(rt.inspect_state(|s| s.window_outer_gap.slider.value()), 0.0);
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

    // Custom values and out-of-bounds clamping (-10 -> 0, 128 -> 64).
    let _ = rt.update_state(|state, tx| {
        pages::appearance::apply_window_inner_gap(state, 16.0, tx);
        pages::appearance::apply_window_outer_gap(state, 24.0, tx);
        true
    });
    let _ = step_expect_frame(&mut rt, "custom gaps 16/24");
    assert_eq!(
        rt.inspect_state(|s| s.window_inner_gap.slider.value()),
        16.0
    );
    assert_eq!(
        rt.inspect_state(|s| s.window_outer_gap.slider.value()),
        24.0
    );
    assert_eq!(host.theme_snapshot().tokens.space.inner_gap_px(), 16);
    assert_eq!(host.theme_snapshot().tokens.space.outer_gap_px(), 24);

    let _ = rt.update_state(|state, tx| {
        pages::appearance::apply_window_inner_gap(state, -10.0, tx);
        pages::appearance::apply_window_outer_gap(state, 128.0, tx);
        true
    });
    let _ = step_expect_frame(&mut rt, "clamped gaps 0/64");
    assert_eq!(rt.inspect_state(|s| s.window_inner_gap.slider.value()), 0.0);
    assert_eq!(
        rt.inspect_state(|s| s.window_outer_gap.slider.value()),
        64.0
    );
    assert_eq!(host.theme_snapshot().tokens.space.inner_gap_px(), 0);
    assert_eq!(host.theme_snapshot().tokens.space.outer_gap_px(), 64);

    // Reset theme overrides restores default gaps (10 / 12) on both controls.
    let _ = rt.update_state(|state, tx| {
        state.reset_theme_overrides(tx);
        true
    });
    let _ = step_expect_frame(&mut rt, "reset window gaps");
    assert_eq!(
        rt.inspect_state(|s| s.window_inner_gap.slider.value()),
        10.0
    );
    assert_eq!(
        rt.inspect_state(|s| s.window_outer_gap.slider.value()),
        12.0
    );
    assert!(
        rt.runtime().live_only_warnings().is_empty(),
        "window spacing UI must produce zero live_only_warnings: {:?}",
        rt.runtime().live_only_warnings()
    );

    // 3. Disk persistence round-trip via ThemeStore (same path used by LiveSettingsHost::patch_theme).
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
fn bar_workspace_count_stepper_persists_clamps_clears_legacy_min_slots_and_searches_cleanly() {
    let host = Arc::new(InMemorySettingsHost::new());
    // Seed a legacy extension-local `min_slots` override so we verify the unified Settings
    // control clears it when updated.
    {
        let mut cfg = host.shell_config();
        let _ = cfg.extensions.set_extension_setting(
            "kylver.workspaces",
            "min_slots",
            serde_json::json!(7),
        );
        host.save_shell_config(&cfg).expect("seed legacy min_slots");
    }

    let state = SettingsState::new(
        Arc::clone(&host) as Arc<dyn KylverSettingsHost>,
        SettingsPage::Bar,
    );
    assert_eq!(state.shell_config.workspace_count, 5);

    // Search keywords ("workspaces", "count", "slots") must match the Bar page.
    for query in ["workspaces", "count", "slots"] {
        assert!(
            kylver_settings::pages::bar::matches_search(&state, query),
            "Bar page search must match `{query}`"
        );
    }

    let mut rt = CpuPanelRuntime::new(
        kylver_settings::APP_ID,
        state,
        view,
        (SETTINGS_WIDTH, 2400.0),
        1.0,
    )
    .expect("settings runtime");
    let _ = step_expect_frame(&mut rt, "bar workspace count initial");

    // Clicking `+` increments workspace_count from 5 -> 6 and clears legacy min_slots.
    let (inc_x, inc_y) = rt
        .runtime()
        .find("bar-workspace-count-inc")
        .expect("workspace count + button");
    dispatch_pointer_button(&mut rt, inc_x, inc_y, PointerButton::Primary, true);
    let _ = step_expect_frame(&mut rt, "ws count inc down");
    dispatch_pointer_button(&mut rt, inc_x, inc_y, PointerButton::Primary, false);
    let _ = step_expect_frame(&mut rt, "ws count inc up");

    assert_eq!(host.shell_config().workspace_count, 6);
    assert!(
        host.shell_config()
            .extensions
            .extension_settings_json("kylver.workspaces")
            .get("min_slots")
            .is_none(),
        "updating unified workspace_count must clear legacy kylver.workspaces.min_slots override"
    );

    // Clicking `-` decrements workspace_count from 6 -> 5.
    let (dec_x, dec_y) = rt
        .runtime()
        .find("bar-workspace-count-dec")
        .expect("workspace count - button");
    dispatch_pointer_button(&mut rt, dec_x, dec_y, PointerButton::Primary, true);
    let _ = step_expect_frame(&mut rt, "ws count dec down");
    dispatch_pointer_button(&mut rt, dec_x, dec_y, PointerButton::Primary, false);
    let _ = step_expect_frame(&mut rt, "ws count dec up");
    assert_eq!(host.shell_config().workspace_count, 5);

    // Clamping bounds via SettingsState::set_workspace_count (0 -> 1, 99 -> 10).
    rt.update_state(|s, _| {
        s.set_workspace_count(99);
        true
    });
    let _ = step_expect_frame(&mut rt, "ws count max");
    assert_eq!(host.shell_config().workspace_count, 10);

    rt.update_state(|s, _| {
        s.set_workspace_count(0);
        true
    });
    let _ = step_expect_frame(&mut rt, "ws count min");
    assert_eq!(host.shell_config().workspace_count, 1);

    assert!(
        rt.runtime().live_only_warnings().is_empty(),
        "Bar page workspace count stepper must produce zero live_only_warnings: {:?}",
        rt.runtime().live_only_warnings()
    );
}
