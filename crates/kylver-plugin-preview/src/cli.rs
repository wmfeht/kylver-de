// SPDX-License-Identifier: MIT

use std::path::PathBuf;
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use kylver_core::ChromeMode;
use kylver_services::BarBackgroundMode;
use kylver_shell_core::{BarEdge, parse_bar_edge};
use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_tokens::ThemeTone;
use serde_json::Value;

use crate::state::PreviewChromeState;

pub const DEFAULT_PREVIEW_WIDTH: f32 = 1280.0;
pub const DEFAULT_PREVIEW_HEIGHT: f32 = 800.0;
const MAX_VIEWPORT_DIMENSION: f32 = 8192.0;

#[derive(Debug, Clone, Default)]
pub struct HeadlessOptions {
    pub snap: Option<PathBuf>,
    pub tree: Option<PathBuf>,
    pub script: Option<PathBuf>,
    pub crop: Option<String>,
    pub settle: bool,
}

impl HeadlessOptions {
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.snap.is_some() || self.tree.is_some() || self.script.is_some()
    }
}

#[derive(Debug, Clone)]
pub struct CliConfig {
    pub plugin_path: PathBuf,
    pub fixture: FixtureProfile,
    pub fixture_explicit: bool,
    pub data_path: Option<PathBuf>,
    pub preset: Option<String>,
    pub tone: Option<ThemeTone>,
    pub light: bool,
    pub viewport_size: (f32, f32),
    pub scale: f32,
    pub edge: Option<BarEdge>,
    pub floating: bool,
    pub bar_background: Option<BarBackgroundMode>,
    pub bar_scale: Option<f32>,
    pub open_panel: bool,
    pub open_modal: bool,
    pub trigger_events: Vec<String>,
    pub chrome_mode: Option<ChromeMode>,
    pub chrome_state: Option<PreviewChromeState>,
    pub tab_count: Option<usize>,
    pub hit_overlay: bool,
    pub desktop_freeze: bool,
    pub desktop_show_hit_regions: bool,
    pub desktop_show_mesh_points: bool,
    pub desktop_wallpaper: Option<String>,
    pub desktop_unix_time: Option<i64>,
    pub desktop_advance_ms: Option<u64>,
    pub trace_out: Option<PathBuf>,
    pub embedded_fonts: bool,
    pub headless: HeadlessOptions,
}

impl Default for CliConfig {
    fn default() -> Self {
        Self {
            plugin_path: PathBuf::new(),
            fixture: FixtureProfile::Rich,
            fixture_explicit: false,
            data_path: None,
            preset: None,
            tone: None,
            light: false,
            viewport_size: (DEFAULT_PREVIEW_WIDTH, DEFAULT_PREVIEW_HEIGHT),
            scale: 1.0,
            edge: None,
            floating: false,
            bar_background: None,
            bar_scale: None,
            open_panel: false,
            open_modal: false,
            trigger_events: Vec::new(),
            chrome_mode: None,
            chrome_state: None,
            tab_count: None,
            hit_overlay: true,
            desktop_freeze: false,
            desktop_show_hit_regions: false,
            desktop_show_mesh_points: false,
            desktop_wallpaper: None,
            desktop_unix_time: None,
            desktop_advance_ms: None,
            trace_out: None,
            embedded_fonts: false,
            headless: HeadlessOptions::default(),
        }
    }
}

pub fn print_help() {
    println!(
        "\
kylver-plugin-preview — Preview Kylver shell extensions and chrome decoration packs

USAGE:
  kylver-plugin-preview <PLUGIN_DIR> [OPTIONS]

OPTIONS:
  --fixture <PROFILE>           Base offline fixture: rich (default), minimal, stress, recording
  --data <PATH>                 Sparse JSON/TOML overlay deep-merged onto ShellSnapshot
  --preset <NAME>               Theme preset slug (e.g. kylver-dark, kylver-light, tokyo-night)
  --tone <TONE>                 Theme tone: default, darker, lighter, contrast
  --light                       Start in light mode (kylver-light)
  --size <WxH>                  Logical viewport size (default: 1280x800)
  --scale <FLOAT>               Display scale factor (default: 1.0)
  --edge <EDGE>                 Status bar edge: top, bottom, left, right
  --floating                    Enable floating bar mode
  --bar-bg <MODE>               Bar backdrop: opaque, glassy, transparent
  --bar-scale <FLOAT>           Bar height scale multiplier (0.5..=2.0)
  --open-panel                  Open the extension's anchored popup panel on startup
  --open-modal                  Open the extension modal on startup
  --trigger-event <NAME|T:JSON> Trigger a named overlay event or raw topic:json (repeatable)
  --chrome-mode <MODE>          Decoration mode: titlebar, tab_strip, none
  --chrome-state <STATE>        Decoration state: rest, focused, urgent, hover-close, hover-min, hover-max, hover-tab
  --tabs <COUNT>                Number of synthetic tabs for tab strip preview (1..=6)
  --no-hit-overlay              Hide hit-zone overlay outlines in chrome preview
  --freeze                      Freeze desktop widget animations at rest frame
  --show-hit-regions            Show desktop widget interactive hit-region outlines
  --show-mesh-points            Show desktop widget mesh control points
  --wallpaper <NAME>            Desktop backdrop: midnight, dusk, light, checker, solid
  --unix-time <SECS>            Deterministic desktop virtual clock start (UTC seconds)
  --advance-ms <MS>             Advance desktop virtual clock by MS before capture
  --trace-out <OUT.json>        Export sanitized deterministic desktop trace JSON
  --embedded-fonts              Skip host Nerd Font discovery (use embedded Inter only)
  --list-fixtures               Print available fixture profiles and exit

HEADLESS OPTIONS:
  --snap <OUT.png>              Render deterministic offscreen PNG and exit
  --tree <OUT.json>             Dump element tree + layout + preview telemetry JSON and exit
  --script <SCRIPT.json>        Replay pointer/keyboard JSON script on virtual clock
  --crop <KEY|x,y,w,h>          Crop --snap output to an element key or rectangle
  --settle                      Run extra layout passes before snapshot
  -h, --help                    Show this help message"
    );
}

pub fn parse_cli(raw_args: Vec<String>) -> Result<Option<CliConfig>> {
    let mut cfg = CliConfig::default();
    let mut positional_path: Option<PathBuf> = None;
    let mut args = raw_args.into_iter();

    while let Some(arg) = args.next() {
        let mut next_val = || {
            args.next()
                .ok_or_else(|| anyhow::anyhow!("{arg} requires a value"))
        };
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                return Ok(None);
            }
            "--list-fixtures" => {
                for p in FixtureProfile::ALL {
                    println!("{}", p.as_str());
                }
                return Ok(None);
            }
            "--fixture" => {
                cfg.fixture = FixtureProfile::from_str(&next_val()?).map_err(anyhow::Error::msg)?;
                cfg.fixture_explicit = true;
            }
            "--data" => cfg.data_path = Some(PathBuf::from(next_val()?)),
            "--preset" => cfg.preset = Some(next_val()?),
            "--tone" => {
                let raw = next_val()?;
                cfg.tone = Some(
                    ThemeTone::from_str(&raw)
                        .map_err(|_| anyhow::anyhow!("unknown --tone `{raw}`"))?,
                );
            }
            "--light" => cfg.light = true,
            "--size" => cfg.viewport_size = parse_dimensions(&next_val()?)?,
            "--scale" => {
                let raw = next_val()?;
                cfg.scale = parse_positive_float("--scale", &raw)?.clamp(0.5, 4.0);
            }
            "--edge" => {
                let raw = next_val()?;
                cfg.edge = Some(parse_bar_edge(&raw).ok_or_else(|| {
                    anyhow::anyhow!("unknown --edge `{raw}` (expected: top, bottom, left, right)")
                })?);
            }
            "--floating" => cfg.floating = true,
            "--bar-bg" => cfg.bar_background = Some(parse_bar_bg(&next_val()?)?),
            "--bar-scale" => {
                let raw = next_val()?;
                cfg.bar_scale = Some(parse_positive_float("--bar-scale", &raw)?.clamp(0.5, 2.0));
            }
            "--open-panel" => cfg.open_panel = true,
            "--open-modal" => cfg.open_modal = true,
            "--trigger-event" => cfg.trigger_events.push(next_val()?),
            "--chrome-mode" => cfg.chrome_mode = Some(parse_chrome_mode(&next_val()?)?),
            "--chrome-state" => {
                let raw = next_val()?;
                cfg.chrome_state = Some(PreviewChromeState::parse(&raw).ok_or_else(|| {
                    anyhow::anyhow!(
                        "unknown --chrome-state `{raw}` (expected: rest, focused, urgent, hover-close, hover-min, hover-max, hover-tab)"
                    )
                })?);
            }
            "--tabs" => {
                let raw = next_val()?;
                let n: usize = raw
                    .parse()
                    .with_context(|| format!("invalid --tabs value `{raw}`"))?;
                if !(1..=6).contains(&n) {
                    bail!("--tabs must be between 1 and 6, got {n}");
                }
                cfg.tab_count = Some(n);
            }
            "--no-hit-overlay" => cfg.hit_overlay = false,
            "--embedded-fonts" => cfg.embedded_fonts = true,
            "--snap" => cfg.headless.snap = Some(PathBuf::from(next_val()?)),
            "--tree" => cfg.headless.tree = Some(PathBuf::from(next_val()?)),
            "--script" => cfg.headless.script = Some(PathBuf::from(next_val()?)),
            "--crop" => cfg.headless.crop = Some(next_val()?),
            "--settle" => cfg.headless.settle = true,
            "--" => {
                positional_path = parse_after_dashdash(&mut args, positional_path)?;
                break;
            }
            other if crate::desktop::try_parse_desktop_flag(&mut cfg, other, &mut args)? => {}
            other if other.starts_with('-') => {
                bail!("unknown flag `{other}` (pass --help for usage)");
            }
            path_arg => {
                if positional_path.is_some() {
                    bail!("unexpected extra positional argument `{path_arg}`");
                }
                positional_path = Some(PathBuf::from(path_arg));
            }
        }
    }

    if cfg.open_panel && cfg.open_modal {
        bail!("--open-panel and --open-modal are mutually exclusive");
    }
    let Some(plugin_path) = positional_path else {
        bail!(
            "missing <PLUGIN_DIR> argument (usage: kylver-plugin-preview <PLUGIN_DIR> [OPTIONS])"
        );
    };
    cfg.plugin_path = plugin_path;
    Ok(Some(cfg))
}

pub fn parse_trigger_spec(raw: &str) -> Result<(String, Value)> {
    if let Some((topic, payload_str)) = raw.split_once(':') {
        let topic = topic.trim();
        if topic.is_empty() {
            bail!("--trigger-event topic cannot be empty");
        }
        let payload = if payload_str.trim().is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_str(payload_str)
                .with_context(|| format!("invalid JSON payload in --trigger-event `{raw}`"))?
        };
        Ok((topic.to_owned(), payload))
    } else {
        let topic = raw.trim();
        if topic.is_empty() {
            bail!("--trigger-event name or topic cannot be empty");
        }
        Ok((topic.to_owned(), serde_json::json!({})))
    }
}

fn parse_dimensions(raw: &str) -> Result<(f32, f32)> {
    let normalized = raw.trim().to_ascii_lowercase();
    let Some((w_str, h_str)) = normalized.split_once('x') else {
        bail!("expected WxH dimensions (e.g. 1280x800), got `{raw}`");
    };
    let w = parse_positive_float("--size width", w_str)?;
    let h = parse_positive_float("--size height", h_str)?;
    if w > MAX_VIEWPORT_DIMENSION || h > MAX_VIEWPORT_DIMENSION {
        bail!("--size dimensions must not exceed {MAX_VIEWPORT_DIMENSION:.0}px, got `{raw}`");
    }
    Ok((w, h))
}

fn parse_positive_float(flag: &str, raw: &str) -> Result<f32> {
    let val: f32 = raw
        .parse()
        .with_context(|| format!("invalid {flag} `{raw}`"))?;
    if !val.is_finite() || val <= 0.0 {
        bail!("{flag} must be a finite positive number, got `{raw}`");
    }
    Ok(val)
}

fn parse_bar_bg(raw: &str) -> Result<BarBackgroundMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "opaque" | "solid" => Ok(BarBackgroundMode::Opaque),
        "glassy" | "glass" => Ok(BarBackgroundMode::Glassy),
        "transparent" | "none" => Ok(BarBackgroundMode::Transparent),
        other => bail!("unknown --bar-bg `{other}` (expected: opaque, glassy, transparent)"),
    }
}

fn parse_chrome_mode(raw: &str) -> Result<ChromeMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "titlebar" => Ok(ChromeMode::Titlebar),
        "tab_strip" | "tab-strip" | "tabs" => Ok(ChromeMode::TabStrip),
        "none" | "border" => Ok(ChromeMode::None),
        other => bail!("unknown --chrome-mode `{other}` (expected: titlebar, tab_strip, none)"),
    }
}

fn parse_after_dashdash(
    args: &mut impl Iterator<Item = String>,
    mut positional: Option<PathBuf>,
) -> Result<Option<PathBuf>> {
    if let Some(path_arg) = args.next() {
        if positional.is_some() {
            bail!("unexpected extra positional argument `{path_arg}`");
        }
        positional = Some(PathBuf::from(path_arg));
    }
    if let Some(extra) = args.next() {
        bail!("unexpected extra positional argument `{extra}`");
    }
    Ok(positional)
}
