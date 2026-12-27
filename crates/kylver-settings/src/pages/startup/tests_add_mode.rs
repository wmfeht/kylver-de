// SPDX-License-Identifier: MIT

use std::path::PathBuf;
use std::sync::Arc;

use kylver_services::{AppBadge, DesktopApp};
use kylver_tokens::{SemanticTokens, bundled_presets};

use super::*;
use crate::controls::{MIN_BODY_CONTRAST, linear_contrast_ratio};
use crate::host::InMemorySettingsHost;
use crate::state::SettingsPage;

fn startup_state() -> (Arc<InMemorySettingsHost>, SettingsState) {
    let host = Arc::new(InMemorySettingsHost::new());
    let state = SettingsState::new(host.clone(), SettingsPage::Startup);
    (host, state)
}

fn sample_foot_app() -> DesktopApp {
    DesktopApp {
        id: "apps.foot".to_owned(),
        desktop_id: "foot".to_owned(),
        name: "Foot Terminal".to_owned(),
        generic_name: "Wayland terminal emulator".to_owned(),
        comment: "Fast Wayland terminal".to_owned(),
        exec: "foot".to_owned(),
        raw_exec: "foot".to_owned(),
        icon_name: "foot".to_owned(),
        icon_path: None,
        keywords: Vec::new(),
        categories: Vec::new(),
        terminal: true,
        prefers_non_default_gpu: false,
        startup_wm_class: None,
        badge: AppBadge::None,
        desktop_file: PathBuf::from("/usr/share/applications/foot.desktop"),
    }
}

fn assert_mode_selector_contrast_and_radii(tokens: &SemanticTokens, roundness: f32) {
    let mut tuned = tokens.clone();
    tuned.roundness = roundness;
    let look = KylverLook::from_tokens_with_focus(&tuned, true);
    let base_bg = look.transparency.opaque(look.kit.c.bg_base);
    let card = composite_srgb_over(card_surface(&look), base_bg);
    let strip_bg = composite_srgb_over(look.fill.muted, card);

    for active in [true, false] {
        let (fill, _border, ink, hover) = mode_segment_colors(&look, active);
        for (state_name, layer) in [("rest", fill), ("hover", hover)] {
            let bg = composite_srgb_over(layer, strip_bg);
            let fg = composite_srgb_over(ink, bg);
            let ratio = linear_contrast_ratio(fg, bg);
            assert!(
                ratio >= MIN_BODY_CONTRAST,
                "{} roundness={roundness} active={active} {state_name}: contrast {ratio:.2} < {MIN_BODY_CONTRAST}",
                tokens.name
            );
        }
    }

    let expected_outer = if roundness == 0.0 { 0.0 } else { 8.0 };
    let expected_inner = if roundness == 0.0 { 0.0 } else { 6.0 };
    assert_eq!(look.round(8.0), expected_outer);
    assert_eq!(look.round(6.0), expected_inner);
}

#[test]
fn add_mode_selector_switches_preserves_draft_and_resets_on_discard_or_submit() {
    let (host, mut state) = startup_state();
    let sample_app = sample_foot_app();
    host.set_installed_apps(vec![sample_app.clone()]);

    state.open_startup_add_form();
    assert_eq!(state.startup.add_mode, StartupAddMode::ManualCommand);
    assert!(!required_fields_filled(&state));
    assert!(show_startup_fields(&state));

    state.set_startup_add_mode(StartupAddMode::PickInstalledApp);
    assert_eq!(state.startup.add_mode, StartupAddMode::PickInstalledApp);
    assert!(!show_startup_fields(&state));
    assert!(!required_fields_filled(&state));

    apply_installed_app_to_draft(&mut state, &sample_app);
    assert_eq!(
        state.startup_app_picker.selected_label.as_deref(),
        Some("Foot Terminal")
    );
    assert!(show_startup_fields(&state));
    assert!(required_fields_filled(&state));

    state.startup_app_picker.open = true;
    state.set_startup_add_mode(StartupAddMode::ManualCommand);
    assert_eq!(state.startup.add_mode, StartupAddMode::ManualCommand);
    assert!(!state.startup_app_picker.is_open());
    assert_eq!(
        draft_text(&state, DRAFT_KEY_NAME, &state.startup.draft_name),
        "Foot Terminal"
    );

    state.set_startup_add_mode(StartupAddMode::PickInstalledApp);
    state.hide_startup_add_form();
    assert_eq!(state.startup.add_mode, StartupAddMode::PickInstalledApp);
    state.open_startup_add_form();
    assert_eq!(state.startup.add_mode, StartupAddMode::PickInstalledApp);

    state.cancel_startup_add_form();
    assert_eq!(state.startup.add_mode, StartupAddMode::ManualCommand);
    assert!(state.startup_app_picker.selected_label.is_none());
    assert!(!required_fields_filled(&state));
}

#[test]
fn required_fields_gate_submit_for_missing_and_whitespace_values() {
    let (_host, mut state) = startup_state();
    state.open_startup_add_form();

    assert!(!required_fields_filled(&state));

    state
        .draft_edits
        .insert(DRAFT_KEY_NAME.to_owned(), TextEdit::new("   "));
    state
        .draft_edits
        .insert(DRAFT_KEY_EXEC.to_owned(), TextEdit::new("syncthing"));
    assert!(!required_fields_filled(&state));

    state
        .draft_edits
        .insert(DRAFT_KEY_NAME.to_owned(), TextEdit::new("Syncthing"));
    state
        .draft_edits
        .insert(DRAFT_KEY_EXEC.to_owned(), TextEdit::new(" \t "));
    assert!(!required_fields_filled(&state));

    state
        .draft_edits
        .insert(DRAFT_KEY_EXEC.to_owned(), TextEdit::new("syncthing"));
    assert!(required_fields_filled(&state));
}

#[test]
fn labels_avoid_double_plus_and_mode_selector_meets_wcag_aa_contrast() {
    assert!(!ADD_STARTUP_LABEL.contains('+'));
    assert_eq!(ADD_STARTUP_LABEL, "Add Startup App");

    for tokens in bundled_presets() {
        assert_mode_selector_contrast_and_radii(&tokens, 0.0);
        assert_mode_selector_contrast_and_radii(&tokens, 1.0);
    }
}

#[test]
fn clear_cached_editors_preserves_add_mode_with_and_without_draft() {
    let (host, mut state) = startup_state();
    let sample_app = sample_foot_app();
    host.set_installed_apps(vec![sample_app.clone()]);

    state.open_startup_add_form();
    state.set_startup_add_mode(StartupAddMode::PickInstalledApp);
    assert!(!state.has_startup_draft());

    state.clear_cached_editors();
    assert_eq!(state.startup.add_mode, StartupAddMode::PickInstalledApp);

    apply_installed_app_to_draft(&mut state, &sample_app);
    state.clear_cached_editors();
    assert_eq!(state.startup.add_mode, StartupAddMode::PickInstalledApp);
    assert_eq!(
        state.startup_app_picker.selected_label.as_deref(),
        Some("Foot Terminal")
    );
}

#[test]
fn clearing_picked_draft_fields_hides_fields_and_clears_stale_selection() {
    let (host, mut state) = startup_state();
    let sample_app = sample_foot_app();
    host.set_installed_apps(vec![sample_app.clone()]);

    state.open_startup_add_form();
    state.set_startup_add_mode(StartupAddMode::PickInstalledApp);
    apply_installed_app_to_draft(&mut state, &sample_app);
    assert!(show_startup_fields(&state));

    for key in [DRAFT_KEY_NAME, DRAFT_KEY_EXEC, DRAFT_KEY_COMMENT] {
        state.draft_edits.insert(key.to_owned(), TextEdit::new(""));
    }
    state.startup.draft_terminal = false;
    assert!(!state.has_startup_draft());
    assert!(!show_startup_fields(&state));

    state.clear_cached_editors();
    assert!(state.startup_app_picker.selected_label.is_none());
    assert_eq!(state.startup.add_mode, StartupAddMode::PickInstalledApp);
}

#[test]
fn startup_form_hint_omits_duplicate_copy_when_installed_catalog_is_empty() {
    let (host, mut state) = startup_state();
    host.set_installed_apps(Vec::new());

    state.open_startup_add_form();
    assert_eq!(
        startup_form_hint(&state),
        Some("Name and command are required.")
    );

    state.set_startup_add_mode(StartupAddMode::PickInstalledApp);
    assert_eq!(startup_form_hint(&state), None);

    host.set_installed_apps(vec![sample_foot_app()]);
    state.refresh_startup_installed_apps();
    assert_eq!(
        startup_form_hint(&state),
        Some("Name and command are required.")
    );

    apply_installed_app_to_draft(&mut state, &sample_foot_app());
    assert_eq!(startup_form_hint(&state), None);
}

#[test]
fn startup_field_width_fits_command_placeholder_and_clamps_narrow_layouts() {
    let (_host, state) = startup_state();
    assert_eq!(startup_field_width(&state.look, 1126.0), FIELD_BASE_WIDTH);
    assert_eq!(startup_field_width(&state.look, 646.0), FIELD_BASE_WIDTH);
    assert_eq!(
        startup_field_width(&state.look, 330.0),
        330.0 - FIELD_ROW_INSET
    );
}
