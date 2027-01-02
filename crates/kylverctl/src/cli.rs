// SPDX-License-Identifier: MIT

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

pub const MIN_ROUNDNESS_PERCENT: u16 = 0;

pub const MAX_ROUNDNESS_PERCENT: u16 = 200;

#[derive(Debug, Clone, PartialEq, Parser)]
#[command(
    name = "kylverctl",
    version,
    about = "Native Rust control CLI for kylver-de",
    long_about = "Send JSON-line control commands to a running `kylver` compositor over its Unix domain socket."
)]
pub struct Cli {
    #[arg(
        long,
        global = true,
        value_name = "PATH",
        value_parser = parse_socket_path
    )]
    pub socket: Option<PathBuf>,

    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Command,
}

impl Cli {
    #[must_use]
    pub fn socket_path(&self) -> PathBuf {
        self.socket.clone().unwrap_or_else(default_socket_path)
    }

    #[must_use]
    pub fn to_request(&self) -> Option<ControlRequest> {
        self.command.to_request()
    }
}

#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum Command {
    Ping,

    Status,

    Workspace {
        #[arg(value_name = "ID", value_parser = clap::value_parser!(u32).range(1..))]
        id: u32,
        #[arg(long, value_name = "NAME", value_parser = parse_non_empty)]
        output: Option<String>,
    },

    Layout {
        #[command(subcommand)]
        command: LayoutSubcommand,
    },

    Overview {
        #[command(subcommand)]
        command: OverviewSubcommand,
    },

    Window {
        #[command(subcommand)]
        command: WindowSubcommand,
    },

    Windows,

    Layers,

    Launcher {
        #[command(subcommand)]
        command: LauncherSubcommand,
    },

    Bar {
        #[command(subcommand)]
        command: BarSubcommand,
    },

    Theme {
        #[command(subcommand)]
        command: ThemeSubcommand,
    },

    Decoration {
        #[command(subcommand)]
        command: DecorationSubcommand,
    },

    Wallpaper {
        #[command(subcommand)]
        command: Option<WallpaperSubcommand>,
    },

    Monitor {
        #[command(subcommand)]
        command: MonitorSubcommand,
    },

    NightLight {
        #[command(subcommand)]
        command: NightLightSubcommand,
    },

    Hdr {
        #[command(subcommand)]
        command: HdrSubcommand,
    },

    Rules {
        #[command(subcommand)]
        command: RulesSubcommand,
    },

    Shell {
        #[command(subcommand)]
        command: ShellSubcommand,
    },

    Settings {
        #[arg(value_name = "PAGE", value_parser = parse_non_empty)]
        page: Option<String>,
    },

    Workflow {
        #[command(subcommand)]
        command: WorkflowSubcommand,
    },

    Capture {
        #[command(subcommand)]
        command: CaptureSubcommand,
    },

    Lock {
        #[command(subcommand)]
        command: Option<LockSubcommand>,
    },

    Dpms {
        #[arg(long, global = true, value_name = "NAME", value_parser = parse_non_empty)]
        output: Option<String>,

        #[command(subcommand)]
        command: DpmsSubcommand,
    },

    Input {
        #[command(subcommand)]
        command: InputSubcommand,
    },

    Sync {
        #[command(subcommand)]
        command: SyncSubcommand,
    },

    #[command(about = "Launch a command on the primary or discrete GPU")]
    Launch(crate::launch::LaunchOptions),

    Quit,

    #[command(about = "Drive a broker or private test driver through the automation protocol")]
    Drive(crate::drive::Options),

    Plugin {
        #[command(subcommand)]
        command: crate::plugin::PluginSubcommand,
    },

    Doctor {
        #[arg(long, help = "Check only automation readiness through the broker")]
        automation: bool,
        #[arg(long, default_value_t = false)]
        strict: bool,
    },

    #[command(about = "Inspect install source, check cached update status, or apply updates")]
    Update {
        #[command(subcommand)]
        command: crate::update::UpdateSubcommand,
    },

    #[command(about = "Detect, configure, or restore greetd/SDDM login manager setup")]
    LoginManager(crate::login_manager::LoginManagerArgs),
}

impl Command {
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
            Self::Layers => ControlRequest::Layers,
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
            Self::Shell { command } => return command.to_request(),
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
            Self::Launch(_)
            | Self::Doctor { .. }
            | Self::Drive(_)
            | Self::Plugin { .. }
            | Self::Update { .. }
            | Self::LoginManager(_) => {
                return None;
            }
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutArg {
    pub key: String,
    pub value: serde_json::Value,
}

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

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum LayoutSubcommand {
    Get {
        #[arg(long, value_name = "NAME", value_parser = parse_non_empty)]
        output: Option<String>,
    },

    Set {
        #[arg(value_name = "ID", value_parser = parse_non_empty)]
        id: String,
        #[arg(long, value_name = "NAME", value_parser = parse_non_empty)]
        output: Option<String>,
    },

    Cycle {
        #[arg(long, value_name = "NAME", value_parser = parse_non_empty)]
        output: Option<String>,
    },

    List,

    Reload,

    Cmd {
        #[arg(value_name = "COMMAND", value_parser = parse_non_empty)]
        command: String,

        #[arg(long, value_name = "NAME", value_parser = parse_non_empty)]
        output: Option<String>,

        #[arg(value_name = "KEY=VALUE", value_parser = parse_layout_arg)]
        args: Vec<LayoutArg>,
    },
}

impl LayoutSubcommand {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliDirection {
    Left,
    Right,
    Up,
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

#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum OverviewSubcommand {
    Toggle,

    Open,

    Close {
        #[arg(long, default_value_t = false)]
        cancel: bool,
    },

    ConfirmPull,

    Move {
        #[arg(value_enum)]
        direction: CliDirection,
    },

    JumpSection {
        #[arg(allow_hyphen_values = true, value_name = "DELTA")]
        delta: i32,
    },

    Scroll {
        #[arg(allow_hyphen_values = true, value_name = "DELTA_Y", value_parser = parse_finite_f32)]
        delta_y: f32,
    },

    Filter {
        #[arg(value_name = "QUERY", default_value = "")]
        query: String,
    },
}

impl OverviewSubcommand {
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

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum WindowSubcommand {
    List,

    Focus {
        #[arg(value_name = "ID")]
        id: u64,
    },

    Close {
        #[arg(value_name = "ID")]
        id: Option<u64>,
    },

    Float {
        #[arg(value_name = "ID")]
        id: Option<u64>,
    },

    Minimize {
        #[arg(value_name = "ID")]
        id: Option<u64>,
    },

    Restore {
        #[arg(value_name = "ID")]
        id: Option<u64>,
    },

    Stash {
        #[arg(value_name = "ID")]
        id: Option<u64>,
    },

    Unstash {
        #[arg(value_name = "ID")]
        id: Option<u64>,
    },
}

impl WindowSubcommand {
    #[must_use]
    pub fn to_request(&self) -> ControlRequest {
        match self {
            Self::List => ControlRequest::WindowList,
            Self::Focus { id } => ControlRequest::WindowFocus { id: *id },
            Self::Close { id } => ControlRequest::WindowClose { id: *id },
            Self::Float { id } => ControlRequest::WindowToggleFloat { id: *id },
            Self::Minimize { id } => ControlRequest::MinimizeWindow { id: *id },
            Self::Restore { id } => ControlRequest::RestoreWindow { id: *id },
            Self::Stash { id } => ControlRequest::StashWindow { id: *id },
            Self::Unstash { id } => ControlRequest::UnstashWindow { id: *id },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum LauncherSubcommand {
    Toggle {
        #[arg(value_name = "ROUTE", value_parser = parse_non_empty)]
        route: Option<String>,
    },

    Show {
        #[arg(value_name = "ROUTE", value_parser = parse_non_empty)]
        route: Option<String>,
    },

    Close,

    Refresh,

    Pin {
        #[arg(value_name = "ID", value_parser = parse_non_empty)]
        id: String,
    },

    Unpin {
        #[arg(value_name = "ID", value_parser = parse_non_empty)]
        id: String,
    },
}

impl LauncherSubcommand {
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

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum BarSubcommand {
    Show,

    Hide,

    Toggle,
}

impl BarSubcommand {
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

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum ThemeSubcommand {
    Get,

    List,

    Reload,

    Set {
        #[arg(value_name = "NAME", value_parser = parse_non_empty)]
        name: String,
    },

    Roundness {
        #[arg(value_name = "PERCENT", value_parser = parse_roundness_percent)]
        percent: u16,
    },
}

impl ThemeSubcommand {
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

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum DecorationSubcommand {
    Get,

    List,

    Set {
        #[arg(value_name = "ID", value_parser = parse_non_empty)]
        id: String,
    },

    Reload,
}

impl DecorationSubcommand {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum WallpaperFitArg {
    Cover,
    Contain,
    Stretch,
    Center,
}

impl WallpaperFitArg {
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

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum ShellSubcommand {
    List,

    Show {
        #[arg(value_name = "ID", value_parser = parse_non_empty)]
        id: String,
    },

    Hide {
        #[arg(value_name = "ID", value_parser = parse_non_empty)]
        id: String,
    },

    Toggle {
        #[arg(value_name = "ID", value_parser = parse_non_empty)]
        id: String,
    },

    Dispatch {
        #[arg(value_name = "TARGET", value_parser = parse_non_empty)]
        target: String,

        #[arg(value_name = "ACTION", value_parser = parse_non_empty)]
        action: String,

        #[arg(value_name = "ARGS")]
        args: Vec<String>,
    },

    Reload,

    Restart {
        #[arg(long)]
        no_wait: bool,
    },

    Status,

    Enable,

    Disable,
}

impl ShellSubcommand {
    #[must_use]
    pub fn to_request(&self) -> Option<ControlRequest> {
        Some(match self {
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
            Self::Status | Self::Enable | Self::Disable => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum WorkflowSubcommand {
    Reload,
}

impl WorkflowSubcommand {
    #[must_use]
    pub const fn to_request(&self) -> ControlRequest {
        match self {
            Self::Reload => ControlRequest::WorkflowReload,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliOverlayMode {
    Screenshot,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliAudioMode {
    None,
    System,
    Mic,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedRegion {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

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

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum CaptureSubcommand {
    Overlay {
        #[arg(long, value_enum)]
        mode: Option<CliOverlayMode>,
    },

    Screenshot {
        #[arg(long, value_name = "GEOMETRY", value_parser = parse_capture_region, conflicts_with = "window")]
        region: Option<ParsedRegion>,

        #[arg(long, value_name = "ID", conflicts_with = "region")]
        window: Option<u64>,

        #[arg(long, default_value_t = false)]
        cursor: bool,

        #[arg(long, default_value_t = false)]
        no_clipboard: bool,

        #[arg(long, short = 'o', value_name = "PATH", value_parser = parse_non_empty)]
        output: Option<String>,

        #[arg(long, default_value_t = false)]
        annotate: bool,
    },

    Record {
        #[command(subcommand)]
        command: RecordSubcommand,
    },

    Status,
}

impl CaptureSubcommand {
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

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum LockSubcommand {
    Lock,

    Status,

    Wake,
}

impl LockSubcommand {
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

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum DpmsSubcommand {
    On,

    Off,

    Toggle,

    Status,
}

impl DpmsSubcommand {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SyncToneArg {
    Default,
    Darker,
    Lighter,
    Contrast,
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

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum SyncSubcommand {
    List,

    Status,

    Tone {
        #[arg(value_enum, requires_if("inherit", "target"))]
        tone: SyncToneArg,

        #[arg(long, value_name = "ID", value_parser = parse_non_empty)]
        target: Option<String>,
    },

    Preview {
        #[arg(value_name = "TARGET", value_parser = parse_non_empty)]
        target: Option<String>,
    },

    Run {
        #[arg(value_name = "TARGET", value_parser = parse_non_empty)]
        target: Option<String>,

        #[arg(long, default_value_t = false)]
        force: bool,
    },

    Enable {
        #[arg(value_name = "TARGET", value_parser = parse_non_empty)]
        target: String,
    },

    Disable {
        #[arg(value_name = "TARGET", value_parser = parse_non_empty)]
        target: String,
    },

    Auto {
        #[arg(value_name = "TARGET", value_parser = parse_non_empty)]
        target: String,
    },

    Set {
        #[arg(value_name = "TARGET", value_parser = parse_non_empty)]
        target: String,

        #[arg(value_name = "KEY", value_parser = parse_non_empty)]
        key: String,

        #[arg(
            value_name = "VALUE",
            allow_hyphen_values = true,
            value_parser = parse_sync_setting_value
        )]
        value: serde_json::Value,
    },

    Reset {
        #[arg(value_name = "TARGET", value_parser = parse_non_empty)]
        target: String,
    },

    Revert {
        #[arg(value_name = "TARGET", value_parser = parse_non_empty)]
        target: String,

        #[arg(long, conflicts_with = "keep")]
        force: bool,

        #[arg(long, conflicts_with = "force")]
        keep: bool,
    },

    Reload,
}

impl SyncSubcommand {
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

pub fn parse_sync_setting_value(raw: &str) -> Result<serde_json::Value, std::convert::Infallible> {
    Ok(serde_json::from_str(raw).unwrap_or_else(|_| serde_json::Value::String(raw.to_owned())))
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum RecordSubcommand {
    Start {
        #[arg(long, value_name = "GEOMETRY", value_parser = parse_capture_region, conflicts_with = "window")]
        region: Option<ParsedRegion>,

        #[arg(long, value_name = "ID", conflicts_with = "region")]
        window: Option<u64>,

        #[arg(long, default_value_t = false)]
        no_cursor: bool,

        #[arg(long, value_enum, default_value_t = CliAudioMode::None)]
        audio: CliAudioMode,

        #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u32).range(10..=120))]
        fps: u32,

        #[arg(long, short = 'o', value_name = "PATH", value_parser = parse_non_empty)]
        output: Option<String>,
    },

    Stop,

    Toggle {
        #[arg(long, value_name = "GEOMETRY", value_parser = parse_capture_region, conflicts_with = "window")]
        region: Option<ParsedRegion>,

        #[arg(long, value_name = "ID", conflicts_with = "region")]
        window: Option<u64>,

        #[arg(long, default_value_t = false)]
        no_cursor: bool,

        #[arg(long, value_enum, default_value_t = CliAudioMode::None)]
        audio: CliAudioMode,

        #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u32).range(10..=120))]
        fps: u32,
    },
}

impl RecordSubcommand {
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
