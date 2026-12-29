// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::{NetworkDeviceInfo, NetworkKind};
use rune::ElementInfo;

fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    let eps = 0.5;
    a[0] < b[0] + b[2] - eps
        && b[0] < a[0] + a[2] - eps
        && a[1] < b[1] + b[3] - eps
        && b[1] < a[1] + a[3] - eps
}

fn find_el<'a>(elements: &'a [ElementInfo], key: &str) -> &'a ElementInfo {
    elements
        .iter()
        .find(|el| el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element with key `{key}`"))
}

fn find_text<'a>(elements: &'a [ElementInfo], needle: &str) -> &'a ElementInfo {
    elements
        .iter()
        .find(|el| el.text.as_deref() == Some(needle))
        .unwrap_or_else(|| panic!("missing text element `{needle}`"))
}

fn assert_within_x(inner: [f32; 4], outer: [f32; 4], label: &str) {
    let eps = 1.5;
    assert!(
        inner[0] >= outer[0] - eps && inner[0] + inner[2] <= outer[0] + outer[2] + eps,
        "{label}: rect {inner:?} spills horizontally outside container {outer:?}"
    );
}

fn assert_below(control: [f32; 4], label: [f32; 4], ctx: &str) {
    assert!(
        control[1] >= label[1] + label[3] - 0.5,
        "{ctx}: expected control {control:?} below label {label:?}"
    );
}

fn assert_no_overlap(a: [f32; 4], b: [f32; 4], ctx: &str) {
    assert!(
        !rects_overlap(a, b),
        "{ctx}: unexpected overlap between {a:?} and {b:?}"
    );
}

fn set_theme(rt: &mut Panel, preset: &str) {
    let _ = rt.update_state(|state, tx| {
        state.set_theme_preset(preset, tx);
        true
    });
}

fn navigate(rt: &mut Panel, page: SettingsPage) {
    let _ = rt.update_state(|state, _| {
        state.navigate_to(page);
        true
    });
}

fn seed_wired_ethernet(rt: &mut Panel) {
    let _ = rt.update_state(|state, _| {
        state.network.snapshot.active_kind = NetworkKind::Ethernet;
        state.network.snapshot.active_iface = Some("enp3s0".to_owned());
        state.network.snapshot.devices = vec![NetworkDeviceInfo {
            object_path: "/org/freedesktop/NetworkManager/Devices/1".to_owned(),
            iface: "enp3s0".to_owned(),
            kind: NetworkKind::Ethernet,
            state: 100,
            connected: true,
            ipv4_address: Some("192.168.1.42".to_owned()),
            gateway: Some("192.168.1.1".to_owned()),
            speed_mbps: Some(1000),
            carrier: Some(true),
        }];
        true
    });
}

fn check_extensions(rt: &mut Panel, compact: bool, ctx: &str) {
    navigate(rt, SettingsPage::Extensions);
    step_expect_frame(rt, ctx);
    let els = rt.runtime().elements();
    let card = find_el(&els, "scripts-card").rect;

    let (title_key, control_key, min_w) = (
        "settings-row-title-extensions-window-decorations",
        "extensions-open-appearance-decoration",
        120.0,
    );
    let title = find_el(&els, title_key).rect;
    let control = find_el(&els, control_key).rect;
    assert!(
        title[2] >= min_w,
        "{ctx}: `{title_key}` too narrow ({}px < {min_w}px)",
        title[2]
    );
    assert_no_overlap(title, control, &format!("{ctx} {title_key}"));
    assert_within_x(control, card, &format!("{ctx} {control_key}"));
    if compact {
        assert_below(control, title, &format!("{ctx} {title_key}"));
    } else {
        assert!(
            control[0] >= title[0] + title[2] - 0.5,
            "{ctx}: expected `{control_key}` inline to the right of `{title_key}`"
        );
    }
}

fn check_windows(rt: &mut Panel, _compact: bool, ctx: &str) {
    navigate(rt, SettingsPage::Windows);
    step_expect_frame(rt, ctx);
    let els = rt.runtime().elements();
    let card = find_el(&els, "windows-layout-section").rect;
    let preview = find_el(&els, "windows-layout-preview").rect;
    let title = find_el(&els, "settings-row-title-windows-window-layout").rect;
    let open_btn = find_el(&els, "windows-open-extensions").rect;

    assert_within_x(preview, card, &format!("{ctx} windows-layout-preview"));
    assert_within_x(title, card, &format!("{ctx} windows-layout-title"));
    assert_within_x(open_btn, card, &format!("{ctx} windows-open-extensions"));
    assert_no_overlap(preview, title, &format!("{ctx} preview vs layout title"));
    assert_no_overlap(preview, open_btn, &format!("{ctx} preview vs open btn"));
    assert_no_overlap(title, open_btn, &format!("{ctx} layout title vs open btn"));
}

fn check_network(rt: &mut Panel, compact: bool, ctx: &str) {
    seed_wired_ethernet(rt);
    navigate(rt, SettingsPage::Network);
    step_expect_frame(rt, ctx);
    let els = rt.runtime().elements();
    let card = find_el(&els, "network-card-active").rect;
    let eth_row = find_el(&els, "network-eth-row-0-enp3s0").rect;
    let iface = find_text(&els, "enp3s0").rect;
    let controls = find_el(&els, "network-eth-controls-0-enp3s0").rect;
    let disconnect = find_el(&els, "network-eth-disconnect-0-enp3s0").rect;

    assert!(
        iface[2] >= 40.0,
        "{ctx}: wired interface name too narrow ({}px)",
        iface[2]
    );
    assert_eq!(
        els.iter()
            .filter(|el| el.text.as_deref() == Some("enp3s0"))
            .count(),
        1,
        "{ctx}: wired interface name `enp3s0` must appear only once"
    );
    assert_no_overlap(iface, controls, &format!("{ctx} eth iface vs controls"));
    assert_no_overlap(iface, disconnect, &format!("{ctx} eth iface vs disconnect"));
    assert_within_x(controls, card, &format!("{ctx} eth controls"));
    assert_within_x(disconnect, eth_row, &format!("{ctx} eth disconnect"));
    if compact {
        assert_below(controls, iface, &format!("{ctx} eth controls"));
    }
}

fn check_startup(rt: &mut Panel, compact: bool, ctx: &str) {
    navigate(rt, SettingsPage::Startup);
    step_expect_frame(rt, ctx);
    let els = rt.runtime().elements();
    let toolbar = find_el(&els, "startup-toolbar").rect;
    let subtitle = find_text(
        &els,
        "Manage XDG autostart .desktop applications launched when you sign in.",
    )
    .rect;
    let add_btn = find_el(&els, "startup-add-toggle").rect;

    assert_no_overlap(subtitle, add_btn, &format!("{ctx} startup subtitle vs add"));
    assert_within_x(add_btn, toolbar, &format!("{ctx} startup add"));
    if compact {
        assert_below(add_btn, subtitle, &format!("{ctx} startup add"));
    }

    let _ = rt.update_state(|state, _| {
        state.open_startup_add_form();
        true
    });
    step_expect_frame(rt, &format!("{ctx} add form"));
    let els = rt.runtime().elements();
    let add_card = find_el(&els, "startup-add-card").rect;
    for (title_key, field_key) in [
        (
            "settings-row-title-startup-add-name",
            "settings-text-startup-name",
        ),
        (
            "settings-row-title-startup-add-exec",
            "settings-text-startup-exec",
        ),
    ] {
        let title = find_el(&els, title_key).rect;
        let field = find_el(&els, field_key).rect;
        assert_no_overlap(title, field, &format!("{ctx} {title_key}"));
        assert_within_x(field, add_card, &format!("{ctx} {field_key}"));
    }
}

fn check_keyboard(rt: &mut Panel, _compact: bool, ctx: &str) {
    navigate(rt, SettingsPage::Input);
    step_expect_frame(rt, ctx);
    let els = rt.runtime().elements();
    let header = find_el(&els, "input-xkb-layouts-header").rect;
    let heading = find_text(&els, "KEYBOARD LAYOUTS").rect;
    let add_menu = find_el(&els, "settings-choice-input-xkb-add-layout-toggle").rect;

    assert_no_overlap(heading, add_menu, &format!("{ctx} keyboard heading vs add"));
    assert_within_x(add_menu, header, &format!("{ctx} keyboard add"));
}

fn check_app_sync(rt: &mut Panel, compact: bool, ctx: &str) {
    navigate(rt, SettingsPage::AppSync);
    step_expect_frame(rt, ctx);
    let els = rt.runtime().elements();
    assert!(
        rt.runtime()
            .find("settings-row-app-sync-global-tone-row")
            .is_none(),
        "{ctx}: Global Theme Tone row must be removed"
    );
    let row = find_el(&els, "settings-row-app-sync-actions-summary").rect;
    let title = find_el(&els, "settings-row-title-app-sync-actions-summary").rect;
    let run_all = find_el(&els, "app-sync-run-all").rect;

    assert!(
        title[2] >= 100.0,
        "{ctx}: Synchronization title too narrow ({}px)",
        title[2]
    );
    assert_no_overlap(title, run_all, &format!("{ctx} app sync actions"));
    assert_within_x(run_all, row, &format!("{ctx} app sync run all"));
    if compact {
        assert_below(run_all, title, &format!("{ctx} app sync run all"));
    }
}

fn check_system(rt: &mut Panel, compact: bool, ctx: &str) {
    navigate(rt, SettingsPage::System);
    step_expect_frame(rt, ctx);
    let els = rt.runtime().elements();
    let editor_row = find_el(&els, "settings-row-system-preferred-editor").rect;
    let editor_title = find_el(&els, "settings-row-title-system-preferred-editor").rect;
    let editor_field = find_el(&els, "settings-text-system-preferred-editor").rect;
    assert!(
        editor_title[2] >= 120.0,
        "{ctx}: Preferred text editor title too narrow ({}px)",
        editor_title[2]
    );
    assert_no_overlap(editor_title, editor_field, &format!("{ctx} system editor"));
    assert_within_x(editor_field, editor_row, &format!("{ctx} system editor"));

    let term_row = find_el(&els, "settings-row-system-preferred-terminal").rect;
    let term_title = find_el(&els, "settings-row-title-system-preferred-terminal").rect;
    let term_field = find_el(&els, "settings-text-system-preferred-terminal").rect;
    assert!(
        term_title[2] >= 110.0,
        "{ctx}: Preferred terminal title too narrow ({}px)",
        term_title[2]
    );
    assert_no_overlap(term_title, term_field, &format!("{ctx} system terminal"));
    assert_within_x(term_field, term_row, &format!("{ctx} system terminal"));

    let ipc_trigger = find_el(&els, "settings-disclosure-system-advanced-env");
    let _ = ipc_trigger;
    let _ = rt.update_state(|state, _| {
        state.toggle_disclosure("system-advanced-env", false);
        true
    });
    step_expect_frame(rt, &format!("{ctx} system env expanded"));
    let els = rt.runtime().elements();
    let ipc_row = find_el(&els, "settings-row-system-compositor-ipc").rect;
    let ipc_title = find_el(&els, "settings-row-title-system-compositor-ipc").rect;
    let ipc_path = find_el(&els, "system-ipc-socket-path").rect;
    assert!(
        ipc_title[2] >= 130.0,
        "{ctx}: Compositor IPC socket title too narrow ({}px)",
        ipc_title[2]
    );
    assert_no_overlap(ipc_title, ipc_path, &format!("{ctx} system ipc"));
    assert_within_x(ipc_path, ipc_row, &format!("{ctx} system ipc"));
    if compact {
        assert_below(editor_field, editor_title, &format!("{ctx} system editor"));
        assert_below(ipc_path, ipc_title, &format!("{ctx} system ipc"));
    }
    let _ = rt.update_state(|state, _| {
        state.toggle_disclosure("system-advanced-env", true);
        true
    });
}

fn check_appearance(rt: &mut Panel, compact: bool, ctx: &str) {
    navigate(rt, SettingsPage::Appearance);
    step_expect_frame(rt, ctx);
    let els = rt.runtime().elements();
    let wp_row = find_el(&els, "settings-row-desktop-wallpaper").rect;
    let wp_title = find_el(&els, "settings-row-title-desktop-wallpaper").rect;
    let wp_picker = find_el(&els, "appearance-wallpaper-picker").rect;
    assert!(
        wp_title[2] >= 110.0,
        "{ctx}: Desktop wallpaper title too narrow ({}px)",
        wp_title[2]
    );
    assert_no_overlap(wp_title, wp_picker, &format!("{ctx} wallpaper"));
    assert_within_x(wp_picker, wp_row, &format!("{ctx} wallpaper"));
    if compact {
        assert_below(wp_picker, wp_title, &format!("{ctx} wallpaper"));
    }

    let deco_row = find_el(&els, "settings-row-decoration-pack").rect;
    let deco_title = find_el(&els, "settings-row-title-decoration-pack").rect;
    let deco_picker = find_el(&els, "settings-choice-appearance-decoration-pack-toggle").rect;
    assert!(
        deco_title[2] >= 130.0,
        "{ctx}: Window decoration pack title too narrow ({}px)",
        deco_title[2]
    );
    assert_no_overlap(deco_title, deco_picker, &format!("{ctx} decoration pack"));
    assert_within_x(deco_picker, deco_row, &format!("{ctx} decoration pack"));
    if compact {
        assert_below(deco_picker, deco_title, &format!("{ctx} decoration pack"));
    }
}

#[test]
fn issue_352_compact_and_standard_layouts_avoid_truncation_and_overlap() {
    for preset in ["kylver-dark", "kylver-light"] {
        for (vp_label, size, compact) in [
            ("760x520", (MIN_WIDTH, MIN_HEIGHT), true),
            ("960x720", (SETTINGS_WIDTH, SETTINGS_HEIGHT), false),
        ] {
            let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, size);
            set_theme(&mut rt, preset);
            let ctx = format!("{preset}/{vp_label}");
            check_windows(&mut rt, compact, &ctx);
            check_extensions(&mut rt, compact, &ctx);
            check_network(&mut rt, compact, &ctx);
            check_startup(&mut rt, compact, &ctx);
            check_keyboard(&mut rt, compact, &ctx);
            check_app_sync(&mut rt, compact, &ctx);
            check_system(&mut rt, compact, &ctx);
            check_appearance(&mut rt, compact, &ctx);
            assert!(
                rt.runtime().live_only_warnings().is_empty(),
                "{ctx}: unexpected live_only warnings: {:?}",
                rt.runtime().live_only_warnings()
            );
        }
    }
}

fn assert_nav_visible_in_rail(rt: &mut Panel, page: SettingsPage, ctx: &str) {
    rt.runtime_mut().settle_all();
    rt.mark_dirty();
    step_expect_frame(rt, ctx);
    let els = rt.runtime().elements();
    let viewport = find_el(&els, "settings-rail-scroll").rect;
    let item = find_el(&els, &format!("settings-nav-{}", page.key())).rect;
    let eps = 2.0;
    assert!(
        item[1] >= viewport[1] - eps && item[1] + item[3] <= viewport[1] + viewport[3] + eps,
        "{ctx}: active nav item {:?} rect {item:?} must be visible inside rail viewport {viewport:?}",
        page
    );
}

fn shrink_switch_and_widen(rt: &mut Panel, page: SettingsPage, shrink_ctx: &str, widen_ctx: &str) {
    rt.runtime_mut().set_viewport((MIN_WIDTH, MIN_HEIGHT), 1.0);
    rt.mark_dirty();
    step_expect_frame(rt, shrink_ctx);
    assert!(rt.runtime().find("settings-rail").is_none());
    navigate(rt, page);
    rt.runtime_mut()
        .set_viewport((SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0);
    rt.mark_dirty();
    step_expect_frame(rt, widen_ctx);
    assert!(rt.runtime().find("settings-rail").is_some());
    assert_nav_visible_in_rail(rt, page, widen_ctx);
}

#[test]
fn issue_352_compact_sidebar_collapses_and_restores_with_active_nav_visible() {
    let (_host, mut rt) =
        open_page_at_size(SettingsPage::System, (SETTINGS_WIDTH, SETTINGS_HEIGHT));
    step_expect_frame(&mut rt, "standard 960x720");
    assert!(rt.runtime().find("settings-rail").is_some());
    assert!(
        rt.runtime().find("settings-rail-toggle").is_none(),
        "sidebar toggle must stay hidden at standard 960x720 width"
    );

    rt.runtime_mut().set_viewport((MIN_WIDTH, MIN_HEIGHT), 1.0);
    rt.mark_dirty();
    step_expect_frame(&mut rt, "compact 760x520");
    assert!(rt.runtime().find("settings-rail").is_some());
    assert!(rt.runtime().find("settings-rail-toggle").is_some());

    click_control(&mut rt, "settings-rail-toggle", "collapse sidebar");
    assert!(rt.runtime().find("settings-rail").is_none());
    check_windows(&mut rt, false, "760x520-collapsed-rail");
    check_extensions(&mut rt, false, "760x520-collapsed-rail");

    navigate(&mut rt, SettingsPage::System);
    step_expect_frame(&mut rt, "navigate to System while collapsed");
    click_control(&mut rt, "settings-rail-toggle", "restore sidebar");
    assert!(rt.runtime().find("settings-rail").is_some());
    assert_nav_visible_in_rail(&mut rt, SettingsPage::System, "restore sidebar on System");

    navigate(&mut rt, SettingsPage::PowerLock);
    click_control(
        &mut rt,
        "settings-rail-toggle",
        "collapse sidebar on PowerLock",
    );
    assert!(rt.runtime().find("settings-rail").is_none());
    rt.runtime_mut()
        .set_viewport((SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0);
    rt.mark_dirty();
    step_expect_frame(&mut rt, "widen to 960x720");
    assert!(rt.runtime().find("settings-rail").is_some());
    assert_nav_visible_in_rail(
        &mut rt,
        SettingsPage::PowerLock,
        "widen restore on PowerLock",
    );

    shrink_switch_and_widen(
        &mut rt,
        SettingsPage::Appearance,
        "second shrink to 760x520",
        "widen on Appearance",
    );
    shrink_switch_and_widen(
        &mut rt,
        SettingsPage::System,
        "third shrink to 760x520",
        "third widen restore on System",
    );

    assert!(
        rt.runtime().live_only_warnings().is_empty(),
        "unexpected live_only warnings: {:?}",
        rt.runtime().live_only_warnings()
    );
}

#[test]
fn issue_613_compact_and_desktop_search_breakpoints() {
    for (w, h) in [(MIN_WIDTH, MIN_HEIGHT), (879.0, 640.0)] {
        let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (w, h));
        let _ = rt.update_state(|s, _| {
            s.search_query.replace_text("drag");
            true
        });
        let ctx = format!("compact search {w}x{h}");
        step_expect_frame(&mut rt, &ctx);
        let els = rt.runtime().elements();
        assert!(rt.runtime().find("settings-rail").is_none(), "{ctx}");
        assert!(
            rt.runtime().find("settings-search-compact-back").is_some(),
            "{ctx}"
        );
        assert!(
            els.iter()
                .any(|el| el.text.as_deref() == Some("Search settings")),
            "{ctx}: expected `Search settings` header"
        );
        let search_rect = find_el(&els, "settings-search").rect;
        let viewport_rect = find_el(&els, "settings-page-scroll").rect;
        let footer_rect = find_el(&els, "settings-search-footer").rect;
        assert_below(viewport_rect, search_rect, &ctx);
        assert_no_overlap(viewport_rect, footer_rect, &ctx);
        assert!(
            rt.runtime().find("settings-page-body-appearance").is_none(),
            "{ctx}: page body must not appear under results"
        );

        click_control(&mut rt, "settings-search-compact-back", "compact Back");
        assert!(rt.inspect_state(|s| s.search_query.text.is_empty()));
        assert!(rt.runtime().find("settings-search-results").is_none());
    }

    for (w, h) in [(880.0, 640.0), (1440.0, 900.0)] {
        let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (w, h));
        let _ = rt.update_state(|s, _| {
            s.search_query.replace_text("drag");
            true
        });
        let ctx = format!("desktop search {w}x{h}");
        step_expect_frame(&mut rt, &ctx);
        let els = rt.runtime().elements();
        assert!(rt.runtime().find("settings-rail").is_some(), "{ctx}");
        assert!(
            rt.runtime().find("settings-search-compact-back").is_none(),
            "{ctx}"
        );
        assert!(
            els.iter()
                .any(|el| el.text.as_deref() == Some("Search results")),
            "{ctx}: expected `Search results` header"
        );
        assert!(
            rt.runtime().find("settings-search-footer").is_some(),
            "{ctx}"
        );
        assert!(
            rt.runtime().find("settings-page-body-appearance").is_none(),
            "{ctx}: page body must not appear under results"
        );
    }
}
