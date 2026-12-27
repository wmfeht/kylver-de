// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::WorkspaceSwitchingMode;

#[test]
fn windows_page_completes_all_four_tiling_tasks_without_editor_or_bar() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Windows, (SETTINGS_WIDTH, 1700.0));
    step_expect_frame(&mut rt, "windows initial");

    click_control(
        &mut rt,
        "settings-choice-windows-active-layout-toggle",
        "open window layout menu",
    );
    click_control(
        &mut rt,
        "settings-choice-windows-active-layout-opt-1",
        "select dwindle layout",
    );
    assert_eq!(
        rt.inspect_state(|s| s.diagnostics.active_layout.clone()),
        "kylver.dwindle"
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
    assert_eq!(host.shell_config().workspace_count, 6);

    click_control(
        &mut rt,
        "settings-switch-windows-workspace-switching",
        "link workspaces across monitors",
    );
    assert_eq!(
        host.shell_config().workspace_switching,
        WorkspaceSwitchingMode::Linked
    );

    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Windows);
    assert!(host.recorded_editor_opens().is_empty());
    assert!(rt.runtime().live_only_warnings().is_empty());
}

#[test]
fn windows_layout_example_updates_for_layouts_and_gaps() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Windows, (SETTINGS_WIDTH, 1200.0));

    for (layout_id, expected_label, inner, outer, expected_note) in [
        (
            "kylver.master",
            "Master",
            0.0,
            0.0,
            "Master \u{00B7} Gapless",
        ),
        (
            "kylver.dwindle",
            "Dwindle",
            8.0,
            16.0,
            "Dwindle \u{00B7} 8 px inner \u{00B7} 16 px outer",
        ),
        (
            "kylver.scroll",
            "Scroll",
            64.0,
            64.0,
            "Scroll \u{00B7} 64 px inner \u{00B7} 64 px outer",
        ),
        (
            "kylver.floating",
            "Floating",
            10.0,
            12.0,
            "Floating \u{00B7} 10 px inner \u{00B7} 12 px outer",
        ),
        (
            "custom.spiral",
            "Custom.spiral",
            4.0,
            10.0,
            "Custom.spiral \u{00B7} 4 px inner \u{00B7} 10 px outer",
        ),
    ] {
        let _ = rt.update_state(|s, tx| {
            pages::windows::apply_window_inner_gap(s, inner, tx);
            pages::windows::apply_window_outer_gap(s, outer, tx);
            s.diagnostics.active_layout = layout_id.to_owned();
            true
        });
        step_expect_frame(&mut rt, &format!("preview {layout_id}"));
        let els = rt.runtime().elements();
        let preview = els
            .iter()
            .find(|e| e.key.as_deref() == Some("windows-layout-preview"))
            .expect("layout preview element");
        let label = preview.label.as_deref().unwrap_or("");
        assert!(
            label.contains(expected_label),
            "preview label `{label}` must contain `{expected_label}`"
        );
        assert!(
            els.iter().any(|e| e.text.as_deref() == Some(expected_note)),
            "missing layout example caption `{expected_note}`"
        );
    }
}

#[test]
fn windows_advanced_links_and_bar_workspace_widget_link_cross_navigate() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Windows, (SETTINGS_WIDTH, 1700.0));
    step_expect_frame(&mut rt, "windows advanced");

    click_control(
        &mut rt,
        "windows-edit-active-layout",
        "edit active layout link",
    );
    click_control(
        &mut rt,
        "windows-open-layouts-folder",
        "open layouts folder link",
    );
    assert_eq!(host.recorded_editor_opens().len(), 2);
    assert!(matches!(
        host.recorded_editor_opens()[1],
        EditorTarget::Directory(_)
    ));

    click_control(&mut rt, "windows-open-extensions", "open extensions link");
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Extensions);
    assert!(rt.runtime().find("layouts-open-folder-button").is_some());

    let _ = rt.update_state(|s, _| {
        s.navigate_to(SettingsPage::Windows);
        true
    });
    step_expect_frame(&mut rt, "back to windows");
    click_control(&mut rt, "windows-open-bar", "open bar link");
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Bar);
    assert!(
        rt.runtime()
            .find("settings-row-windows-workspace-count")
            .is_none()
    );
    assert!(
        rt.runtime()
            .find("settings-row-windows-workspace-switching")
            .is_none()
    );

    click_control(&mut rt, "bar-zone-card-left", "select Left zone");
    click_control(
        &mut rt,
        "bar-selected-settings",
        "workspaces widget gear links to Windows & Workspaces",
    );
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Windows);
    assert!(
        rt.runtime()
            .find("settings-row-windows-workspace-count")
            .is_some()
    );
    assert!(
        rt.runtime()
            .elements()
            .iter()
            .any(|e| { e.focused && e.key.as_deref() == Some("windows-workspace-count-inc") })
    );
}

#[test]
fn moved_controls_no_longer_duplicate_on_appearance_or_extensions() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (SETTINGS_WIDTH, 1600.0));
    step_expect_frame(&mut rt, "appearance without gaps");
    assert!(rt.runtime().find("settings-row-window-inner-gap").is_none());
    assert!(rt.runtime().find("settings-row-window-outer-gap").is_none());
    assert!(rt.runtime().find("settings-row-decoration-pack").is_some());

    let _ = rt.update_state(|s, _| {
        s.navigate_to(SettingsPage::Extensions);
        true
    });
    step_expect_frame(&mut rt, "extensions without duplicate layout picker");
    assert!(
        rt.runtime()
            .find("settings-choice-extensions-active-layout-toggle")
            .is_none()
    );
    assert!(
        rt.runtime()
            .find("settings-row-extensions-window-decorations")
            .is_some()
    );
    assert!(rt.runtime().find("layouts-card").is_some());
    assert!(rt.runtime().find("workspace-layouts-card").is_some());
}
