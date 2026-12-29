// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::sync::mpsc;

use kylver_services::WallpaperCatalogEntry;
use kylver_services::theme::WallpaperOutputTarget;
use kylver_shell_core::{ShellDispatcher, SurfaceContext};
use kylver_tokens::WallpaperMode;
use rune::Key;

use super::*;
use crate::luau_renderer::default_image_cache;

fn sample_wp(idx: usize, active: bool) -> WallpaperCatalogEntry {
    WallpaperCatalogEntry {
        path: format!("/nonexistent/wp-{idx}.png"),
        filename: format!("wp-{idx}.png"),
        label: format!("Wallpaper {idx}"),
        theme_slug: "tokyo-night".to_owned(),
        is_user: false,
        is_video: false,
        is_hdr: idx == 2,
        is_active: active,
        thumbnail_path: None,
        width: Some(1920),
        height: Some(1080),
        file_size: Some(200_000),
    }
}

fn populated_state(live_preview: bool, diffuse: bool) -> WallpaperPickerState {
    let mut state = WallpaperPickerState {
        diffuse_backdrop: diffuse,
        live_preview_on_navigate: live_preview,
        wallpapers: (1..=5).map(|i| sample_wp(i, i == 3)).collect(),
        ..WallpaperPickerState::default()
    };
    let _ = state.reduce(WallpaperPickerAction::Open {
        opened_monitor: None,
    });
    state
}

#[test]
fn open_selects_active_wallpaper_and_aliases_match() {
    let state = populated_state(true, true);
    assert!(state.opened);
    assert_eq!(state.selected, 2);
    assert_eq!(
        state.current_entry().map(|e| e.path.as_str()),
        Some("/nonexistent/wp-3.png")
    );
    for alias in [
        "kylver.wallpaper-picker",
        "picker.wallpaper",
        "wallpaper-picker",
        "picker.background",
        "PICKER.WALLPAPER",
    ] {
        assert!(is_wallpaper_picker_id(alias), "expected alias: {alias}");
    }
    assert!(!is_wallpaper_picker_id("kylver.theme-picker"));
}

#[test]
fn live_preview_navigates_and_reverts_cleanly_on_escape_and_outside_click() {
    let mut state = populated_state(true, true);
    let _ = state.reduce(WallpaperPickerAction::SyncOutputs {
        available: true,
        mode: Some(WallpaperMode::Same),
        outputs: vec![WallpaperOutputTarget {
            name: "DP-1".to_owned(),
            wallpaper: Some("/nonexistent/wp-3.png".to_owned()),
            source: "default".to_owned(),
        }],
        mirrored: BTreeMap::new(),
        default_wallpaper: Some("/nonexistent/wp-3.png".to_owned()),
        span_wallpaper: None,
    });

    let eff = state.reduce(WallpaperPickerAction::Step(1));
    assert_eq!(state.selected, 3);
    assert!(eff.contains(&WallpaperPickerEffect::SetWallpaper {
        path: "/nonexistent/wp-4.png".to_owned(),
        output: None,
        mode: None,
    }));

    let eff = state.reduce(WallpaperPickerAction::Escape);
    assert!(!state.opened);
    assert!(eff.contains(&WallpaperPickerEffect::SetWallpaper {
        path: "/nonexistent/wp-3.png".to_owned(),
        output: None,
        mode: None,
    }));
    assert!(eff.contains(&WallpaperPickerEffect::CloseModal { reason: "escape" }));

    // Re-open, navigate, then close via outside_click -> reverts cleanly.
    let _ = state.reduce(WallpaperPickerAction::Open {
        opened_monitor: None,
    });
    let _ = state.reduce(WallpaperPickerAction::Step(-1));
    let eff = state.reduce(WallpaperPickerAction::Close {
        reason: "outside_click",
    });
    assert!(eff.contains(&WallpaperPickerEffect::SetWallpaper {
        path: "/nonexistent/wp-3.png".to_owned(),
        output: None,
        mode: None,
    }));
}

#[test]
fn live_preview_disabled_does_not_apply_until_enter() {
    let mut state = populated_state(false, false);
    let eff = state.reduce(WallpaperPickerAction::Step(1));
    assert_eq!(state.selected, 3);
    assert!(
        !eff.iter()
            .any(|e| matches!(e, WallpaperPickerEffect::SetWallpaper { .. }))
    );

    let eff = state.reduce(WallpaperPickerAction::ApplySelected { keep_open: false });
    assert!(eff.contains(&WallpaperPickerEffect::SetWallpaper {
        path: "/nonexistent/wp-4.png".to_owned(),
        output: None,
        mode: None,
    }));
    assert!(eff.contains(&WallpaperPickerEffect::CloseModal { reason: "apply" }));
}

#[test]
fn per_monitor_resolves_mirrored_output_and_targets_apply() {
    let mut state = populated_state(false, true);
    let mut mirrored = BTreeMap::new();
    mirrored.insert("HDMI-A-1".to_owned(), "DP-1".to_owned());
    let _ = state.reduce(WallpaperPickerAction::SyncOutputs {
        available: true,
        mode: Some(WallpaperMode::PerMonitor),
        outputs: vec![
            WallpaperOutputTarget {
                name: "DP-1".to_owned(),
                wallpaper: Some("/nonexistent/wp-2.png".to_owned()),
                source: "override".to_owned(),
            },
            WallpaperOutputTarget {
                name: "DP-2".to_owned(),
                wallpaper: Some("/nonexistent/wp-1.png".to_owned()),
                source: "override".to_owned(),
            },
        ],
        mirrored,
        default_wallpaper: Some("/nonexistent/wp-1.png".to_owned()),
        span_wallpaper: None,
    });
    let _ = state.reduce(WallpaperPickerAction::Open {
        opened_monitor: Some("HDMI-A-1".to_owned()),
    });
    assert_eq!(state.target_output.as_deref(), Some("DP-1"));
    assert_eq!(state.selected, 1);

    let eff = state.reduce(WallpaperPickerAction::ApplySelected { keep_open: true });
    assert!(eff.contains(&WallpaperPickerEffect::SetWallpaper {
        path: "/nonexistent/wp-2.png".to_owned(),
        output: Some("DP-1".to_owned()),
        mode: Some(WallpaperMode::PerMonitor),
    }));
    assert!(eff.contains(&WallpaperPickerEffect::RefreshOutputs));
}

#[test]
fn overlay_renders_empty_and_populated_and_handles_keys() {
    let hub = kylver_services::ServiceHub::offline();
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let overlay = WallpaperPickerOverlay::new(Some(hub.clone()), default_image_cache(), dispatcher);
    let snap = std::sync::Arc::new(hub.snapshot());
    let ctx = SurfaceContext::new("luau-modal", snap.clone(), None, (1440.0, 900.0), 1.0, true);
    let look = crate::look_from_snapshot(&snap);

    overlay.open(&serde_json::json!({}), None);
    let _empty = overlay.render(&ctx, &look);
    assert!(overlay.handle_key(&rune::KeyEvent {
        key: Key::Escape,
        mods: rune::Mods::default(),
    }));

    overlay.dispatch_action(WallpaperPickerAction::SyncWallpapers(vec![
        sample_wp(1, true),
        sample_wp(2, false),
    ]));
    overlay.dispatch_action(WallpaperPickerAction::Open {
        opened_monitor: None,
    });
    assert!(overlay.handle_key(&rune::KeyEvent {
        key: Key::Right,
        mods: rune::Mods::default(),
    }));
    let _populated = overlay.render(&ctx, &look);
}
