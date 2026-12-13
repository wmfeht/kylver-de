use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use kylver_services::config::{
    BarBackgroundMode, BarLayoutConfig, BarPosition, BarZone, LauncherLayout, MAX_BAR_HEIGHT_SCALE,
    MAX_FLOATING_MARGIN, MAX_IDLE_TIMEOUT_SECS, MAX_LAUNCHER_BACKDROP_DIM,
    MAX_LAUNCHER_TOP_INSET_PX, MAX_RECENT_LIMIT, MAX_SCROLLBAR_HOVER_WIDTH, MIN_BAR_HEIGHT_SCALE,
    MIN_SCROLLBAR_HOVER_WIDTH, PinnedLayout, ShellConfig,
};
use kylver_services::theme::{ThemeService, WallpaperFit};
use kylver_services::tz::{
    DaylightKind, daylight_times, format_in_zone, lunar_phase, parse_zone, relative_offset_secs,
    solar_position, subsolar_point, zone_info_at, zone_offset_secs,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum JsonValKind {
    Str(String),
    Int(i64),
    U64Max,
    Float(f64),
    Bool(bool),
    Null,
    NestedWithNull,
    ArrayWithNull,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ConfigThemeTzAction {
    // ShellConfig / BarLayoutConfig / ExtensionsConfig
    BarAddWidget {
        zone: u8,
        widget: String,
    },
    BarRemoveWidget {
        zone: u8,
        widget: String,
    },
    BarMoveInZone {
        zone: u8,
        widget: String,
        delta: isize,
    },
    BarMoveToZone {
        widget: String,
        zone: u8,
    },
    BarClearLayout,
    BarInjectDirtyLayout,
    ExtSetDisabled {
        id: String,
        disabled: bool,
    },
    ExtSetSetting {
        id: String,
        key: String,
        val: JsonValKind,
    },
    ConfigSetEdgeValues {
        bar_scale: FloatInput,
        margin_x: FloatInput,
        margin_y: FloatInput,
        max_recent: usize,
        top_inset: FloatInput,
        backdrop_dim: u8,
        hover_width: u32,
        screensaver_secs: u64,
        lock_secs: u64,
        editor: Option<String>,
    },
    ConfigSaveReloadCheck,

    // ThemeService
    ThemeApplyPreset(String),
    ThemeApplyToml(String),
    ThemeSetTextSize(FloatInput),
    ThemeSetWallpaper {
        which: u8,
        fit: Option<u8>,
    },
    ThemeCycleWallpaper(isize),
    ThemeReload,

    // Timezone & Solar/Lunar
    TzZoneCheck {
        zone_a: String,
        zone_b: String,
        unix_secs: i64,
        fmt: String,
    },
    SolarLunarCheck {
        unix_secs: i64,
        lat_deg: FloatInput,
        lon_deg: FloatInput,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum FloatInput {
    Finite(f64),
    Nan,
    Inf,
    NegInf,
}

impl FloatInput {
    fn as_f64(self) -> f64 {
        match self {
            Self::Finite(v) => v,
            Self::Nan => f64::NAN,
            Self::Inf => f64::INFINITY,
            Self::NegInf => f64::NEG_INFINITY,
        }
    }

    fn as_f32(self) -> f32 {
        self.as_f64() as f32
    }
}

fn zone_from_u8(z: u8) -> BarZone {
    BarZone::ALL[(z as usize) % BarZone::ALL.len()]
}

fn fit_from_u8(f: u8) -> WallpaperFit {
    match f % 4 {
        0 => WallpaperFit::Cover,
        1 => WallpaperFit::Contain,
        2 => WallpaperFit::Stretch,
        _ => WallpaperFit::Center,
    }
}

pub struct ConfigThemeTzApp {
    pub _tmp: TempDir,
    pub config_path: PathBuf,
    pub config: ShellConfig,
    pub theme: ThemeService,
    pub last_theme_rev: u64,
    pub wp_a: PathBuf,
    pub wp_b: PathBuf,
    pub wp_bad: PathBuf,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ConfigThemeTzSnap {
    pub active_preset: String,
    pub theme_rev: u64,
    pub disabled_ext_count: usize,
    pub ext_settings_count: usize,
}

pub struct ConfigThemeTzHost;

/// Minimal valid 1x1 PNG bytes.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, // PNG sig
    0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, // IHDR
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, // 1x1
    0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xDE, // rgb, crc
    0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, // IDAT
    0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0,
    0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82, // IEND
];

impl Host for ConfigThemeTzHost {
    type App = ConfigThemeTzApp;
    type Action = ConfigThemeTzAction;
    type Reply = ();
    type Snap = ConfigThemeTzSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<ConfigThemeTzApp, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
        let config_path = tmp.path().join("kylver/shell.toml");
        let user_theme = tmp.path().join("kylver/theme.toml");
        let wp_state = tmp.path().join("state/wallpapers.toml");
        let themes_dir = tmp.path().join("kylver/themes");
        let wp_dir = tmp.path().join("wallpapers");
        fs::create_dir_all(&themes_dir)
            .map_err(|e| Failure::assert("mkdir-themes", format!("{e}")))?;
        fs::create_dir_all(&wp_dir).map_err(|e| Failure::assert("mkdir-wp", format!("{e}")))?;

        fs::write(
            themes_dir.join("everforest.toml"),
            "name = \"everforest\"\ndecoration = \"everforest\"\n[surface]\naccent = \"#7fbbb3\"\n",
        )
        .map_err(|e| Failure::assert("write-custom-theme", format!("{e}")))?;

        let wp_a = wp_dir.join("alpha.png");
        let wp_b = wp_dir.join("beta.png");
        let wp_bad = wp_dir.join("notes.txt");
        fs::write(&wp_a, TINY_PNG).map_err(|e| Failure::assert("write-wp-a", format!("{e}")))?;
        fs::write(&wp_b, TINY_PNG).map_err(|e| Failure::assert("write-wp-b", format!("{e}")))?;
        fs::write(&wp_bad, b"not an image")
            .map_err(|e| Failure::assert("write-wp-bad", format!("{e}")))?;

        let theme =
            ThemeService::from_paths_full(None, Some(user_theme), Some(wp_state), vec![wp_dir]);
        let initial_rev = theme.snapshot().revision;

        Ok(ConfigThemeTzApp {
            _tmp: tmp,
            config_path,
            config: ShellConfig::default(),
            theme,
            last_theme_rev: initial_rev,
            wp_a,
            wp_b,
            wp_bad,
            err: None,
        })
    }

    fn act(
        &self,
        app: &mut ConfigThemeTzApp,
        action: ConfigThemeTzAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.err = None;
        match action {
            ConfigThemeTzAction::BarAddWidget { zone, widget } => {
                let layout = app
                    .config
                    .bar
                    .layout
                    .get_or_insert_with(BarLayoutConfig::default);
                let z = zone_from_u8(zone);
                let existed = layout.contains(&widget).is_some();
                let added = layout.add_to_zone(z, widget.clone());
                let trimmed = widget.trim();
                if trimmed.is_empty() && added {
                    app.err = Some((
                        "bar-layout-rejects-blank".to_owned(),
                        "add_to_zone accepted blank widget".to_owned(),
                    ));
                } else if existed && added {
                    app.err = Some((
                        "bar-layout-no-dup-add".to_owned(),
                        format!("add_to_zone duplicated existing widget {widget:?}"),
                    ));
                } else if !trimmed.is_empty()
                    && !existed
                    && (!added || layout.contains(trimmed) != Some(z))
                {
                    app.err = Some((
                        "bar-layout-add-places".to_owned(),
                        format!("add_to_zone failed to place {widget:?} in {z:?}"),
                    ));
                }
            }
            ConfigThemeTzAction::BarRemoveWidget { zone, widget } => {
                if let Some(ref mut layout) = app.config.bar.layout {
                    let z = zone_from_u8(zone);
                    let was_in_zone = layout.contains(&widget) == Some(z);
                    let removed = layout.remove_from_zone(z, &widget);
                    if was_in_zone != removed {
                        app.err = Some((
                            "bar-layout-remove-agrees".to_owned(),
                            format!(
                                "remove_from_zone({z:?}, {widget:?}) returned {removed}, expected {was_in_zone}"
                            ),
                        ));
                    }
                }
            }
            ConfigThemeTzAction::BarMoveInZone {
                zone,
                widget,
                delta,
            } => {
                if let Some(ref mut layout) = app.config.bar.layout {
                    let z = zone_from_u8(zone);
                    let before: BTreeSet<String> = layout.zone(z).iter().cloned().collect();
                    let _ = layout.move_in_zone(z, &widget, delta);
                    let after: BTreeSet<String> = layout.zone(z).iter().cloned().collect();
                    if before != after {
                        app.err = Some((
                            "bar-layout-move-in-zone-preserves-set".to_owned(),
                            format!("move_in_zone changed set: {before:?} -> {after:?}"),
                        ));
                    }
                }
            }
            ConfigThemeTzAction::BarMoveToZone { widget, zone } => {
                if let Some(ref mut layout) = app.config.bar.layout {
                    let z = zone_from_u8(zone);
                    let prev = layout.contains(&widget);
                    let moved = layout.move_to_zone(&widget, z);
                    match prev {
                        Some(old_z) if old_z != z => {
                            if !moved || layout.contains(&widget) != Some(z) {
                                app.err = Some((
                                    "bar-layout-move-to-zone".to_owned(),
                                    format!(
                                        "move_to_zone({widget:?}, {z:?}) failed from {old_z:?}"
                                    ),
                                ));
                            }
                        }
                        _ => {
                            if moved {
                                app.err = Some((
                                    "bar-layout-move-noop".to_owned(),
                                    format!(
                                        "move_to_zone({widget:?}, {z:?}) returned true when prev={prev:?}"
                                    ),
                                ));
                            }
                        }
                    }
                }
            }
            ConfigThemeTzAction::BarClearLayout => {
                app.config.bar.layout = None;
            }
            ConfigThemeTzAction::BarInjectDirtyLayout => {
                app.config.bar.layout = Some(BarLayoutConfig {
                    left: vec![
                        " kylver.clock ".to_owned(),
                        "".to_owned(),
                        "kylver.clock".to_owned(),
                    ],
                    center_begin: vec!["kylver.clock".to_owned(), "kylver.perf".to_owned()],
                    center: vec!["   ".to_owned(), "kylver.perf".to_owned()],
                    center_end: Vec::new(),
                    right: vec!["kylver.power".to_owned()],
                });
                let norm = app.config.bar.layout.clone().unwrap().normalized();
                let norm2 = norm.clone().normalized();
                if norm != norm2 {
                    app.err = Some((
                        "bar-layout-normalize-idempotent".to_owned(),
                        format!(
                            "BarLayoutConfig::normalized not idempotent: {norm:?} != {norm2:?}"
                        ),
                    ));
                }
                app.config.bar.layout = Some(norm);
            }
            ConfigThemeTzAction::ExtSetDisabled { id, disabled } => {
                app.config.extensions.set_disabled(&id, disabled);
                let trimmed = id.trim();
                if !trimmed.is_empty() && app.config.extensions.is_disabled(trimmed) != disabled {
                    app.err = Some((
                        "ext-disabled-agrees".to_owned(),
                        format!("set_disabled({id:?}, {disabled}) did not stick"),
                    ));
                }
            }
            ConfigThemeTzAction::ExtSetSetting { id, key, val } => {
                let json_val = match val {
                    JsonValKind::Str(s) => serde_json::Value::String(s),
                    JsonValKind::Int(i) => serde_json::json!(i),
                    JsonValKind::U64Max => serde_json::json!(u64::MAX),
                    JsonValKind::Float(f) => serde_json::Number::from_f64(f)
                        .map_or(serde_json::Value::Null, serde_json::Value::Number),
                    JsonValKind::Bool(b) => serde_json::Value::Bool(b),
                    JsonValKind::Null => serde_json::Value::Null,
                    JsonValKind::NestedWithNull => {
                        serde_json::json!({ "keep": 42, "drop": null })
                    }
                    JsonValKind::ArrayWithNull => {
                        serde_json::json!([1, null, "ok"])
                    }
                };
                let ok = app
                    .config
                    .extensions
                    .set_extension_setting(&id, &key, json_val);
                if (id.trim().is_empty() || key.trim().is_empty()) && ok {
                    app.err = Some((
                        "ext-setting-rejects-blank".to_owned(),
                        format!("accepted blank ext_id={id:?} or key={key:?}"),
                    ));
                }
            }
            ConfigThemeTzAction::ConfigSetEdgeValues {
                bar_scale,
                margin_x,
                margin_y,
                max_recent,
                top_inset,
                backdrop_dim,
                hover_width,
                screensaver_secs,
                lock_secs,
                editor,
            } => {
                app.config.general.editor = editor;
                app.config.bar.bar_height_scale = bar_scale.as_f32();
                app.config.bar.floating_margin_x = margin_x.as_f32();
                app.config.bar.floating_margin_y = margin_y.as_f32();
                app.config.bar.position = match max_recent % 4 {
                    0 => BarPosition::Top,
                    1 => BarPosition::Bottom,
                    2 => BarPosition::Left,
                    _ => BarPosition::Right,
                };
                app.config.bar.background = match backdrop_dim % 3 {
                    0 => BarBackgroundMode::Opaque,
                    1 => BarBackgroundMode::Glassy,
                    _ => BarBackgroundMode::Transparent,
                };
                app.config.launcher.layout = if hover_width % 2 == 0 {
                    LauncherLayout::StartMenu
                } else {
                    LauncherLayout::Omacast
                };
                app.config.launcher.pinned_layout = if max_recent % 2 == 0 {
                    PinnedLayout::Tiles
                } else {
                    PinnedLayout::List
                };
                app.config.launcher.max_recent = max_recent;
                app.config.launcher.top_inset_px = top_inset.as_f32();
                app.config.launcher.backdrop_dim = backdrop_dim;
                app.config.scrollbars.hover_width = hover_width;
                app.config.idle.screensaver_secs = screensaver_secs;
                app.config.idle.lock_secs = lock_secs;
            }
            ConfigThemeTzAction::ConfigSaveReloadCheck => {
                let norm1 = app.config.clone().normalized();
                let norm2 = norm1.clone().normalized();
                if norm1 != norm2 {
                    app.err = Some((
                        "shell-config-normalize-idempotent".to_owned(),
                        format!(
                            "ShellConfig::normalized not idempotent:\n 1={norm1:?}\n 2={norm2:?}"
                        ),
                    ));
                    return Ok(());
                }
                // Check all normalized bounds.
                if !(MIN_BAR_HEIGHT_SCALE..=MAX_BAR_HEIGHT_SCALE)
                    .contains(&norm1.bar.bar_height_scale)
                    || !(0.0..=MAX_FLOATING_MARGIN).contains(&norm1.bar.floating_margin_x)
                    || !(0.0..=MAX_FLOATING_MARGIN).contains(&norm1.bar.floating_margin_y)
                    || norm1.launcher.max_recent > MAX_RECENT_LIMIT
                    || !(0.0..=MAX_LAUNCHER_TOP_INSET_PX).contains(&norm1.launcher.top_inset_px)
                    || norm1.launcher.backdrop_dim > MAX_LAUNCHER_BACKDROP_DIM
                    || !(MIN_SCROLLBAR_HOVER_WIDTH..=MAX_SCROLLBAR_HOVER_WIDTH)
                        .contains(&norm1.scrollbars.hover_width)
                    || norm1.idle.screensaver_secs > MAX_IDLE_TIMEOUT_SECS
                    || norm1.idle.lock_secs > MAX_IDLE_TIMEOUT_SECS
                {
                    app.err = Some((
                        "shell-config-bounds-clamped".to_owned(),
                        format!("normalized ShellConfig out of bounds: {norm1:?}"),
                    ));
                    return Ok(());
                }

                if let Err(e) = app.config.save_atomic(&app.config_path) {
                    app.err = Some((
                        "shell-config-save-atomic".to_owned(),
                        format!("save_atomic failed: {e}"),
                    ));
                    return Ok(());
                }
                match ShellConfig::load_from_path(&app.config_path) {
                    Ok(reloaded) => {
                        if reloaded != norm1 {
                            app.err = Some((
                                "shell-config-save-load-roundtrip".to_owned(),
                                format!(
                                    "reloaded != normalized:\n expected={norm1:?}\n reloaded={reloaded:?}"
                                ),
                            ));
                        }
                        app.config = reloaded;
                    }
                    Err(e) => {
                        app.err = Some((
                            "shell-config-reload-parse".to_owned(),
                            format!("load_from_path failed after save_atomic: {e}"),
                        ));
                    }
                }
            }
            ConfigThemeTzAction::ThemeApplyPreset(name) => {
                let prev_rev = app.theme.snapshot().revision;
                match app.theme.apply_preset(&name) {
                    Ok(snap) => {
                        if snap.active_preset != name {
                            app.err = Some((
                                "theme-preset-active".to_owned(),
                                format!("apply_preset({name:?}) active={:?}", snap.active_preset),
                            ));
                            return Ok(());
                        }
                        if snap.revision < prev_rev {
                            app.err = Some((
                                "theme-rev-monotonic".to_owned(),
                                format!("revision went backward: {prev_rev} -> {}", snap.revision),
                            ));
                            return Ok(());
                        }
                        app.last_theme_rev = snap.revision;
                        let reloaded = app.theme.reload();
                        if reloaded.active_preset != name {
                            app.err = Some((
                                "theme-preset-persists-reload".to_owned(),
                                format!(
                                    "preset {name:?} did not persist across reload (got {:?})",
                                    reloaded.active_preset
                                ),
                            ));
                        }
                        app.last_theme_rev = reloaded.revision;
                    }
                    Err(_) => {
                        if name == "tokyo-night" || name == "nord" || name == "everforest" {
                            app.err = Some((
                                "theme-known-preset-succeeds".to_owned(),
                                format!("known preset {name:?} failed to apply"),
                            ));
                        }
                    }
                }
            }
            ConfigThemeTzAction::ThemeApplyToml(payload) => {
                let prev_rev = app.theme.snapshot().revision;
                if let Ok(snap) = app.theme.apply_toml(&payload) {
                    if snap.revision < prev_rev {
                        app.err = Some((
                            "theme-rev-monotonic".to_owned(),
                            format!(
                                "revision decreased after apply_toml: {prev_rev} -> {}",
                                snap.revision
                            ),
                        ));
                    }
                    app.last_theme_rev = snap.revision;
                }
            }
            ConfigThemeTzAction::ThemeSetTextSize(px_in) => {
                let px = px_in.as_f32();
                let res = app.theme.set_text_size(px);
                if !px.is_finite() {
                    if res.is_ok() {
                        app.err = Some((
                            "theme-text-size-rejects-nonfinite".to_owned(),
                            format!("set_text_size({px:?}) succeeded"),
                        ));
                    }
                } else {
                    match res {
                        Ok(snap) => {
                            let expected = px.clamp(8.0, 28.0);
                            if (snap.tokens.typography.base_size - expected).abs() > 1e-4 {
                                app.err = Some((
                                    "theme-text-size-clamped".to_owned(),
                                    format!(
                                        "set_text_size({px}) -> {}, expected {expected}",
                                        snap.tokens.typography.base_size
                                    ),
                                ));
                                return Ok(());
                            }
                            let reloaded = app.theme.reload();
                            if (reloaded.tokens.typography.base_size - expected).abs() > 1e-4 {
                                app.err = Some((
                                    "theme-text-size-persists".to_owned(),
                                    format!(
                                        "base_size did not persist across reload: {} != {expected}",
                                        reloaded.tokens.typography.base_size
                                    ),
                                ));
                            }
                            app.last_theme_rev = reloaded.revision;
                        }
                        Err(e) => {
                            app.err = Some((
                                "theme-text-size-finite-succeeds".to_owned(),
                                format!("set_text_size({px}) failed: {e}"),
                            ));
                        }
                    }
                }
            }
            ConfigThemeTzAction::ThemeSetWallpaper { which, fit } => {
                let (path, expect_ok) = match which {
                    0 => (app.wp_a.clone(), true),
                    1 => (app.wp_b.clone(), true),
                    2 => (app.wp_bad.clone(), false),
                    _ => (app._tmp.path().join("does-not-exist.png"), false),
                };
                let path_str = path.to_string_lossy().into_owned();
                let res = app.theme.set_wallpaper(&path_str, fit.map(fit_from_u8));
                match (expect_ok, res) {
                    (true, Ok(snap)) => {
                        let reloaded = app.theme.reload();
                        if snap.tokens.wallpaper.is_none() || reloaded.tokens.wallpaper.is_none() {
                            app.err = Some((
                                "theme-wallpaper-persists".to_owned(),
                                format!("wallpaper {path_str:?} missing after set/reload"),
                            ));
                        }
                        app.last_theme_rev = reloaded.revision;
                    }
                    (true, Err(e)) => {
                        app.err = Some((
                            "theme-valid-wallpaper-succeeds".to_owned(),
                            format!("set_wallpaper({path_str:?}) failed: {e}"),
                        ));
                    }
                    (false, Ok(_)) => {
                        app.err = Some((
                            "theme-invalid-wallpaper-rejected".to_owned(),
                            format!("set_wallpaper({path_str:?}) unexpectedly succeeded"),
                        ));
                    }
                    (false, Err(_)) => {}
                }
            }
            ConfigThemeTzAction::ThemeCycleWallpaper(delta) => {
                match app.theme.cycle_wallpaper(delta) {
                    Ok(snap) => {
                        if snap.tokens.wallpaper.is_none() {
                            app.err = Some((
                                "theme-cycle-sets-wallpaper".to_owned(),
                                "cycle_wallpaper returned snapshot with wallpaper=None".to_owned(),
                            ));
                        }
                        app.last_theme_rev = snap.revision;
                    }
                    Err(e) => {
                        app.err = Some((
                            "theme-cycle-succeeds-with-wallpapers".to_owned(),
                            format!(
                                "cycle_wallpaper({delta}) failed with 2 wallpapers present: {e}"
                            ),
                        ));
                    }
                }
            }
            ConfigThemeTzAction::ThemeReload => {
                let snap = app.theme.reload();
                if snap.revision < app.last_theme_rev {
                    app.err = Some((
                        "theme-rev-monotonic".to_owned(),
                        format!(
                            "reload revision decreased: {} -> {}",
                            app.last_theme_rev, snap.revision
                        ),
                    ));
                }
                app.last_theme_rev = snap.revision;
            }
            ConfigThemeTzAction::TzZoneCheck {
                zone_a,
                zone_b,
                unix_secs,
                fmt,
            } => {
                // Case-insensitive parse_zone agreement.
                if parse_zone(&zone_a) != parse_zone(&zone_a.to_ascii_lowercase())
                    || parse_zone(&zone_a) != parse_zone(&zone_a.to_ascii_uppercase())
                {
                    app.err = Some((
                        "tz-parse-case-insensitive".to_owned(),
                        format!("parse_zone not case-insensitive for {zone_a:?}"),
                    ));
                    return Ok(());
                }

                if let Some(info) = zone_info_at(&zone_a, unix_secs) {
                    if info.utc_offset_secs != info.base_offset_secs + info.dst_offset_secs {
                        app.err = Some((
                            "tz-offset-sum".to_owned(),
                            format!(
                                "utc_offset={} != base {} + dst {} for {zone_a} at {unix_secs}",
                                info.utc_offset_secs, info.base_offset_secs, info.dst_offset_secs
                            ),
                        ));
                        return Ok(());
                    }
                    if info.is_dst != (info.dst_offset_secs != 0) {
                        app.err = Some((
                            "tz-is-dst-agrees".to_owned(),
                            format!("is_dst disagrees with dst_offset_secs for {info:?}"),
                        ));
                        return Ok(());
                    }
                    if zone_offset_secs(&zone_a, unix_secs) != Some(info.utc_offset_secs) {
                        app.err = Some((
                            "tz-zone-offset-agrees".to_owned(),
                            format!("zone_offset_secs disagrees with zone_info_at for {zone_a}"),
                        ));
                        return Ok(());
                    }
                }

                // Antisymmetry of relative_offset_secs.
                let ab = relative_offset_secs(&zone_a, &zone_b, unix_secs);
                let ba = relative_offset_secs(&zone_b, &zone_a, unix_secs);
                match (ab, ba) {
                    (Some(x), Some(y)) if x != -y => {
                        app.err = Some((
                            "tz-relative-offset-antisymmetric".to_owned(),
                            format!("relative_offset({zone_a}, {zone_b})={x} != -({y})"),
                        ));
                        return Ok(());
                    }
                    (Some(_), None) | (None, Some(_)) => {
                        app.err = Some((
                            "tz-relative-offset-symmetry-option".to_owned(),
                            format!("relative_offset asymmetric Some/None for {zone_a}, {zone_b}"),
                        ));
                        return Ok(());
                    }
                    _ => {}
                }

                // format_in_zone must never panic even on malformed strftime strings.
                let formatted = format_in_zone(&zone_a, unix_secs, &fmt);
                if (fmt == "%Q" || fmt == "%" || fmt == "%#") && formatted.is_some() {
                    app.err = Some((
                        "tz-format-rejects-malformed-spec".to_owned(),
                        format!("format_in_zone accepted malformed fmt {fmt:?}: {formatted:?}"),
                    ));
                }
            }
            ConfigThemeTzAction::SolarLunarCheck {
                unix_secs,
                lat_deg,
                lon_deg,
            } => {
                let lat_deg = lat_deg.as_f64();
                let lon_deg = lon_deg.as_f64();
                let pos = solar_position(unix_secs, lat_deg, lon_deg);
                let (sub_lat, sub_lon) = subsolar_point(unix_secs);
                if (sub_lat - pos.declination_deg).abs() > 1e-9
                    || (sub_lon - pos.subsolar_lon_deg).abs() > 1e-9
                {
                    app.err = Some((
                        "solar-subsolar-agrees".to_owned(),
                        format!(
                            "subsolar_point ({sub_lat}, {sub_lon}) != solar_position ({}, {})",
                            pos.declination_deg, pos.subsolar_lon_deg
                        ),
                    ));
                    return Ok(());
                }

                if !pos.declination_deg.is_finite()
                    || !pos.subsolar_lon_deg.is_finite()
                    || !pos.equation_of_time_min.is_finite()
                    || !pos.altitude_deg.is_finite()
                    || !pos.azimuth_deg.is_finite()
                {
                    app.err = Some((
                        "solar-position-always-finite".to_owned(),
                        format!(
                            "solar_position({unix_secs}, {lat_deg}, {lon_deg}) returned non-finite field: {pos:?}"
                        ),
                    ));
                    return Ok(());
                }

                if !(-90.0..=90.0).contains(&pos.altitude_deg)
                    || !(0.0..360.0).contains(&pos.azimuth_deg)
                {
                    app.err = Some((
                        "solar-position-ranges".to_owned(),
                        format!(
                            "solar_position({unix_secs}, {lat_deg}, {lon_deg}) out of range: {pos:?}"
                        ),
                    ));
                    return Ok(());
                }

                let dl = daylight_times(unix_secs, lat_deg, lon_deg);
                match dl.kind {
                    DaylightKind::PolarDay => {
                        if dl.sunrise_unix.is_some()
                            || dl.sunset_unix.is_some()
                            || dl.daylight_secs != 86_400
                        {
                            app.err = Some((
                                "daylight-polar-day-invariants".to_owned(),
                                format!("PolarDay violated invariants: {dl:?}"),
                            ));
                            return Ok(());
                        }
                    }
                    DaylightKind::PolarNight => {
                        if dl.sunrise_unix.is_some()
                            || dl.sunset_unix.is_some()
                            || dl.daylight_secs != 0
                        {
                            app.err = Some((
                                "daylight-polar-night-invariants".to_owned(),
                                format!("PolarNight violated invariants: {dl:?}"),
                            ));
                            return Ok(());
                        }
                    }
                    DaylightKind::Normal => {
                        let (Some(rise), Some(set)) = (dl.sunrise_unix, dl.sunset_unix) else {
                            app.err = Some((
                                "daylight-normal-has-rise-set".to_owned(),
                                format!("Normal day missing sunrise/sunset: {dl:?}"),
                            ));
                            return Ok(());
                        };
                        if !(rise <= dl.solar_noon_unix && dl.solar_noon_unix <= set && rise < set)
                        {
                            app.err = Some((
                                "daylight-rise-noon-set-order".to_owned(),
                                format!(
                                    "Normal day ordering violated for lat={lat_deg} lon={lon_deg} ts={unix_secs}: {dl:?}"
                                ),
                            ));
                            return Ok(());
                        }
                        if dl.daylight_secs > 86_400 {
                            app.err = Some((
                                "daylight-secs-bounded".to_owned(),
                                format!("daylight_secs > 86400: {dl:?}"),
                            ));
                            return Ok(());
                        }
                        if let Some(dawn) = dl.civil_dawn_unix
                            && dawn > rise
                        {
                            app.err = Some((
                                "daylight-dawn-before-sunrise".to_owned(),
                                format!(
                                    "civil_dawn ({dawn}) > sunrise ({rise}) at lat={lat_deg} lon={lon_deg} ts={unix_secs}: {dl:?}"
                                ),
                            ));
                            return Ok(());
                        }
                        if let Some(dusk) = dl.civil_dusk_unix
                            && dusk < set
                        {
                            app.err = Some((
                                "daylight-dusk-after-sunset".to_owned(),
                                format!(
                                    "civil_dusk ({dusk}) < sunset ({set}) at lat={lat_deg} lon={lon_deg} ts={unix_secs}: {dl:?}"
                                ),
                            ));
                            return Ok(());
                        }
                    }
                }

                let lp = lunar_phase(unix_secs);
                if !lp.phase.is_finite()
                    || !lp.illumination.is_finite()
                    || !lp.age_days.is_finite()
                    || !(0.0..1.0).contains(&lp.phase)
                    || !(0.0..=1.0).contains(&lp.illumination)
                    || !(0.0..29.531).contains(&lp.age_days)
                {
                    app.err = Some((
                        "lunar-phase-ranges".to_owned(),
                        format!("lunar_phase({unix_secs}) out of range: {lp:?}"),
                    ));
                }
            }
        }
        Ok(())
    }

    fn observe(&self, app: &ConfigThemeTzApp, _ctx: &HostCtx) -> Option<ConfigThemeTzSnap> {
        let snap = app.theme.snapshot();
        Some(ConfigThemeTzSnap {
            active_preset: snap.active_preset,
            theme_rev: snap.revision,
            disabled_ext_count: app.config.extensions.disabled.len(),
            ext_settings_count: app.config.extensions.settings.len(),
        })
    }
}

pub struct ConfigThemeTzTest;

impl Test for ConfigThemeTzTest {
    type State = ();
    type Action = ConfigThemeTzAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "config-theme-tz".to_owned(),
            description: Some(
                "ShellConfig clamping/layout/persistence, ThemeService switching/wallpaper/text-size, and IANA tz + solar/lunar ephemeris".to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["ctt".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("ctt", ConfigThemeTzHost)
    }

    fn state(&self) -> () {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<ConfigThemeTzAction>> {
        let mut out = Vec::new();

        // Bar layout actions
        for z in 0..5u8 {
            for w in ["kylver.clock", "kylver.workspaces", "kylver.power", "  "] {
                out.push(Choice::exact(ConfigThemeTzAction::BarAddWidget {
                    zone: z,
                    widget: w.to_owned(),
                }));
                out.push(Choice::exact(ConfigThemeTzAction::BarRemoveWidget {
                    zone: z,
                    widget: w.to_owned(),
                }));
            }
        }
        for (w, z, delta) in [
            ("kylver.clock", 0u8, -2isize),
            ("kylver.clock", 0, 1),
            ("kylver.workspaces", 2, 10),
        ] {
            out.push(Choice::exact(ConfigThemeTzAction::BarMoveInZone {
                zone: z,
                widget: w.to_owned(),
                delta,
            }));
            out.push(Choice::exact(ConfigThemeTzAction::BarMoveToZone {
                widget: w.to_owned(),
                zone: (z + 1) % 5,
            }));
        }
        out.push(Choice::exact(ConfigThemeTzAction::BarClearLayout));
        out.push(Choice::exact(ConfigThemeTzAction::BarInjectDirtyLayout));

        // Extensions actions
        for id in ["kylver.clock", "kylver.tray", "  "] {
            out.push(Choice::exact(ConfigThemeTzAction::ExtSetDisabled {
                id: id.to_owned(),
                disabled: true,
            }));
            out.push(Choice::exact(ConfigThemeTzAction::ExtSetDisabled {
                id: id.to_owned(),
                disabled: false,
            }));
        }
        for (id, key, val) in [
            ("kylver.clock", "format_24h", JsonValKind::Bool(true)),
            ("kylver.clock", "interval", JsonValKind::Int(60)),
            ("kylver.clock", "big_u64", JsonValKind::U64Max),
            ("kylver.clock", "scale", JsonValKind::Float(1.5)),
            ("kylver.clock", "nested", JsonValKind::NestedWithNull),
            ("kylver.clock", "arr", JsonValKind::ArrayWithNull),
            ("kylver.clock", "format_24h", JsonValKind::Null),
            ("kylver.clock", "interval", JsonValKind::Null),
            ("kylver.clock", "big_u64", JsonValKind::Null),
            ("kylver.clock", "scale", JsonValKind::Null),
            ("kylver.clock", "nested", JsonValKind::Null),
            ("kylver.clock", "arr", JsonValKind::Null),
            ("  ", "k", JsonValKind::Str("v".to_owned())),
        ] {
            out.push(Choice::exact(ConfigThemeTzAction::ExtSetSetting {
                id: id.to_owned(),
                key: key.to_owned(),
                val,
            }));
        }

        // Edge numeric config values
        out.push(Choice::exact(ConfigThemeTzAction::ConfigSetEdgeValues {
            bar_scale: FloatInput::Nan,
            margin_x: FloatInput::Inf,
            margin_y: FloatInput::Finite(-10.0),
            max_recent: 9999,
            top_inset: FloatInput::NegInf,
            backdrop_dim: 255,
            hover_width: 0,
            screensaver_secs: u64::MAX,
            lock_secs: 0,
            editor: Some("  ".to_owned()),
        }));
        out.push(Choice::exact(ConfigThemeTzAction::ConfigSetEdgeValues {
            bar_scale: FloatInput::Finite(0.1),
            margin_x: FloatInput::Finite(12.5),
            margin_y: FloatInput::Finite(8.0),
            max_recent: 12,
            top_inset: FloatInput::Finite(48.0),
            backdrop_dim: 40,
            hover_width: 14,
            screensaver_secs: 180,
            lock_secs: 600,
            editor: Some(" zed --wait ".to_owned()),
        }));
        out.push(Choice::exact(ConfigThemeTzAction::ConfigSaveReloadCheck).weight(4));

        // ThemeService actions
        for preset in [
            "tokyo-night",
            "nord",
            "everforest",
            "kylver-dark",
            "bogus-preset",
        ] {
            out.push(Choice::exact(ConfigThemeTzAction::ThemeApplyPreset(
                preset.to_owned(),
            )));
        }
        for toml in [
            "roundness = 120\n[surface]\naccent = \"#ff55aa\"\n",
            "[[[bad toml",
        ] {
            out.push(Choice::exact(ConfigThemeTzAction::ThemeApplyToml(
                toml.to_owned(),
            )));
        }
        for px in [
            FloatInput::Finite(4.0),
            FloatInput::Finite(14.0),
            FloatInput::Finite(40.0),
            FloatInput::Nan,
            FloatInput::Inf,
        ] {
            out.push(Choice::exact(ConfigThemeTzAction::ThemeSetTextSize(px)));
        }
        out.push(Choice::exact(ConfigThemeTzAction::ThemeSetWallpaper {
            which: 0,
            fit: Some(0),
        }));
        out.push(Choice::exact(ConfigThemeTzAction::ThemeSetWallpaper {
            which: 1,
            fit: Some(1),
        }));
        out.push(Choice::exact(ConfigThemeTzAction::ThemeSetWallpaper {
            which: 2,
            fit: None,
        }));
        out.push(Choice::exact(ConfigThemeTzAction::ThemeSetWallpaper {
            which: 3,
            fit: None,
        }));
        for delta in [-1isize, 1, 3, 0] {
            out.push(Choice::exact(ConfigThemeTzAction::ThemeCycleWallpaper(
                delta,
            )));
        }
        out.push(Choice::exact(ConfigThemeTzAction::ThemeReload));

        // Timezone checks (winter, summer, DST transition, invalid zone, malformed fmt)
        for (za, zb, ts, fmt) in [
            (
                "America/Chicago",
                "Asia/Tokyo",
                1_736_942_400,
                "%Y-%m-%d %H:%M",
            ),
            ("America/Chicago", "Europe/London", 1_752_580_800, "%Z %z"),
            ("Asia/Kathmandu", "Pacific/Chatham", 1_752_580_800, "%H:%M"),
            ("UTC", "America/New_York", 1_741_507_200, "%Q"),
            ("Not/A_Zone", "UTC", 1_752_580_800, "%"),
        ] {
            out.push(Choice::exact(ConfigThemeTzAction::TzZoneCheck {
                zone_a: za.to_owned(),
                zone_b: zb.to_owned(),
                unix_secs: ts,
                fmt: fmt.to_owned(),
            }));
        }

        // Solar/Lunar checks (equator, mid-lat, arctic summer/winter, poles, NaN/Inf!)
        for (ts, lat, lon) in [
            (
                1_742_472_000,
                FloatInput::Finite(0.0),
                FloatInput::Finite(0.0),
            ),
            (
                1_742_472_000,
                FloatInput::Finite(51.5074),
                FloatInput::Finite(-0.1278),
            ),
            (
                1_750_507_200,
                FloatInput::Finite(69.6492),
                FloatInput::Finite(18.9553),
            ),
            (
                1_766_318_400,
                FloatInput::Finite(69.6492),
                FloatInput::Finite(18.9553),
            ),
            (
                1_750_507_200,
                FloatInput::Finite(66.56),
                FloatInput::Finite(0.0),
            ),
            (
                1_742_472_000,
                FloatInput::Finite(90.0),
                FloatInput::Finite(0.0),
            ),
            (
                1_742_472_000,
                FloatInput::Finite(-90.0),
                FloatInput::Finite(180.0),
            ),
            (
                1_750_507_200,
                FloatInput::Finite(65.5),
                FloatInput::Finite(139.6503),
            ),
            (1_750_507_200, FloatInput::Nan, FloatInput::Finite(0.0)),
            (1_750_507_200, FloatInput::Finite(40.0), FloatInput::Nan),
            (1_750_507_200, FloatInput::Finite(40.0), FloatInput::Inf),
        ] {
            out.push(Choice::exact(ConfigThemeTzAction::SolarLunarCheck {
                unix_secs: ts,
                lat_deg: lat,
                lon_deg: lon,
            }));
        }

        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: ConfigThemeTzAction) -> Result<(), Failure> {
        w.send("ctt", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<ConfigThemeTzApp>("ctt");
        if let Some((ref name, ref msg)) = app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }

        // BarLayoutConfig invariant: no duplicate widget IDs across zones.
        if let Some(ref layout) = app.config.bar.layout {
            let mut seen = BTreeSet::new();
            for zone in BarZone::ALL {
                if BarZone::from_key(zone.key()) != Some(zone) {
                    return Err(Failure::assert(
                        "bar-zone-key-roundtrip",
                        format!("BarZone::from_key({:?}) failed", zone.key()),
                    ));
                }
                for widget in layout.zone(zone) {
                    if widget.trim().is_empty() {
                        return Err(Failure::assert(
                            "bar-layout-no-empty-widget",
                            format!("empty widget in {zone:?}"),
                        ));
                    }
                    if !seen.insert(widget.clone()) {
                        return Err(Failure::assert(
                            "bar-layout-unique-across-zones",
                            format!("widget {widget:?} duplicated across zones"),
                        ));
                    }
                    if layout.contains(widget) != Some(zone) {
                        return Err(Failure::assert(
                            "bar-layout-contains-agrees",
                            format!("contains({widget:?}) != Some({zone:?})"),
                        ));
                    }
                }
            }
        }

        // ExtensionsConfig invariant: disabled has no duplicates; no empty setting tables.
        let mut seen_disabled = BTreeSet::new();
        for id in &app.config.extensions.disabled {
            if id.trim().is_empty() || !seen_disabled.insert(id.clone()) {
                return Err(Failure::assert(
                    "ext-disabled-unique-nonempty",
                    format!("invalid/duplicate disabled extension {id:?}"),
                ));
            }
        }
        for (ext_id, tbl) in &app.config.extensions.settings {
            if ext_id.trim().is_empty() || tbl.is_empty() {
                return Err(Failure::assert(
                    "ext-settings-no-empty-tables",
                    format!("empty extension settings table for {ext_id:?}"),
                ));
            }
        }

        Ok(())
    }
}
