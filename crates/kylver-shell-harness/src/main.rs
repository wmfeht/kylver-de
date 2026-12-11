//! CLI entrypoint for the headless Kylver shell/bar/widget development harness.
//!
//! Strips Kylver-specific harness flags (`--live`, `--fixture`, `--preset`, `--edge`,
//! `--floating`, `--open-panel`, `--open-modal`, `--trigger-event`, `--only-ext`, etc.) and
//! forwards all remaining Rune tooling flags (`--snap`, `--tree`, `--script`, `--crop`, `--strip`,
//! `--video`, `--trace`, `--settle`, `--scene`, `--list-scenes`, `--size`, `--scale`, `--at`, ...)
//! straight to [`rune::App`].

use std::path::PathBuf;
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use kylver_services::BarBackgroundMode;
use kylver_shell_core::parse_bar_edge;
use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_shell_harness::scenes::SCENES;
use kylver_shell_harness::{BarMode, HarnessConfig, HarnessMode, build_app};
use serde_json::Value;
use tracing_subscriber::EnvFilter;

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new(
            "kylver_shell_harness=info,kylver_shell_core=warn,kylver_shell_ui=warn,kylver_luau=info",
        )
    });
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}

fn print_help() {
    println!(
        "\
kylver-shell-harness — Headless Rune test & visual dev harness for Kylver bar and widgets

KYLVER HARNESS FLAGS:
  --live                          Attach to real session D-Bus/XDG services (default: offline fixtures)
  --fixture <PROFILE>             Offline fixture: rich (default), minimal, stress, recording
  --preset <NAME>                 Kylver TOML theme preset name (e.g. default)
  --edge <EDGE>                   Status bar edge: top, bottom, left, right
  --floating                      Force floating bar mode with shadow bleed
  --bar-bg <MODE>                 Bar backdrop: opaque, glassy, transparent
  --bar-scale <FLOAT>             Bar height scale multiplier (0.5..=2.0)
  --notch <WxH>                   Synthetic top display notch (e.g. 220x32)
  --luau-bar                      Render standalone 5-zone LuauStatusBar instead of StatusBar
  --extensions-dir <PATH>         Bundled Luau extensions directory (default: auto-discover)
  --only-ext <ID1,ID2,...>        Load only the listed extension IDs
  --no-extensions                 Disable Luau extensions and render built-in chrome only
  --open-panel <EXT_ID>           Open an extension's anchored popup panel (e.g. kylver.audio)
  --open-modal <ID_OR_ALIAS>      Open a modal extension (e.g. kylver.wallpaper-picker)
  --trigger-event <TOPIC:JSON>    Deliver synthetic extension event on startup (repeatable)
  --show-launcher                 Open the Start Menu launcher on startup
  --show-toasts                   Show notification toast cards on startup
  --show-capture-hud              Show the active-recording border HUD on startup
  --wallpaper <PATH>              Render a real wallpaper PNG/JPEG behind the shell chrome
  --embedded-fonts                Skip host Nerd Font discovery (use Rune embedded Inter only)
  --list-fixtures                 Print available offline fixture profiles and exit
  -h, --help                      Show this help message (use --rune-help for Rune flags)

COMMON RUNE HEADLESS FLAGS (forwarded directly to Rune):
  --snap <OUT.png>                Render deterministic offscreen PNG
  --tree <OUT.json>               Dump element tree + layout/a11y + `kylver` host telemetry
  --script <SCRIPT.json>          Replay synthetic pointer/keyboard script on virtual clock
  --crop <KEY|x,y,w,h>            Crop pixel output to an element key (e.g. status-bar-root)
  --strip <OUT.png>               Render contact sheet strip (--frames N --every M)
  --video <OUT.mp4>               Render headless video (--keys --pointer --fps N)
  --trace <OUT.jsonl>             Dump frame-by-frame motion trace
  --scene <NAME>                  Apply a built-in scene preset (--list-scenes to inspect)
  --settle                        Run extra zero-dt layout passes so anchors settle before snap
  --size <WxH>                    Logical viewport size (default: 1440x900)
  --scale <FLOAT>                 Display scale factor (default: 1.0)
  --at <SECS>                     Virtual capture timestamp in seconds

BUILT-IN SCENES:
  {}
",
        SCENES
            .iter()
            .map(|(name, _)| *name)
            .collect::<Vec<_>>()
            .join(", ")
    );
}

fn parse_dimensions(raw: &str) -> Result<(f32, f32)> {
    let normalized = raw.trim().to_ascii_lowercase();
    let Some((w_str, h_str)) = normalized.split_once('x') else {
        bail!("expected WxH dimensions (e.g. 1440x900), got `{raw}`");
    };
    let w: f32 = w_str
        .parse()
        .with_context(|| format!("invalid width `{w_str}` in `{raw}`"))?;
    let h: f32 = h_str
        .parse()
        .with_context(|| format!("invalid height `{h_str}` in `{raw}`"))?;
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        bail!("dimensions must be finite positive numbers, got `{raw}`");
    }
    Ok((w, h))
}

fn parse_bar_bg(raw: &str) -> Result<BarBackgroundMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "opaque" | "solid" => Ok(BarBackgroundMode::Opaque),
        "glassy" | "glass" => Ok(BarBackgroundMode::Glassy),
        "transparent" | "none" => Ok(BarBackgroundMode::Transparent),
        other => bail!("unknown --bar-bg `{other}` (expected: opaque, glassy, transparent)"),
    }
}

fn parse_trigger_event(raw: &str) -> Result<(String, Value)> {
    if let Some((topic, payload_str)) = raw.split_once(':') {
        let trimmed_topic = topic.trim();
        if trimmed_topic.is_empty() {
            bail!("--trigger-event topic cannot be empty");
        }
        let payload: Value = if payload_str.trim().is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_str(payload_str)
                .with_context(|| format!("invalid JSON payload in --trigger-event `{raw}`"))?
        };
        Ok((trimmed_topic.to_owned(), payload))
    } else {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            bail!("--trigger-event topic cannot be empty");
        }
        Ok((trimmed.to_owned(), serde_json::json!({})))
    }
}

fn parse_cli(raw_args: Vec<String>) -> Result<Option<(HarnessConfig, Vec<String>)>> {
    let mut cfg = HarnessConfig::default();
    let mut rune_args = Vec::new();
    let mut live_mode = false;
    let mut fixture_profile = FixtureProfile::Rich;

    let mut i = 0;
    while i < raw_args.len() {
        let arg = raw_args[i].as_str();
        let next_val = |idx: &mut usize, flag: &str| -> Result<String> {
            *idx += 1;
            raw_args
                .get(*idx)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("{flag} requires a value"))
        };

        match arg {
            "-h" | "--help" => {
                print_help();
                return Ok(None);
            }
            "--rune-help" => {
                rune_args.push("--help".to_owned());
            }
            "--list-fixtures" => {
                for profile in FixtureProfile::ALL {
                    println!("{}", profile.as_str());
                }
                return Ok(None);
            }
            "--live" => {
                live_mode = true;
            }
            "--fixture" => {
                let raw = next_val(&mut i, "--fixture")?;
                fixture_profile = FixtureProfile::from_str(&raw).map_err(anyhow::Error::msg)?;
            }
            "--preset" => {
                cfg.theme_preset = Some(next_val(&mut i, "--preset")?);
            }
            "--edge" => {
                let raw = next_val(&mut i, "--edge")?;
                let edge = parse_bar_edge(&raw).ok_or_else(|| {
                    anyhow::anyhow!("unknown --edge `{raw}` (expected: top, bottom, left, right)")
                })?;
                cfg.edge = Some(edge);
            }
            "--floating" => {
                cfg.floating = Some(true);
            }
            "--bar-bg" => {
                let raw = next_val(&mut i, "--bar-bg")?;
                cfg.bar_background = Some(parse_bar_bg(&raw)?);
            }
            "--bar-scale" => {
                let raw = next_val(&mut i, "--bar-scale")?;
                let scale: f32 = raw
                    .parse()
                    .with_context(|| format!("invalid --bar-scale `{raw}`"))?;
                cfg.bar_height_scale = Some(scale);
            }
            "--notch" => {
                let raw = next_val(&mut i, "--notch")?;
                cfg.notch = Some(parse_dimensions(&raw)?);
            }
            "--luau-bar" => {
                cfg.bar_mode = BarMode::LuauStatusBar;
            }
            "--extensions-dir" => {
                cfg.extensions_dir = Some(PathBuf::from(next_val(&mut i, "--extensions-dir")?));
            }
            "--only-ext" => {
                let raw = next_val(&mut i, "--only-ext")?;
                let list: Vec<String> = raw
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
                cfg.only_extensions = Some(list);
            }
            "--no-extensions" => {
                cfg.no_extensions = true;
            }
            "--open-panel" => {
                cfg.open_panel = Some(next_val(&mut i, "--open-panel")?);
            }
            "--open-modal" => {
                cfg.open_modal = Some(next_val(&mut i, "--open-modal")?);
            }
            "--trigger-event" => {
                let raw = next_val(&mut i, "--trigger-event")?;
                cfg.trigger_events.push(parse_trigger_event(&raw)?);
            }
            "--show-launcher" => {
                cfg.show_launcher = true;
            }
            "--show-toasts" => {
                cfg.show_toasts = true;
            }
            "--show-capture-hud" => {
                cfg.show_capture_hud = true;
            }
            "--wallpaper" => {
                cfg.wallpaper_path = Some(PathBuf::from(next_val(&mut i, "--wallpaper")?));
            }
            "--embedded-fonts" => {
                cfg.embedded_fonts = true;
            }
            // Mirror Rune's `--size` and `--scale` into `HarnessConfig` while still forwarding
            // them to Rune so `OutputInfo` and `SurfaceContext` match the requested viewport.
            "--size" => {
                let raw = next_val(&mut i, "--size")?;
                cfg.viewport_size = parse_dimensions(&raw)?;
                rune_args.push("--size".to_owned());
                rune_args.push(raw);
            }
            "--scale" => {
                let raw = next_val(&mut i, "--scale")?;
                let s: f32 = raw
                    .parse()
                    .with_context(|| format!("invalid --scale `{raw}`"))?;
                cfg.scale = s;
                rune_args.push("--scale".to_owned());
                rune_args.push(raw);
            }
            other => {
                rune_args.push(other.to_owned());
            }
        }
        i += 1;
    }

    cfg.mode = if live_mode {
        HarnessMode::Live
    } else {
        HarnessMode::Offline(fixture_profile)
    };

    Ok(Some((cfg, rune_args)))
}

fn main() -> Result<()> {
    init_tracing();

    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let Some((cfg, rune_args)) = parse_cli(raw_args)? else {
        return Ok(());
    };

    let app = build_app(cfg, Some(rune_args))?;
    app.run();
    Ok(())
}
