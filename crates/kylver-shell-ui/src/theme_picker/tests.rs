// SPDX-License-Identifier: MIT

use std::path::PathBuf;
use std::sync::mpsc;

use kylver_services::{ServiceHub, ThemeCatalogEntry, ThemeOwnership, ThemePaletteSummary};
use kylver_shell_core::{ShellAction, ShellDispatcher, SurfaceContext};
use rune::Key;

use super::*;
use crate::luau_renderer::default_image_cache;

fn sample_theme(slug: &str, name: &str, is_active: bool, is_user: bool) -> ThemeCatalogEntry {
    ThemeCatalogEntry {
        slug: slug.to_owned(),
        name: name.to_owned(),
        dir: format!("/nonexistent/themes/{slug}"),
        is_user,
        is_stock: !is_user,
        ownership: if is_user {
            ThemeOwnership::Custom
        } else {
            ThemeOwnership::Stock
        },
        origin_stock: None,
        cloned_from: None,
        deletable: is_user && !is_active,
        is_active,
        is_light: slug.contains("light"),
        preview_path: Some(format!("/nonexistent/themes/{slug}/preview.png")),
        preview_file_size: Some(256_000),
        thumbnail_path: None,
        background_count: 1,
        palette: ThemePaletteSummary::from_tokens(&kylver_tokens::SemanticTokens::dark_default()),
    }
}

fn populated_state(live_preview: bool, diffuse: bool) -> ThemePickerState {
    let mut state = ThemePickerState {
        diffuse_backdrop: diffuse,
        live_preview_on_navigate: live_preview,
        themes: vec![
            sample_theme("nord", "Nord", false, false),
            sample_theme("tokyo-night", "Tokyo Night", true, false),
            sample_theme("gruvbox-dark", "Gruvbox Dark", false, false),
            sample_theme("custom-dawn", "Custom Dawn", false, true),
        ],
        ..ThemePickerState::default()
    };
    let _ = state.reduce(ThemePickerAction::Open {
        filter: String::new(),
    });
    state
}

#[test]
fn open_selects_active_theme_and_aliases_match() {
    let state = populated_state(true, true);
    assert!(state.opened);
    assert_eq!(state.selected, 1);
    assert_eq!(
        state.current_entry().map(|e| e.slug.as_str()),
        Some("tokyo-night")
    );
    for alias in [
        "kylver.theme-picker",
        "picker.theme",
        "theme-picker",
        "themes",
        "THEMES",
    ] {
        assert!(is_theme_picker_id(alias), "expected alias match: {alias}");
    }
    assert!(!is_theme_picker_id("kylver.wallpaper-picker"));
}

#[test]
fn keyboard_nav_live_preview_and_escape_revert() {
    let mut state = populated_state(true, true);

    let eff = state.reduce(ThemePickerAction::Step(1));
    assert_eq!(state.selected, 2);
    assert!(state.preview_active);
    assert_eq!(state.preview_slug.as_deref(), Some("gruvbox-dark"));
    assert!(eff.contains(&ThemePickerEffect::PreviewColors(Some(
        "gruvbox-dark".to_owned()
    ))));

    let eff = state.reduce(ThemePickerAction::Home);
    assert_eq!(state.selected, 0);
    assert!(eff.contains(&ThemePickerEffect::PreviewColors(Some("nord".to_owned()))));

    let eff = state.reduce(ThemePickerAction::End);
    assert_eq!(state.selected, 3);
    assert!(eff.contains(&ThemePickerEffect::PreviewColors(Some(
        "custom-dawn".to_owned()
    ))));

    let eff = state.reduce(ThemePickerAction::Escape);
    assert!(!state.opened);
    assert!(!state.preview_active);
    assert!(eff.contains(&ThemePickerEffect::PreviewColors(None)));
    assert!(eff.contains(&ThemePickerEffect::CloseModal { reason: "escape" }));
}

#[test]
fn live_preview_disabled_only_previews_on_space_toggle() {
    let mut state = populated_state(false, false);

    let eff = state.reduce(ThemePickerAction::Step(1));
    assert_eq!(state.selected, 2);
    assert!(!state.preview_active);
    assert!(
        !eff.iter()
            .any(|e| matches!(e, ThemePickerEffect::PreviewColors(_)))
    );

    let eff = state.reduce(ThemePickerAction::TogglePreview);
    assert!(state.preview_active);
    assert!(eff.contains(&ThemePickerEffect::PreviewColors(Some(
        "gruvbox-dark".to_owned()
    ))));

    let eff = state.reduce(ThemePickerAction::TogglePreview);
    assert!(!state.preview_active);
    assert!(eff.contains(&ThemePickerEffect::PreviewColors(None)));
}

#[test]
fn type_to_filter_backspace_and_escape_clears_before_closing() {
    let mut state = populated_state(true, true);
    let _ = state.reduce(ThemePickerAction::TypeText("dark".to_owned()));
    assert_eq!(state.filter, "dark");
    assert_eq!(state.filtered.len(), 1);
    assert_eq!(
        state.current_entry().map(|e| e.slug.as_str()),
        Some("gruvbox-dark")
    );

    let _ = state.reduce(ThemePickerAction::TypeText("z".to_owned()));
    assert!(state.filtered.is_empty());
    let apply_empty = state.reduce(ThemePickerAction::ApplySelected { keep_open: false });
    assert!(apply_empty.is_empty());

    let _ = state.reduce(ThemePickerAction::Backspace);
    assert_eq!(state.filtered.len(), 1);

    let eff = state.reduce(ThemePickerAction::Escape);
    assert!(state.opened, "first Esc clears filter instead of closing");
    assert!(state.filter.is_empty());
    assert_eq!(state.filtered.len(), 4);
    assert!(
        !eff.contains(&ThemePickerEffect::CloseModal { reason: "escape" }),
        "first Esc must not close modal"
    );

    let eff = state.reduce(ThemePickerAction::Escape);
    assert!(!state.opened);
    assert!(eff.contains(&ThemePickerEffect::CloseModal { reason: "escape" }));
}

#[test]
fn apply_commits_without_revert_on_close() {
    let mut state = populated_state(true, true);
    let _ = state.reduce(ThemePickerAction::Step(1));
    let eff = state.reduce(ThemePickerAction::ApplySelected { keep_open: false });
    assert!(eff.contains(&ThemePickerEffect::ApplyTheme {
        slug: "gruvbox-dark".to_owned(),
        keep_open: false,
    }));
    assert!(
        !eff.iter()
            .any(|e| matches!(e, ThemePickerEffect::CloseModal { .. }))
    );
    assert!(state.opened);

    let ok_eff = state.reduce(ThemePickerAction::ApplySucceeded {
        slug: "gruvbox-dark".to_owned(),
        keep_open: false,
    });
    assert!(ok_eff.contains(&ThemePickerEffect::CloseModal { reason: "apply" }));
    assert!(!state.opened);

    let close_eff = state.reduce(ThemePickerAction::Close { reason: "apply" });
    assert!(!close_eff.contains(&ThemePickerEffect::PreviewColors(None)));
}

#[test]
fn failed_apply_keeps_modal_open_and_preserves_preview_revert() {
    let mut state = populated_state(true, true);
    let _ = state.reduce(ThemePickerAction::Step(1));
    let _ = state.reduce(ThemePickerAction::ApplySelected { keep_open: false });
    let _ = state.reduce(ThemePickerAction::ApplyFailed {
        error: "write denied".to_owned(),
    });
    assert!(state.opened);
    assert!(state.preview_active);
    assert_eq!(state.last_error.as_deref(), Some("write denied"));

    let esc_eff = state.reduce(ThemePickerAction::Escape);
    assert!(esc_eff.contains(&ThemePickerEffect::PreviewColors(None)));
    assert!(esc_eff.contains(&ThemePickerEffect::CloseModal { reason: "escape" }));
}

#[test]
fn delete_confirmation_protects_stock_and_allows_user_theme_removal() {
    let mut state = populated_state(true, true);
    let _ = state.reduce(ThemePickerAction::RequestDelete);
    assert!(state.confirm_delete.is_none(), "stock theme cannot delete");

    let _ = state.reduce(ThemePickerAction::End);
    let _ = state.reduce(ThemePickerAction::RequestDelete);
    assert_eq!(
        state.confirm_delete.as_ref().map(|e| e.slug.as_str()),
        Some("custom-dawn")
    );
    assert_eq!(state.confirm_choice, ConfirmChoice::Cancel);

    // Carousel navigation is blocked while confirmation dialog is open.
    let _ = state.reduce(ThemePickerAction::Step(-1));
    assert_eq!(state.selected, 3);

    let _ = state.reduce(ThemePickerAction::ConfirmToggleChoice);
    assert_eq!(state.confirm_choice, ConfirmChoice::Delete);
    let eff = state.reduce(ThemePickerAction::ConfirmAccept);
    assert!(state.confirm_delete.is_none());
    assert!(eff.contains(&ThemePickerEffect::PreviewColors(None)));
    assert!(eff.contains(&ThemePickerEffect::RemoveTheme("custom-dawn".to_owned())));

    let _ = state.reduce(ThemePickerAction::RemoveSucceeded("custom-dawn".to_owned()));
    assert_eq!(state.themes.len(), 3);
}

#[test]
fn thumbnail_ready_ignores_unsafe_paths_and_updates_valid_paths() {
    let mut state = populated_state(true, true);
    let _ = state.reduce(ThemePickerAction::ThumbnailReady {
        source_path: "/nonexistent/themes/nord/preview.png".to_owned(),
        thumbnail_path: "../escape.png".to_owned(),
    });
    assert!(state.themes[0].thumbnail_path.is_none());

    let _ = state.reduce(ThemePickerAction::ThumbnailReady {
        source_path: "/nonexistent/themes/nord/preview.png".to_owned(),
        thumbnail_path: "/tmp/thumb-nord.png".to_owned(),
    });
    assert_eq!(
        state.themes[0].thumbnail_path.as_deref(),
        Some("/tmp/thumb-nord.png")
    );
}

#[test]
fn overlay_handles_keys_and_renders_bar_button() {
    let hub = ServiceHub::offline();
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let overlay = ThemePickerOverlay::new(Some(hub.clone()), default_image_cache(), dispatcher);
    overlay.open(&serde_json::json!({}));
    assert!(overlay.handle_key(&rune::KeyEvent {
        key: Key::Right,
        mods: rune::Mods::default(),
    }));

    let snap = std::sync::Arc::new(hub.snapshot());
    let ctx = SurfaceContext::new("status-bar", snap.clone(), None, (1440.0, 900.0), 1.0, true);
    let look = crate::look_from_snapshot(&snap);
    let _bar = theme_picker_bar_widget(&ctx, &look, false, false);
    let _bar_vert = theme_picker_bar_widget(&ctx, &look, true, true);
    let _ = overlay.render(&ctx, &look);
    let _ = PathBuf::from(".");
}

#[test]
fn closed_picker_ignores_interactive_actions_and_stale_preview_succeeded() {
    let mut state = populated_state(true, true);
    let _ = state.reduce(ThemePickerAction::Close { reason: "escape" });
    assert!(!state.opened);

    assert!(state.reduce(ThemePickerAction::Step(1)).is_empty());
    assert!(
        state
            .reduce(ThemePickerAction::ApplySelected { keep_open: false })
            .is_empty()
    );
    assert!(state.reduce(ThemePickerAction::TogglePreview).is_empty());
    assert!(
        state
            .reduce(ThemePickerAction::TypeText("nord".to_owned()))
            .is_empty()
    );
    assert!(!state.preview_active);
    assert_eq!(state.preview_slug, None);

    let _ = state.reduce(ThemePickerAction::PreviewSucceeded(Some("nord".to_owned())));
    assert!(!state.preview_active);
    assert_eq!(state.preview_slug, None);

    let _ = state.reduce(ThemePickerAction::PreviewSucceeded(None));
    assert!(!state.preview_active);
    assert_eq!(state.preview_slug, None);
}

#[test]
fn escape_and_apply_clear_drag_and_confirm_state() {
    let mut state = populated_state(true, true);
    let _ = state.reduce(ThemePickerAction::DragDown);
    assert_eq!(state.drag_start_index, Some(1));
    let eff = state.reduce(ThemePickerAction::Escape);
    assert!(eff.contains(&ThemePickerEffect::CloseModal { reason: "escape" }));
    assert_eq!(state.drag_start_index, None);
    assert!(state.confirm_delete.is_none());

    let _ = state.reduce(ThemePickerAction::Open {
        filter: String::new(),
    });
    let _ = state.reduce(ThemePickerAction::End);
    let _ = state.reduce(ThemePickerAction::DragDown);
    let _ = state.reduce(ThemePickerAction::RequestDelete);
    assert!(state.confirm_delete.is_some());
    assert!(state.drag_start_index.is_some());

    let eff = state.reduce(ThemePickerAction::ApplySucceeded {
        slug: "custom-dawn".to_owned(),
        keep_open: false,
    });
    assert!(eff.contains(&ThemePickerEffect::CloseModal { reason: "apply" }));
    assert_eq!(state.drag_start_index, None);
    assert!(state.confirm_delete.is_none());
}

#[test]
fn overlay_apply_dispatches_sync_compositor_theme_not_apply_preset() {
    let hub = ServiceHub::offline();
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let overlay = ThemePickerOverlay::new(Some(hub.clone()), default_image_cache(), dispatcher);
    overlay.open(&serde_json::json!({}));
    assert!(overlay.handle_key(&rune::KeyEvent {
        key: Key::Right,
        mods: rune::Mods::default(),
    }));
    while rx.try_recv().is_ok() {}

    overlay.dispatch_action(ThemePickerAction::ApplySelected { keep_open: false });
    let actions: Vec<_> = rx.try_iter().collect();
    assert!(actions.contains(&ShellAction::SyncCompositorTheme));
    assert!(
        !actions
            .iter()
            .any(|a| matches!(a, ShellAction::ApplyThemePreset(_)))
    );
    hub.stop();
}

#[test]
fn filter_pill_meets_contrast_across_all_bundled_presets() {
    for name in kylver_tokens::bundled_preset_names() {
        let tokens = kylver_tokens::preset_by_name(name)
            .unwrap_or_else(|| panic!("bundled preset `{name}` must load"));
        let look = kylver_kit::look::KylverLook::from_tokens(&tokens);
        let pill_bg = crate::composite_srgb_over(look.bg_raised, look.bg_base);
        let clear_hover_bg = crate::composite_srgb_over(look.kit.c.hover, pill_bg);
        let text_ratio = crate::linear_contrast_ratio(look.text_strong, pill_bg);
        let icon_ratio = crate::linear_contrast_ratio(look.text_base, pill_bg);
        let clear_hover_ratio = crate::linear_contrast_ratio(look.text_base, clear_hover_bg);
        let border_vs_raised = crate::linear_contrast_ratio(look.text_muted, pill_bg);
        let border_vs_base = crate::linear_contrast_ratio(look.text_muted, look.bg_base);
        let caret_ratio = crate::linear_contrast_ratio(look.kit.c.border_focus, pill_bg);
        assert!(
            text_ratio >= 4.5,
            "preset `{name}` filter pill text contrast {text_ratio:.2}:1 < 4.5:1"
        );
        assert!(
            icon_ratio >= 4.5,
            "preset `{name}` filter pill icon contrast {icon_ratio:.2}:1 < 4.5:1"
        );
        assert!(
            clear_hover_ratio >= 3.0,
            "preset `{name}` filter pill clear hover icon contrast {clear_hover_ratio:.2}:1 < 3.0:1"
        );
        assert!(
            border_vs_raised >= 3.0,
            "preset `{name}` filter pill border vs raised contrast {border_vs_raised:.2}:1 < 3.0:1"
        );
        assert!(
            border_vs_base >= 3.0,
            "preset `{name}` filter pill border vs base contrast {border_vs_base:.2}:1 < 3.0:1"
        );
        assert!(
            caret_ratio >= 3.0,
            "preset `{name}` filter pill caret contrast {caret_ratio:.2}:1 < 3.0:1"
        );
    }
}
