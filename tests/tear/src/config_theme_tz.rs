// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use kylver_services::config::{
    BarBackgroundMode, BarPosition, LauncherLayout, MAX_BAR_HEIGHT_SCALE, MAX_FLOATING_MARGIN,
    MAX_IDLE_TIMEOUT_SECS, MAX_LAUNCHER_BACKDROP_DIM, MAX_LAUNCHER_TOP_INSET_PX, MAX_RECENT_LIMIT,
    MAX_SCROLLBAR_HOVER_WIDTH, MIN_BAR_HEIGHT_SCALE, MIN_SCROLLBAR_HOVER_WIDTH, PinnedLayout,
    ShellConfig,
};
use kylver_services::theme::{ThemeService, WallpaperFit};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

mod bar;
mod theme;
mod time;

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

fn bar_out_of_bounds(norm1: &ShellConfig) -> bool {
    !(MIN_BAR_HEIGHT_SCALE..=MAX_BAR_HEIGHT_SCALE).contains(&norm1.bar.bar_height_scale)
        || !(0.0..=MAX_FLOATING_MARGIN).contains(&norm1.bar.floating_margin_x)
        || !(0.0..=MAX_FLOATING_MARGIN).contains(&norm1.bar.floating_margin_y)
}

fn launcher_out_of_bounds(norm1: &ShellConfig) -> bool {
    norm1.launcher.max_recent > MAX_RECENT_LIMIT
        || !(0.0..=MAX_LAUNCHER_TOP_INSET_PX).contains(&norm1.launcher.top_inset_px)
        || norm1.launcher.backdrop_dim > MAX_LAUNCHER_BACKDROP_DIM
}

fn out_of_bounds(norm1: &ShellConfig) -> bool {
    bar_out_of_bounds(norm1)
        || launcher_out_of_bounds(norm1)
        || !(MIN_SCROLLBAR_HOVER_WIDTH..=MAX_SCROLLBAR_HOVER_WIDTH)
            .contains(&norm1.scrollbars.hover_width)
        || norm1.idle.screensaver_secs > MAX_IDLE_TIMEOUT_SECS
        || norm1.idle.lock_secs > MAX_IDLE_TIMEOUT_SECS
}

impl ConfigThemeTzApp {
    fn set_disabled(&mut self, id: &str, disabled: bool) {
        self.config.extensions.set_disabled(id, disabled);
        let trimmed = id.trim();
        if !trimmed.is_empty() && self.config.extensions.is_disabled(trimmed) != disabled {
            self.err = Some((
                "ext-disabled-agrees".to_owned(),
                format!("set_disabled({id:?}, {disabled}) did not stick"),
            ));
        }
    }

    fn set_setting(&mut self, id: &str, key: &str, val: JsonValKind) {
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
        let ok = self
            .config
            .extensions
            .set_extension_setting(id, key, json_val);
        let blank = id.trim().is_empty() || key.trim().is_empty();
        if blank && ok {
            self.err = Some((
                "ext-setting-rejects-blank".to_owned(),
                format!("accepted blank ext_id={id:?} or key={key:?}"),
            ));
        }
    }

    fn set_layout_options(&mut self, max_recent: usize, backdrop_dim: u8, hover_width: u32) {
        self.config.bar.position = match max_recent % 4 {
            0 => BarPosition::Top,
            1 => BarPosition::Bottom,
            2 => BarPosition::Left,
            _ => BarPosition::Right,
        };
        self.config.bar.background = match backdrop_dim % 3 {
            0 => BarBackgroundMode::Opaque,
            1 => BarBackgroundMode::Glassy,
            _ => BarBackgroundMode::Transparent,
        };
        self.config.launcher.layout = if hover_width.is_multiple_of(2) {
            LauncherLayout::StartMenu
        } else {
            LauncherLayout::Omacast
        };
        self.config.launcher.pinned_layout = if max_recent.is_multiple_of(2) {
            PinnedLayout::Tiles
        } else {
            PinnedLayout::List
        };
    }

    fn save_reload(&mut self) {
        let norm1 = self.config.clone().normalized();
        let norm2 = norm1.clone().normalized();
        if norm1 != norm2 {
            self.err = Some((
                "shell-config-normalize-idempotent".to_owned(),
                format!("ShellConfig::normalized not idempotent:\n 1={norm1:?}\n 2={norm2:?}"),
            ));
            return;
        }
        // Check all normalized bounds.
        if out_of_bounds(&norm1) {
            self.err = Some((
                "shell-config-bounds-clamped".to_owned(),
                format!("normalized ShellConfig out of bounds: {norm1:?}"),
            ));
            return;
        }

        if let Err(e) = self.config.save_atomic(&self.config_path) {
            self.err = Some((
                "shell-config-save-atomic".to_owned(),
                format!("save_atomic failed: {e}"),
            ));
            return;
        }
        match ShellConfig::load_from_path(&self.config_path) {
            Ok(reloaded) => {
                if reloaded != norm1 {
                    self.err = Some((
                        "shell-config-save-load-roundtrip".to_owned(),
                        format!(
                            "reloaded != normalized:\n expected={norm1:?}\n reloaded={reloaded:?}"
                        ),
                    ));
                }
                self.config = reloaded;
            }
            Err(e) => {
                self.err = Some((
                    "shell-config-reload-parse".to_owned(),
                    format!("load_from_path failed after save_atomic: {e}"),
                ));
            }
        }
    }
}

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
            ConfigThemeTzAction::BarAddWidget { zone, widget } => app.add_widget(zone, widget),
            ConfigThemeTzAction::BarRemoveWidget { zone, widget } => {
                app.remove_widget(zone, &widget)
            }
            ConfigThemeTzAction::BarMoveInZone {
                zone,
                widget,
                delta,
            } => app.move_in_zone(zone, &widget, delta),
            ConfigThemeTzAction::BarMoveToZone { widget, zone } => app.move_to_zone(&widget, zone),
            ConfigThemeTzAction::BarClearLayout => app.config.bar.layout = None,
            ConfigThemeTzAction::BarInjectDirtyLayout => app.inject_dirty_layout(),
            ConfigThemeTzAction::ExtSetDisabled { id, disabled } => app.set_disabled(&id, disabled),
            ConfigThemeTzAction::ExtSetSetting { id, key, val } => app.set_setting(&id, &key, val),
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
                app.set_bar_dimensions(bar_scale, margin_x, margin_y);
                app.set_layout_options(max_recent, backdrop_dim, hover_width);
                app.set_launcher_limits(max_recent, top_inset, backdrop_dim);
                app.config.scrollbars.hover_width = hover_width;
                app.config.idle.screensaver_secs = screensaver_secs;
                app.config.idle.lock_secs = lock_secs;
            }
            ConfigThemeTzAction::ConfigSaveReloadCheck => app.save_reload(),
            ConfigThemeTzAction::ThemeApplyPreset(name) => app.apply_preset(name),
            ConfigThemeTzAction::ThemeApplyToml(payload) => app.apply_toml(&payload),
            ConfigThemeTzAction::ThemeSetTextSize(px) => app.set_text_size(px),
            ConfigThemeTzAction::ThemeSetWallpaper { which, fit } => app.set_wallpaper(which, fit),
            ConfigThemeTzAction::ThemeCycleWallpaper(delta) => app.cycle_wallpaper(delta),
            ConfigThemeTzAction::ThemeReload => app.reload_theme(),
            ConfigThemeTzAction::TzZoneCheck {
                zone_a,
                zone_b,
                unix_secs,
                fmt,
            } => {
                app.err = time::check_zone(&zone_a, &zone_b, unix_secs, &fmt).err();
            }
            ConfigThemeTzAction::SolarLunarCheck {
                unix_secs,
                lat_deg,
                lon_deg,
            } => {
                app.err =
                    time::check_ephemeris(unix_secs, lat_deg.as_f64(), lon_deg.as_f64()).err();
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

fn extension_choices(out: &mut Vec<Choice<ConfigThemeTzAction>>) {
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
}

fn config_choices(out: &mut Vec<Choice<ConfigThemeTzAction>>) {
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
}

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

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<ConfigThemeTzAction>> {
        let mut out = Vec::new();
        bar::choices(&mut out);
        extension_choices(&mut out);
        config_choices(&mut out);
        theme::choices(&mut out);
        time::zone_choices(&mut out);
        time::ephemeris_choices(&mut out);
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
            bar::check_layout(layout)?;
        }

        // ExtensionsConfig invariant: disabled has no duplicates; no empty setting tables.
        app.check_disabled()?;
        app.check_settings()
    }
}

impl ConfigThemeTzApp {
    fn set_bar_dimensions(
        &mut self,
        bar_scale: FloatInput,
        margin_x: FloatInput,
        margin_y: FloatInput,
    ) {
        self.config.bar.bar_height_scale = bar_scale.as_f32();
        self.config.bar.floating_margin_x = margin_x.as_f32();
        self.config.bar.floating_margin_y = margin_y.as_f32();
    }

    fn set_launcher_limits(&mut self, max_recent: usize, top_inset: FloatInput, backdrop_dim: u8) {
        self.config.launcher.max_recent = max_recent;
        self.config.launcher.top_inset_px = top_inset.as_f32();
        self.config.launcher.backdrop_dim = backdrop_dim;
    }

    fn check_disabled(&self) -> Result<(), Failure> {
        let mut seen_disabled = BTreeSet::new();
        for id in &self.config.extensions.disabled {
            if id.trim().is_empty() || !seen_disabled.insert(id.clone()) {
                return Err(Failure::assert(
                    "ext-disabled-unique-nonempty",
                    format!("invalid/duplicate disabled extension {id:?}"),
                ));
            }
        }
        Ok(())
    }

    fn check_settings(&self) -> Result<(), Failure> {
        for (ext_id, tbl) in &self.config.extensions.settings {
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
