// SPDX-License-Identifier: MIT

//! `clap`-derived CLI definition and [`ControlRequest`] translation for `kylverctl`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};
use kylver_protocol::ipc::{
    BarAction, CaptureAction, CaptureAudioMode, CaptureOverlayMode, CaptureTarget, ControlRequest,
    DecorationCommand, Direction, DpmsAction, LauncherAction, LockAction, OverviewAction,
    SyncCommand, SyncRevertMode, SyncTargetMode, SyncToneOverride, ThemeCommand, WallpaperCommand,
    default_socket_path,
};
use kylver_tokens::{MAX_ROUNDNESS, MIN_ROUNDNESS, SemanticTokens, clamp_roundness};

mod hdr;
mod input;
mod monitor;
mod night_light;
mod rules;

pub use hdr::*;
pub use input::*;
pub use monitor::MonitorSubcommand;
pub use night_light::*;
pub use rules::RulesSubcommand;

/// Minimum valid parametric roundness percentage (`0%`, square corners).
pub const MIN_ROUNDNESS_PERCENT: u16 = 0;

/// Maximum valid parametric roundness percentage (`200%`, double base radius).
pub const MAX_ROUNDNESS_PERCENT: u16 = 200;

/// Native control CLI for the `kylver` Wayland compositor and `kylver-shell`.
#[derive(Debug, Clone, PartialEq, Parser)]
#[command(
    name = "kylverctl",
    version,
    about = "Native Rust control CLI for kylver-de",
    long_about = "Send JSON-line control commands to a running `kylver` compositor over its Unix domain socket."
)]
pub struct Cli {
    /// Override the broker socket for automation or the compositor socket for other commands.
    #[arg(
        long,
        global = true,
        value_name = "PATH",
        value_parser = parse_socket_path
    )]
    pub socket: Option<PathBuf>,

    /// Emit raw pretty-printed JSON instead of human-readable tables and summaries.
    #[arg(long, global = true)]
    pub json: bool,

    /// Control operation to execute.
    #[command(subcommand)]
    pub command: Command,
}

impl Cli {
    /// Resolves the target Unix domain socket path, honoring `--socket` over
    /// [`default_socket_path`].
    #[must_use]
    pub fn socket_path(&self) -> PathBuf {
        self.socket.clone().unwrap_or_else(default_socket_path)
    }

    /// Converts the parsed CLI subcommand into a wire [`ControlRequest`], returning `None` for
    /// local-only subcommands such as [`Command::Doctor`].
    #[must_use]
    pub fn to_request(&self) -> Option<ControlRequest> {
        self.command.to_request()
    }
}

/// Top-level `kylverctl` subcommands.
#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum Command {
    /// Health-check the running `kylver` compositor.
    Ping,

    /// Query a live snapshot of workspaces, layouts, windows, outputs, theme, and shell panels.
    Status,

    /// Switch focus to a 1-based workspace identifier.
    Workspace {
        /// 1-based workspace identifier.
        #[arg(value_name = "ID", value_parser = clap::value_parser!(u32).range(1..))]
        id: u32,
        /// Optional output connector name to target.
        #[arg(long, value_name = "NAME", value_parser = parse_non_empty)]
        output: Option<String>,
    },

    /// Inspect or change the active workspace layout plugin.
    Layout {
        /// Layout action to run.
        #[command(subcommand)]
        command: LayoutSubcommand,
    },

    /// Open, close, toggle, or filter the global horizontal window overview.
    Overview {
        /// Overview action to run.
        #[command(subcommand)]
        command: OverviewSubcommand,
    },

    /// List, focus, close, stash, unstash, or toggle floating state on top-level windows.
    Window {
        /// Window action to run.
        #[command(subcommand)]
        command: WindowSubcommand,
    },

    /// List open and stashed top-level windows (shorthand for `window list`).
    Windows,

    /// Control the `kylver-shell` Start Menu / launcher.
    Launcher {
        /// Launcher action to run.
        #[command(subcommand)]
        command: LauncherSubcommand,
    },

    /// Show, hide, or toggle the `kylver-shell` status bar.
    Bar {
        /// Bar visibility action to run.
        #[command(subcommand)]
        command: BarSubcommand,
    },

    /// Inspect, reload, or mutate the active theme and parametric roundness.
    Theme {
        /// Theme action to run.
        #[command(subcommand)]
        command: ThemeSubcommand,
    },

    /// Inspect, switch, or reload `.luau` window decoration packs.
    Decoration {
        /// Decoration action to run.
        #[command(subcommand)]
        command: DecorationSubcommand,
    },

    /// Inspect, switch, cycle, or open the interactive picker for desktop wallpapers.
    Wallpaper {
        /// Wallpaper action to run (defaults to `get`).
        #[command(subcommand)]
        command: Option<WallpaperSubcommand>,
    },

    /// Inspect and reconfigure connected display monitors.
    Monitor {
        /// Monitor action to run.
        #[command(subcommand)]
        command: MonitorSubcommand,
    },

    /// Inspect and configure compositor Night Light color temperature and schedule.
    NightLight {
        /// Night Light action to run.
        #[command(subcommand)]
        command: NightLightSubcommand,
    },

    /// Inspect and configure HDR output calibration, per-window profiles, rules, and capture mode.
    Hdr {
        /// HDR operation to run.
        #[command(subcommand)]
        command: HdrSubcommand,
    },

    /// Inspect, reload, or mutate unified `rules/*.toml` window rules.
    Rules {
        /// Rules operation to run.
        #[command(subcommand)]
        command: RulesSubcommand,
    },

    /// Inspect and dispatch commands to out-of-process `kylver-shell` panels.
    Shell {
        /// Shell action to run.
        #[command(subcommand)]
        command: ShellSubcommand,
    },

    /// Open or focus the Kylver Desktop Settings window, optionally navigating to a page.
    Settings {
        /// Optional settings page slug (`appearance`, `app-sync`, `bar`, `launcher`, `notifications`, `keybinds`, `extensions`, `system`, `about`).
        #[arg(value_name = "PAGE", value_parser = parse_non_empty)]
        page: Option<String>,
    },

    /// Manage and reload compositor `.luau` keybind & workflow plugins.
    Workflow {
        /// Workflow action to run.
        #[command(subcommand)]
        command: WorkflowSubcommand,
    },

    /// Capture screenshots, record hardware-accelerated videos, or open the capture overlay.
    Capture {
        /// Capture action to run.
        #[command(subcommand)]
        command: CaptureSubcommand,
    },

    /// Lock the session, query session lock status, or wake displays without unlocking.
    Lock {
        /// Optional lock subcommand (defaults to locking the session immediately).
        #[command(subcommand)]
        command: Option<LockSubcommand>,
    },

    /// Control display power management (DPMS) on, off, toggle, or status.
    Dpms {
        /// Optional output connector name to target (e.g. `DP-1`, `eDP-1`).
        #[arg(long, global = true, value_name = "NAME", value_parser = parse_non_empty)]
        output: Option<String>,

        /// DPMS power action to run.
        #[command(subcommand)]
        command: DpmsSubcommand,
    },

    /// Inspect and configure input devices, keyboard layouts, touchpad, pointer, and cursor.
    Input {
        /// Input operation to run.
        #[command(subcommand)]
        command: InputSubcommand,
    },

    /// Inspect, preview, execute, configure, or revert external app theme & settings sync.
    Sync {
        /// External app sync operation to run.
        #[command(subcommand)]
        command: SyncSubcommand,
    },

    /// Ask the compositor session to shut down cleanly.
    Quit,

    #[command(about = "Drive a broker or private test driver through the automation protocol")]
    Drive(crate::drive::Options),

    /// Run local environment, asset, packaging, hardware, and live compositor diagnostics.
    Doctor {
        #[arg(long, help = "Check only automation readiness through the broker")]
        automation: bool,
        /// Treat warnings as failures (exit non-zero on `warn` as well as `fail`).
        #[arg(long, default_value_t = false)]
        strict: bool,
    },
}

impl Command {
    /// Translates this CLI subcommand into a protocol [`ControlRequest`], returning `None` for
    /// local-only commands handled directly by `kylverctl` (such as [`Self::Doctor`]).
    #[must_use]
    pub fn to_request(&self) -> Option<ControlRequest> {
        Some(match self {
            Self::Ping => ControlRequest::Ping,
            Self::Status => ControlRequest::Status,
            Self::Workspace { id, output } => ControlRequest::SwitchWorkspace {
                id: *id,
                output: output.clone(),
            },
            Self::Layout { command } => command.to_request(),
            Self::Overview { command } => command.to_request(),
            Self::Window { command } => command.to_request(),
            Self::Windows => ControlRequest::WindowList,
            Self::Launcher { command } => command.to_request(),
            Self::Bar { command } => command.to_request(),
            Self::Theme { command } => command.to_request(),
            Self::Decoration { command } => command.to_request(),
            Self::Wallpaper { command } => command.as_ref().map_or_else(
                || WallpaperSubcommand::Get.to_request(),
                WallpaperSubcommand::to_request,
            ),
            Self::Monitor { command } => command.to_request(),
            Self::NightLight { command } => command.to_request(),
            Self::Hdr { command } => return command.to_request(),
            Self::Rules { command } => command.to_request(),
            Self::Shell { command } => command.to_request(),
            Self::Settings { page } => ControlRequest::Settings { page: page.clone() },
            Self::Workflow { command } => command.to_request(),
            Self::Capture { command } => command.to_request(),
            Self::Lock { command } => command.as_ref().map_or(
                LockSubcommand::Lock.to_request(),
                LockSubcommand::to_request,
            ),
            Self::Dpms { output, command } => command.to_request(output.clone()),
            Self::Input { command } => command.to_request(),
            Self::Sync { command } => command.to_request(),
            Self::Quit => ControlRequest::Quit,
            Self::Doctor { .. } | Self::Drive(_) => return None,
        })
    }
}

/// Parsed `key=value` argument passed to `kylverctl layout cmd`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutArg {
    /// Argument key name.
    pub key: String,
    /// Typed JSON argument value (`bool`, integer, float, or string).
    pub value: serde_json::Value,
}

/// Parses a `key=value` layout command argument, converting `true`/`false`, signed integers, and
/// finite floating-point numbers into typed JSON values while preserving relative specs (such as
/// `+10%`, `-10%`, or `+100`) and all other values as strings.
///
/// # Errors
/// Returns a human-readable validation error if `raw` does not contain `=` or has an empty key.
pub fn parse_layout_arg(raw: &str) -> Result<LayoutArg, String> {
    let Some((raw_key, raw_val)) = raw.split_once('=') else {
        return Err(format!(
            "invalid layout argument `{raw}`: expected `key=value`"
        ));
    };
    let key = raw_key.trim();
    if key.is_empty() {
        return Err(format!(
            "invalid layout argument `{raw}`: key must not be empty"
        ));
    }

    let value = parse_layout_arg_value(raw_val);
    Ok(LayoutArg {
        key: key.to_owned(),
        value,
    })
}

fn parse_layout_arg_value(raw: &str) -> serde_json::Value {
    match raw {
        "true" => serde_json::Value::Bool(true),
        "false" => serde_json::Value::Bool(false),
        _ => parse_layout_number(raw)
            .map(serde_json::Value::Number)
            .unwrap_or_else(|| serde_json::Value::String(raw.to_owned())),
    }
}

fn parse_layout_number(raw: &str) -> Option<serde_json::Number> {
    // Preserve leading `+` strings (e.g. `+100` or `+10%`) so relative size specs are never
    // collapsed into unsigned absolute pixel integers.
    if raw.starts_with('+') {
        return None;
    }
    if let Ok(value) = raw.parse::<i64>() {
        return Some(value.into());
    }
    raw.parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .and_then(serde_json::Number::from_f64)
}

/// Subcommands under `kylverctl layout`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum LayoutSubcommand {
    /// Print the active workspace's layout plugin ID.
    Get {
        /// Optional output connector name to target.
        #[arg(long, value_name = "NAME", value_parser = parse_non_empty)]
        output: Option<String>,
    },

    /// Set the active workspace to a named layout plugin.
    Set {
        /// Layout plugin ID (for example: `master`, `dwindle`, `scroll`, `floating`).
        #[arg(value_name = "ID", value_parser = parse_non_empty)]
        id: String,
        /// Optional output connector name to target.
        #[arg(long, value_name = "NAME", value_parser = parse_non_empty)]
        output: Option<String>,
    },

    /// Cycle the active workspace to the next registered layout plugin.
    Cycle {
        /// Optional output connector name to target.
        #[arg(long, value_name = "NAME", value_parser = parse_non_empty)]
        output: Option<String>,
    },

    /// List all registered layout plugins.
    List,

    /// Rescan and reload `.luau` layout plugins from disk.
    Reload,

    /// Dispatch a named layout command with optional `key=value` arguments to the active layout.
    Cmd {
        /// Layout command name (for example: `set_column_width`, `maximize_column`).
        #[arg(value_name = "COMMAND", value_parser = parse_non_empty)]
        command: String,

        /// Optional output connector name to target.
        #[arg(long, value_name = "NAME", value_parser = parse_non_empty)]
        output: Option<String>,

        /// Optional `key=value` arguments parsed as `bool`, `int`, `float`, or `string`.
        #[arg(value_name = "KEY=VALUE", value_parser = parse_layout_arg)]
        args: Vec<LayoutArg>,
    },
}

impl LayoutSubcommand {
    /// Converts this layout subcommand into a [`ControlRequest`].
    #[must_use]
    pub fn to_request(&self) -> ControlRequest {
        match self {
            Self::Get { output } => ControlRequest::LayoutGet {
                output: output.clone(),
            },
            Self::Set { id, output } => ControlRequest::LayoutSet {
                id: id.clone(),
                output: output.clone(),
            },
            Self::Cycle { output } => ControlRequest::LayoutCycle {
                output: output.clone(),
            },
            Self::List => ControlRequest::LayoutList,
            Self::Reload => ControlRequest::LayoutReload,
            Self::Cmd {
                command,
                output,
                args,
            } => ControlRequest::LayoutCommand {
                command: command.clone(),
                args: args
                    .iter()
                    .map(|arg| (arg.key.clone(), arg.value.clone()))
                    .collect::<BTreeMap<_, _>>(),
                output: output.clone(),
            },
        }
    }
}

/// Cardinal navigation direction for `kylverctl overview move`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliDirection {
    /// Move selection left.
    Left,
    /// Move selection right.
    Right,
    /// Move selection up.
    Up,
    /// Move selection down.
    Down,
}

impl From<CliDirection> for Direction {
    fn from(dir: CliDirection) -> Self {
        match dir {
            CliDirection::Left => Self::Left,
            CliDirection::Right => Self::Right,
            CliDirection::Up => Self::Up,
            CliDirection::Down => Self::Down,
        }
    }
}

fn parse_finite_f32(raw: &str) -> Result<f32, String> {
    let parsed: f32 = raw
        .parse()
        .map_err(|_| format!("invalid floating-point number `{raw}`"))?;
    if !parsed.is_finite() {
        return Err(format!("expected finite number, got `{raw}`"));
    }
    Ok(parsed)
}

/// Subcommands under `kylverctl overview`.
#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum OverviewSubcommand {
    /// Toggle overview mode (cancels if active, opens if inactive).
    Toggle,

    /// Open overview mode if currently inactive.
    Open,

    /// Close overview mode (confirms selected item by default; pass `--cancel` to restore origin).
    Close {
        /// Cancel overview and restore the pre-overview workspace and focused window.
        #[arg(long, default_value_t = false)]
        cancel: bool,
    },

    /// Confirm overview and pull the selected window into the origin workspace at primary slot 0.
    ConfirmPull,

    /// Move overview selection in a cardinal 2D grid / row direction.
    Move {
        /// Navigation direction (`left`, `right`, `up`, `down`).
        #[arg(value_enum)]
        direction: CliDirection,
    },

    /// Jump overview selection up/down by a signed workspace/stash section delta.
    JumpSection {
        /// Signed section delta (`-1` previous section, `1` next section).
        #[arg(allow_hyphen_values = true, value_name = "DELTA")]
        delta: i32,
    },

    /// Scroll the unfiltered overview grid vertically by `delta_y` logical pixels.
    Scroll {
        /// Signed vertical scroll offset delta in logical pixels (e.g. `120` or `-120`).
        #[arg(allow_hyphen_values = true, value_name = "DELTA_Y", value_parser = parse_finite_f32)]
        delta_y: f32,
    },

    /// Replace the active overview filter query (omit or pass `""` to clear).
    Filter {
        /// Filter query string (empty string clears the filter).
        #[arg(value_name = "QUERY", default_value = "")]
        query: String,
    },
}

impl OverviewSubcommand {
    /// Converts this overview subcommand into a [`ControlRequest`].
    #[must_use]
    pub fn to_request(&self) -> ControlRequest {
        let action = match self {
            Self::Toggle => OverviewAction::Toggle,
            Self::Open => OverviewAction::Open,
            Self::Close { cancel } => OverviewAction::Close { confirm: !*cancel },
            Self::ConfirmPull => OverviewAction::ConfirmPull,
            Self::Move { direction } => OverviewAction::MoveSelection {
                direction: (*direction).into(),
            },
            Self::JumpSection { delta } => OverviewAction::JumpSection { delta: *delta },
            Self::Scroll { delta_y } => OverviewAction::Scroll { delta_y: *delta_y },
            Self::Filter { query } => OverviewAction::SetFilter {
                query: query.clone(),
            },
        };
        ControlRequest::Overview { action }
    }
}

/// Subcommands under `kylverctl window`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum WindowSubcommand {
    /// List open and stashed top-level windows.
    List,

    /// Focus a window by compositor window ID.
    Focus {
        /// Stable 64-bit compositor window identifier.
        #[arg(value_name = "ID")]
        id: u64,
    },

    /// Close a window by ID, or close the currently focused window when omitted.
    Close {
        /// Optional window ID (defaults to the focused window).
        #[arg(value_name = "ID")]
        id: Option<u64>,
    },

    /// Toggle floating mode on a window by ID, or on the focused window when omitted.
    Float {
        /// Optional window ID (defaults to the focused window).
        #[arg(value_name = "ID")]
        id: Option<u64>,
    },

    /// Stash a window by ID into the hidden Window Stash, or stash the focused window when omitted.
    Stash {
        /// Optional window ID (defaults to the focused window).
        #[arg(value_name = "ID")]
        id: Option<u64>,
    },

    /// Unstash a stashed window by ID into the active workspace, or unstash the most recently
    /// stashed window when omitted.
    Unstash {
        /// Optional window ID (defaults to the most recently stashed window).
        #[arg(value_name = "ID")]
        id: Option<u64>,
    },
}

impl WindowSubcommand {
    /// Converts this window subcommand into a [`ControlRequest`].
    #[must_use]
    pub fn to_request(&self) -> ControlRequest {
        match self {
            Self::List => ControlRequest::WindowList,
            Self::Focus { id } => ControlRequest::WindowFocus { id: *id },
            Self::Close { id } => ControlRequest::WindowClose { id: *id },
            Self::Float { id } => ControlRequest::WindowToggleFloat { id: *id },
            Self::Stash { id } => ControlRequest::StashWindow { id: *id },
            Self::Unstash { id } => ControlRequest::UnstashWindow { id: *id },
        }
    }
}

/// Subcommands under `kylverctl launcher`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum LauncherSubcommand {
    /// Toggle launcher visibility, optionally opening a specific route.
    Toggle {
        /// Optional launcher route path (for example: `apps`, `windows`, `appearance`).
        #[arg(value_name = "ROUTE", value_parser = parse_non_empty)]
        route: Option<String>,
    },

    /// Show the launcher, optionally navigated to a specific route.
    Show {
        /// Optional launcher route path.
        #[arg(value_name = "ROUTE", value_parser = parse_non_empty)]
        route: Option<String>,
    },

    /// Hide/close the launcher.
    Close,

    /// Refresh launcher providers and indexed applications.
    Refresh,

    /// Pin a launcher item by identifier.
    Pin {
        /// Launcher item or desktop entry identifier.
        #[arg(value_name = "ID", value_parser = parse_non_empty)]
        id: String,
    },

    /// Remove a pinned launcher item by identifier.
    Unpin {
        /// Launcher item or desktop entry identifier.
        #[arg(value_name = "ID", value_parser = parse_non_empty)]
        id: String,
    },
}

impl LauncherSubcommand {
    /// Converts this launcher subcommand into a [`ControlRequest`].
    #[must_use]
    pub fn to_request(&self) -> ControlRequest {
        match self {
            Self::Toggle { route } => ControlRequest::Launcher {
                action: LauncherAction::Toggle,
                route: route.clone(),
                item_id: None,
            },
            Self::Show { route } => ControlRequest::Launcher {
                action: LauncherAction::Show,
                route: route.clone(),
                item_id: None,
            },
            Self::Close => ControlRequest::Launcher {
                action: LauncherAction::Close,
                route: None,
                item_id: None,
            },
            Self::Refresh => ControlRequest::Launcher {
                action: LauncherAction::Refresh,
                route: None,
                item_id: None,
            },
            Self::Pin { id } => ControlRequest::Launcher {
                action: LauncherAction::Pin,
                route: None,
                item_id: Some(id.clone()),
            },
            Self::Unpin { id } => ControlRequest::Launcher {
                action: LauncherAction::Unpin,
                route: None,
                item_id: Some(id.clone()),
            },
        }
    }
}

/// Subcommands under `kylverctl bar`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum BarSubcommand {
    /// Show the status bar.
    Show,

    /// Hide the status bar.
    Hide,

    /// Toggle status bar visibility.
    Toggle,
}

impl BarSubcommand {
    /// Converts this bar subcommand into a [`ControlRequest`].
    #[must_use]
    pub const fn to_request(&self) -> ControlRequest {
        let action = match self {
            Self::Show => BarAction::Show,
            Self::Hide => BarAction::Hide,
            Self::Toggle => BarAction::Toggle,
        };
        ControlRequest::Bar { action }
    }
}

/// Subcommands under `kylverctl theme`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum ThemeSubcommand {
    /// Display active theme metadata and semantic token summary.
    Get,

    /// List all available themes (built-in presets and custom `~/.config/kylver/themes/*.toml`).
    List,

    /// Reload TOML theme files from disk and broadcast updates atomically.
    Reload,

    /// Switch to a named theme preset (bundled presets include `kylver`, `kylver-dark`,
    /// `kylver-light`, `tokyo-night`, `catppuccin-mocha`, `nord`, `gruvbox-dark`).
    Set {
        /// Theme or preset name.
        #[arg(value_name = "NAME", value_parser = parse_non_empty)]
        name: String,
    },

    /// Update the `0–200%` parametric roundness multiplier.
    Roundness {
        /// Parametric roundness percentage (`0..=200`, optional trailing `%`).
        #[arg(value_name = "PERCENT", value_parser = parse_roundness_percent)]
        percent: u16,
    },
}

impl ThemeSubcommand {
    /// Converts this theme subcommand into a [`ControlRequest`].
    #[must_use]
    pub fn to_request(&self) -> ControlRequest {
        let command = match self {
            Self::Get => ThemeCommand::Get,
            Self::List => ThemeCommand::List,
            Self::Reload => ThemeCommand::Reload,
            Self::Set { name } => ThemeCommand::Set { name: name.clone() },
            Self::Roundness { percent } => ThemeCommand::Roundness { percent: *percent },
        };
        ControlRequest::Theme { command }
    }
}

/// Subcommands under `kylverctl decoration`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum DecorationSubcommand {
    /// Print the active window decoration pack ID.
    Get,

    /// List all discovered window decoration packs.
    List,

    /// Switch the active window decoration pack (for example: `default`, `neon`, `minimal`).
    Set {
        /// Decoration pack ID.
        #[arg(value_name = "ID", value_parser = parse_non_empty)]
        id: String,
    },

    /// Reload all `.luau` window decoration packs from disk.
    Reload,
}

impl DecorationSubcommand {
    /// Converts this decoration subcommand into a [`ControlRequest`].
    #[must_use]
    pub fn to_request(&self) -> ControlRequest {
        let command = match self {
            Self::Get => DecorationCommand::Get,
            Self::List => DecorationCommand::List,
            Self::Set { id } => DecorationCommand::Set { id: id.clone() },
            Self::Reload => DecorationCommand::Reload,
        };
        ControlRequest::Decoration { command }
    }
}

/// Fit mode CLI argument for `kylverctl wallpaper set --fit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum WallpaperFitArg {
    /// Scale preserving aspect ratio to completely fill the output (default).
    Cover,
    /// Scale preserving aspect ratio to fit inside the output.
    Contain,
    /// Stretch to fill the exact output dimensions.
    Stretch,
    /// Display centered at native pixel size.
    Center,
}

impl WallpaperFitArg {
    /// Returns the canonical wire string for this fit mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cover => "cover",
            Self::Contain => "contain",
            Self::Stretch => "stretch",
            Self::Center => "center",
        }
    }
}

/// Wallpaper mode CLI argument for `kylverctl wallpaper mode` and `set --mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum WallpaperModeArg {
    Same,
    PerMonitor,
    Span,
}

impl WallpaperModeArg {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Same => "same",
            Self::PerMonitor => "per-monitor",
            Self::Span => "span",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum WallpaperSubcommand {
    Get,

    List {
        #[arg(long)]
        all: bool,
    },

    Set {
        #[arg(value_name = "PATH", value_parser = parse_non_empty)]
        path: String,

        #[arg(long, value_enum)]
        fit: Option<WallpaperFitArg>,

        #[arg(long, value_name = "OUTPUT", value_parser = parse_non_empty)]
        output: Option<String>,

        #[arg(long, value_enum)]
        mode: Option<WallpaperModeArg>,
    },

    Mode {
        #[arg(value_enum)]
        mode: WallpaperModeArg,
    },

    Next {
        #[arg(long, value_name = "OUTPUT", value_parser = parse_non_empty)]
        output: Option<String>,
    },

    Prev {
        #[arg(long, value_name = "OUTPUT", value_parser = parse_non_empty)]
        output: Option<String>,
    },

    Clear {
        #[arg(long, value_name = "OUTPUT", value_parser = parse_non_empty)]
        output: Option<String>,
    },

    Picker,
}

impl WallpaperSubcommand {
    #[must_use]
    pub fn to_request(&self) -> ControlRequest {
        let command = match self {
            Self::Get => WallpaperCommand::Get,
            Self::List { all } => WallpaperCommand::List { all: *all },
            Self::Set {
                path,
                fit,
                output,
                mode,
            } => WallpaperCommand::Set {
                path: path.clone(),
                fit: fit.map(|f| f.as_str().to_owned()),
                output: output.clone(),
                mode: mode.map(|m| m.as_str().to_owned()),
            },
            Self::Mode { mode } => WallpaperCommand::Mode {
                mode: mode.as_str().to_owned(),
            },
            Self::Next { output } => WallpaperCommand::Next {
                output: output.clone(),
            },
            Self::Prev { output } => WallpaperCommand::Prev {
                output: output.clone(),
            },
            Self::Clear { output } => WallpaperCommand::Clear {
                output: output.clone(),
            },
            Self::Picker => WallpaperCommand::Picker,
        };
        ControlRequest::Wallpaper { command }
    }
}

/// Subcommands under `kylverctl shell`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum ShellSubcommand {
    /// List shell panels registered by `kylver-shell`.
    List,

    /// Show a shell panel by stable panel ID.
    Show {
        /// Registered panel identifier (for example: `bar:DP-1`, `launcher`).
        #[arg(value_name = "ID", value_parser = parse_non_empty)]
        id: String,
    },

    /// Hide a shell panel by stable panel ID.
    Hide {
        /// Registered panel identifier.
        #[arg(value_name = "ID", value_parser = parse_non_empty)]
        id: String,
    },

    /// Toggle visibility of a shell panel by stable panel ID.
    Toggle {
        /// Registered panel identifier.
        #[arg(value_name = "ID", value_parser = parse_non_empty)]
        id: String,
    },

    /// Dispatch a target/action command to `kylver-shell`.
    Dispatch {
        /// Target component or panel identifier.
        #[arg(value_name = "TARGET", value_parser = parse_non_empty)]
        target: String,

        /// Action name to execute on `target`.
        #[arg(value_name = "ACTION", value_parser = parse_non_empty)]
        action: String,

        /// Optional positional arguments forwarded to the target action.
        #[arg(value_name = "ARGS")]
        args: Vec<String>,
    },

    /// Ask `kylver-shell` to reload its configuration and extensions.
    Reload,

    /// Reset any open shell supervisor circuit breaker and respawn `kylver-shell`.
    Restart {
        /// Return immediately once the restart request is queued instead of waiting for readiness.
        #[arg(long)]
        no_wait: bool,
    },
}

impl ShellSubcommand {
    /// Converts this shell subcommand into a [`ControlRequest`].
    #[must_use]
    pub fn to_request(&self) -> ControlRequest {
        match self {
            Self::List => ControlRequest::ShellList,
            Self::Show { id } => ControlRequest::ShellShow { id: id.clone() },
            Self::Hide { id } => ControlRequest::ShellHide { id: id.clone() },
            Self::Toggle { id } => ControlRequest::ShellToggle { id: id.clone() },
            Self::Dispatch {
                target,
                action,
                args,
            } => ControlRequest::ShellDispatch {
                target: target.clone(),
                action: action.clone(),
                args: args.clone(),
            },
            Self::Reload => ControlRequest::ShellReload,
            Self::Restart { no_wait } => ControlRequest::ShellRestart { wait: !no_wait },
        }
    }
}

/// Subcommands under `kylverctl workflow`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum WorkflowSubcommand {
    /// Reload `.luau` keybind/workflow plugins and `keybinds.toml` overrides from disk.
    Reload,
}

impl WorkflowSubcommand {
    /// Converts this workflow subcommand into a [`ControlRequest`].
    #[must_use]
    pub const fn to_request(&self) -> ControlRequest {
        match self {
            Self::Reload => ControlRequest::WorkflowReload,
        }
    }
}

/// Overlay initial mode argument for `kylverctl capture overlay --mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliOverlayMode {
    /// Screenshot capture mode.
    Screenshot,
    /// Video recording mode.
    Video,
}

impl From<CliOverlayMode> for CaptureOverlayMode {
    fn from(value: CliOverlayMode) -> Self {
        match value {
            CliOverlayMode::Screenshot => Self::Screenshot,
            CliOverlayMode::Video => Self::Video,
        }
    }
}

/// Audio source argument for `kylverctl capture record`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliAudioMode {
    /// No audio track.
    None,
    /// Desktop/system audio monitor.
    System,
    /// Microphone input.
    Mic,
    /// Both system audio and microphone mixed together.
    Both,
}

impl From<CliAudioMode> for CaptureAudioMode {
    fn from(value: CliAudioMode) -> Self {
        match value {
            CliAudioMode::None => Self::None,
            CliAudioMode::System => Self::System,
            CliAudioMode::Mic => Self::Mic,
            CliAudioMode::Both => Self::Both,
        }
    }
}

/// Parsed logical capture region (`X,Y,WxH` or `X,Y WxH`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedRegion {
    /// Left X offset in logical pixels.
    pub x: i32,
    /// Top Y offset in logical pixels.
    pub y: i32,
    /// Width in logical pixels.
    pub width: u32,
    /// Height in logical pixels.
    pub height: u32,
}

/// Parses a region specification in `X,Y,WxH` or `X,Y WxH` format (compatible with `slurp` output).
///
/// # Errors
/// Returns a human-readable error if the syntax is invalid or width/height is zero.
pub fn parse_capture_region(raw: &str) -> Result<ParsedRegion, String> {
    let trimmed = raw.trim();
    let Some((x_s, after_x)) = trimmed.split_once(',') else {
        return Err(format!(
            "invalid region `{raw}`: expected `X,Y,WxH` or `X,Y WxH`"
        ));
    };
    let after_x = after_x.trim_start();
    let Some((y_s, wh_s)) = after_x
        .split_once(',')
        .or_else(|| after_x.split_once(char::is_whitespace))
    else {
        return Err(format!(
            "invalid region `{raw}`: expected `X,Y,WxH` or `X,Y WxH`"
        ));
    };

    let x: i32 = x_s
        .trim()
        .parse()
        .map_err(|_| format!("invalid region X coordinate in `{raw}`"))?;
    let y: i32 = y_s
        .trim()
        .parse()
        .map_err(|_| format!("invalid region Y coordinate in `{raw}`"))?;
    let (width, height) = parse_wh(wh_s.trim(), raw)?;
    Ok(ParsedRegion {
        x,
        y,
        width,
        height,
    })
}

fn parse_wh(part: &str, raw: &str) -> Result<(u32, u32), String> {
    let Some((w_s, h_s)) = part.split_once(['x', 'X']) else {
        return Err(format!("invalid region size `{part}` in `{raw}`"));
    };
    let w: u32 = w_s
        .trim()
        .parse()
        .map_err(|_| format!("invalid region width in `{raw}`"))?;
    let h: u32 = h_s
        .trim()
        .parse()
        .map_err(|_| format!("invalid region height in `{raw}`"))?;
    if w == 0 || h == 0 {
        return Err(format!(
            "region width and height must be positive in `{raw}`"
        ));
    }
    Ok((w, h))
}

fn resolve_cli_capture_target(region: Option<ParsedRegion>, window: Option<u64>) -> CaptureTarget {
    if let Some(r) = region {
        CaptureTarget::Region {
            x: r.x,
            y: r.y,
            width: r.width,
            height: r.height,
        }
    } else if let Some(id) = window {
        CaptureTarget::Window { id }
    } else {
        CaptureTarget::FullScreen
    }
}

/// Subcommands under `kylverctl capture`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum CaptureSubcommand {
    /// Open the interactive Rune capture selection overlay on `kylver-shell`.
    Overlay {
        /// Initial capture mode (`screenshot` or `video`).
        #[arg(long, value_enum)]
        mode: Option<CliOverlayMode>,
    },

    /// Capture a PNG screenshot natively from the compositor.
    Screenshot {
        /// Capture a logical rectangle (`X,Y,WxH` or `slurp`-style `X,Y WxH`).
        #[arg(long, value_name = "GEOMETRY", value_parser = parse_capture_region, conflicts_with = "window")]
        region: Option<ParsedRegion>,

        /// Capture a specific managed window by compositor window ID.
        #[arg(long, value_name = "ID", conflicts_with = "region")]
        window: Option<u64>,

        /// Include the pointer cursor in the captured screenshot.
        #[arg(long, default_value_t = false)]
        cursor: bool,

        /// Skip copying the saved PNG to the Wayland clipboard via `wl-copy`.
        #[arg(long, default_value_t = false)]
        no_clipboard: bool,

        /// Explicit output PNG file path.
        #[arg(long, short = 'o', value_name = "PATH", value_parser = parse_non_empty)]
        output: Option<String>,

        /// Open the saved screenshot in the configured annotator.
        #[arg(long, default_value_t = false)]
        annotate: bool,
    },

    /// Start, stop, or toggle hardware-accelerated compositor screen recording.
    Record {
        /// Recording subcommand.
        #[command(subcommand)]
        command: RecordSubcommand,
    },

    /// Query live capture and screen recording status.
    Status,
}

impl CaptureSubcommand {
    /// Converts this capture subcommand into a [`ControlRequest`].
    #[must_use]
    pub fn to_request(&self) -> ControlRequest {
        let action = match self {
            Self::Overlay { mode } => CaptureAction::Overlay {
                mode: mode.map(Into::into),
            },
            Self::Screenshot {
                region,
                window,
                cursor,
                no_clipboard,
                output,
                annotate,
            } => CaptureAction::Screenshot {
                target: resolve_cli_capture_target(*region, *window),
                include_cursor: *cursor,
                copy_to_clipboard: !*no_clipboard,
                save_path: output.clone(),
                annotate: *annotate,
            },
            Self::Record { command } => command.to_action(),
            Self::Status => CaptureAction::Status,
        };
        ControlRequest::Capture { action }
    }
}

/// Subcommands under `kylverctl lock`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum LockSubcommand {
    /// Lock the session immediately.
    Lock,

    /// Query live session lock phase, readiness, and DPMS status.
    Status,

    /// Wake sleeping displays from DPMS off without unlocking the session.
    Wake,
}

impl LockSubcommand {
    /// Converts this lock subcommand into a [`ControlRequest`].
    #[must_use]
    pub const fn to_request(&self) -> ControlRequest {
        let action = match self {
            Self::Lock => LockAction::Lock,
            Self::Status => LockAction::Status,
            Self::Wake => LockAction::Wake,
        };
        ControlRequest::Lock { action }
    }
}

/// Subcommands under `kylverctl dpms`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum DpmsSubcommand {
    /// Power display output(s) on.
    On,

    /// Power display output(s) off.
    Off,

    /// Toggle current display power state.
    Toggle,

    /// Query current display power (DPMS) status.
    Status,
}

impl DpmsSubcommand {
    /// Converts this DPMS subcommand and optional target connector name into a [`ControlRequest`].
    #[must_use]
    pub fn to_request(&self, output: Option<String>) -> ControlRequest {
        let action = match self {
            Self::On => DpmsAction::On,
            Self::Off => DpmsAction::Off,
            Self::Toggle => DpmsAction::Toggle,
            Self::Status => DpmsAction::Status,
        };
        ControlRequest::Dpms { action, output }
    }
}

/// Theme tone / contrast CLI argument for `kylverctl sync tone`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SyncToneArg {
    /// Unmodified base theme tokens and derived ramps.
    Default,
    /// Deeper surface luminance ramp while preserving elevation steps and WCAG contrast.
    Darker,
    /// Lifted, softer surface luminance ramp while keeping WCAG AA legibility intact.
    Lighter,
    /// High-contrast separation meeting elevated WCAG floors.
    Contrast,
    /// Clear a per-target tone override and inherit the global tone (requires `--target`).
    Inherit,
}

impl From<SyncToneArg> for SyncToneOverride {
    fn from(value: SyncToneArg) -> Self {
        match value {
            SyncToneArg::Default => Self::Default,
            SyncToneArg::Darker => Self::Darker,
            SyncToneArg::Lighter => Self::Lighter,
            SyncToneArg::Contrast => Self::Contrast,
            SyncToneArg::Inherit => Self::Inherit,
        }
    }
}

/// Subcommands under `kylverctl sync`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum SyncSubcommand {
    /// List all discovered external sync targets, modes, tones, and detection states.
    List,

    /// Show global sync status, active tone, context hash, and per-target reconciliation states.
    Status,

    /// Set the global theme tone/contrast modifier or set/clear a per-target override.
    Tone {
        /// Tone value (`default`, `darker`, `lighter`, `contrast`, or `inherit` with `--target`).
        #[arg(value_enum, requires_if("inherit", "target"))]
        tone: SyncToneArg,

        /// Optional target plugin ID to override instead of changing the global tone.
        #[arg(long, value_name = "ID", value_parser = parse_non_empty)]
        target: Option<String>,
    },

    /// Run sync reducers in dry-run mode and display unified diffs without touching disk.
    Preview {
        /// Optional target plugin ID (previews all active targets when omitted).
        #[arg(value_name = "TARGET", value_parser = parse_non_empty)]
        target: Option<String>,
    },

    /// Execute external app sync immediately for all active targets or one target.
    Run {
        /// Optional target plugin ID (syncs all active targets when omitted).
        #[arg(value_name = "TARGET", value_parser = parse_non_empty)]
        target: Option<String>,

        /// Overwrite conflicting Kylver-owned files instead of pausing with conflict status.
        #[arg(long, default_value_t = false)]
        force: bool,
    },

    /// Force-enable a sync target in `sync.toml` and reconcile.
    Enable {
        /// Target plugin ID (for example: `kylver.kitty`).
        #[arg(value_name = "TARGET", value_parser = parse_non_empty)]
        target: String,
    },

    /// Disable a sync target in `sync.toml`.
    Disable {
        /// Target plugin ID (for example: `kylver.zed`).
        #[arg(value_name = "TARGET", value_parser = parse_non_empty)]
        target: String,
    },

    /// Set a sync target back to automatic host-detection mode in `sync.toml` and reconcile.
    Auto {
        /// Target plugin ID (for example: `kylver.kitty`).
        #[arg(value_name = "TARGET", value_parser = parse_non_empty)]
        target: String,
    },

    /// Update a single per-target plugin setting validated against `[[settings_schema]]`.
    Set {
        /// Target plugin ID.
        #[arg(value_name = "TARGET", value_parser = parse_non_empty)]
        target: String,

        /// Setting key declared in the target manifest's `[[settings_schema]]`.
        #[arg(value_name = "KEY", value_parser = parse_non_empty)]
        key: String,

        /// Setting value (parsed as JSON first so `true`, `0.85`, `42`, `["a","b"]` stay typed,
        /// falling back to a string for bare values).
        #[arg(
            value_name = "VALUE",
            allow_hyphen_values = true,
            value_parser = parse_sync_setting_value
        )]
        value: serde_json::Value,
    },

    /// Reset all user setting overrides for a target back to manifest `[defaults]`.
    Reset {
        /// Target plugin ID whose settings should be reset.
        #[arg(value_name = "TARGET", value_parser = parse_non_empty)]
        target: String,
    },

    /// Cleanly undo all Kylver-managed changes for a target using the state ledger and backups.
    Revert {
        /// Target plugin ID to revert.
        #[arg(value_name = "TARGET", value_parser = parse_non_empty)]
        target: String,

        /// Discard post-sync edits and restore original backups or delete created files.
        #[arg(long, conflicts_with = "keep")]
        force: bool,

        /// Keep current files on disk and stop tracking the target in the ledger.
        #[arg(long, conflicts_with = "force")]
        keep: bool,
    },

    /// Re-discover sync manifests, reducers, and templates from disk.
    Reload,
}

impl SyncSubcommand {
    /// Converts this sync subcommand into a [`ControlRequest`].
    #[must_use]
    pub fn to_request(&self) -> ControlRequest {
        let command = match self {
            Self::List => SyncCommand::List,
            Self::Status => SyncCommand::Status,
            Self::Tone { tone, target } => SyncCommand::SetTone {
                target: target.clone(),
                tone: (*tone).into(),
            },
            Self::Preview { target } => SyncCommand::Preview {
                target: target.clone(),
            },
            Self::Run { target, force } => SyncCommand::Run {
                target: target.clone(),
                force: *force,
            },
            Self::Enable { target } => SyncCommand::SetMode {
                target: target.clone(),
                mode: SyncTargetMode::Enabled,
            },
            Self::Disable { target } => SyncCommand::SetMode {
                target: target.clone(),
                mode: SyncTargetMode::Disabled,
            },
            Self::Auto { target } => SyncCommand::SetMode {
                target: target.clone(),
                mode: SyncTargetMode::Auto,
            },
            Self::Set { target, key, value } => SyncCommand::SetSetting {
                target: target.clone(),
                key: key.clone(),
                value: value.clone(),
            },
            Self::Reset { target } => SyncCommand::ResetSettings {
                target: target.clone(),
            },
            Self::Revert {
                target,
                force,
                keep,
            } => SyncCommand::Revert {
                target: target.clone(),
                mode: if *force {
                    SyncRevertMode::Force
                } else if *keep {
                    SyncRevertMode::Keep
                } else {
                    SyncRevertMode::Safe
                },
            },
            Self::Reload => SyncCommand::Reload,
        };
        ControlRequest::Sync { command }
    }
}

/// Parses a `kylverctl sync set <target> <key> <value>` value as JSON first (preserving booleans,
/// numbers, arrays, objects, and `null`), falling back to a raw JSON string for bare values.
///
/// # Errors
/// This parser never fails; the [`Result`] signature satisfies `clap`'s `value_parser` contract.
pub fn parse_sync_setting_value(raw: &str) -> Result<serde_json::Value, std::convert::Infallible> {
    Ok(serde_json::from_str(raw).unwrap_or_else(|_| serde_json::Value::String(raw.to_owned())))
}

/// Subcommands under `kylverctl capture record`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum RecordSubcommand {
    /// Start recording the screen, a region, or a specific window to MP4.
    Start {
        /// Record a logical rectangle (`X,Y,WxH` or `X,Y WxH`).
        #[arg(long, value_name = "GEOMETRY", value_parser = parse_capture_region, conflicts_with = "window")]
        region: Option<ParsedRegion>,

        /// Record a specific managed window by compositor window ID.
        #[arg(long, value_name = "ID", conflicts_with = "region")]
        window: Option<u64>,

        /// Omit the pointer cursor from the recorded video.
        #[arg(long, default_value_t = false)]
        no_cursor: bool,

        /// Audio source to include (`none`, `system`, `mic`, `both`).
        #[arg(long, value_enum, default_value_t = CliAudioMode::None)]
        audio: CliAudioMode,

        /// Target frame rate (`10..=120`).
        #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u32).range(10..=120))]
        fps: u32,

        /// Explicit output MP4 file path.
        #[arg(long, short = 'o', value_name = "PATH", value_parser = parse_non_empty)]
        output: Option<String>,
    },

    /// Stop the active screen recording and finalize the MP4 container.
    Stop,

    /// Stop recording if active, otherwise start recording with the given options.
    Toggle {
        /// Record a logical rectangle (`X,Y,WxH` or `X,Y WxH`).
        #[arg(long, value_name = "GEOMETRY", value_parser = parse_capture_region, conflicts_with = "window")]
        region: Option<ParsedRegion>,

        /// Record a specific managed window by compositor window ID.
        #[arg(long, value_name = "ID", conflicts_with = "region")]
        window: Option<u64>,

        /// Omit the pointer cursor from the recorded video.
        #[arg(long, default_value_t = false)]
        no_cursor: bool,

        /// Audio source to include (`none`, `system`, `mic`, `both`).
        #[arg(long, value_enum, default_value_t = CliAudioMode::None)]
        audio: CliAudioMode,

        /// Target frame rate (`10..=120`).
        #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u32).range(10..=120))]
        fps: u32,
    },
}

impl RecordSubcommand {
    /// Converts this record subcommand into a [`CaptureAction`].
    #[must_use]
    pub fn to_action(&self) -> CaptureAction {
        match self {
            Self::Start {
                region,
                window,
                no_cursor,
                audio,
                fps,
                output,
            } => CaptureAction::RecordStart {
                target: resolve_cli_capture_target(*region, *window),
                include_cursor: !*no_cursor,
                audio: (*audio).into(),
                fps: *fps,
                save_path: output.clone(),
            },
            Self::Stop => CaptureAction::RecordStop,
            Self::Toggle {
                region,
                window,
                no_cursor,
                audio,
                fps,
            } => CaptureAction::RecordToggle {
                target: resolve_cli_capture_target(*region, *window),
                include_cursor: !*no_cursor,
                audio: (*audio).into(),
                fps: *fps,
            },
        }
    }
}

/// Parses and validates a `0..=200` parametric roundness percentage string (accepting an optional
/// trailing `%`).
///
/// # Errors
/// Returns a human-readable validation error if `raw` is not an integer in `0..=200`.
pub fn parse_roundness_percent(raw: &str) -> Result<u16, String> {
    let trimmed = raw.trim();
    let numeric = trimmed.strip_suffix('%').unwrap_or(trimmed).trim();
    if numeric.is_empty() {
        return Err(format!(
            "invalid roundness `{raw}`: expected an integer percentage in {MIN_ROUNDNESS_PERCENT}..={MAX_ROUNDNESS_PERCENT}"
        ));
    }

    let percent: u16 = numeric.parse().map_err(|_| {
        format!(
            "invalid roundness `{raw}`: expected an integer percentage in {MIN_ROUNDNESS_PERCENT}..={MAX_ROUNDNESS_PERCENT}"
        )
    })?;

    if !(MIN_ROUNDNESS_PERCENT..=MAX_ROUNDNESS_PERCENT).contains(&percent) {
        return Err(format!(
            "roundness `{percent}` is out of range: expected {MIN_ROUNDNESS_PERCENT}..={MAX_ROUNDNESS_PERCENT}%"
        ));
    }

    let multiplier = roundness_percent_to_multiplier(percent);
    debug_assert!((MIN_ROUNDNESS..=MAX_ROUNDNESS).contains(&multiplier));

    Ok(percent)
}

/// Converts a `0..=200` percentage into the canonical `[0.0, 2.0]` roundness multiplier defined
/// by `kylver-tokens`.
#[must_use]
pub fn roundness_percent_to_multiplier(percent: u16) -> f32 {
    clamp_roundness(SemanticTokens::roundness_from_percent(percent))
}

fn parse_non_empty(raw: &str) -> Result<String, String> {
    if raw.trim().is_empty() {
        return Err("value must not be empty".to_owned());
    }
    Ok(raw.to_owned())
}

fn parse_socket_path(raw: &str) -> Result<PathBuf, String> {
    if raw.trim().is_empty() {
        return Err("--socket path must not be empty".to_owned());
    }
    Ok(PathBuf::from(raw))
}

#[cfg(test)]
mod tests;
