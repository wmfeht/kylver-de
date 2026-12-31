// SPDX-License-Identifier: MIT

use super::*;
use crate::ServiceHub;

use std::sync::atomic::{AtomicUsize, Ordering};

struct ThemeEvents {
    initial: u64,
    hits: Arc<AtomicUsize>,
}

impl ThemeEvents {
    fn subscribe(hub: &ServiceHub) -> Self {
        let slice_hits = Arc::new(AtomicUsize::new(0));
        let hits_cb = Arc::clone(&slice_hits);
        hub.subscribe_slices(&[crate::ServiceSlice::Theme], move |_| {
            hits_cb.fetch_add(1, Ordering::AcqRel);
        });
        let rev0 = hub.snapshot().slices.theme;
        Self {
            initial: rev0,
            hits: slice_hits,
        }
    }

    fn assert_changes(&self, hub: &ServiceHub, count: usize) {
        assert_eq!(hub.snapshot().slices.theme, self.initial + count as u64);
        assert_eq!(self.hits.load(Ordering::Acquire), count);
    }
}

fn assert_preview(hub: &ServiceHub, slug: &str) {
    assert_eq!(hub.snapshot().theme.active_preset, slug);
    assert_eq!(hub.preview_theme_slug().as_deref(), Some(slug));
}

fn assert_committed_protected(hub: &ServiceHub) {
    // Persisted theme remains active in `current_theme_info()` and `list_theme_entries()`,
    // protecting `my-active` from deletion during preview.
    assert_eq!(hub.current_theme_info().slug, "my-active");
    let entries_during_a = hub.list_theme_entries();
    let active_entry = entries_during_a
        .iter()
        .find(|e| e.slug == "my-active")
        .expect("my-active entry");
    assert!(active_entry.is_active);
    assert!(!active_entry.deletable);
}

fn assert_both_protected(hub: &ServiceHub) {
    // While previewing `my-inactive`, BOTH `my-active` (persisted) and `my-inactive`
    // (previewed) are protected from deletion.
    let entries_during_b = hub.list_theme_entries();
    assert!(
        !entries_during_b
            .iter()
            .find(|e| e.slug == "my-active")
            .expect("my-active")
            .deletable
    );
    assert!(
        !entries_during_b
            .iter()
            .find(|e| e.slug == "my-inactive")
            .expect("my-inactive")
            .deletable
    );
}

fn assert_original_restored(hub: &ServiceHub, original: &ThemeSnapshot) {
    assert_eq!(hub.snapshot().theme.active_preset, "my-active");
    assert_eq!(hub.snapshot().theme.tokens, original.tokens);
    assert_eq!(hub.preview_theme_slug(), None);
}

fn preview_chain(
    hub: &ServiceHub,
    events: &ThemeEvents,
    original: &ThemeSnapshot,
) -> ThemeSnapshot {
    // Clearing preview when NO preview is active is an idempotent no-op.
    let noop = hub
        .preview_theme_preset(None)
        .expect("noop revert without active preview");
    assert_eq!(noop, *original);
    events.assert_changes(hub, 0);

    // Preview A: `tokyo-night`.
    let prev_a = hub
        .preview_theme_preset(Some("tokyo-night"))
        .expect("preview tokyo-night");
    assert_eq!(prev_a.active_preset, "tokyo-night");
    assert_preview(hub, "tokyo-night");
    events.assert_changes(hub, 1);
    assert_committed_protected(hub);

    // Preview B (chained directly from A): `my-inactive`.
    let prev_b = hub
        .preview_theme_preset(Some("my-inactive"))
        .expect("preview my-inactive");
    assert_eq!(prev_b.active_preset, "my-inactive");
    assert_eq!(prev_b.tokens.surface.accent.to_hex_rgb(), "#9944cc");
    assert_preview(hub, "my-inactive");
    events.assert_changes(hub, 2);
    assert_both_protected(hub);

    // Invalid preview slugs fail without disturbing active preview B.
    assert!(hub.preview_theme_preset(Some("../escape")).is_err());
    assert!(hub.preview_theme_preset(Some("nonexistent")).is_err());
    assert_preview(hub, "my-inactive");
    prev_b
}

#[test]
fn preview_theme_preset_chains_without_disk_writes_and_restores_original_committed_theme() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = crate::ServicePaths::in_dir(dir.path());
    let user_theme_file = dir.path().join("config/theme.toml");
    let user_themes = dir.path().join("config/themes");
    fs::create_dir_all(&user_themes).expect("mkdir user themes");

    // Seed a committed user theme with custom override in `theme.toml`.
    fs::write(
        user_themes.join("my-active.toml"),
        "name = \"My Active\"\n[surface]\naccent = \"#12ab34\"\n",
    )
    .expect("write my-active");
    fs::write(
        user_themes.join("my-inactive.toml"),
        "name = \"My Inactive\"\n[surface]\naccent = \"#9944cc\"\n",
    )
    .expect("write my-inactive");
    let initial_toml = "preset = \"my-active\"\nroundness = 160\n";
    fs::write(&user_theme_file, initial_toml).expect("write theme.toml");
    let mtime_before = fs::metadata(&user_theme_file)
        .expect("stat theme.toml")
        .modified()
        .expect("mtime");

    let hub = crate::ServiceHub::with_paths(paths);
    let original = hub.snapshot().theme;
    assert_eq!(original.active_preset, "my-active");
    assert!((original.tokens.roundness - 1.6).abs() < 1e-6);
    assert_eq!(original.tokens.surface.accent.to_hex_rgb(), "#12ab34");

    let events = ThemeEvents::subscribe(&hub);
    let prev_b = preview_chain(&hub, &events, &original);

    // Revert preview (`None`): must restore EXACT original committed `my-active` (including
    // `roundness = 1.6`), NOT preview A (`tokyo-night`)!
    let restored = hub.preview_theme_preset(None).expect("revert preview");
    assert_eq!(restored.active_preset, "my-active");
    assert_eq!(restored.tokens, original.tokens);
    assert!(restored.revision > prev_b.revision);
    assert_original_restored(&hub, &original);
    events.assert_changes(&hub, 3);

    // Second consecutive `preview_theme_preset(None)` is also a clean idempotent no-op.
    let second_noop = hub
        .preview_theme_preset(None)
        .expect("second revert is noop");
    assert_eq!(second_noop, restored);
    events.assert_changes(&hub, 3);

    // `theme.toml` on disk was NEVER modified.
    assert_eq!(
        fs::read_to_string(&user_theme_file).expect("read theme.toml"),
        initial_toml
    );
    let mtime_after = fs::metadata(&user_theme_file)
        .expect("stat theme.toml after")
        .modified()
        .expect("mtime after");
    assert_eq!(mtime_before, mtime_after);
}

fn assert_commit_survives_revert(hub: &ServiceHub) {
    // Preview A -> Commit B -> stale Revert(None) MUST keep B.
    let _ = hub
        .preview_theme_preset(Some("tokyo-night"))
        .expect("preview A");
    assert_eq!(hub.preview_theme_slug().as_deref(), Some("tokyo-night"));

    let applied = hub.apply_theme_preset("nord").expect("commit B");
    assert_eq!(applied.active_preset, "nord");
    assert_eq!(hub.preview_theme_slug(), None);
    assert_eq!(hub.snapshot().theme.active_preset, "nord");

    let after_stale_revert = hub
        .preview_theme_preset(None)
        .expect("stale revert after commit");
    assert_eq!(after_stale_revert.active_preset, "nord");
    assert_eq!(hub.snapshot().theme.active_preset, "nord");
}

fn assert_reload_survives_revert(hub: &ServiceHub, dir: &Path) {
    // Preview A -> disk reload -> stale Revert(None) MUST keep reloaded theme.
    let _ = hub
        .preview_theme_preset(Some("gruvbox-dark"))
        .expect("preview gruvbox");
    fs::write(
        dir.join("config/theme.toml"),
        "preset = \"catppuccin-mocha\"\n",
    )
    .expect("write catppuccin");
    let reloaded = hub.reload_theme();
    assert_eq!(reloaded.active_preset, "catppuccin-mocha");
    assert_eq!(hub.preview_theme_slug(), None);

    let after_reload_revert = hub
        .preview_theme_preset(None)
        .expect("stale revert after reload");
    assert_eq!(after_reload_revert.active_preset, "catppuccin-mocha");
}

fn assert_wallpaper_survives_revert(hub: &ServiceHub, wallpaper_file: &Path) {
    // Preview A -> set_wallpaper -> stale Revert(None) MUST keep committed theme + wallpaper.
    let _ = hub
        .preview_theme_preset(Some("tokyo-night"))
        .expect("preview before set_wallpaper");
    let after_wp = hub
        .set_wallpaper(&wallpaper_file.to_string_lossy(), None)
        .expect("set wallpaper");
    assert_eq!(after_wp.active_preset, "catppuccin-mocha");
    assert_eq!(hub.preview_theme_slug(), None);
    let canon_wp = fs::canonicalize(wallpaper_file)
        .expect("canon wp")
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        after_wp.tokens.wallpaper.as_deref(),
        Some(canon_wp.as_str())
    );
    let after_wp_revert = hub
        .preview_theme_preset(None)
        .expect("stale revert after set_wallpaper");
    assert_eq!(
        after_wp_revert.tokens.wallpaper.as_deref(),
        Some(canon_wp.as_str())
    );
}

fn assert_text_size_survives_revert(hub: &ServiceHub) {
    // Preview A -> set_text_size -> stale Revert(None) MUST keep updated text size.
    let _ = hub
        .preview_theme_preset(Some("nord"))
        .expect("preview before set_text_size");
    let after_text = hub.set_text_size(16.0).expect("set text size");
    assert!((after_text.tokens.typography.base_size - 16.0).abs() < 1e-6);
    assert_eq!(hub.preview_theme_slug(), None);
    let after_text_revert = hub
        .preview_theme_preset(None)
        .expect("stale revert after set_text_size");
    assert!((after_text_revert.tokens.typography.base_size - 16.0).abs() < 1e-6);
}

fn assert_toml_survives_revert(hub: &ServiceHub) {
    // Preview A -> apply_theme_toml -> stale Revert(None) MUST keep applied TOML tokens.
    let _ = hub
        .preview_theme_preset(Some("kylver-light"))
        .expect("preview light");
    let toml_applied = hub
        .apply_theme_toml("[surface]\naccent = \"#44ee88\"\n")
        .expect("apply toml");
    assert_eq!(toml_applied.tokens.surface.accent.to_hex_rgb(), "#44ee88");
    assert_eq!(hub.preview_theme_slug(), None);
    let after_toml_revert = hub
        .preview_theme_preset(None)
        .expect("stale revert after apply_toml");
    assert_eq!(
        after_toml_revert.tokens.surface.accent.to_hex_rgb(),
        "#44ee88"
    );
}

#[test]
fn commit_and_reload_clear_preview_state_so_stale_revert_never_overwrites() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = crate::ServicePaths::in_dir(dir.path());
    fs::create_dir_all(dir.path().join("config/wallpapers")).expect("mkdir wallpapers");
    fs::write(
        dir.path().join("config/theme.toml"),
        "preset = \"kylver-dark\"\n",
    )
    .expect("write initial theme.toml");
    let wallpaper_file = dir.path().join("config/wallpapers/calm.png");
    fs::write(&wallpaper_file, b"png-bytes").expect("write wallpaper");

    let hub = crate::ServiceHub::with_paths(paths);
    assert_eq!(hub.snapshot().theme.active_preset, "kylver-dark");

    assert_commit_survives_revert(&hub);
    assert_reload_survives_revert(&hub, dir.path());
    assert_wallpaper_survives_revert(&hub, &wallpaper_file);
    assert_text_size_survives_revert(&hub);
    assert_toml_survives_revert(&hub);
}

#[test]
fn compositor_theme_toml_preserves_preview_when_matching_and_skips_stale_after_local_commit() {
    let offline = crate::ServiceHub::offline();
    let _ = offline.apply_theme_preset("nord").expect("apply nord");
    let _ = offline
        .preview_theme_preset(Some("tokyo-night"))
        .expect("preview tokyo-night");
    let matching_nord = "preset = \"nord\"\n";
    let preserved = offline
        .apply_compositor_theme_toml(matching_nord)
        .expect("matching compositor payload");
    assert_eq!(preserved.active_preset, "tokyo-night");
    assert_eq!(offline.preview_theme_slug().as_deref(), Some("tokyo-night"));

    let dir = tempfile::tempdir().expect("tempdir");
    let paths = crate::ServicePaths::in_dir(dir.path());
    let theme_path = paths.user_theme.clone().expect("user theme");
    let hub = crate::ServiceHub::with_paths(paths);
    let _ = hub.apply_theme_preset("nord").expect("commit nord");
    let _ = hub
        .apply_theme_preset("gruvbox-dark")
        .expect("commit gruvbox");

    let stale = hub
        .apply_compositor_theme_toml("preset = \"nord\"\n")
        .expect("stale compositor payload");
    assert_eq!(stale.active_preset, "gruvbox-dark");
    assert_eq!(hub.snapshot().theme.active_preset, "gruvbox-dark");

    let _ = hub
        .preview_theme_preset(Some("tokyo-night"))
        .expect("preview tokyo-night");
    fs::write(&theme_path, "preset = \"catppuccin-mocha\"\n").expect("external write");
    let external = hub
        .apply_compositor_theme_toml("preset = \"nord\"\n")
        .expect("external disk change wins");
    assert_eq!(external.active_preset, "catppuccin-mocha");
    assert_eq!(hub.preview_theme_slug(), None);
}

#[test]
fn slice_revisions_ignore_regressed_counters() {
    let mut current = crate::SliceRevisions::initial();
    current.bump(crate::ServiceSlice::Theme);
    let mut stale = crate::SliceRevisions::initial();
    stale.bump(crate::ServiceSlice::Config);

    assert_eq!(
        stale.changed_slices(&current),
        vec![crate::ServiceSlice::Config]
    );
    assert!(!stale.any_changed(&current, &[crate::ServiceSlice::Theme]));
    assert!(stale.any_changed(&current, &[crate::ServiceSlice::Config]));
}
