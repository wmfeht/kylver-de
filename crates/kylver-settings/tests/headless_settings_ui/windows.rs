// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::WorkspaceSwitchingMode;
use rune::Mods;

fn element_by_key(rt: &Panel, key: &str) -> rune::ElementInfo {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element `{key}`"))
}

fn assert_has_keys(rt: &Panel, keys: &[&str]) {
    for key in keys {
        assert!(rt.runtime().find(key).is_some(), "missing key `{key}`");
    }
}

fn assert_missing_keys(rt: &Panel, keys: &[&str]) {
    for key in keys {
        assert!(
            rt.runtime().find(key).is_none(),
            "unexpected key `{key}` must not render"
        );
    }
}

fn assert_has_texts(rt: &Panel, expected: &[&str]) {
    let els = rt.runtime().elements();
    for text in expected {
        assert!(
            els.iter().any(|e| e.text.as_deref() == Some(*text)),
            "missing text `{text}`"
        );
    }
}

fn enabled_extensions_snapshot(rt: &mut Panel) -> Vec<(String, bool)> {
    rt.inspect_state(|s| {
        s.extensions
            .iter()
            .map(|e| (e.id.clone(), e.enabled))
            .collect()
    })
}

fn assert_master_drawer_expanded(rt: &mut Panel) {
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Extensions);
    assert_eq!(
        rt.inspect_state(|s| s.selected_layout_id.clone()),
        Some("kylver.master".to_owned())
    );
    assert_has_keys(rt, &["layouts-drawer-kylver.master"]);
    assert_missing_keys(rt, &["layouts-drawer-kylver.dwindle"]);
    assert!(element_by_key(rt, "layouts-select-kylver.master").focused);
}

fn verify_return_shortcut(rt: &mut Panel, name: &str, ev: KeyEvent, saved_offset: f32) {
    let _ = rt.key_event(ev, true, false);
    step_expect_frame(rt, &format!("return via {name}"));
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Windows);
    assert!(!rt.inspect_state(|s| s.should_close));
    assert!(
        element_by_key(rt, "windows-open-extensions").focused,
        "{name} must restore focus to windows-open-extensions"
    );
    let restored_offset = rt.inspect_state(|s| s.page_bar.pos().offset[1]);
    assert!(
        (restored_offset - saved_offset).abs() <= 1.0,
        "{name} must restore scroll offset {saved_offset}, got {restored_offset}"
    );
}

#[test]
fn windows_page_shows_readonly_layout_preview_and_spacing_workspace_controls() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Windows, (1440.0, 900.0));
    step_expect_frame(&mut rt, "windows initial");

    assert_has_keys(&rt, &["windows-layout-preview", "windows-open-extensions"]);
    assert_has_texts(
        &rt,
        &[
            "WINDOW LAYOUT",
            "Current layout",
            "Master Stack",
            "WINDOW SPACING",
            "Between tiled windows",
            "Between tiled windows and screen edges",
            "WORKSPACES",
            "Workspace count",
            "Keep 1\u{2013}10 persistent workspaces.",
            "Switch all monitors to the same workspace number.",
        ],
    );
    assert_missing_keys(
        &rt,
        &[
            "settings-choice-windows-active-layout-toggle",
            "windows-edit-active-layout",
            "windows-open-layouts-folder",
            "windows-open-bar",
            "windows-advanced-section",
        ],
    );

    let _ = rt.update_state(|s, tx| {
        pages::windows::apply_window_inner_gap(s, 6.0, tx);
        pages::windows::apply_window_outer_gap(s, 18.0, tx);
        true
    });
    step_expect_frame(&mut rt, "windows gaps adjusted");
    assert_eq!(host.theme_snapshot().tokens.space.inner_gap_px(), 6);
    assert_eq!(host.theme_snapshot().tokens.space.outer_gap_px(), 18);

    click_control(
        &mut rt,
        "windows-workspace-count-inc",
        "increase workspaces",
    );
    click_control(
        &mut rt,
        "settings-switch-windows-workspace-switching",
        "link workspaces across monitors",
    );
    assert_eq!(host.shell_config().workspace_count, 6);
    assert_eq!(
        host.shell_config().workspace_switching,
        WorkspaceSwitchingMode::Linked
    );
    assert!(host.recorded_editor_opens().is_empty());
}

#[test]
fn windows_layout_preview_updates_for_layouts_and_gaps() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Windows, (1440.0, 900.0));

    for (layout_id, expected_label, inner, outer) in [
        ("kylver.master", "Master Stack", 0.0, 0.0),
        ("kylver.dwindle", "Dwindle", 8.0, 16.0),
        ("kylver.scroll", "Scroll", 64.0, 64.0),
        ("kylver.floating", "Floating", 10.0, 12.0),
        ("custom.spiral", "Custom.spiral", 4.0, 10.0),
    ] {
        let _ = rt.update_state(|s, tx| {
            pages::windows::apply_window_inner_gap(s, inner, tx);
            pages::windows::apply_window_outer_gap(s, outer, tx);
            s.diagnostics.active_layout = layout_id.to_owned();
            true
        });
        step_expect_frame(&mut rt, &format!("preview {layout_id}"));
        let preview = element_by_key(&rt, "windows-layout-preview");
        let label = preview.label.as_deref().unwrap_or("");
        assert!(
            label.contains(expected_label)
                && label.contains(&format!("{inner:.0} px inner gap"))
                && label.contains(&format!("{outer:.0} px outer gap")),
            "unexpected preview label `{label}`"
        );
        assert_eq!(
            element_by_key(&rt, "settings-row-title-windows-window-layout")
                .text
                .as_deref(),
            Some(expected_label)
        );
    }
}

#[test]
fn open_in_extensions_expands_active_layout_and_returns_focus_and_scroll() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Windows, (1440.0, 520.0));
    rt.runtime_mut().on_key = Some(SettingsState::handle_key);
    step_expect_frame(&mut rt, "windows initial short viewport");

    let initial_layout = rt.inspect_state(|s| s.diagnostics.active_layout.clone());
    let initial_assignments = rt.inspect_state(|s| s.workspace_layouts.workspaces.clone());
    let initial_enabled = enabled_extensions_snapshot(&mut rt);

    let _ = rt.update_state(|_, tx| {
        tx.scroll_to_y("settings-page-scroll", 24.0);
        true
    });
    step_expect_frame(&mut rt, "windows scrolled before jump");
    let saved_offset = rt.inspect_state(|s| s.page_bar.pos().offset[1]);

    click_control(
        &mut rt,
        "windows-open-extensions",
        "open active layout in extensions",
    );
    settle_drawer(&mut rt);
    assert_master_drawer_expanded(&mut rt);
    assert_eq!(
        rt.inspect_state(|s| s.diagnostics.active_layout.clone()),
        initial_layout
    );
    assert_eq!(
        rt.inspect_state(|s| s.workspace_layouts.workspaces.clone()),
        initial_assignments
    );
    assert_eq!(enabled_extensions_snapshot(&mut rt), initial_enabled);

    let alt_left = KeyEvent {
        key: Key::Left,
        mods: Mods {
            alt: true,
            ..Mods::default()
        },
    };
    for (name, ev) in [
        ("Escape", KeyEvent::from(Key::Escape)),
        ("Alt+Left", alt_left),
        ("BrowserBack", KeyEvent::from(Key::BrowserBack)),
    ] {
        verify_return_shortcut(&mut rt, name, ev, saved_offset);
        click_control(
            &mut rt,
            "windows-open-extensions",
            &format!("re-open after {name}"),
        );
        settle_drawer(&mut rt);
        assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Extensions);
    }

    assert!(rt.update_state(|s, tx| s.return_to_link(tx)));
    step_expect_frame(&mut rt, "return via return_to_link");
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Windows);
    assert!(element_by_key(&rt, "windows-open-extensions").focused);
}

#[test]
fn open_in_extensions_tracks_external_layout_switches_and_missing_layouts() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Windows, (1440.0, 900.0));
    rt.runtime_mut().on_key = Some(SettingsState::handle_key);

    let _ = rt.update_state(|s, _| {
        s.set_layout("kylver.dwindle");
        true
    });
    step_expect_frame(&mut rt, "switched to dwindle outside settings");
    assert_eq!(
        element_by_key(&rt, "settings-row-title-windows-window-layout")
            .text
            .as_deref(),
        Some("Dwindle")
    );

    click_control(
        &mut rt,
        "windows-open-extensions",
        "open dwindle in extensions",
    );
    settle_drawer(&mut rt);
    assert_eq!(
        rt.inspect_state(|s| s.selected_layout_id.clone()),
        Some("kylver.dwindle".to_owned())
    );
    assert_has_keys(&rt, &["layouts-drawer-kylver.dwindle"]);
    assert!(element_by_key(&rt, "layouts-select-kylver.dwindle").focused);

    let _ = rt.key_event(KeyEvent::from(Key::Escape), true, false);
    step_expect_frame(&mut rt, "return from dwindle");
    assert!(element_by_key(&rt, "windows-open-extensions").focused);

    let _ = rt.update_state(|s, _| {
        s.diagnostics.active_layout = "custom.missing".to_owned();
        true
    });
    step_expect_frame(&mut rt, "missing layout active");
    click_control(
        &mut rt,
        "windows-open-extensions",
        "open missing layout fallback",
    );
    step_expect_frame(&mut rt, "extensions fallback");
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Extensions);
    assert!(element_by_key(&rt, "layouts-reload-button").focused);
}

fn rect_center_y(r: [f32; 4]) -> f32 {
    r[1] + r[3] * 0.5
}

fn label_block_bounds(caption: [f32; 4], title: [f32; 4]) -> [f32; 4] {
    let left = caption[0].min(title[0]);
    let top = caption[1].min(title[1]);
    let right = (caption[0] + caption[2]).max(title[0] + title[2]);
    let bottom = (caption[1] + caption[3]).max(title[1] + title[3]);
    [left, top, right - left, bottom - top]
}

fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[0] + b[2] - 0.5
        && a[0] + a[2] > b[0] + 0.5
        && a[1] < b[1] + b[3] - 0.5
        && a[1] + a[3] > b[1] + 0.5
}

#[test]
fn windows_page_fits_1440_and_compact_widths_without_overlap() {
    for (w, h, ctx) in [
        (1440.0, 900.0, "windows 1440x900"),
        (860.0, 640.0, "windows compact 860x640"),
        (760.0, 640.0, "windows compact 760x640"),
        (620.0, 560.0, "windows narrow 620x560"),
    ] {
        let (_host, mut rt) = open_page_at_size(SettingsPage::Windows, (w, h));
        step_expect_frame(&mut rt, ctx);
        let card = element_by_key(&rt, "windows-layout-section").rect;
        let preview = element_by_key(&rt, "windows-layout-preview").rect;
        let caption = element_by_key(&rt, "windows-layout-caption").rect;
        let title = element_by_key(&rt, "settings-row-title-windows-window-layout").rect;
        let label_block = label_block_bounds(caption, title);
        let open_btn = element_by_key(&rt, "windows-open-extensions").rect;

        for (name, r) in [
            ("preview", preview),
            ("caption", caption),
            ("title", title),
            ("open_btn", open_btn),
        ] {
            assert!(
                r[0] >= card[0] - 0.5 && r[0] + r[2] <= card[0] + card[2] + 0.5,
                "{ctx}: `{name}` ({r:?}) overflows card ({card:?})"
            );
        }
        assert!(
            !rects_overlap(preview, label_block),
            "{ctx}: preview ({preview:?}) overlaps label block ({label_block:?})"
        );
        assert!(
            !rects_overlap(preview, open_btn),
            "{ctx}: preview ({preview:?}) overlaps button ({open_btn:?})"
        );
        assert!(
            !rects_overlap(label_block, open_btn),
            "{ctx}: label block ({label_block:?}) overlaps button ({open_btn:?})"
        );
    }
}

#[test]
fn windows_layout_card_keeps_preview_and_label_paired_at_760_and_stacks_at_620() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Windows, (760.0, 640.0));
    step_expect_frame(&mut rt, "windows 760x640");
    let preview = element_by_key(&rt, "windows-layout-preview").rect;
    let caption = element_by_key(&rt, "windows-layout-caption").rect;
    let title = element_by_key(&rt, "settings-row-title-windows-window-layout").rect;
    let label_block = label_block_bounds(caption, title);
    let open_btn = element_by_key(&rt, "windows-open-extensions").rect;

    assert!(
        label_block[0] >= preview[0] + preview[2] - 0.5,
        "760x640: label block ({label_block:?}) must sit beside preview ({preview:?})"
    );
    assert!(
        (rect_center_y(preview) - rect_center_y(label_block)).abs() <= 1.0,
        "760x640: preview center ({}) and label block center ({}) must align",
        rect_center_y(preview),
        rect_center_y(label_block)
    );
    let btn_below = open_btn[1] >= preview[1] + preview[3] - 0.5
        && open_btn[1] >= label_block[1] + label_block[3] - 0.5;
    let btn_aligned_beside = (rect_center_y(open_btn) - rect_center_y(preview)).abs() <= 1.0;
    assert!(
        btn_below || btn_aligned_beside,
        "760x640: open_btn ({open_btn:?}) must wrap below preview|label ({preview:?}, {label_block:?}) or center beside it"
    );

    let (_host, mut narrow_rt) = open_page_at_size(SettingsPage::Windows, (620.0, 560.0));
    step_expect_frame(&mut narrow_rt, "windows 620x560");
    let n_preview = element_by_key(&narrow_rt, "windows-layout-preview").rect;
    let n_caption = element_by_key(&narrow_rt, "windows-layout-caption").rect;
    let n_title = element_by_key(&narrow_rt, "settings-row-title-windows-window-layout").rect;
    let n_label = label_block_bounds(n_caption, n_title);
    let n_btn = element_by_key(&narrow_rt, "windows-open-extensions").rect;

    assert!(
        n_label[1] >= n_preview[1] + n_preview[3] - 0.5,
        "620x560: label block ({n_label:?}) must stack below preview ({n_preview:?})"
    );
    assert!(
        n_btn[1] >= n_label[1] + n_label[3] - 0.5,
        "620x560: open_btn ({n_btn:?}) must stack below label block ({n_label:?})"
    );
    assert!(
        (n_preview[0] - n_label[0]).abs() <= 1.0 && (n_preview[0] - n_btn[0]).abs() <= 1.0,
        "620x560: stacked items must share left edge ({n_preview:?}, {n_label:?}, {n_btn:?})"
    );
}

#[test]
fn windows_page_respects_square_and_rounded_look_radii() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Windows, (1440.0, 900.0));
    let _ = rt.update_state(|s, _| {
        s.look.roundness = 0.0;
        true
    });
    step_expect_frame(&mut rt, "windows square mode");
    assert_eq!(element_by_key(&rt, "windows-layout-preview").radius, 0.0);
    assert_eq!(element_by_key(&rt, "windows-open-extensions").radius, 0.0);

    let _ = rt.update_state(|s, _| {
        s.look.roundness = 1.0;
        true
    });
    step_expect_frame(&mut rt, "windows rounded mode");
    assert!(element_by_key(&rt, "windows-layout-preview").radius > 0.0);
    assert!(element_by_key(&rt, "windows-open-extensions").radius > 0.0);
}

#[test]
fn bar_workspace_widget_gear_still_links_to_workspace_count() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Bar, (SETTINGS_WIDTH, 1700.0));
    step_expect_frame(&mut rt, "bar initial");
    click_control(&mut rt, "bar-zone-card-left", "select Left zone");
    click_control(
        &mut rt,
        "bar-selected-settings",
        "workspaces widget gear links to Windows & Workspaces",
    );
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Windows);
    assert_has_keys(&rt, &["settings-row-windows-workspace-count"]);
    assert!(element_by_key(&rt, "windows-workspace-count-inc").focused);
}

#[test]
fn moved_controls_no_longer_duplicate_on_appearance_or_extensions() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (SETTINGS_WIDTH, 1600.0));
    step_expect_frame(&mut rt, "appearance without gaps");
    assert_missing_keys(
        &rt,
        &[
            "settings-row-window-inner-gap",
            "settings-row-window-outer-gap",
        ],
    );
    assert_has_keys(&rt, &["settings-row-decoration-pack"]);

    let _ = rt.update_state(|s, _| {
        s.navigate_to(SettingsPage::Extensions);
        true
    });
    step_expect_frame(&mut rt, "extensions without duplicate layout picker");
    assert_missing_keys(
        &rt,
        &[
            "settings-choice-extensions-active-layout-toggle",
            "workspace-layouts-card",
            "layouts-use-kylver.master",
            "layouts-use-kylver.dwindle",
            "layouts-use-kylver.scroll",
            "layouts-use-kylver.floating",
        ],
    );
    assert_has_keys(
        &rt,
        &[
            "settings-row-extensions-window-decorations",
            "layouts-card",
            "layouts-reload-button",
            "layouts-toggle-kylver.scroll",
        ],
    );
}
