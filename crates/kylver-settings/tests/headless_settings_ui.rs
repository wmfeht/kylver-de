// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::EditorTarget;
use kylver_settings::{
    InMemorySettingsHost, KylverSettingsHost, MIN_HEIGHT, MIN_WIDTH, NAV_GROUPS, SETTINGS_HEIGHT,
    SETTINGS_WIDTH, SettingsPage, SettingsState, dispatch_pointer_button, pages, view,
};
use kylver_shell_core::CpuPanelRuntime;
use kylver_tokens::ThemeOverride;
use rune::{FontSmoothing, Key, KeyEvent, Mods, PointerButton};
use serde_json::json;

#[path = "headless_settings_ui/app_sync.rs"]
mod app_sync;
#[path = "headless_settings_ui/app_sync_pause.rs"]
mod app_sync_pause;
#[path = "headless_settings_ui/appearance.rs"]
mod appearance;
#[path = "headless_settings_ui/appearance_effects.rs"]
mod appearance_effects;
#[path = "headless_settings_ui/appearance_wallpaper.rs"]
mod appearance_wallpaper;
#[path = "headless_settings_ui/audio_settings.rs"]
mod audio_settings;
#[path = "headless_settings_ui/bar.rs"]
mod bar;
#[path = "headless_settings_ui/bar_editor.rs"]
mod bar_editor;
#[path = "headless_settings_ui/bar_effects.rs"]
mod bar_effects;
#[path = "headless_settings_ui/bar_inline_config.rs"]
mod bar_inline_config;
#[path = "headless_settings_ui/bar_reset.rs"]
mod bar_reset;
#[path = "headless_settings_ui/bluetooth.rs"]
mod bluetooth;
#[path = "headless_settings_ui/compact_layout.rs"]
mod compact_layout;
#[path = "headless_settings_ui/connectivity.rs"]
mod connectivity;
#[path = "headless_settings_ui/consolidation.rs"]
mod consolidation;
#[path = "headless_settings_ui/content_width.rs"]
mod content_width;
#[path = "headless_settings_ui/disabled_shell.rs"]
mod disabled_shell;
#[path = "headless_settings_ui/displays.rs"]
mod displays;
#[path = "headless_settings_ui/displays_gpu.rs"]
mod displays_gpu;
#[path = "headless_settings_ui/displays_target.rs"]
mod displays_target;
#[path = "headless_settings_ui/extensions.rs"]
mod extensions;
#[path = "headless_settings_ui/inactive_controls.rs"]
mod inactive_controls;
#[path = "headless_settings_ui/input_audio.rs"]
mod input_audio;
#[path = "headless_settings_ui/keybinds.rs"]
mod keybinds;
#[path = "headless_settings_ui/keybinds_conflicts.rs"]
mod keybinds_conflicts;
#[path = "headless_settings_ui/keybinds_jump_feedback.rs"]
mod keybinds_jump_feedback;
#[path = "headless_settings_ui/keybinds_keycaps.rs"]
mod keybinds_keycaps;
#[path = "headless_settings_ui/keybinds_search.rs"]
mod keybinds_search;
#[path = "headless_settings_ui/launcher_settings.rs"]
mod launcher_settings;
#[path = "headless_settings_ui/network_labels.rs"]
mod network_labels;
#[path = "headless_settings_ui/notifications.rs"]
mod notifications;
#[path = "headless_settings_ui/observation.rs"]
mod observation;
#[path = "headless_settings_ui/page_scroll.rs"]
mod page_scroll;
#[path = "headless_settings_ui/power_settings.rs"]
mod power_settings;
#[path = "headless_settings_ui/search_actions.rs"]
mod search_actions;
#[path = "headless_settings_ui/search_banners.rs"]
mod search_banners;
#[path = "headless_settings_ui/search_ranking.rs"]
mod search_ranking;
#[path = "headless_settings_ui/shell.rs"]
mod shell;
#[path = "headless_settings_ui/sidebar_subtitles.rs"]
mod sidebar_subtitles;
#[path = "headless_settings_ui/startup.rs"]
mod startup;
#[path = "headless_settings_ui/system.rs"]
mod system;
#[path = "headless_settings_ui/system_diagnostics.rs"]
mod system_diagnostics;
#[path = "headless_settings_ui/window_styles.rs"]
mod window_styles;
#[path = "headless_settings_ui/windows.rs"]
mod windows;

type Panel = CpuPanelRuntime<SettingsState>;

fn page_state(page: SettingsPage) -> (Arc<InMemorySettingsHost>, SettingsState) {
    let host = Arc::new(InMemorySettingsHost::new());
    let state = SettingsState::new(host.clone(), page);
    (host, state)
}

fn open_page_at_size(page: SettingsPage, size: (f32, f32)) -> (Arc<InMemorySettingsHost>, Panel) {
    let (host, state) = page_state(page);
    let rt = CpuPanelRuntime::new("org.kylver.Settings.test", state, view, size, 1.0)
        .expect("create GPU-free CpuPanelRuntime");
    (host, rt)
}

fn open_page(page: SettingsPage) -> (Arc<InMemorySettingsHost>, Panel) {
    open_page_at_size(page, (SETTINGS_WIDTH, SETTINGS_HEIGHT))
}

fn step_expect_frame(rt: &mut Panel, context: &str) -> u32 {
    let glass = rt.inspect_state(|s| s.glass_spec());
    let had_commit = rt.frame_seq() > 0;
    let instance_count = match rt
        .step_frame(0.016, glass)
        .unwrap_or_else(|err| panic!("{context}: step_frame failed: {err}"))
    {
        Some(commit) => {
            rt.on_frame_done(commit.slot_idx, commit.frame_seq);
            commit.instance_count
        }
        None if had_commit => rt.instances().len() as u32,
        None => panic!("{context}: initial dirty state must emit FrameCommitMeta"),
    };
    assert!(
        instance_count > 10,
        "{context}: expected > 10 Rune instances, got {instance_count}"
    );
    assert!(
        rt.max_seen_atlas_row() > 0,
        "{context}: must populate R8 CPU glyph atlas rows"
    );
    instance_count
}

fn settle_drawer(rt: &mut Panel) {
    rt.runtime_mut().settle_all();
    rt.mark_dirty();
    step_expect_frame(rt, "settled drawer layout");
}

fn assert_inline(rt: &Panel, keys: [&str; 3]) {
    let [trigger, field, next] = keys.map(|key| {
        rt.runtime()
            .find(key)
            .unwrap_or_else(|| panic!("missing {key}"))
            .1
    });
    assert!(
        trigger < field && field < next,
        "{keys:?} out of order: {trigger}, {field}, {next}"
    );
}

fn click_control(rt: &mut Panel, key: &str, context: &str) {
    let (x, y) = rt
        .runtime()
        .find(key)
        .unwrap_or_else(|| panic!("{context}: missing {key}"));
    dispatch_pointer_button(rt, x, y, PointerButton::Primary, true);
    step_expect_frame(rt, &format!("{context} down"));
    dispatch_pointer_button(rt, x, y, PointerButton::Primary, false);
    step_expect_frame(rt, &format!("{context} up"));
}

#[test]
fn renders_all_fifteen_pages_cpu_only_with_instances_and_r8_atlas() {
    assert_eq!(SettingsPage::ALL.len(), 18);
    assert_eq!(NAV_GROUPS.len(), 4);

    let viewports = [
        ("standard-960x720", (SETTINGS_WIDTH, SETTINGS_HEIGHT)),
        ("compact-760x520", (MIN_WIDTH, MIN_HEIGHT)),
    ];
    let presets = ["kylver-dark", "kylver-light"];
    let roundness_values = [0.0_f32, 1.0_f32];

    for (vp_label, size) in viewports {
        let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, size);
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
    let (_host, mut rt) = open_page(SettingsPage::Appearance);
    let _ = rt.update_state(|state, _| {
        state.set_transparency_enabled(true);
        true
    });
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
    let (_host, mut rt) = open_page(SettingsPage::Appearance);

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
    assert_eq!(
        matching,
        vec![SettingsPage::Notifications, SettingsPage::Displays]
    );

    // Rendering Appearance while searching for "discord" exercises the cross-page empty hint.
    let commit = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("step_frame")
        .expect("empty-search hint must render");
    assert!(commit.instance_count > 5);
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);

    let cases: &[(&str, &[SettingsPage])] = &[
        ("frosted", &[SettingsPage::Appearance]),
        ("firefox", &[SettingsPage::Launcher]),
        ("kylver.audio", &[SettingsPage::Bar]),
        ("kylver.custom-demo", &[SettingsPage::Extensions]),
        ("bottom margin", &[SettingsPage::Notifications]),
        ("keybinds.luau", &[SettingsPage::Keybinds]),
        ("screensaver", &[SettingsPage::PowerLock]),
        ("smithay", &[SettingsPage::System]),
    ];
    for &(query, pages) in cases {
        let _ = rt.update_state(|state, _| {
            state.search_query.replace_text(query);
            true
        });
        for &page in pages {
            assert!(
                rt.inspect_state(|s| s.page_matches_search(page)),
                "{query} must match {page:?}"
            );
        }
    }
    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("kylver.audio");
        true
    });
    assert!(
        !rt.inspect_state(|s| s.page_matches_search(SettingsPage::Extensions)),
        "core extension kylver.audio must not match Extensions page"
    );
}

#[test]
fn pages_five_through_eight_search_keywords_always_render_matching_sections() {
    let (_host, mut state) = page_state(SettingsPage::Keybinds);

    // Every keyword in SEARCH_KEYWORDS must produce non-empty build() output.
    let cases: &[(SettingsPage, &str)] = &[
        (
            SettingsPage::WindowStyles,
            pages::window_styles::SEARCH_KEYWORDS,
        ),
        (SettingsPage::Windows, pages::windows::SEARCH_KEYWORDS),
        (SettingsPage::Keybinds, pages::keybinds::SEARCH_KEYWORDS),
        (SettingsPage::Extensions, pages::extensions::SEARCH_KEYWORDS),
        (SettingsPage::System, pages::system::SEARCH_KEYWORDS),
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
                SettingsPage::WindowStyles => pages::window_styles::build(&state, &mut menu_layer),
                SettingsPage::Windows => pages::windows::build(&state, &mut menu_layer),
                SettingsPage::Keybinds => pages::keybinds::build(&state),
                SettingsPage::Extensions => pages::extensions::build(&state, &mut menu_layer),
                SettingsPage::System => pages::system::build(&state),
                _ => unreachable!(),
            };
            assert!(
                !built.is_empty(),
                "page {page:?} build() must not return empty for keyword `{word}`"
            );
        }
    }
}

#[test]
fn cross_page_search_matches_and_renders_all_seven_new_pages() {
    let (_host, mut rt) = open_page(SettingsPage::Appearance);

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

fn exact_label_cases() -> Vec<(&'static str, SettingsPage, SettingsPage, &'static str)> {
    let mut cases = vec![
        (
            "Test Sound",
            SettingsPage::Audio,
            SettingsPage::Appearance,
            "settings-search-result-audio-test-sound",
        ),
        (
            "Saved Networks",
            SettingsPage::Network,
            SettingsPage::Appearance,
            "settings-search-result-page-network",
        ),
        (
            "Add Startup App",
            SettingsPage::Startup,
            SettingsPage::Appearance,
            "settings-search-result-page-startup",
        ),
        (
            "Desktop wallpaper",
            SettingsPage::Appearance,
            SettingsPage::Audio,
            "settings-search-result-page-appearance",
        ),
        (
            "Link workspaces across monitors",
            SettingsPage::Windows,
            SettingsPage::Appearance,
            "settings-search-result-windows-workspace-switching",
        ),
        (
            "vertical clearance 120 px",
            SettingsPage::Launcher,
            SettingsPage::Appearance,
            "settings-search-result-launcher-top-inset-custom",
        ),
        (
            "touchpad snapping 1.00",
            SettingsPage::Input,
            SettingsPage::Appearance,
            "settings-search-result-input-touchpad-accel-speed",
        ),
    ];
    cases.extend(about_and_displays_exact_label_cases());
    cases
}

fn about_and_displays_exact_label_cases()
-> Vec<(&'static str, SettingsPage, SettingsPage, &'static str)> {
    vec![
        (
            "Reset settings to defaults",
            SettingsPage::System,
            SettingsPage::Appearance,
            "settings-search-result-page-system",
        ),
        (
            "Desktop services",
            SettingsPage::System,
            SettingsPage::Appearance,
            "settings-search-result-page-system",
        ),
        (
            "Allow unverified HDR",
            SettingsPage::Displays,
            SettingsPage::Appearance,
            "settings-search-result-displays-hdr-eDP-1",
        ),
        (
            "Logical X offset",
            SettingsPage::Displays,
            SettingsPage::Appearance,
            "settings-search-result-page-displays",
        ),
        (
            "Custom stream SDR white",
            SettingsPage::Displays,
            SettingsPage::Appearance,
            "settings-search-result-page-displays",
        ),
        (
            "Add Window Profile",
            SettingsPage::Displays,
            SettingsPage::Appearance,
            "settings-search-result-page-displays",
        ),
    ]
}

fn issue_351_cases(active_layout_name: &str) -> Vec<(&str, SettingsPage, SettingsPage, &str)> {
    let mut cases = exact_label_cases();
    cases.extend([
        (
            "tiling",
            SettingsPage::Windows,
            SettingsPage::Appearance,
            "settings-search-result-windows-window-layout",
        ),
        (
            "Window layout",
            SettingsPage::Windows,
            SettingsPage::Appearance,
            "settings-search-result-windows-window-layout",
        ),
        (
            "layout window",
            SettingsPage::Windows,
            SettingsPage::Audio,
            "settings-search-result-windows-window-layout",
        ),
        (
            active_layout_name,
            SettingsPage::Windows,
            SettingsPage::Appearance,
            "settings-search-result-windows-window-layout",
        ),
        (
            "Dwindle",
            SettingsPage::Windows,
            SettingsPage::Appearance,
            "settings-search-result-windows-window-layout",
        ),
        (
            "layouts",
            SettingsPage::Windows,
            SettingsPage::Appearance,
            "settings-search-result-windows-window-layout",
        ),
    ]);
    cases
}

fn build_page_elements(probe: &SettingsState, page: SettingsPage) -> Vec<rune::El> {
    let mut menu_layer = Vec::new();
    match page {
        SettingsPage::Appearance => pages::appearance::build(probe, &mut menu_layer),
        SettingsPage::AppSync => pages::app_sync::build(probe, &mut menu_layer),
        SettingsPage::Bar => pages::bar::build(probe, &mut menu_layer),
        SettingsPage::Launcher => pages::launcher::build(probe, &mut menu_layer),
        SettingsPage::Notifications => pages::notifications::build(probe, &mut menu_layer),
        SettingsPage::WindowStyles => pages::window_styles::build(probe, &mut menu_layer),
        SettingsPage::Windows => pages::windows::build(probe, &mut menu_layer),
        SettingsPage::Keybinds => pages::keybinds::build(probe),
        SettingsPage::Extensions => pages::extensions::build(probe, &mut menu_layer),
        SettingsPage::Displays => pages::displays::build(probe, &mut menu_layer),
        SettingsPage::Input => pages::input::build(probe, &mut menu_layer),
        SettingsPage::Audio => pages::audio::build(probe, &mut menu_layer),
        SettingsPage::Network => pages::network::build(probe, &mut menu_layer),
        SettingsPage::Bluetooth => pages::bluetooth::build(probe, &mut menu_layer),
        SettingsPage::PowerLock => pages::power_lock::build(probe, &mut menu_layer),
        SettingsPage::Startup => pages::startup::build(probe, &mut menu_layer),
        SettingsPage::Updates => pages::updates::build(probe),
        SettingsPage::System => pages::system::build(probe),
    }
}

fn assert_sidebar_matches_render_for_all_pages(query: &str) {
    let (_probe_host, mut probe) = page_state(SettingsPage::Appearance);
    for page in SettingsPage::ALL {
        if page == SettingsPage::Updates && !kylver_tokens::updates::updater_enabled() {
            continue;
        }
        probe.navigate_to(page);
        probe.search_query.replace_text(query);
        let sidebar = probe.page_matches_search(page);
        let rendered = build_page_elements(&probe, page);
        assert_eq!(
            sidebar,
            !rendered.is_empty(),
            "query `{query}` mismatch on {page:?}: sidebar={sidebar} rendered_empty={}",
            rendered.is_empty()
        );
    }
}

#[test]
fn issue_351_exact_labels_and_tiling_layout_match_in_page_and_sidebar() {
    let (_host, mut rt) = open_page(SettingsPage::Appearance);

    let active_layout_name = rt.inspect_state(|s| {
        let id = s.diagnostics.active_layout.as_str();
        id.strip_prefix("kylver.").unwrap_or(id).to_owned()
    });
    for (query, target_page, other_page, expected_key) in issue_351_cases(&active_layout_name) {
        let _ = rt.update_state(|state, _| {
            state.navigate_to(other_page);
            state.search_query.replace_text(query);
            true
        });
        let (matched_from_other, matching_pages) =
            rt.inspect_state(|s| (s.page_matches_search(target_page), s.matching_pages()));
        assert!(
            matched_from_other && matching_pages.contains(&target_page),
            "query `{query}` from {other_page:?} must highlight {target_page:?} in sidebar, got {matching_pages:?}"
        );
        let _ = step_expect_frame(&mut rt, &format!("sidebar `{query}` from {other_page:?}"));

        let _ = rt.update_state(|state, _| {
            state.navigate_to(target_page);
            true
        });
        let _ = step_expect_frame(&mut rt, &format!("target `{query}` on {target_page:?}"));
        assert!(
            rt.runtime().find("settings-empty-search").is_none(),
            "query `{query}` on {target_page:?} must not render empty search state"
        );
        assert!(
            rt.runtime().find("settings-search-results").is_some(),
            "query `{query}` on {target_page:?} must render search results view"
        );
        assert!(
            rt.runtime().find(expected_key).is_some(),
            "query `{query}` on {target_page:?} must render `{expected_key}`"
        );
        assert!(
            rt.runtime()
                .find(&format!("settings-page-body-{}", target_page.key()))
                .is_none(),
            "query `{query}` on {target_page:?} must not render page body under search results"
        );
        assert_sidebar_matches_render_for_all_pages(query);
    }
}

fn assert_power_battery_suspend_search(rt: &mut Panel) {
    let _ = rt.update_state(|state, _| {
        state.power_lock.power.battery.is_present = false;
        state
            .search_query
            .replace_text("Auto-suspend only on battery");
        true
    });
    assert!(
        rt.inspect_state(|s| !s.page_matches_search(SettingsPage::PowerLock)),
        "battery-only suspend row must not match when no battery is present"
    );
    let _ = rt.update_state(|state, _| {
        state.power_lock.power.battery.is_present = true;
        true
    });
    assert!(
        rt.inspect_state(|s| s.page_matches_search(SettingsPage::PowerLock)),
        "battery-only suspend row must match when a battery is present"
    );
    let _ = step_expect_frame(rt, "power battery-only suspend search while off");
    assert!(
        rt.runtime()
            .find("settings-search-result-power-idle-suspend-battery-only")
            .is_some()
    );
    assert!(
        rt.runtime()
            .find("power-idle-suspend-secs-slider")
            .is_none(),
        "page body must not render underneath search results"
    );
    let _ = rt.update_state(|state, _| {
        state.set_suspend_timeout_secs(900);
        true
    });
    let _ = step_expect_frame(rt, "power battery-only suspend search while active");
    let hits = rt.inspect_state(|s| {
        kylver_settings::search_results::collect_search_results(
            s,
            &kylver_settings::search::SearchQuery::parse("Auto-suspend only on battery"),
        )
    });
    assert!(
        hits.iter().any(|h| {
            h.id == "power-idle-suspend-battery-only"
                && h.parent.as_ref().is_some_and(|p| p.satisfied)
        }),
        "active suspend should unblock battery-only suspend search hit"
    );
}

#[test]
fn issue_351_power_and_startup_dynamic_search_gates() {
    let (_host, mut rt) = open_page(SettingsPage::PowerLock);
    assert_power_battery_suspend_search(&mut rt);

    let _ = rt.update_state(|state, _| {
        state.navigate_to(SettingsPage::Startup);
        state.search_query.replace_text("Close Form");
        true
    });
    assert!(
        rt.inspect_state(|s| !s.page_matches_search(SettingsPage::Startup)),
        "Close Form must not match when the startup add form is closed"
    );
    let _ = rt.update_state(|state, _| {
        state.open_startup_add_form();
        true
    });
    assert!(
        rt.inspect_state(|s| s.page_matches_search(SettingsPage::Startup)),
        "Close Form must match when the startup add form is open"
    );
    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("Prefill name, command");
        true
    });
    let _ = step_expect_frame(&mut rt, "startup add form field search");
    assert!(rt.inspect_state(|s| s.page_matches_search(SettingsPage::Startup)));
    assert!(rt.runtime().find("settings-search-results").is_some());
    assert!(rt.runtime().find("startup-add-card").is_none());
    assert!(rt.runtime().find("startup-entries-card").is_none());
}

#[test]
fn issue_351_about_and_displays_dynamic_search_gates() {
    let (_host, mut rt) = open_page(SettingsPage::System);
    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("Live health summary");
        true
    });
    assert!(
        rt.inspect_state(|s| s.page_matches_search(SettingsPage::System)),
        "default extension health description must match when shell is active"
    );
    let _ = step_expect_frame(&mut rt, "about extension health default description");
    assert!(
        rt.runtime()
            .find("settings-search-result-page-system")
            .is_some()
    );

    let _ = rt.update_state(|state, _| {
        state.navigate_to(SettingsPage::Appearance);
        state.select_display("eDP-1");
        state.search_query.replace_text("SDR content brightness");
        true
    });
    assert!(
        rt.inspect_state(|s| !s.page_matches_search(SettingsPage::Displays)),
        "SDR content brightness must not match when selected display lacks active HDR"
    );
    let _ = rt.update_state(|state, _| {
        state.select_display("DP-1");
        true
    });
    assert!(
        rt.inspect_state(|s| !s.page_matches_search(SettingsPage::Displays)),
        "SDR content brightness must not match while DP-1 HDR is off"
    );
    let _ = rt.update_state(|state, _| {
        state.update_display_draft("DP-1", |o| o.hdr_enabled = true);
        state.apply_display_draft();
        state.keep_display_changes();
        true
    });
    assert!(
        rt.inspect_state(|s| s.page_matches_search(SettingsPage::Displays)),
        "SDR content brightness must match once DP-1 HDR is confirmed active"
    );
    let _ = rt.update_state(|state, _| {
        state.navigate_to(SettingsPage::Displays);
        true
    });
    let _ = step_expect_frame(
        &mut rt,
        "displays SDR content brightness search on active DP-1",
    );
    assert!(
        rt.runtime()
            .find("settings-search-result-hdr-sdr-white-DP-1")
            .is_some()
    );
}

#[test]
fn issue_351_backlight_dynamic_device_and_unavailable_search() {
    let (_host, mut rt) = open_page(SettingsPage::Displays);
    let _ = rt.update_state(|state, _| {
        state.select_display("eDP-1");
        state.displays.backlight.available = true;
        state.displays.backlight.device = Some("intel_backlight".to_owned());
        state.search_query.replace_text("intel_backlight");
        true
    });
    assert!(rt.inspect_state(|s| s.page_matches_search(SettingsPage::Displays)));
    let _ = step_expect_frame(&mut rt, "backlight live device search");
    assert!(
        rt.runtime()
            .find("settings-search-result-displays-backlight-eDP-1")
            .is_some()
    );

    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("Backlight unavailable");
        true
    });
    assert!(rt.inspect_state(|s| !s.page_matches_search(SettingsPage::Displays)));

    let _ = rt.update_state(|state, _| {
        state.displays.backlight.available = false;
        state.displays.backlight.device = Some("stale_backlight".to_owned());
        true
    });
    assert!(rt.inspect_state(|s| s.page_matches_search(SettingsPage::Displays)));
    let _ = step_expect_frame(&mut rt, "backlight unavailable search");
    assert!(
        rt.runtime()
            .find("settings-search-result-displays-backlight-eDP-1")
            .is_some()
    );

    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("stale_backlight");
        true
    });
    assert!(rt.inspect_state(|s| !s.page_matches_search(SettingsPage::Displays)));
}
