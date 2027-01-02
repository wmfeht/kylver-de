// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use kylver_tokens::{
    BUNDLED_PRESET_NAMES, MAX_ROUNDNESS, MIN_ROUNDNESS, MotionOverride, Rgba, SemanticTokens,
    SurfaceEffectsOverride, SurfaceOverride, ThemeOverride, ThemeStore, TokenError, WallpaperFit,
    normalize_theme_slug, preset_by_name,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

mod math;
mod persistence;
mod wallpaper;

fn visual_override(
    accent_hex: Option<String>,
    glow_enabled: Option<bool>,
    workspace_slide_gap: Option<i32>,
) -> ThemeOverride {
    let accent = accent_hex.as_deref().and_then(|h| Rgba::from_hex(h).ok());
    ThemeOverride {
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
    }
}

impl TokensAction {
    fn apply(self, app: &mut TokensApp) -> Result<(), Failure> {
        use TokensAction::*;
        match self {
            PersistPreset(slug) => app.persist_preset(&slug),
            PersistRoundness(pct) => app.persist_roundness(pct),
            PersistBaseSize(px) => app.persist_size(px),
            PersistBaseSizeNan => app.persist_nan(),
            PersistDecoration(deco) => app.persist_decoration(&deco),
            PersistOverride {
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
                app.persist_override(ThemeOverride {
                    roundness: roundness_pct.map(|p| p as f32 / 100.0),
                    base_radius: base_radius.map(|r| r as f32),
                    wallpaper,
                    wallpaper_fit: wallpaper_fit.map(WallpaperFit::from),
                    ..visual_override(accent_hex, glow_enabled, workspace_slide_gap)
                });
            }
            ResetOverrides => app.reset_overrides(),
            ApplyMemoryOverride {
                preset,
                roundness_pct,
            } => app.apply_memory_override(preset, roundness_pct),
            SetThemeInMemory(slug) => app.set_theme(&slug),
            ReplaceTokens {
                name,
                roundness_pct,
                base_radius,
            } => app.replace_tokens(name, roundness_pct, base_radius),
            WriteCustomTheme {
                slug,
                parent,
                accent,
                corrupt,
            } => app.write_custom_theme(&slug, custom_theme(&slug, parent, &accent, corrupt))?,
            WriteCorruptUserToml => app.write_corrupt()?,
            WriteSystemPreset(preset) => app.write_system_preset(&preset)?,
            PersistWallpaper { theme, img, fit } => app.persist_wallpaper(theme, img, fit),
            CheckWallpaperDiscovery {
                active_theme,
                include_all,
            } => app.err = app.check_discovery(active_theme, include_all).err(),
            CheckColorMath {
                c1,
                c2,
                alpha_pct,
                hex_input,
            } => app.err = math::check_colors(c1, c2, alpha_pct, &hex_input).err(),
            CheckRoundnessMath {
                roundness_pct,
                outer_base,
                padding,
            } => app.err = math::check_roundness(roundness_pct, outer_base, padding).err(),
            Reload => app.reload(),
        }
        Ok(())
    }
}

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

fn custom_theme(slug: &str, parent: Option<String>, accent: &str, corrupt: bool) -> String {
    if corrupt {
        "[[[ not valid toml\nbase = ???".to_owned()
    } else {
        let mut s = format!("name = \"{slug}\"\n");
        if let Some(p) = parent {
            s.push_str(&format!("preset = \"{p}\"\n"));
        }
        s.push_str(&format!("[surface]\naccent = \"{accent}\"\n"));
        s
    }
}

impl TokensApp {
    fn apply_memory_override(&mut self, preset: Option<String>, roundness_pct: Option<i32>) {
        let prev_rev = self.store.revision();
        let ov = ThemeOverride {
            preset,
            roundness: roundness_pct.map(|p| p as f32 / 100.0),
            ..ThemeOverride::default()
        };
        let snap = self.store.apply_override(&ov);
        if snap.revision != prev_rev + 1 {
            self.err = Some((
                "apply-override-rev-bump".to_owned(),
                format!("expected rev {}, got {}", prev_rev + 1, snap.revision),
            ));
        }
    }

    fn set_theme(&mut self, slug: &str) {
        let prev_rev = self.store.revision();
        match self.store.set_theme(slug) {
            Ok(snap) => {
                if snap.revision != prev_rev + 1 {
                    self.err = Some((
                        "set-theme-rev-bump".to_owned(),
                        format!("expected rev {}, got {}", prev_rev + 1, snap.revision),
                    ));
                }
                if self.store.resolve_theme(slug).is_none() {
                    self.err = Some((
                        "set-theme-unresolvable-succeeded".to_owned(),
                        format!("set_theme({slug:?}) succeeded for unresolvable theme"),
                    ));
                }
            }
            Err(TokenError::UnknownPreset(_)) => {
                if self.store.resolve_theme(slug).is_some() {
                    self.err = Some((
                        "set-theme-resolvable-failed".to_owned(),
                        format!("set_theme({slug:?}) failed for resolvable theme"),
                    ));
                }
            }
            Err(other) => {
                self.err = Some((
                    "set-theme-unexpected-err".to_owned(),
                    format!("set_theme({slug:?}) unexpected error: {other}"),
                ));
            }
        }
    }

    fn replace_tokens(&mut self, name: String, roundness_pct: i32, base_radius: i32) {
        let prev_rev = self.store.revision();
        let mut t = SemanticTokens::dark_default();
        t.name = name;
        t.roundness = roundness_pct as f32 / 100.0;
        t.base_radius = base_radius as f32;
        let snap = self.store.replace(t);
        if snap.revision != prev_rev + 1 {
            self.err = Some((
                "replace-rev-bump".to_owned(),
                format!("expected rev {}, got {}", prev_rev + 1, snap.revision),
            ));
        }
    }

    fn write_custom_theme(&self, slug: &str, content: String) -> Result<(), Failure> {
        let file = self.user_themes_dir.join(format!("{slug}.toml"));
        fs::write(&file, content)
            .map_err(|e| Failure::assert("write-custom-theme", format!("{e}")))?;
        // Verify resolving (even cyclic or corrupt) never hangs or panics
        let _ = self.store.resolve_theme(slug);
        let _ = self.store.available_theme_catalog();
        Ok(())
    }

    fn write_corrupt(&mut self) -> Result<(), Failure> {
        fs::write(
            &self.user_path,
            "this = [broken\n[surface]\nbase = \"nope\"",
        )
        .map_err(|e| Failure::assert("write-corrupt", format!("{e}")))?;
        self.user_toml_corrupt = true;
        let snap = self.store.reload();
        if !snap.tokens.roundness.is_finite() {
            self.err = Some((
                "corrupt-reload-finite".to_owned(),
                "reload on corrupt user.toml produced non-finite roundness".to_owned(),
            ));
        }
        Ok(())
    }

    fn write_system_preset(&self, preset: &str) -> Result<(), Failure> {
        fs::write(&self.system_path, format!("preset = \"{preset}\"\n"))
            .map_err(|e| Failure::assert("write-sys", format!("{e}")))?;
        let _ = self.store.reload();
        Ok(())
    }

    fn reload(&mut self) {
        let prev_rev = self.store.revision();
        let snap = self.store.reload();
        if snap.revision != prev_rev + 1 {
            self.err = Some((
                "reload-rev-bump".to_owned(),
                format!("expected rev {}, got {}", prev_rev + 1, snap.revision),
            ));
        }
    }
}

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
        action.apply(app)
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

fn theme_choices(out: &mut Vec<Choice<TokensAction>>) {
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
}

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

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<TokensAction>> {
        let mut out = Vec::new();
        persistence::choices(&mut out);
        theme_choices(&mut out);
        wallpaper::choices(&mut out);
        math::choices(&mut out);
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

        app.check_catalog()?;
        app.check_temp_files()
    }
}

impl TokensApp {
    fn check_catalog(&self) -> Result<(), Failure> {
        // 4. All bundled presets must always appear in available_themes with no duplicates.
        let avail = self.store.available_themes();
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

        Ok(())
    }

    fn check_temp_files(&self) -> Result<(), Failure> {
        // 5. No stale temp files left behind in user dir.
        if let Some(parent) = self.user_path.parent()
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
