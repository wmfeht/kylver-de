use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use kylver_tokens::{
    BUNDLED_PRESET_NAMES, DEFAULT_DECORATION_ID, LIGHT_LUMINANCE_THRESHOLD, MAX_ROUNDNESS,
    MAX_WORKSPACE_SLIDE_GAP, MIN_ROUNDNESS, MotionOverride, Rgba, SemanticTokens,
    SurfaceEffectsOverride, SurfaceOverride, ThemeOverride, ThemeStore, TokenError, WallpaperFit,
    WallpaperState, clamp_roundness, discover_wallpapers_in_dirs, format_wallpaper_label,
    is_supported_wallpaper_path, normalize_theme_slug, preset_by_name,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum TokensAction {
    PersistPreset(String),
    PersistRoundness(i32),
    PersistBaseSize(i32),
    PersistBaseSizeNan,
    PersistDecoration(String),
    PersistOverride {
        roundness_pct: Option<i32>,
        base_radius: Option<i32>,
        wallpaper: Option<String>,
        wallpaper_fit: Option<FitChoice>,
        glow_enabled: Option<bool>,
        workspace_slide_gap: Option<i32>,
        accent_hex: Option<String>,
    },
    ResetOverrides,
    ApplyMemoryOverride {
        preset: Option<String>,
        roundness_pct: Option<i32>,
    },
    SetThemeInMemory(String),
    ReplaceTokens {
        name: String,
        roundness_pct: i32,
        base_radius: i32,
    },
    WriteCustomTheme {
        slug: String,
        parent: Option<String>,
        accent: String,
        corrupt: bool,
    },
    WriteCorruptUserToml,
    WriteSystemPreset(String),
    PersistWallpaper {
        theme: String,
        img: Option<String>,
        fit: Option<FitChoice>,
    },
    CheckWallpaperDiscovery {
        active_theme: Option<String>,
        include_all: bool,
    },
    CheckColorMath {
        c1: [u8; 4],
        c2: [u8; 4],
        alpha_pct: i32,
        hex_input: String,
    },
    CheckRoundnessMath {
        roundness_pct: i32,
        outer_base: i32,
        padding: i32,
    },
    Reload,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FitChoice {
    Cover,
    Contain,
    Stretch,
    Center,
}

impl From<FitChoice> for WallpaperFit {
    fn from(v: FitChoice) -> Self {
        match v {
            FitChoice::Cover => WallpaperFit::Cover,
            FitChoice::Contain => WallpaperFit::Contain,
            FitChoice::Stretch => WallpaperFit::Stretch,
            FitChoice::Center => WallpaperFit::Center,
        }
    }
}

pub struct TokensApp {
    pub _tmp: TempDir,
    pub system_path: PathBuf,
    pub user_path: PathBuf,
    pub user_themes_dir: PathBuf,
    pub wallpaper_root: PathBuf,
    pub wallpaper_state_path: PathBuf,
    pub store: ThemeStore,
    pub last_revision: u64,
    pub user_toml_corrupt: bool,
    pub seeded_wallpapers: Vec<(String, PathBuf)>,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TokensSnap {
    pub revision: u64,
    pub active_preset: String,
    pub roundness: f32,
    pub decoration: String,
    pub has_wallpaper: bool,
    pub user_toml_corrupt: bool,
}

pub struct TokensHost;

impl Host for TokensHost {
    type App = TokensApp;
    type Action = TokensAction;
    type Reply = ();
    type Snap = TokensSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<TokensApp, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
        let system_dir = tmp.path().join("sys");
        let user_dir = tmp.path().join("user");
        let user_themes_dir = user_dir.join("themes");
        let wallpaper_root = user_dir.join("wallpapers");
        fs::create_dir_all(&system_dir)
            .map_err(|e| Failure::assert("mkdir-sys", format!("mkdir sys failed: {e}")))?;
        fs::create_dir_all(&user_themes_dir)
            .map_err(|e| Failure::assert("mkdir-themes", format!("mkdir themes failed: {e}")))?;
        fs::create_dir_all(&wallpaper_root)
            .map_err(|e| Failure::assert("mkdir-wp", format!("mkdir wp failed: {e}")))?;

        // Seed wallpaper tree with global, theme-matched, mixed-case/underscore, hidden, and non-image files.
        let mut seeded_wallpapers = Vec::new();
        let files: &[(&str, &str, bool)] = &[
            ("", "01-alpine_lake.png", true),
            ("", "readme.txt", false),
            ("", ".hidden.png", false),
            ("nord", "02-fjord_mist.JPG", true),
            ("tokyo-night", "neon-city.webp", true),
            ("Everforest", "pine_forest.png", true),
            ("gruvbox_dark", "warm-dunes.bmp", true),
        ];
        for &(sub, fname, is_valid_visible) in files {
            let dir = if sub.is_empty() {
                wallpaper_root.clone()
            } else {
                let d = wallpaper_root.join(sub);
                fs::create_dir_all(&d)
                    .map_err(|e| Failure::assert("mkdir-wp-sub", format!("mkdir failed: {e}")))?;
                d
            };
            let p = dir.join(fname);
            fs::write(&p, b"img")
                .map_err(|e| Failure::assert("write-wp", format!("write failed: {e}")))?;
            if is_valid_visible {
                seeded_wallpapers.push((normalize_theme_slug(sub), p));
            }
        }

        let system_path = system_dir.join("theme.toml");
        let user_path = user_dir.join("theme.toml");
        let wallpaper_state_path = user_dir.join("wallpapers.toml");
        let store = ThemeStore::load_from_paths(Some(system_path.clone()), Some(user_path.clone()));
        let last_revision = store.revision();

        Ok(TokensApp {
            _tmp: tmp,
            system_path,
            user_path,
            user_themes_dir,
            wallpaper_root,
            wallpaper_state_path,
            store,
            last_revision,
            user_toml_corrupt: false,
            seeded_wallpapers,
            err: None,
        })
    }

    fn act(
        &self,
        app: &mut TokensApp,
        action: TokensAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.err = None;
        match action {
            TokensAction::PersistPreset(slug) => {
                let res = app.store.persist_user_preset(&slug);
                if app.user_toml_corrupt {
                    if !matches!(res, Err(TokenError::InvalidToml(_))) {
                        app.err = Some((
                            "corrupt-toml-persist-fails".to_owned(),
                            format!("expected InvalidToml on corrupt file, got {res:?}"),
                        ));
                    }
                    return Ok(());
                }
                if let Err(e) = res {
                    app.err = Some((
                        "persist-user-preset".to_owned(),
                        format!("persist_user_preset({slug:?}) failed: {e}"),
                    ));
                    return Ok(());
                }
                let snap = app.store.reload();
                if let Some((canonical, _)) = app.store.resolve_theme(&slug)
                    && snap.active_preset != canonical
                {
                    app.err = Some((
                        "preset-roundtrip".to_owned(),
                        format!(
                            "persist_user_preset({slug:?}) resolved to {canonical:?} but reload had active_preset={:?}",
                            snap.active_preset
                        ),
                    ));
                }
            }

            TokensAction::PersistRoundness(pct) => {
                let r = pct as f32 / 100.0;
                let res = app.store.persist_user_roundness(r);
                if app.user_toml_corrupt {
                    if !matches!(res, Err(TokenError::InvalidToml(_))) {
                        app.err = Some((
                            "corrupt-toml-persist-fails".to_owned(),
                            format!("expected InvalidToml on corrupt file, got {res:?}"),
                        ));
                    }
                    return Ok(());
                }
                if let Err(e) = res {
                    app.err = Some((
                        "persist-user-roundness".to_owned(),
                        format!("persist_user_roundness({r}) failed: {e}"),
                    ));
                    return Ok(());
                }
                let expected = clamp_roundness(r);
                let snap = app.store.reload();
                if (snap.tokens.roundness - expected).abs() > 1e-4 {
                    app.err = Some((
                        "persist-roundness-roundtrip".to_owned(),
                        format!(
                            "persist_user_roundness({r}) expected reloaded roundness={expected}, got {}",
                            snap.tokens.roundness
                        ),
                    ));
                }
            }

            TokensAction::PersistBaseSize(px) => {
                let res = app.store.persist_user_base_size(px as f32);
                if app.user_toml_corrupt {
                    return Ok(());
                }
                if let Err(e) = res {
                    app.err = Some((
                        "persist-base-size".to_owned(),
                        format!("persist_user_base_size({px}) failed: {e}"),
                    ));
                    return Ok(());
                }
                let expected = (px as f32).clamp(8.0, 28.0);
                let snap = app.store.reload();
                if (snap.tokens.typography.base_size - expected).abs() > 1e-4 {
                    app.err = Some((
                        "persist-base-size-roundtrip".to_owned(),
                        format!(
                            "persist_user_base_size({px}) expected {expected}, got {}",
                            snap.tokens.typography.base_size
                        ),
                    ));
                }
            }

            TokensAction::PersistBaseSizeNan => {
                if app.user_toml_corrupt {
                    return Ok(());
                }
                if app.store.persist_user_base_size(f32::NAN).is_ok() {
                    app.err = Some((
                        "persist-base-size-nan-rejected".to_owned(),
                        "persist_user_base_size(NaN) unexpectedly succeeded".to_owned(),
                    ));
                    return Ok(());
                }
                if let Ok(raw) = fs::read_to_string(&app.user_path)
                    && raw.contains("nan")
                {
                    app.err = Some((
                        "persist-base-size-no-nan-on-disk".to_owned(),
                        format!("theme.toml contains nan after rejected persist: {raw:?}"),
                    ));
                    return Ok(());
                }
                let _ = app.store.reload();
            }

            TokensAction::PersistDecoration(deco) => {
                let res = app.store.persist_user_decoration(&deco);
                if app.user_toml_corrupt {
                    return Ok(());
                }
                if let Err(e) = res {
                    app.err = Some((
                        "persist-decoration".to_owned(),
                        format!("persist_user_decoration({deco:?}) failed: {e}"),
                    ));
                    return Ok(());
                }
                let snap = app.store.reload();
                let trimmed = deco.trim();
                if !trimmed.is_empty() && snap.tokens.decoration != trimmed {
                    app.err = Some((
                        "persist-decoration-roundtrip".to_owned(),
                        format!(
                            "persist_user_decoration({deco:?}) reloaded as {:?}",
                            snap.tokens.decoration
                        ),
                    ));
                }
            }

            TokensAction::PersistOverride {
                roundness_pct,
                base_radius,
                wallpaper,
                wallpaper_fit,
                glow_enabled,
                workspace_slide_gap,
                accent_hex,
            } => {
                if app.user_toml_corrupt {
                    return Ok(());
                }
                let accent = accent_hex.as_deref().and_then(|h| Rgba::from_hex(h).ok());
                let patch = ThemeOverride {
                    roundness: roundness_pct.map(|p| p as f32 / 100.0),
                    base_radius: base_radius.map(|r| r as f32),
                    wallpaper: wallpaper.clone(),
                    wallpaper_fit: wallpaper_fit.map(WallpaperFit::from),
                    surface: accent.map(|a| SurfaceOverride {
                        accent: Some(a),
                        ..SurfaceOverride::default()
                    }),
                    effects: glow_enabled.map(|g| SurfaceEffectsOverride {
                        glow_enabled: Some(g),
                        ..SurfaceEffectsOverride::default()
                    }),
                    motion: workspace_slide_gap.map(|gap| MotionOverride {
                        workspace_slide_gap: Some(gap as f32),
                        ..MotionOverride::default()
                    }),
                    ..ThemeOverride::default()
                };
                if let Err(e) = app.store.persist_user_override(&patch) {
                    app.err = Some((
                        "persist-override".to_owned(),
                        format!("persist_user_override failed: {e}"),
                    ));
                    return Ok(());
                }
                let snap = app.store.reload();
                if let Some(p) = roundness_pct {
                    let expected = clamp_roundness(p as f32 / 100.0);
                    if (snap.tokens.roundness - expected).abs() > 1e-4 {
                        app.err = Some((
                            "override-roundness-roundtrip".to_owned(),
                            format!(
                                "persist_user_override roundness={expected} reloaded as {}",
                                snap.tokens.roundness
                            ),
                        ));
                    }
                }
                if let Some(gap) = workspace_slide_gap {
                    let expected = (gap as f32).clamp(0.0, MAX_WORKSPACE_SLIDE_GAP);
                    if (snap.tokens.motion.workspace_slide_gap - expected).abs() > 1e-4 {
                        app.err = Some((
                            "override-gap-roundtrip".to_owned(),
                            format!(
                                "workspace_slide_gap={expected} reloaded as {}",
                                snap.tokens.motion.workspace_slide_gap
                            ),
                        ));
                    }
                }
                if let Some(g) = glow_enabled
                    && snap.tokens.effects.glow_enabled != Some(g)
                {
                    app.err = Some((
                        "override-glow-enabled-roundtrip".to_owned(),
                        format!(
                            "glow_enabled={g} reloaded as {:?}",
                            snap.tokens.effects.glow_enabled
                        ),
                    ));
                }
                if let Some(a) = accent
                    && snap.tokens.surface.accent.to_hex_rgba() != a.to_hex_rgba()
                {
                    app.err = Some((
                        "override-accent-roundtrip".to_owned(),
                        format!(
                            "accent {} reloaded as {}",
                            a.to_hex_rgba(),
                            snap.tokens.surface.accent.to_hex_rgba()
                        ),
                    ));
                }
            }

            TokensAction::ResetOverrides => {
                if app.user_toml_corrupt {
                    return Ok(());
                }
                let prev_preset = app.store.snapshot().active_preset.clone();
                if let Err(e) = app.store.reset_user_overrides() {
                    app.err = Some((
                        "reset-overrides".to_owned(),
                        format!("reset_user_overrides failed: {e}"),
                    ));
                    return Ok(());
                }
                let snap = app.store.reload();
                if let Some((canonical, _)) = app.store.resolve_theme(&prev_preset) {
                    // Check that after reset, roundness is back to the theme's default (1.0 if system didn't override)
                    if !app.system_path.exists()
                        && snap.active_preset != canonical
                        && !fs::read_to_string(&app.user_path)
                            .unwrap_or_default()
                            .contains(&snap.active_preset)
                    {
                        app.err = Some((
                            "reset-preserves-preset".to_owned(),
                            format!(
                                "reset_user_overrides lost preset {canonical}, got {}",
                                snap.active_preset
                            ),
                        ));
                    }
                }
            }

            TokensAction::ApplyMemoryOverride {
                preset,
                roundness_pct,
            } => {
                let prev_rev = app.store.revision();
                let ov = ThemeOverride {
                    preset,
                    roundness: roundness_pct.map(|p| p as f32 / 100.0),
                    ..ThemeOverride::default()
                };
                let snap = app.store.apply_override(&ov);
                if snap.revision != prev_rev + 1 {
                    app.err = Some((
                        "apply-override-rev-bump".to_owned(),
                        format!("expected rev {}, got {}", prev_rev + 1, snap.revision),
                    ));
                }
            }

            TokensAction::SetThemeInMemory(slug) => {
                let prev_rev = app.store.revision();
                match app.store.set_theme(&slug) {
                    Ok(snap) => {
                        if snap.revision != prev_rev + 1 {
                            app.err = Some((
                                "set-theme-rev-bump".to_owned(),
                                format!("expected rev {}, got {}", prev_rev + 1, snap.revision),
                            ));
                        }
                        if app.store.resolve_theme(&slug).is_none() {
                            app.err = Some((
                                "set-theme-unresolvable-succeeded".to_owned(),
                                format!("set_theme({slug:?}) succeeded for unresolvable theme"),
                            ));
                        }
                    }
                    Err(TokenError::UnknownPreset(_)) => {
                        if app.store.resolve_theme(&slug).is_some() {
                            app.err = Some((
                                "set-theme-resolvable-failed".to_owned(),
                                format!("set_theme({slug:?}) failed for resolvable theme"),
                            ));
                        }
                    }
                    Err(other) => {
                        app.err = Some((
                            "set-theme-unexpected-err".to_owned(),
                            format!("set_theme({slug:?}) unexpected error: {other}"),
                        ));
                    }
                }
            }

            TokensAction::ReplaceTokens {
                name,
                roundness_pct,
                base_radius,
            } => {
                let prev_rev = app.store.revision();
                let mut t = SemanticTokens::dark_default();
                t.name = name;
                t.roundness = roundness_pct as f32 / 100.0;
                t.base_radius = base_radius as f32;
                let snap = app.store.replace(t);
                if snap.revision != prev_rev + 1 {
                    app.err = Some((
                        "replace-rev-bump".to_owned(),
                        format!("expected rev {}, got {}", prev_rev + 1, snap.revision),
                    ));
                }
            }

            TokensAction::WriteCustomTheme {
                slug,
                parent,
                accent,
                corrupt,
            } => {
                let file = app.user_themes_dir.join(format!("{slug}.toml"));
                let content = if corrupt {
                    "[[[ not valid toml\nbase = ???".to_owned()
                } else {
                    let mut s = format!("name = \"{slug}\"\n");
                    if let Some(p) = parent {
                        s.push_str(&format!("preset = \"{p}\"\n"));
                    }
                    s.push_str(&format!("[surface]\naccent = \"{accent}\"\n"));
                    s
                };
                fs::write(&file, content)
                    .map_err(|e| Failure::assert("write-custom-theme", format!("{e}")))?;
                // Verify resolving (even cyclic or corrupt) never hangs or panics
                let _ = app.store.resolve_theme(&slug);
                let _ = app.store.available_theme_catalog();
            }

            TokensAction::WriteCorruptUserToml => {
                fs::write(&app.user_path, "this = [broken\n[surface]\nbase = \"nope\"")
                    .map_err(|e| Failure::assert("write-corrupt", format!("{e}")))?;
                app.user_toml_corrupt = true;
                let snap = app.store.reload();
                if !snap.tokens.roundness.is_finite() {
                    app.err = Some((
                        "corrupt-reload-finite".to_owned(),
                        "reload on corrupt user.toml produced non-finite roundness".to_owned(),
                    ));
                }
            }

            TokensAction::WriteSystemPreset(preset) => {
                fs::write(&app.system_path, format!("preset = \"{preset}\"\n"))
                    .map_err(|e| Failure::assert("write-sys", format!("{e}")))?;
                let _ = app.store.reload();
            }

            TokensAction::PersistWallpaper { theme, img, fit } => {
                let fit_val = fit.map(WallpaperFit::from);
                if let Err(e) = app
                    .store
                    .persist_user_wallpaper(&theme, img.as_deref(), fit_val)
                {
                    app.err = Some((
                        "persist-wallpaper".to_owned(),
                        format!("persist_user_wallpaper failed: {e}"),
                    ));
                    return Ok(());
                }
                let state = WallpaperState::load_from_file(&app.wallpaper_state_path);
                let slug = normalize_theme_slug(&theme);
                if !slug.is_empty() {
                    match img.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        Some(expected_path) => {
                            let Some(entry) = state.get(&slug) else {
                                app.err = Some((
                                    "wallpaper-state-persisted".to_owned(),
                                    format!("wallpaper for {slug} missing after persist"),
                                ));
                                return Ok(());
                            };
                            if entry.path != expected_path {
                                app.err = Some((
                                    "wallpaper-state-path-match".to_owned(),
                                    format!(
                                        "expected wallpaper path {expected_path:?}, got {:?}",
                                        entry.path
                                    ),
                                ));
                            }
                            if let Some(expected_fit) = fit_val
                                && entry.fit != expected_fit
                            {
                                app.err = Some((
                                    "wallpaper-state-fit-match".to_owned(),
                                    format!(
                                        "expected wallpaper fit {expected_fit:?}, got {:?}",
                                        entry.fit
                                    ),
                                ));
                            }
                        }
                        None => {
                            if state.get(&slug).is_some() {
                                app.err = Some((
                                    "wallpaper-state-cleared".to_owned(),
                                    format!("wallpaper for {slug} was not cleared"),
                                ));
                            }
                        }
                    }
                }
            }

            TokensAction::CheckWallpaperDiscovery {
                active_theme,
                include_all,
            } => {
                let entries = discover_wallpapers_in_dirs(
                    std::slice::from_ref(&app.wallpaper_root),
                    active_theme.as_deref(),
                    include_all,
                );
                let rel = |p: &Path| {
                    p.strip_prefix(&app.wallpaper_root)
                        .unwrap_or(p)
                        .display()
                        .to_string()
                };
                let mut seen_paths = BTreeSet::new();
                for entry in &entries {
                    if !seen_paths.insert(entry.path.clone()) {
                        app.err = Some((
                            "wallpaper-no-duplicates".to_owned(),
                            format!("duplicate wallpaper entry: {:?}", rel(&entry.path)),
                        ));
                        return Ok(());
                    }
                    if !is_supported_wallpaper_path(&entry.path) {
                        app.err = Some((
                            "wallpaper-supported-ext".to_owned(),
                            format!(
                                "unsupported wallpaper extension discovered: {:?}",
                                rel(&entry.path)
                            ),
                        ));
                        return Ok(());
                    }
                    if entry.filename.starts_with('.') {
                        app.err = Some((
                            "wallpaper-no-hidden".to_owned(),
                            format!("hidden file discovered: {}", entry.filename),
                        ));
                        return Ok(());
                    }
                    if entry.label.is_empty() {
                        app.err = Some((
                            "wallpaper-non-empty-label".to_owned(),
                            format!("empty label for {:?}", rel(&entry.path)),
                        ));
                        return Ok(());
                    }
                    let _ = format_wallpaper_label(&entry.path);
                }
                // Check: when include_all == true, EVERY seeded valid visible wallpaper must be discovered!
                if include_all {
                    let got_rels: Vec<String> = entries.iter().map(|e| rel(&e.path)).collect();
                    for (slug, path) in &app.seeded_wallpapers {
                        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
                        if !seen_paths.contains(&canonical) {
                            app.err = Some((
                                "wallpaper-include-all-complete".to_owned(),
                                format!(
                                    "discover_wallpapers_in_dirs(active={active_theme:?}, include_all=true) missed seeded wallpaper {:?} (theme_slug={slug:?}); got {got_rels:?}",
                                    rel(path)
                                ),
                            ));
                            return Ok(());
                        }
                    }
                }
                // Check: when active_theme matches a seeded theme subdir (even with mixed case/underscore),
                // its wallpapers should be discovered first!
                if let Some(ref active) = active_theme {
                    let active_slug = normalize_theme_slug(active);
                    for (slug, path) in &app.seeded_wallpapers {
                        if slug == &active_slug {
                            let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
                            if !seen_paths.contains(&canonical) {
                                app.err = Some((
                                    "wallpaper-active-theme-found".to_owned(),
                                    format!(
                                        "discover_wallpapers_in_dirs(active={active:?}, include_all={include_all}) missed active-theme wallpaper {:?} (normalized slug {slug:?})",
                                        rel(path)
                                    ),
                                ));
                                return Ok(());
                            }
                        }
                    }
                }
            }

            TokensAction::CheckColorMath {
                c1,
                c2,
                alpha_pct,
                hex_input,
            } => {
                let a = Rgba::from_rgba8(c1[0], c1[1], c1[2], c1[3]);
                let b = Rgba::from_rgba8(c2[0], c2[1], c2[2], c2[3]);

                // Hex Display -> from_hex round-trip
                let disp = a.to_string();
                match Rgba::from_hex(&disp) {
                    Ok(reparsed) => {
                        if reparsed.to_hex_rgba() != a.to_hex_rgba() {
                            app.err = Some((
                                "color-display-roundtrip".to_owned(),
                                format!("{a:?} -> {disp:?} -> {reparsed:?}"),
                            ));
                            return Ok(());
                        }
                    }
                    Err(e) => {
                        app.err = Some((
                            "color-display-reparses".to_owned(),
                            format!("Rgba::to_string() {disp:?} failed to reparse: {e}"),
                        ));
                        return Ok(());
                    }
                }

                // Luminance & contrast invariants
                let l1 = a.luminance();
                let l2 = b.luminance();
                if !(0.0..=1.0).contains(&l1) || !(0.0..=1.0).contains(&l2) {
                    app.err = Some((
                        "color-luminance-bounds".to_owned(),
                        format!("luminance out of [0,1]: l1={l1}, l2={l2}"),
                    ));
                    return Ok(());
                }
                if a.is_light() != (l1 > LIGHT_LUMINANCE_THRESHOLD) {
                    app.err = Some((
                        "color-is-light-threshold".to_owned(),
                        format!("is_light disagrees with threshold for l={l1}"),
                    ));
                    return Ok(());
                }
                let cr_ab = a.contrast_ratio(b);
                let cr_ba = b.contrast_ratio(a);
                if !(1.0..=21.001).contains(&cr_ab) || (cr_ab - cr_ba).abs() > 1e-4 {
                    app.err = Some((
                        "color-contrast-symmetric-bounded".to_owned(),
                        format!("contrast_ratio invalid: ab={cr_ab}, ba={cr_ba}"),
                    ));
                    return Ok(());
                }
                if (a.contrast_ratio(a) - 1.0).abs() > 1e-5 {
                    app.err = Some((
                        "color-self-contrast-one".to_owned(),
                        format!("self contrast_ratio != 1.0: {}", a.contrast_ratio(a)),
                    ));
                    return Ok(());
                }

                // Blend invariants
                let t = alpha_pct as f32 / 100.0;
                let blended = a.blend(b, t);
                if !blended.r.is_finite()
                    || !blended.g.is_finite()
                    || !blended.b.is_finite()
                    || !blended.a.is_finite()
                {
                    app.err = Some((
                        "color-blend-finite".to_owned(),
                        format!("blend produced non-finite: {blended:?}"),
                    ));
                    return Ok(());
                }
                let rgba_close = |x: Rgba, y: Rgba| {
                    (x.r - y.r).abs() <= 1e-5
                        && (x.g - y.g).abs() <= 1e-5
                        && (x.b - y.b).abs() <= 1e-5
                        && (x.a - y.a).abs() <= 1e-5
                };
                if !rgba_close(a.blend(b, f32::NAN), a)
                    || !rgba_close(a.blend(b, f32::INFINITY), a)
                    || !rgba_close(a.blend(b, 0.0), a)
                    || !rgba_close(a.blend(b, 1.0), b)
                {
                    app.err = Some((
                        "color-blend-endpoints".to_owned(),
                        format!("blend endpoints violated for a={a:?}, b={b:?}"),
                    ));
                    return Ok(());
                }

                // Arbitrary hex parsing: if Ok, channels must be in [0,1] and roundtrip through to_hex_rgba
                if let Ok(parsed) = Rgba::from_hex(&hex_input) {
                    let s = parsed.to_hex_rgba();
                    if Rgba::from_hex(&s) != Ok(parsed) {
                        app.err = Some((
                            "color-hex-roundtrip".to_owned(),
                            format!("parsed {hex_input:?} -> {parsed:?} -> {s:?} failed roundtrip"),
                        ));
                    }
                }
            }

            TokensAction::CheckRoundnessMath {
                roundness_pct,
                outer_base,
                padding,
            } => {
                let mut t = SemanticTokens::dark_default();
                t.roundness = roundness_pct as f32 / 100.0;
                let outer = outer_base as f32;
                let pad = padding as f32;

                let scaled = t.scaled_radius(outer);
                let inner = t.concentric_inner_radius(outer, pad);
                if !scaled.is_finite() || scaled < 0.0 {
                    app.err = Some((
                        "scaled-radius-nonneg".to_owned(),
                        format!("scaled_radius({outer}) with r={} = {scaled}", t.roundness),
                    ));
                    return Ok(());
                }
                if !inner.is_finite() || inner < 0.0 || inner > scaled + 1e-5 {
                    app.err = Some((
                        "concentric-inner-bounds".to_owned(),
                        format!(
                            "concentric_inner_radius({outer}, {pad})={inner} > scaled={scaled}"
                        ),
                    ));
                    return Ok(());
                }
                // Non-finite inputs must never produce NaN/Inf
                for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                    if t.scaled_radius(bad) != 0.0 {
                        app.err = Some((
                            "scaled-radius-nonfinite".to_owned(),
                            format!("scaled_radius({bad}) != 0.0"),
                        ));
                        return Ok(());
                    }
                    let ci = t.concentric_inner_radius(outer, bad);
                    if !ci.is_finite() || ci < 0.0 {
                        app.err = Some((
                            "concentric-inner-nonfinite-pad".to_owned(),
                            format!("concentric_inner_radius({outer}, {bad}) = {ci}"),
                        ));
                        return Ok(());
                    }
                }
                // roundness_from_percent bounds
                let rfp =
                    SemanticTokens::roundness_from_percent(roundness_pct.clamp(0, 500) as u16);
                if !(MIN_ROUNDNESS..=MAX_ROUNDNESS).contains(&rfp) {
                    app.err = Some((
                        "roundness-from-percent-bounds".to_owned(),
                        format!("roundness_from_percent out of bounds: {rfp}"),
                    ));
                }
            }

            TokensAction::Reload => {
                let prev_rev = app.store.revision();
                let snap = app.store.reload();
                if snap.revision != prev_rev + 1 {
                    app.err = Some((
                        "reload-rev-bump".to_owned(),
                        format!("expected rev {}, got {}", prev_rev + 1, snap.revision),
                    ));
                }
            }
        }
        Ok(())
    }

    fn observe(&self, app: &TokensApp, _ctx: &HostCtx) -> Option<TokensSnap> {
        let snap = app.store.snapshot();
        Some(TokensSnap {
            revision: snap.revision,
            active_preset: snap.active_preset.clone(),
            roundness: snap.tokens.roundness,
            decoration: snap.tokens.decoration.clone(),
            has_wallpaper: snap.tokens.wallpaper.is_some(),
            user_toml_corrupt: app.user_toml_corrupt,
        })
    }
}

pub struct TokensLoaderTest;

impl Test for TokensLoaderTest {
    type State = ();
    type Action = TokensAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "tokens_loader".to_owned(),
            description: Some("kylver-tokens color/contrast/blend, concentric roundness, ThemeStore TOML overrides/persistence, and wallpaper discovery".to_owned()),
            max_steps: Some(20),
            bug: None,
            services: None,
            hosts: vec!["tok".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("tok", TokensHost)
    }

    fn state(&self) -> () {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<TokensAction>> {
        let mut out = Vec::new();
        for preset in [
            "kylver",
            "kylver-dark",
            "tokyo-night",
            "Nord",
            "gruvbox_dark",
            "kylver-light",
            "everforest",
            "cycle-a",
            "missing-theme",
        ] {
            out.push(Choice::exact(TokensAction::PersistPreset(
                preset.to_owned(),
            )));
            out.push(Choice::exact(TokensAction::SetThemeInMemory(
                preset.to_owned(),
            )));
        }
        for pct in [-50, 0, 1, 2, 3, 50, 100, 150, 200, 350] {
            out.push(Choice::exact(TokensAction::PersistRoundness(pct)));
        }
        for px in [-4, 6, 8, 12, 16, 28, 40] {
            out.push(Choice::exact(TokensAction::PersistBaseSize(px)));
        }
        out.push(Choice::exact(TokensAction::PersistBaseSizeNan));

        for deco in [DEFAULT_DECORATION_ID, "kylver.neon", "kylver.minimal", "  "] {
            out.push(Choice::exact(TokensAction::PersistDecoration(
                deco.to_owned(),
            )));
        }

        out.push(Choice::exact(TokensAction::PersistOverride {
            roundness_pct: Some(125),
            base_radius: Some(8),
            wallpaper: Some("/tmp/wp-a.png".to_owned()),
            wallpaper_fit: Some(FitChoice::Contain),
            glow_enabled: Some(false),
            workspace_slide_gap: Some(64),
            accent_hex: Some("#ff55aa".to_owned()),
        }));
        out.push(Choice::exact(TokensAction::PersistOverride {
            roundness_pct: Some(1),
            base_radius: Some(-10),
            wallpaper: Some(String::new()),
            wallpaper_fit: Some(FitChoice::Center),
            glow_enabled: Some(true),
            workspace_slide_gap: Some(500),
            accent_hex: Some("#0fa".to_owned()),
        }));
        out.push(Choice::exact(TokensAction::ResetOverrides).weight(2));
        out.push(Choice::exact(TokensAction::ApplyMemoryOverride {
            preset: Some("tokyo-night".to_owned()),
            roundness_pct: Some(180),
        }));
        out.push(Choice::exact(TokensAction::ApplyMemoryOverride {
            preset: None,
            roundness_pct: Some(0),
        }));
        out.push(Choice::exact(TokensAction::ReplaceTokens {
            name: "custom-ephemeral".to_owned(),
            roundness_pct: 400,
            base_radius: -5,
        }));
        out.push(Choice::exact(TokensAction::WriteCustomTheme {
            slug: "everforest".to_owned(),
            parent: Some("gruvbox-dark".to_owned()),
            accent: "#7fbbb3".to_owned(),
            corrupt: false,
        }));
        out.push(Choice::exact(TokensAction::WriteCustomTheme {
            slug: "cycle-a".to_owned(),
            parent: Some("cycle-b".to_owned()),
            accent: "#112233".to_owned(),
            corrupt: false,
        }));
        out.push(Choice::exact(TokensAction::WriteCustomTheme {
            slug: "cycle-b".to_owned(),
            parent: Some("cycle-a".to_owned()),
            accent: "#332211".to_owned(),
            corrupt: false,
        }));
        out.push(Choice::exact(TokensAction::WriteCustomTheme {
            slug: "broken".to_owned(),
            parent: None,
            accent: "#000000".to_owned(),
            corrupt: true,
        }));
        out.push(Choice::exact(TokensAction::WriteCorruptUserToml));
        out.push(Choice::exact(TokensAction::WriteSystemPreset(
            "nord".to_owned(),
        )));

        for (theme, img, fit) in [
            ("nord", Some("/tmp/fjord.jpg"), Some(FitChoice::Contain)),
            ("everforest", Some("/tmp/pines.png"), None),
            ("nord", None, None),
            ("tokyo-night", Some("   "), Some(FitChoice::Stretch)),
        ] {
            out.push(Choice::exact(TokensAction::PersistWallpaper {
                theme: theme.to_owned(),
                img: img.map(str::to_owned),
                fit,
            }));
        }

        for active in [
            None,
            Some("nord"),
            Some("tokyo-night"),
            Some("everforest"),
            Some("gruvbox-dark"),
        ] {
            for include_all in [false, true] {
                out.push(Choice::exact(TokensAction::CheckWallpaperDiscovery {
                    active_theme: active.map(str::to_owned),
                    include_all,
                }));
            }
        }

        out.push(Choice::exact(TokensAction::CheckColorMath {
            c1: [0, 0, 0, 255],
            c2: [255, 255, 255, 255],
            alpha_pct: 50,
            hex_input: "#f0a".to_owned(),
        }));
        out.push(Choice::exact(TokensAction::CheckColorMath {
            c1: [20, 23, 30, 128],
            c2: [94, 156, 255, 240],
            alpha_pct: -20,
            hex_input: "#14171ef8".to_owned(),
        }));
        out.push(Choice::exact(TokensAction::CheckColorMath {
            c1: [120, 200, 50, 0],
            c2: [240, 104, 114, 255],
            alpha_pct: 250,
            hex_input: "not-a-hex".to_owned(),
        }));

        for (r, base, pad) in [(0, 8, 4), (100, 12, 3), (200, 6, 10), (350, -5, -2)] {
            out.push(Choice::exact(TokensAction::CheckRoundnessMath {
                roundness_pct: r,
                outer_base: base,
                padding: pad,
            }));
        }

        out.push(Choice::exact(TokensAction::Reload).weight(2));
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: TokensAction) -> Result<(), Failure> {
        w.send("tok", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<TokensApp>("tok");
        if let Some((ref name, ref msg)) = app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }

        let snap = app.store.snapshot();
        // 1. Revision must never decrease.
        if snap.revision < app.last_revision {
            return Err(Failure::assert(
                "revision-monotonic",
                format!(
                    "revision decreased: {} < {}",
                    snap.revision, app.last_revision
                ),
            ));
        }

        // 2. Active snapshot tokens must always be normalized (idempotent).
        let renormalized = snap.tokens.clone().normalized();
        if snap.tokens != renormalized {
            return Err(Failure::assert(
                "snapshot-tokens-normalized",
                format!(
                    "active snapshot tokens are not normalized:\n actual={:?}\n norm={:?}",
                    snap.tokens, renormalized
                ),
            ));
        }

        // 3. Roundness and numeric bounds.
        if !(MIN_ROUNDNESS..=MAX_ROUNDNESS).contains(&snap.tokens.roundness) {
            return Err(Failure::assert(
                "roundness-in-bounds",
                format!("roundness {} out of bounds", snap.tokens.roundness),
            ));
        }
        if snap.tokens.decoration.trim().is_empty() {
            return Err(Failure::assert(
                "decoration-non-empty",
                "active decoration ID must never be empty",
            ));
        }

        // 4. All bundled presets must always appear in available_themes with no duplicates.
        let avail = app.store.available_themes();
        let avail_set: BTreeSet<&str> = avail.iter().map(String::as_str).collect();
        if avail_set.len() != avail.len() {
            return Err(Failure::assert(
                "available-themes-unique",
                format!("duplicate theme names in {avail:?}"),
            ));
        }
        for &builtin in BUNDLED_PRESET_NAMES {
            if !avail_set.contains(builtin) {
                return Err(Failure::assert(
                    "bundled-presets-present",
                    format!("missing bundled preset {builtin} in {avail:?}"),
                ));
            }
            if preset_by_name(builtin).is_none() {
                return Err(Failure::assert(
                    "preset-by-name-resolves",
                    format!("preset_by_name({builtin:?}) returned None"),
                ));
            }
        }

        // 5. No stale temp files left behind in user dir.
        if let Some(parent) = app.user_path.parent()
            && let Ok(entries) = fs::read_dir(parent)
        {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let s = name.to_string_lossy();
                if s.contains(".tmp.") {
                    return Err(Failure::assert(
                        "no-stale-temp-files",
                        format!(
                            "stale atomic temp file left behind: {}",
                            Path::new(&*s).display()
                        ),
                    ));
                }
            }
        }

        Ok(())
    }
}
