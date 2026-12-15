//! Isolated headless unit & rendering tests for `kylver-settings` driven by
//! [`InMemorySettingsHost`] and GPU-free [`CpuPanelRuntime`].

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
#[path = "headless_settings_ui/appearance.rs"]
mod appearance;
#[path = "headless_settings_ui/bar.rs"]
mod bar;
#[path = "headless_settings_ui/connectivity.rs"]
mod connectivity;
#[path = "headless_settings_ui/displays.rs"]
mod displays;
#[path = "headless_settings_ui/extensions.rs"]
mod extensions;
#[path = "headless_settings_ui/input_audio.rs"]
mod input_audio;
#[path = "headless_settings_ui/keybinds.rs"]
mod keybinds;
#[path = "headless_settings_ui/shell.rs"]
mod shell;
#[path = "headless_settings_ui/system.rs"]
mod system;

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
    assert_eq!(SettingsPage::ALL.len(), 16);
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
    assert_eq!(matching, vec![SettingsPage::Notifications]);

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
        (
            "kylver.audio",
            &[SettingsPage::Bar, SettingsPage::Extensions],
        ),
        ("keybinds.luau", &[SettingsPage::Keybinds]),
        ("world clocks", &[SettingsPage::Extensions]),
        ("screensaver", &[SettingsPage::System]),
        ("smithay", &[SettingsPage::About]),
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
}

#[test]
fn pages_five_through_eight_search_keywords_always_render_matching_sections() {
    let (_host, mut state) = page_state(SettingsPage::Keybinds);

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
