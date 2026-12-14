//! `clap`-derived CLI definition and [`ControlRequest`] translation for `kylverctl`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use clap::{ArgAction, Parser, Subcommand, ValueEnum};
use kylver_protocol::ipc::{
    BarAction, CaptureAction, CaptureAudioMode, CaptureOverlayMode, CaptureTarget, ControlRequest,
    DecorationCommand, Direction, DpmsAction, InputCommand, LauncherAction, LockAction,
    MonitorCommand, NightLightCommand, OverviewAction, SyncCommand, SyncTargetMode,
    SyncToneOverride, TearingPolicy, ThemeCommand, WallpaperCommand, default_socket_path,
};
use kylver_tokens::{
    AccelProfile, ClickMethod, MAX_ACCEL_SPEED, MAX_CURSOR_SIZE, MAX_REPEAT_DELAY_MS,
    MAX_REPEAT_RATE, MAX_ROUNDNESS, MAX_SCROLL_FACTOR, MIN_ACCEL_SPEED, MIN_CURSOR_SIZE,
    MIN_REPEAT_DELAY_MS, MIN_REPEAT_RATE, MIN_ROUNDNESS, MIN_SCROLL_FACTOR, ScrollMethod,
    SemanticTokens, TapButtonMap, clamp_roundness,
};

/// Minimum valid parametric roundness percentage (`0%`, square corners).
pub const MIN_ROUNDNESS_PERCENT: u16 = 0;

/// Maximum valid parametric roundness percentage (`200%`, double base radius).
pub const MAX_ROUNDNESS_PERCENT: u16 = 200;

/// Minimum supported Night Light color temperature in Kelvin.
pub const MIN_NIGHT_LIGHT_TEMP_K: u32 = 1700;

/// Maximum supported Night Light color temperature in Kelvin.
pub const MAX_NIGHT_LIGHT_TEMP_K: u32 = 6500;

/// Native control CLI for the `kylver` Wayland compositor and `kylver-shell`.
#[derive(Debug, Clone, PartialEq, Parser)]
#[command(
    name = "kylverctl",
    version,
    about = "Native Rust control CLI for kylver-de",
    long_about = "Send JSON-line control commands to a running `kylver` compositor over its Unix domain socket."
)]
pub struct Cli {
    /// Override the compositor control socket path (defaults to `$KYLVER_SOCKET` or `$XDG_RUNTIME_DIR/kylver-<WAYLAND_DISPLAY>.sock`).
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
        /// Wallpaper action to run.
        #[command(subcommand)]
        command: WallpaperSubcommand,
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

    /// Run local environment, asset, packaging, hardware, and live compositor diagnostics.
    Doctor {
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
            Self::Workspace { id } => ControlRequest::SwitchWorkspace { id: *id },
            Self::Layout { command } => command.to_request(),
            Self::Overview { command } => command.to_request(),
            Self::Window { command } => command.to_request(),
            Self::Windows => ControlRequest::WindowList,
            Self::Launcher { command } => command.to_request(),
            Self::Bar { command } => command.to_request(),
            Self::Theme { command } => command.to_request(),
            Self::Decoration { command } => command.to_request(),
            Self::Wallpaper { command } => command.to_request(),
            Self::Monitor { command } => command.to_request(),
            Self::NightLight { command } => command.to_request(),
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
            Self::Doctor { .. } => return None,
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
        "true" => return serde_json::Value::Bool(true),
        "false" => return serde_json::Value::Bool(false),
        _ => {}
    }

    // Preserve leading `+` strings (e.g. `+100` or `+10%`) so relative size specs are never
    // collapsed into unsigned absolute pixel integers.
    if !raw.starts_with('+') {
        if let Ok(int_val) = raw.parse::<i64>() {
            return serde_json::Value::Number(int_val.into());
        }
        if let Ok(float_val) = raw.parse::<f64>()
            && float_val.is_finite()
            && let Some(num) = serde_json::Number::from_f64(float_val)
        {
            return serde_json::Value::Number(num);
        }
    }

    serde_json::Value::String(raw.to_owned())
}

/// Subcommands under `kylverctl layout`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum LayoutSubcommand {
    /// Print the active workspace's layout plugin ID.
    Get,

    /// Set the active workspace to a named layout plugin.
    Set {
        /// Layout plugin ID (for example: `master`, `dwindle`, `scroll`, `floating`).
        #[arg(value_name = "ID", value_parser = parse_non_empty)]
        id: String,
    },

    /// Cycle the active workspace to the next registered layout plugin.
    Cycle,

    /// List all registered layout plugins.
    List,

    /// Dispatch a named layout command with optional `key=value` arguments to the active layout.
    Cmd {
        /// Layout command name (for example: `set_column_width`, `maximize_column`).
        #[arg(value_name = "COMMAND", value_parser = parse_non_empty)]
        command: String,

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
            Self::Get => ControlRequest::LayoutGet,
            Self::Set { id } => ControlRequest::LayoutSet { id: id.clone() },
            Self::Cycle => ControlRequest::LayoutCycle,
            Self::List => ControlRequest::LayoutList,
            Self::Cmd { command, args } => ControlRequest::LayoutCommand {
                command: command.clone(),
                args: args
                    .iter()
                    .map(|arg| (arg.key.clone(), arg.value.clone()))
                    .collect::<BTreeMap<_, _>>(),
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

/// Subcommands under `kylverctl wallpaper`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum WallpaperSubcommand {
    /// Print the active wallpaper path and fit mode.
    Get,

    /// List discovered Kylver wallpapers (`~/.config/kylver/wallpapers`, `~/Pictures/Wallpapers`).
    List {
        /// Include wallpapers from other theme subdirectories as well.
        #[arg(long)]
        all: bool,
    },

    /// Set the active theme's desktop wallpaper to an image file.
    Set {
        /// Path to a PNG, JPEG, WebP, BMP, or GIF image.
        #[arg(value_name = "PATH", value_parser = parse_non_empty)]
        path: String,

        /// Scaling/alignment fit mode (`cover`, `contain`, `stretch`, `center`).
        #[arg(long, value_enum)]
        fit: Option<WallpaperFitArg>,
    },

    /// Cycle to the next discovered wallpaper.
    Next,

    /// Cycle to the previous discovered wallpaper.
    Prev,

    /// Clear the active theme's wallpaper back to the solid theme backdrop.
    Clear,

    /// Open or toggle the interactive `kylver-shell` wallpaper picker modal.
    Picker,
}

impl WallpaperSubcommand {
    /// Converts this wallpaper subcommand into a [`ControlRequest`].
    #[must_use]
    pub fn to_request(&self) -> ControlRequest {
        let command = match self {
            Self::Get => WallpaperCommand::Get,
            Self::List { all } => WallpaperCommand::List { all: *all },
            Self::Set { path, fit } => WallpaperCommand::Set {
                path: path.clone(),
                fit: fit.map(|f| f.as_str().to_owned()),
            },
            Self::Next => WallpaperCommand::Next,
            Self::Prev => WallpaperCommand::Prev,
            Self::Clear => WallpaperCommand::Clear,
            Self::Picker => WallpaperCommand::Picker,
        };
        ControlRequest::Wallpaper { command }
    }
}

/// Subcommands under `kylverctl monitor`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum MonitorSubcommand {
    /// List connected monitors with resolution, refresh rate, scale, and rotation.
    List,

    /// Show details for a single monitor (or the primary/focused monitor when omitted).
    Get {
        /// Optional connector name (e.g. `DP-1`, `eDP-1`).
        #[arg(value_name = "NAME", value_parser = parse_non_empty)]
        name: Option<String>,
    },

    /// Apply and persist display resolution, refresh rate, fractional scale, rotation, or layout.
    Set {
        /// Target connector name (e.g. `DP-1`, `eDP-1`).
        #[arg(value_name = "NAME", value_parser = parse_non_empty)]
        name: String,

        /// Physical mode width in pixels.
        #[arg(long)]
        width: Option<u32>,

        /// Physical mode height in pixels.
        #[arg(long)]
        height: Option<u32>,

        /// Refresh rate in Hz (e.g. `60`, `144`, `239.96`).
        #[arg(long, value_parser = parse_refresh_mhz)]
        refresh: Option<u32>,

        /// Fractional scale factor (e.g. `1`, `1.25`, `1.5`, `1.6`, `2`).
        #[arg(long, value_parser = parse_scale_120)]
        scale: Option<u32>,

        /// Quarter-turn rotation in degrees (`0`, `90`, `180`, `270`).
        #[arg(long, value_parser = parse_rotation_turns)]
        rotate: Option<u8>,

        /// Logical X position in multi-monitor layout.
        #[arg(long, allow_hyphen_values = true)]
        x: Option<i32>,

        /// Logical Y position in multi-monitor layout.
        #[arg(long, allow_hyphen_values = true)]
        y: Option<i32>,

        /// Mirror target connector name (pass empty string `""` to disable mirroring).
        #[arg(long = "mirror-of")]
        mirror_of: Option<String>,

        /// Variable Refresh Rate (VRR / Adaptive Sync) mode (`off`, `fullscreen_only`, or `on`).
        #[arg(long, value_parser = parse_vrr_mode)]
        vrr: Option<kylver_protocol::ipc::VrrMode>,

        /// Asynchronous page-flip (tearing) policy (`off`, `fullscreen`, or `always`).
        #[arg(long, value_parser = parse_tearing_policy)]
        tearing: Option<TearingPolicy>,
    },
}

impl MonitorSubcommand {
    /// Converts this monitor subcommand into a [`ControlRequest`].
    #[must_use]
    pub fn to_request(&self) -> ControlRequest {
        let command = match self {
            Self::List => MonitorCommand::List,
            Self::Get { name } => MonitorCommand::Get { name: name.clone() },
            Self::Set {
                name,
                width,
                height,
                refresh,
                scale,
                rotate,
                x,
                y,
                mirror_of,
                vrr,
                tearing,
            } => MonitorCommand::Set {
                name: name.clone(),
                width: *width,
                height: *height,
                refresh_mhz: *refresh,
                scale_120: *scale,
                transform: *rotate,
                x: *x,
                y: *y,
                mirror_of: mirror_of.clone(),
                enabled: None,
                vrr: *vrr,
                tearing: *tearing,
            },
        };
        ControlRequest::Monitor { command }
    }
}

fn parse_vrr_mode(raw: &str) -> Result<kylver_protocol::ipc::VrrMode, String> {
    kylver_protocol::ipc::VrrMode::parse(raw).ok_or_else(|| {
        format!("invalid VRR mode `{raw}` (expected `off`, `fullscreen_only`, or `on`)")
    })
}

fn parse_tearing_policy(raw: &str) -> Result<TearingPolicy, String> {
    raw.parse()
}

fn parse_refresh_mhz(raw: &str) -> Result<u32, String> {
    let hz: f64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid refresh rate `{raw}` (expected Hz, e.g. 144)"))?;
    if !hz.is_finite() || !(1.0..=1000.0).contains(&hz) {
        return Err(format!(
            "refresh rate must be between 1 and 1000 Hz, got `{raw}`"
        ));
    }
    Ok((hz * 1000.0).round() as u32)
}

fn parse_scale_120(raw: &str) -> Result<u32, String> {
    let scale: f64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid scale `{raw}` (expected factor like 1, 1.25, 2)"))?;
    if !scale.is_finite() || !(0.5..=4.0).contains(&scale) {
        return Err(format!("scale must be between 0.5 and 4.0, got `{raw}`"));
    }
    Ok((scale * 120.0).round() as u32)
}

fn parse_rotation_turns(raw: &str) -> Result<u8, String> {
    match raw.trim() {
        "0" => Ok(0),
        "90" | "1" => Ok(1),
        "180" | "2" => Ok(2),
        "270" | "3" => Ok(3),
        other => Err(format!(
            "invalid rotation `{other}` (expected 0, 90, 180, or 270)"
        )),
    }
}

/// Scheduling mode CLI argument for `kylverctl night-light set --mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum NightLightModeArg {
    /// Disable Night Light.
    Off,
    /// Constant nighttime temperature whenever enabled.
    Manual,
    /// Fixed daily local-time window (`--start HH:MM --end HH:MM`).
    Schedule,
    /// Automatic sunrise/sunset solar ephemeris (`--lat <DEG> --lon <DEG>`).
    #[value(name = "solar", alias = "auto-solar")]
    Solar,
}

impl NightLightModeArg {
    /// Returns the canonical wire mode string understood by `kylver` IPC.
    #[must_use]
    pub const fn as_wire_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Manual => "manual",
            Self::Schedule => "schedule",
            Self::Solar => "auto-solar",
        }
    }
}

/// Subcommands under `kylverctl night-light`.
#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum NightLightSubcommand {
    /// Show current Night Light state, active color temperature, mode, and yielded outputs.
    #[command(alias = "get")]
    Status,

    /// Enable Night Light (activating manual mode if previously off).
    On,

    /// Disable Night Light and smoothly return to neutral 6500K daylight.
    Off,

    /// Toggle Night Light on or off with a smooth color-temperature ramp.
    Toggle,

    /// Configure Night Light target color temperature, scheduling mode, times, or coordinates.
    #[command(arg_required_else_help = true)]
    Set {
        /// Nighttime target color temperature in Kelvin (`1700..=6500`, optional trailing `K`).
        #[arg(long, alias = "temperature", value_name = "KELVIN", value_parser = parse_night_light_temp)]
        temp: Option<u32>,

        /// Scheduling mode (`manual`, `schedule`, `solar`, or `off`).
        #[arg(long, value_enum)]
        mode: Option<NightLightModeArg>,

        /// Schedule start time in 24-hour local `HH:MM` format (e.g. `21:00`).
        #[arg(long, value_name = "HH:MM", value_parser = parse_hhmm_minute)]
        start: Option<u16>,

        /// Schedule end time in 24-hour local `HH:MM` format (e.g. `07:00`).
        #[arg(long, value_name = "HH:MM", value_parser = parse_hhmm_minute)]
        end: Option<u16>,

        /// Observer latitude in degrees (`-90.0..=90.0`) for `solar` mode.
        #[arg(long, value_name = "DEG", allow_hyphen_values = true, value_parser = parse_latitude)]
        lat: Option<f64>,

        /// Observer longitude in degrees (`-180.0..=180.0`) for `solar` mode.
        #[arg(long, value_name = "DEG", allow_hyphen_values = true, value_parser = parse_longitude)]
        lon: Option<f64>,

        /// Smooth twilight transition duration in minutes (`0..=720`).
        #[arg(long, value_name = "MINS", value_parser = clap::value_parser!(u16).range(0..=720))]
        transition: Option<u16>,
    },
}

impl NightLightSubcommand {
    /// Converts this Night Light subcommand into a [`ControlRequest`].
    #[must_use]
    pub fn to_request(&self) -> ControlRequest {
        let command = match self {
            Self::Status => NightLightCommand::Get,
            Self::On => NightLightCommand::On,
            Self::Off => NightLightCommand::Off,
            Self::Toggle => NightLightCommand::Toggle,
            Self::Set {
                temp,
                mode,
                start,
                end,
                lat,
                lon,
                transition,
            } => NightLightCommand::Set {
                temperature_k: *temp,
                mode: mode.map(|m| m.as_wire_str().to_owned()),
                start_minute: *start,
                end_minute: *end,
                latitude_deg: *lat,
                longitude_deg: *lon,
                transition_mins: *transition,
            },
        };
        ControlRequest::NightLight { command }
    }
}

/// Parses a Night Light temperature in Kelvin (`1700..=6500`, accepting an optional trailing `K`).
///
/// # Errors
/// Returns a human-readable validation error if `raw` is not an integer within `1700..=6500`.
pub fn parse_night_light_temp(raw: &str) -> Result<u32, String> {
    let trimmed = raw.trim();
    let numeric = trimmed
        .strip_suffix('K')
        .or_else(|| trimmed.strip_suffix('k'))
        .unwrap_or(trimmed)
        .trim();
    if numeric.is_empty() || !numeric.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "invalid color temperature `{raw}` (expected integer in {MIN_NIGHT_LIGHT_TEMP_K}..={MAX_NIGHT_LIGHT_TEMP_K})"
        ));
    }
    let kelvin: u32 = numeric.parse().map_err(|_| {
        format!(
            "invalid color temperature `{raw}` (expected integer in {MIN_NIGHT_LIGHT_TEMP_K}..={MAX_NIGHT_LIGHT_TEMP_K})"
        )
    })?;
    if !(MIN_NIGHT_LIGHT_TEMP_K..=MAX_NIGHT_LIGHT_TEMP_K).contains(&kelvin) {
        return Err(format!(
            "color temperature must be between {MIN_NIGHT_LIGHT_TEMP_K} and {MAX_NIGHT_LIGHT_TEMP_K} K, got {kelvin}K"
        ));
    }
    Ok(kelvin)
}

/// Parses a 24-hour local clock time `HH:MM` into minutes since local midnight (`0..1440`).
///
/// # Errors
/// Returns a human-readable validation error if `raw` is not valid `HH:MM` (`00:00..=23:59`).
pub fn parse_hhmm_minute(raw: &str) -> Result<u16, String> {
    let trimmed = raw.trim();
    let Some((hh_str, mm_str)) = trimmed.split_once(':') else {
        return Err(format!(
            "invalid time `{raw}` (expected 24-hour HH:MM, e.g. 21:00)"
        ));
    };
    if mm_str.len() != 2
        || hh_str.is_empty()
        || hh_str.len() > 2
        || !hh_str.bytes().all(|b| b.is_ascii_digit())
        || !mm_str.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(format!(
            "invalid time `{raw}` (expected 24-hour HH:MM, e.g. 21:00)"
        ));
    }
    let hours: u16 = hh_str
        .parse()
        .map_err(|_| format!("invalid hour in `{raw}` (expected 00..=23)"))?;
    let mins: u16 = mm_str
        .parse()
        .map_err(|_| format!("invalid minute in `{raw}` (expected 00..=59)"))?;
    if hours >= 24 || mins >= 60 {
        return Err(format!(
            "time `{raw}` out of range (expected 00:00..=23:59)"
        ));
    }
    Ok(hours * 60 + mins)
}

fn parse_latitude(raw: &str) -> Result<f64, String> {
    let lat: f64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid latitude `{raw}` (expected degrees in -90..=90)"))?;
    if !lat.is_finite() || !(-90.0..=90.0).contains(&lat) {
        return Err(format!(
            "latitude must be between -90.0 and 90.0 degrees, got `{raw}`"
        ));
    }
    Ok(lat)
}

fn parse_longitude(raw: &str) -> Result<f64, String> {
    let lon: f64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid longitude `{raw}` (expected degrees in -180..=180)"))?;
    if !lon.is_finite() || !(-180.0..=180.0).contains(&lon) {
        return Err(format!(
            "longitude must be between -180.0 and 180.0 degrees, got `{raw}`"
        ));
    }
    Ok(lon)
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
    Restart,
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
            Self::Restart => ControlRequest::ShellRestart,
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
            } => CaptureAction::Screenshot {
                target: resolve_cli_capture_target(*region, *window),
                include_cursor: *cursor,
                copy_to_clipboard: !*no_clipboard,
                save_path: output.clone(),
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

/// Touchpad multi-finger tap button map CLI argument (`lrm` or `lmr`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TapButtonMapArg {
    /// 1 finger = left, 2 fingers = right, 3 fingers = middle.
    Lrm,
    /// 1 finger = left, 2 fingers = middle, 3 fingers = right.
    Lmr,
}

impl From<TapButtonMapArg> for TapButtonMap {
    fn from(value: TapButtonMapArg) -> Self {
        match value {
            TapButtonMapArg::Lrm => Self::Lrm,
            TapButtonMapArg::Lmr => Self::Lmr,
        }
    }
}

/// Touchpad clickpad click method CLI argument (`button-areas`, `clickfinger`, or `none`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ClickMethodArg {
    /// Software button areas along the bottom edge.
    #[value(name = "button-areas")]
    ButtonAreas,
    /// Multi-finger click detection (1 = left, 2 = right, 3 = middle).
    Clickfinger,
    /// Disable software click methods.
    None,
}

impl From<ClickMethodArg> for ClickMethod {
    fn from(value: ClickMethodArg) -> Self {
        match value {
            ClickMethodArg::ButtonAreas => Self::ButtonAreas,
            ClickMethodArg::Clickfinger => Self::Clickfinger,
            ClickMethodArg::None => Self::None,
        }
    }
}

/// Touchpad/pointer scroll method CLI argument (`two-finger`, `edge`, `on-button-down`, or `no-scroll`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ScrollMethodArg {
    /// Two-finger touchpad scrolling.
    #[value(name = "two-finger")]
    TwoFinger,
    /// Single-finger edge scrolling.
    Edge,
    /// Hold a designated button and move pointer to scroll.
    #[value(name = "on-button-down")]
    OnButtonDown,
    /// Disable virtual scrolling.
    #[value(name = "no-scroll")]
    NoScroll,
}

impl From<ScrollMethodArg> for ScrollMethod {
    fn from(value: ScrollMethodArg) -> Self {
        match value {
            ScrollMethodArg::TwoFinger => Self::TwoFinger,
            ScrollMethodArg::Edge => Self::Edge,
            ScrollMethodArg::OnButtonDown => Self::OnButtonDown,
            ScrollMethodArg::NoScroll => Self::NoScroll,
        }
    }
}

/// Pointer/touchpad acceleration profile CLI argument (`adaptive` or `flat`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum AccelProfileArg {
    /// Velocity-dependent pointer acceleration.
    Adaptive,
    /// Linear 1:1 unaccelerated pointer motion.
    Flat,
}

impl From<AccelProfileArg> for AccelProfile {
    fn from(value: AccelProfileArg) -> Self {
        match value {
            AccelProfileArg::Adaptive => Self::Adaptive,
            AccelProfileArg::Flat => Self::Flat,
        }
    }
}

/// Subcommands under `kylverctl input`.
#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum InputSubcommand {
    /// Show active keyboard layout, cursor theme/size, and connected input devices.
    Status,

    /// List connected `libinput` devices with kind, name, USB/PCI IDs, and mapped output.
    Devices,

    /// Reload `input.toml` layers from disk and re-apply settings live.
    Reload,

    /// Inspect or switch active XKB keyboard layouts.
    Layout {
        /// Keyboard layout action to run.
        #[command(subcommand)]
        command: InputLayoutSubcommand,
    },

    /// Configure keyboard XKB layout/model/options and repeat delay/rate.
    Keyboard {
        /// Keyboard configuration action to run.
        #[command(subcommand)]
        command: InputKeyboardSubcommand,
    },

    /// Configure touchpad tapping, natural scrolling, click/scroll methods, DWT, and acceleration.
    Touchpad {
        /// Touchpad configuration action to run.
        #[command(subcommand)]
        command: InputTouchpadSubcommand,
    },

    /// Configure external pointer/mouse acceleration, scrolling, and buttons.
    Pointer {
        /// Pointer configuration action to run.
        #[command(subcommand)]
        command: InputPointerSubcommand,
    },

    /// Configure cursor theme name and logical size.
    Cursor {
        /// Cursor configuration action to run.
        #[command(subcommand)]
        command: InputCursorSubcommand,
    },
}

impl InputSubcommand {
    /// Converts this input subcommand into a [`ControlRequest`].
    #[must_use]
    pub fn to_request(&self) -> ControlRequest {
        let command = match self {
            Self::Status => InputCommand::Status,
            Self::Devices => InputCommand::Devices,
            Self::Reload => InputCommand::Reload,
            Self::Layout { command } => command.to_command(),
            Self::Keyboard { command } => command.to_command(),
            Self::Touchpad { command } => command.to_command(),
            Self::Pointer { command } => command.to_command(),
            Self::Cursor { command } => command.to_command(),
        };
        ControlRequest::Input { command }
    }
}

/// Subcommands under `kylverctl input layout`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum InputLayoutSubcommand {
    /// Show the active XKB keyboard layout, configured layout slots, and repeat settings.
    Get,

    /// Cycle forward to the next configured XKB keyboard layout.
    Next,

    /// Cycle backward to the previous configured XKB keyboard layout.
    Prev,

    /// Activate a specific XKB keyboard layout by 0-based index or layout code (e.g. `1`, `de`).
    Set {
        /// Zero-based layout index or XKB layout code / short code.
        #[arg(value_name = "TARGET", value_parser = parse_non_empty)]
        target: String,
    },
}

impl InputLayoutSubcommand {
    /// Converts this input layout subcommand into an [`InputCommand`].
    #[must_use]
    pub fn to_command(&self) -> InputCommand {
        match self {
            Self::Get => InputCommand::LayoutGet,
            Self::Next => InputCommand::LayoutNext,
            Self::Prev => InputCommand::LayoutPrev,
            Self::Set { target } => InputCommand::LayoutSet {
                target: target.clone(),
            },
        }
    }
}

/// Subcommands under `kylverctl input keyboard`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum InputKeyboardSubcommand {
    /// Update and persist `[keyboard]` settings in `~/.config/kylver/input.toml`.
    #[command(arg_required_else_help = true)]
    Set {
        /// Comma-separated XKB layout codes (e.g. `us,de,jp`).
        #[arg(long, value_name = "LAYOUTS", value_parser = parse_non_empty)]
        layout: Option<String>,

        /// Comma-separated XKB layout variants (pass `""` to clear).
        #[arg(long, value_name = "VARIANTS")]
        variant: Option<String>,

        /// XKB keyboard model (e.g. `pc105`, or `""` for default).
        #[arg(long, value_name = "MODEL")]
        model: Option<String>,

        /// Comma-separated XKB options (e.g. `grp:win_space_toggle`, or `""` to clear).
        #[arg(long, value_name = "OPTIONS")]
        options: Option<String>,

        /// Key repeat delay in milliseconds (`100..=2000`).
        #[arg(
            long = "repeat-delay",
            value_name = "MS",
            allow_hyphen_values = true,
            value_parser = parse_repeat_delay
        )]
        repeat_delay: Option<i32>,

        /// Key repeat rate in characters per second (`0..=200`; `0` disables repeat).
        #[arg(
            long = "repeat-rate",
            value_name = "CPS",
            allow_hyphen_values = true,
            value_parser = parse_repeat_rate
        )]
        repeat_rate: Option<i32>,
    },
}

impl InputKeyboardSubcommand {
    /// Converts this keyboard subcommand into an [`InputCommand`].
    #[must_use]
    pub fn to_command(&self) -> InputCommand {
        match self {
            Self::Set {
                layout,
                variant,
                model,
                options,
                repeat_delay,
                repeat_rate,
            } => InputCommand::KeyboardSet {
                layout: layout.clone(),
                variant: variant.clone(),
                model: model.clone(),
                options: options.clone(),
                repeat_delay: *repeat_delay,
                repeat_rate: *repeat_rate,
            },
        }
    }
}

/// Subcommands under `kylverctl input touchpad`.
#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum InputTouchpadSubcommand {
    /// Update and persist `[touchpad]` settings in `~/.config/kylver/input.toml`.
    #[command(arg_required_else_help = true)]
    Set {
        /// Enable or disable tap-to-click (`true`/`false`, `on`/`off`).
        #[arg(long, value_name = "BOOL", action = ArgAction::Set, value_parser = parse_cli_bool)]
        tap: Option<bool>,

        /// Multi-finger tap button map (`lrm` or `lmr`).
        #[arg(long = "tap-button-map", value_enum)]
        tap_button_map: Option<TapButtonMapArg>,

        /// Enable or disable natural scrolling (`true`/`false`, `on`/`off`).
        #[arg(
            long = "natural-scroll",
            value_name = "BOOL",
            action = ArgAction::Set,
            value_parser = parse_cli_bool
        )]
        natural_scroll: Option<bool>,

        /// Clickpad physical click method (`button-areas`, `clickfinger`, or `none`).
        #[arg(long = "click-method", value_enum)]
        click_method: Option<ClickMethodArg>,

        /// Touchpad scroll method (`two-finger`, `edge`, `on-button-down`, or `no-scroll`).
        #[arg(long = "scroll-method", value_enum)]
        scroll_method: Option<ScrollMethodArg>,

        /// Enable or disable disable-while-typing (`true`/`false`, `on`/`off`).
        #[arg(long, value_name = "BOOL", action = ArgAction::Set, value_parser = parse_cli_bool)]
        dwt: Option<bool>,

        /// Pointer acceleration speed (`-1.0..=1.0`).
        #[arg(
            long = "accel-speed",
            value_name = "F64",
            allow_hyphen_values = true,
            value_parser = parse_accel_speed
        )]
        accel_speed: Option<f64>,

        /// Pointer acceleration profile (`adaptive` or `flat`).
        #[arg(long = "accel-profile", value_enum)]
        accel_profile: Option<AccelProfileArg>,

        /// Enable or disable middle-click emulation (`true`/`false`, `on`/`off`).
        #[arg(
            long = "middle-emulation",
            value_name = "BOOL",
            action = ArgAction::Set,
            value_parser = parse_cli_bool
        )]
        middle_emulation: Option<bool>,

        /// Enable or disable left-handed button swap (`true`/`false`, `on`/`off`).
        #[arg(
            long = "left-handed",
            value_name = "BOOL",
            action = ArgAction::Set,
            value_parser = parse_cli_bool
        )]
        left_handed: Option<bool>,

        /// Scroll speed multiplier (`0.1..=10.0`).
        #[arg(
            long = "scroll-factor",
            value_name = "F64",
            allow_hyphen_values = true,
            value_parser = parse_scroll_factor
        )]
        scroll_factor: Option<f64>,
    },
}

impl InputTouchpadSubcommand {
    /// Converts this touchpad subcommand into an [`InputCommand`].
    #[must_use]
    pub fn to_command(&self) -> InputCommand {
        match self {
            Self::Set {
                tap,
                tap_button_map,
                natural_scroll,
                click_method,
                scroll_method,
                dwt,
                accel_speed,
                accel_profile,
                middle_emulation,
                left_handed,
                scroll_factor,
            } => InputCommand::TouchpadSet {
                tap: *tap,
                tap_button_map: tap_button_map.map(Into::into),
                natural_scroll: *natural_scroll,
                click_method: click_method.map(Into::into),
                scroll_method: scroll_method.map(Into::into),
                dwt: *dwt,
                accel_speed: *accel_speed,
                accel_profile: accel_profile.map(Into::into),
                middle_emulation: *middle_emulation,
                left_handed: *left_handed,
                scroll_factor: *scroll_factor,
            },
        }
    }
}

/// Subcommands under `kylverctl input pointer`.
#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum InputPointerSubcommand {
    /// Update and persist `[pointer]` settings in `~/.config/kylver/input.toml`.
    #[command(arg_required_else_help = true)]
    Set {
        /// Pointer acceleration speed (`-1.0..=1.0`).
        #[arg(
            long = "accel-speed",
            value_name = "F64",
            allow_hyphen_values = true,
            value_parser = parse_accel_speed
        )]
        accel_speed: Option<f64>,

        /// Pointer acceleration profile (`adaptive` or `flat`).
        #[arg(long = "accel-profile", value_enum)]
        accel_profile: Option<AccelProfileArg>,

        /// Enable or disable natural scrolling (`true`/`false`, `on`/`off`).
        #[arg(
            long = "natural-scroll",
            value_name = "BOOL",
            action = ArgAction::Set,
            value_parser = parse_cli_bool
        )]
        natural_scroll: Option<bool>,

        /// Enable or disable left-handed button swap (`true`/`false`, `on`/`off`).
        #[arg(
            long = "left-handed",
            value_name = "BOOL",
            action = ArgAction::Set,
            value_parser = parse_cli_bool
        )]
        left_handed: Option<bool>,

        /// Enable or disable middle-click emulation (`true`/`false`, `on`/`off`).
        #[arg(
            long = "middle-emulation",
            value_name = "BOOL",
            action = ArgAction::Set,
            value_parser = parse_cli_bool
        )]
        middle_emulation: Option<bool>,

        /// Scroll speed multiplier (`0.1..=10.0`).
        #[arg(
            long = "scroll-factor",
            value_name = "F64",
            allow_hyphen_values = true,
            value_parser = parse_scroll_factor
        )]
        scroll_factor: Option<f64>,
    },
}

impl InputPointerSubcommand {
    /// Converts this pointer subcommand into an [`InputCommand`].
    #[must_use]
    pub fn to_command(&self) -> InputCommand {
        match self {
            Self::Set {
                accel_speed,
                accel_profile,
                natural_scroll,
                left_handed,
                middle_emulation,
                scroll_factor,
            } => InputCommand::PointerSet {
                accel_speed: *accel_speed,
                accel_profile: accel_profile.map(Into::into),
                natural_scroll: *natural_scroll,
                left_handed: *left_handed,
                middle_emulation: *middle_emulation,
                scroll_factor: *scroll_factor,
            },
        }
    }
}

/// Subcommands under `kylverctl input cursor`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum InputCursorSubcommand {
    /// Update and persist `[cursor]` theme name or logical size in `~/.config/kylver/input.toml`.
    #[command(arg_required_else_help = true)]
    Set {
        /// XCursor theme name (e.g. `Adwaita`, `breeze`).
        #[arg(long, value_name = "NAME", value_parser = parse_non_empty)]
        theme: Option<String>,

        /// Cursor logical size in pixels (`16..=64`).
        #[arg(
            long,
            value_name = "PX",
            allow_hyphen_values = true,
            value_parser = parse_cursor_size
        )]
        size: Option<u32>,
    },
}

impl InputCursorSubcommand {
    /// Converts this cursor subcommand into an [`InputCommand`].
    #[must_use]
    pub fn to_command(&self) -> InputCommand {
        match self {
            Self::Set { theme, size } => InputCommand::CursorSet {
                theme: theme.clone(),
                size: *size,
            },
        }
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
            Self::Revert { target } => SyncCommand::Revert {
                target: target.clone(),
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

/// Parses a CLI boolean flag value (`true`/`false`, `on`/`off`, `yes`/`no`, `1`/`0`).
///
/// # Errors
/// Returns a human-readable validation error if `raw` is not a recognized boolean literal.
pub fn parse_cli_bool(raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "on" | "yes" | "1" => Ok(true),
        "false" | "off" | "no" | "0" => Ok(false),
        _ => Err(format!(
            "invalid boolean `{raw}` (expected `true` or `false`)"
        )),
    }
}

/// Parses and validates a pointer/touchpad acceleration speed in `-1.0..=1.0` (rejecting non-finite
/// values).
///
/// # Errors
/// Returns a human-readable validation error if `raw` is not a finite float in `-1.0..=1.0`.
pub fn parse_accel_speed(raw: &str) -> Result<f64, String> {
    let value: f64 = raw.trim().parse().map_err(|_| {
        format!(
            "invalid accel-speed `{raw}` (expected number in {MIN_ACCEL_SPEED}..={MAX_ACCEL_SPEED})"
        )
    })?;
    if !value.is_finite() || !(MIN_ACCEL_SPEED..=MAX_ACCEL_SPEED).contains(&value) {
        return Err(format!(
            "accel-speed must be a finite number between {MIN_ACCEL_SPEED} and {MAX_ACCEL_SPEED}, got `{raw}`"
        ));
    }
    Ok(value)
}

/// Parses and validates a scroll speed multiplier in `0.1..=10.0` (rejecting non-finite values).
///
/// # Errors
/// Returns a human-readable validation error if `raw` is not a finite float in `0.1..=10.0`.
pub fn parse_scroll_factor(raw: &str) -> Result<f64, String> {
    let value: f64 = raw.trim().parse().map_err(|_| {
        format!(
            "invalid scroll-factor `{raw}` (expected number in {MIN_SCROLL_FACTOR}..={MAX_SCROLL_FACTOR})"
        )
    })?;
    if !value.is_finite() || !(MIN_SCROLL_FACTOR..=MAX_SCROLL_FACTOR).contains(&value) {
        return Err(format!(
            "scroll-factor must be a finite number between {MIN_SCROLL_FACTOR} and {MAX_SCROLL_FACTOR}, got `{raw}`"
        ));
    }
    Ok(value)
}

/// Parses and validates a logical cursor pixel size in `16..=64`.
///
/// # Errors
/// Returns a human-readable validation error if `raw` is not an integer in `16..=64`.
pub fn parse_cursor_size(raw: &str) -> Result<u32, String> {
    let value: u32 = raw.trim().parse().map_err(|_| {
        format!(
            "invalid cursor size `{raw}` (expected integer in {MIN_CURSOR_SIZE}..={MAX_CURSOR_SIZE})"
        )
    })?;
    if !(MIN_CURSOR_SIZE..=MAX_CURSOR_SIZE).contains(&value) {
        return Err(format!(
            "cursor size must be between {MIN_CURSOR_SIZE} and {MAX_CURSOR_SIZE} px, got {value}"
        ));
    }
    Ok(value)
}

/// Parses and validates a keyboard repeat delay in milliseconds (`100..=2000`).
///
/// # Errors
/// Returns a human-readable validation error if `raw` is not an integer in `100..=2000`.
pub fn parse_repeat_delay(raw: &str) -> Result<i32, String> {
    let value: i32 = raw.trim().parse().map_err(|_| {
        format!(
            "invalid repeat-delay `{raw}` (expected integer in {MIN_REPEAT_DELAY_MS}..={MAX_REPEAT_DELAY_MS})"
        )
    })?;
    if !(MIN_REPEAT_DELAY_MS..=MAX_REPEAT_DELAY_MS).contains(&value) {
        return Err(format!(
            "repeat-delay must be between {MIN_REPEAT_DELAY_MS} and {MAX_REPEAT_DELAY_MS} ms, got {value}"
        ));
    }
    Ok(value)
}

/// Parses and validates a keyboard repeat rate in characters per second (`0..=200`).
///
/// # Errors
/// Returns a human-readable validation error if `raw` is not an integer in `0..=200`.
pub fn parse_repeat_rate(raw: &str) -> Result<i32, String> {
    let value: i32 = raw.trim().parse().map_err(|_| {
        format!(
            "invalid repeat-rate `{raw}` (expected integer in {MIN_REPEAT_RATE}..={MAX_REPEAT_RATE})"
        )
    })?;
    if !(MIN_REPEAT_RATE..=MAX_REPEAT_RATE).contains(&value) {
        return Err(format!(
            "repeat-rate must be between {MIN_REPEAT_RATE} and {MAX_REPEAT_RATE} cps, got {value}"
        ));
    }
    Ok(value)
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
mod tests {
    use clap::CommandFactory;

    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        let mut argv = Vec::with_capacity(args.len() + 1);
        argv.push("kylverctl");
        argv.extend_from_slice(args);
        Cli::try_parse_from(argv)
    }

    #[test]
    fn clap_command_definition_passes_debug_assert() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_ping_status_workspace_and_quit() {
        let ping = parse(&["ping"]).expect("ping");
        assert!(!ping.json);
        assert_eq!(ping.socket, None);
        assert_eq!(
            ping.to_request().expect("ipc request"),
            ControlRequest::Ping
        );

        let status = parse(&["status", "--json"]).expect("status --json");
        assert!(status.json);
        assert_eq!(
            status.to_request().expect("ipc request"),
            ControlRequest::Status
        );

        let status_leading =
            parse(&["--json", "--socket", "/tmp/k.sock", "status"]).expect("leading global flags");
        assert!(status_leading.json);
        assert_eq!(status_leading.socket, Some(PathBuf::from("/tmp/k.sock")));
        assert_eq!(status_leading.socket_path(), PathBuf::from("/tmp/k.sock"));
        assert_eq!(
            status_leading.to_request().expect("ipc request"),
            ControlRequest::Status
        );

        let ws = parse(&["workspace", "3", "--socket", "/run/test.sock"]).expect("workspace 3");
        assert_eq!(ws.socket, Some(PathBuf::from("/run/test.sock")));
        assert_eq!(
            ws.to_request().expect("ipc request"),
            ControlRequest::SwitchWorkspace { id: 3 }
        );

        let quit = parse(&["quit"]).expect("quit");
        assert_eq!(
            quit.to_request().expect("ipc request"),
            ControlRequest::Quit
        );
    }

    #[test]
    fn parses_all_layout_subcommands() {
        assert_eq!(
            parse(&["layout", "get"])
                .expect("layout get")
                .to_request()
                .expect("ipc request"),
            ControlRequest::LayoutGet
        );
        assert_eq!(
            parse(&["layout", "set", "dwindle"])
                .expect("layout set")
                .to_request()
                .expect("ipc request"),
            ControlRequest::LayoutSet {
                id: "dwindle".to_owned()
            }
        );
        assert_eq!(
            parse(&["layout", "cycle"])
                .expect("layout cycle")
                .to_request()
                .expect("ipc request"),
            ControlRequest::LayoutCycle
        );
        assert_eq!(
            parse(&["layout", "list"])
                .expect("layout list")
                .to_request()
                .expect("ipc request"),
            ControlRequest::LayoutList
        );
        assert_eq!(
            parse(&["layout", "cmd", "maximize_column"])
                .expect("layout cmd no args")
                .to_request()
                .expect("ipc request"),
            ControlRequest::LayoutCommand {
                command: "maximize_column".to_owned(),
                args: BTreeMap::new(),
            }
        );
        assert_eq!(
            parse(&[
                "layout",
                "cmd",
                "set_column_width",
                "spec=+10%",
                "shrink=-10%",
                "animate=true",
                "instant=false",
                "delta=-2",
                "count=4",
                "ratio=0.5",
                "offset=+100",
                "target=up",
            ])
            .expect("layout cmd typed args")
            .to_request()
            .expect("ipc request"),
            ControlRequest::LayoutCommand {
                command: "set_column_width".to_owned(),
                args: BTreeMap::from([
                    ("spec".to_owned(), serde_json::json!("+10%")),
                    ("shrink".to_owned(), serde_json::json!("-10%")),
                    ("animate".to_owned(), serde_json::json!(true)),
                    ("instant".to_owned(), serde_json::json!(false)),
                    ("delta".to_owned(), serde_json::json!(-2)),
                    ("count".to_owned(), serde_json::json!(4)),
                    ("ratio".to_owned(), serde_json::json!(0.5)),
                    ("offset".to_owned(), serde_json::json!("+100")),
                    ("target".to_owned(), serde_json::json!("up")),
                ]),
            }
        );
    }

    #[test]
    fn parses_all_overview_subcommands() {
        assert_eq!(
            parse(&["overview", "toggle"])
                .expect("overview toggle")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Overview {
                action: OverviewAction::Toggle,
            }
        );
        assert_eq!(
            parse(&["overview", "open"])
                .expect("overview open")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Overview {
                action: OverviewAction::Open,
            }
        );
        assert_eq!(
            parse(&["overview", "close"])
                .expect("overview close")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Overview {
                action: OverviewAction::Close { confirm: true },
            }
        );
        assert_eq!(
            parse(&["overview", "close", "--cancel"])
                .expect("overview close --cancel")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Overview {
                action: OverviewAction::Close { confirm: false },
            }
        );
        assert_eq!(
            parse(&["overview", "filter", "firefox"])
                .expect("overview filter firefox")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Overview {
                action: OverviewAction::SetFilter {
                    query: "firefox".to_owned(),
                },
            }
        );
        assert_eq!(
            parse(&["overview", "filter", "code oss"])
                .expect("overview filter multi-word")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Overview {
                action: OverviewAction::SetFilter {
                    query: "code oss".to_owned(),
                },
            }
        );
        assert_eq!(
            parse(&["overview", "filter", ""])
                .expect("overview filter empty")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Overview {
                action: OverviewAction::SetFilter {
                    query: String::new(),
                },
            }
        );
        assert_eq!(
            parse(&["overview", "filter"])
                .expect("overview filter omitted")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Overview {
                action: OverviewAction::SetFilter {
                    query: String::new(),
                },
            }
        );
    }

    #[test]
    fn parses_all_window_subcommands() {
        assert_eq!(
            parse(&["window", "list"])
                .expect("window list")
                .to_request()
                .expect("ipc request"),
            ControlRequest::WindowList
        );
        assert_eq!(
            parse(&["window", "focus", "42"])
                .expect("window focus")
                .to_request()
                .expect("ipc request"),
            ControlRequest::WindowFocus { id: 42 }
        );
        assert_eq!(
            parse(&["window", "close"])
                .expect("window close focused")
                .to_request()
                .expect("ipc request"),
            ControlRequest::WindowClose { id: None }
        );
        assert_eq!(
            parse(&["window", "close", "99"])
                .expect("window close id")
                .to_request()
                .expect("ipc request"),
            ControlRequest::WindowClose { id: Some(99) }
        );
        assert_eq!(
            parse(&["window", "float"])
                .expect("window float focused")
                .to_request()
                .expect("ipc request"),
            ControlRequest::WindowToggleFloat { id: None }
        );
        assert_eq!(
            parse(&["window", "float", "7"])
                .expect("window float id")
                .to_request()
                .expect("ipc request"),
            ControlRequest::WindowToggleFloat { id: Some(7) }
        );
    }

    #[test]
    fn parses_all_launcher_and_bar_subcommands() {
        assert_eq!(
            parse(&["launcher", "toggle"])
                .expect("launcher toggle")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Launcher {
                action: LauncherAction::Toggle,
                route: None,
                item_id: None,
            }
        );
        assert_eq!(
            parse(&["launcher", "toggle", "apps"])
                .expect("launcher toggle route")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Launcher {
                action: LauncherAction::Toggle,
                route: Some("apps".to_owned()),
                item_id: None,
            }
        );
        assert_eq!(
            parse(&["launcher", "show"])
                .expect("launcher show")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Launcher {
                action: LauncherAction::Show,
                route: None,
                item_id: None,
            }
        );
        assert_eq!(
            parse(&["launcher", "show", "windows"])
                .expect("launcher show route")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Launcher {
                action: LauncherAction::Show,
                route: Some("windows".to_owned()),
                item_id: None,
            }
        );
        assert_eq!(
            parse(&["launcher", "close"])
                .expect("launcher close")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Launcher {
                action: LauncherAction::Close,
                route: None,
                item_id: None,
            }
        );
        assert_eq!(
            parse(&["launcher", "refresh"])
                .expect("launcher refresh")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Launcher {
                action: LauncherAction::Refresh,
                route: None,
                item_id: None,
            }
        );
        assert_eq!(
            parse(&["launcher", "pin", "org.mozilla.firefox"])
                .expect("launcher pin")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Launcher {
                action: LauncherAction::Pin,
                route: None,
                item_id: Some("org.mozilla.firefox".to_owned()),
            }
        );
        assert_eq!(
            parse(&["launcher", "unpin", "org.mozilla.firefox"])
                .expect("launcher unpin")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Launcher {
                action: LauncherAction::Unpin,
                route: None,
                item_id: Some("org.mozilla.firefox".to_owned()),
            }
        );

        assert_eq!(
            parse(&["bar", "show"])
                .expect("bar show")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Bar {
                action: BarAction::Show,
            }
        );
        assert_eq!(
            parse(&["bar", "hide"])
                .expect("bar hide")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Bar {
                action: BarAction::Hide,
            }
        );
        assert_eq!(
            parse(&["bar", "toggle"])
                .expect("bar toggle")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Bar {
                action: BarAction::Toggle,
            }
        );
    }

    #[test]
    fn parses_all_theme_subcommands_and_roundness_bounds() {
        assert_eq!(
            parse(&["theme", "get"])
                .expect("theme get")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Theme {
                command: ThemeCommand::Get,
            }
        );
        assert_eq!(
            parse(&["theme", "list"])
                .expect("theme list")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Theme {
                command: ThemeCommand::List,
            }
        );
        assert_eq!(
            parse(&["wallpaper", "get"])
                .expect("wallpaper get")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Wallpaper {
                command: WallpaperCommand::Get,
            }
        );
        assert_eq!(
            parse(&["wallpaper", "list", "--all"])
                .expect("wallpaper list --all")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Wallpaper {
                command: WallpaperCommand::List { all: true },
            }
        );
        assert_eq!(
            parse(&["wallpaper", "set", "/tmp/wall.png", "--fit", "contain"])
                .expect("wallpaper set")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Wallpaper {
                command: WallpaperCommand::Set {
                    path: "/tmp/wall.png".to_owned(),
                    fit: Some("contain".to_owned()),
                },
            }
        );
        assert_eq!(
            parse(&["wallpaper", "next"])
                .expect("wallpaper next")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Wallpaper {
                command: WallpaperCommand::Next,
            }
        );
        assert_eq!(
            parse(&["wallpaper", "picker"])
                .expect("wallpaper picker")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Wallpaper {
                command: WallpaperCommand::Picker,
            }
        );
        assert_eq!(
            parse(&["monitor", "list"])
                .expect("monitor list")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Monitor {
                command: MonitorCommand::List,
            }
        );
        assert_eq!(
            parse(&["monitor", "get", "DP-1"])
                .expect("monitor get")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Monitor {
                command: MonitorCommand::Get {
                    name: Some("DP-1".to_owned()),
                },
            }
        );
        assert_eq!(
            parse(&[
                "monitor",
                "set",
                "DP-1",
                "--width",
                "2560",
                "--height",
                "1440",
                "--refresh",
                "144",
                "--scale",
                "1.25",
                "--rotate",
                "90",
                "--x",
                "0",
                "--y",
                "0",
                "--tearing",
                "fullscreen",
            ])
            .expect("monitor set")
            .to_request()
            .expect("ipc request"),
            ControlRequest::Monitor {
                command: MonitorCommand::Set {
                    name: "DP-1".to_owned(),
                    width: Some(2560),
                    height: Some(1440),
                    refresh_mhz: Some(144_000),
                    scale_120: Some(150),
                    transform: Some(1),
                    x: Some(0),
                    y: Some(0),
                    mirror_of: None,
                    enabled: None,
                    vrr: None,
                    tearing: Some(TearingPolicy::Fullscreen),
                },
            }
        );
        assert!(parse(&["monitor", "set", "DP-1", "--tearing", "always"]).is_ok());
        assert!(parse(&["monitor", "set", "DP-1", "--tearing", "off"]).is_ok());
        assert!(parse(&["monitor", "set", "DP-1", "--tearing", "bogus"]).is_err());
        assert_eq!(
            parse(&["monitor", "set", "DP-1", "--vrr", "fullscreen_only"])
                .expect("monitor set --vrr fullscreen_only")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Monitor {
                command: MonitorCommand::Set {
                    name: "DP-1".to_owned(),
                    width: None,
                    height: None,
                    refresh_mhz: None,
                    scale_120: None,
                    transform: None,
                    x: None,
                    y: None,
                    mirror_of: None,
                    enabled: None,
                    vrr: Some(kylver_protocol::ipc::VrrMode::FullscreenOnly),
                    tearing: None,
                },
            }
        );
        assert_eq!(
            parse(&["monitor", "set", "DP-1", "--vrr", "on"])
                .expect("monitor set --vrr on")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Monitor {
                command: MonitorCommand::Set {
                    name: "DP-1".to_owned(),
                    width: None,
                    height: None,
                    refresh_mhz: None,
                    scale_120: None,
                    transform: None,
                    x: None,
                    y: None,
                    mirror_of: None,
                    enabled: None,
                    vrr: Some(kylver_protocol::ipc::VrrMode::On),
                    tearing: None,
                },
            }
        );
        assert!(parse(&["monitor", "set", "DP-1", "--vrr", "bogus"]).is_err());
        assert_eq!(
            parse(&["theme", "reload"])
                .expect("theme reload")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Theme {
                command: ThemeCommand::Reload,
            }
        );
        assert_eq!(
            parse(&["theme", "set", "tokyo-night"])
                .expect("theme set")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Theme {
                command: ThemeCommand::Set {
                    name: "tokyo-night".to_owned(),
                },
            }
        );

        for (raw, expected_percent, expected_mult) in [
            ("0", 0_u16, 0.0_f32),
            ("0%", 0, 0.0),
            ("75", 75, 0.75),
            ("100", 100, 1.0),
            ("150%", 150, 1.5),
            ("200", 200, 2.0),
            ("200%", 200, 2.0),
        ] {
            let parsed = parse(&["theme", "roundness", raw]).expect("valid roundness");
            assert_eq!(
                parsed.to_request().expect("ipc request"),
                ControlRequest::Theme {
                    command: ThemeCommand::Roundness {
                        percent: expected_percent,
                    },
                }
            );
            assert!(
                (roundness_percent_to_multiplier(expected_percent) - expected_mult).abs() < 1e-6
            );
        }
    }

    #[test]
    fn rejects_invalid_roundness_values() {
        for invalid in [
            "-1", "-10", "201", "250", "99999", "abc", "12.5", "", "   ", "%", "100%%",
        ] {
            assert!(
                parse(&["theme", "roundness", invalid]).is_err(),
                "roundness `{invalid}` must be rejected"
            );
            assert!(
                parse_roundness_percent(invalid).is_err(),
                "parse_roundness_percent(`{invalid}`) must fail"
            );
        }
    }

    #[test]
    fn parses_all_shell_subcommands() {
        assert_eq!(
            parse(&["shell", "list"])
                .expect("shell list")
                .to_request()
                .expect("ipc request"),
            ControlRequest::ShellList
        );
        assert_eq!(
            parse(&["shell", "show", "bar:DP-1"])
                .expect("shell show")
                .to_request()
                .expect("ipc request"),
            ControlRequest::ShellShow {
                id: "bar:DP-1".to_owned(),
            }
        );
        assert_eq!(
            parse(&["shell", "hide", "bar:DP-1"])
                .expect("shell hide")
                .to_request()
                .expect("ipc request"),
            ControlRequest::ShellHide {
                id: "bar:DP-1".to_owned(),
            }
        );
        assert_eq!(
            parse(&["shell", "toggle", "launcher"])
                .expect("shell toggle")
                .to_request()
                .expect("ipc request"),
            ControlRequest::ShellToggle {
                id: "launcher".to_owned(),
            }
        );
        assert_eq!(
            parse(&["shell", "dispatch", "launcher", "toggle"])
                .expect("shell dispatch no args")
                .to_request()
                .expect("ipc request"),
            ControlRequest::ShellDispatch {
                target: "launcher".to_owned(),
                action: "toggle".to_owned(),
                args: Vec::new(),
            }
        );
        let dispatch_with_args = parse(&[
            "shell", "dispatch", "launcher", "open", "apps", "recent", "--json",
        ])
        .expect("shell dispatch with args and trailing --json");
        assert!(dispatch_with_args.json);
        assert_eq!(
            dispatch_with_args.to_request().expect("ipc request"),
            ControlRequest::ShellDispatch {
                target: "launcher".to_owned(),
                action: "open".to_owned(),
                args: vec!["apps".to_owned(), "recent".to_owned()],
            }
        );
        assert_eq!(
            parse(&["shell", "reload"])
                .expect("shell reload")
                .to_request()
                .expect("ipc request"),
            ControlRequest::ShellReload
        );
        assert_eq!(
            parse(&["shell", "restart"])
                .expect("shell restart")
                .to_request()
                .expect("ipc request"),
            ControlRequest::ShellRestart
        );
    }

    #[test]
    fn parses_doctor_subcommand_flags() {
        let bare = parse(&["doctor"]).expect("doctor");
        assert!(!bare.json);
        assert_eq!(bare.socket, None);
        assert_eq!(bare.command, Command::Doctor { strict: false });
        assert_eq!(bare.to_request(), None);

        let strict_json = parse(&["doctor", "--strict", "--json", "--socket", "/tmp/k.sock"])
            .expect("doctor --strict --json");
        assert!(strict_json.json);
        assert_eq!(strict_json.socket, Some(PathBuf::from("/tmp/k.sock")));
        assert_eq!(strict_json.command, Command::Doctor { strict: true });
        assert_eq!(strict_json.to_request(), None);
    }

    #[test]
    fn parses_capture_subcommands_and_region_formats() {
        assert_eq!(
            parse(&["capture", "overlay", "--mode", "video"])
                .expect("capture overlay")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Capture {
                action: CaptureAction::Overlay {
                    mode: Some(CaptureOverlayMode::Video),
                },
            }
        );
        assert_eq!(
            parse(&[
                "capture",
                "screenshot",
                "--region",
                "100,50 640x480",
                "--cursor",
                "--no-clipboard",
                "-o",
                "/tmp/out.png",
            ])
            .expect("capture screenshot region")
            .to_request()
            .expect("ipc request"),
            ControlRequest::Capture {
                action: CaptureAction::Screenshot {
                    target: CaptureTarget::Region {
                        x: 100,
                        y: 50,
                        width: 640,
                        height: 480,
                    },
                    include_cursor: true,
                    copy_to_clipboard: false,
                    save_path: Some("/tmp/out.png".to_owned()),
                },
            }
        );
        assert_eq!(
            parse(&[
                "capture", "record", "start", "--window", "42", "--audio", "both", "--fps", "30",
            ])
            .expect("capture record start")
            .to_request()
            .expect("ipc request"),
            ControlRequest::Capture {
                action: CaptureAction::RecordStart {
                    target: CaptureTarget::Window { id: 42 },
                    include_cursor: true,
                    audio: CaptureAudioMode::Both,
                    fps: 30,
                    save_path: None,
                },
            }
        );
        assert_eq!(
            parse(&["capture", "record", "stop"])
                .expect("capture record stop")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Capture {
                action: CaptureAction::RecordStop,
            }
        );
        assert_eq!(
            parse(&["capture", "status"])
                .expect("capture status")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Capture {
                action: CaptureAction::Status,
            }
        );
        assert_eq!(
            parse(&["settings"])
                .expect("settings bare")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Settings { page: None }
        );
        assert_eq!(
            parse(&["settings", "notifications"])
                .expect("settings notifications")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Settings {
                page: Some("notifications".to_owned()),
            }
        );
        assert_eq!(
            parse(&["workflow", "reload"])
                .expect("workflow reload")
                .to_request()
                .expect("ipc request"),
            ControlRequest::WorkflowReload
        );
    }

    #[test]
    fn parses_capture_region_with_optional_whitespace() {
        let valid_cases = [
            (
                "10,20,100x200",
                ParsedRegion {
                    x: 10,
                    y: 20,
                    width: 100,
                    height: 200,
                },
            ),
            (
                "10, 20, 100x200",
                ParsedRegion {
                    x: 10,
                    y: 20,
                    width: 100,
                    height: 200,
                },
            ),
            (
                "10,20, 100x200",
                ParsedRegion {
                    x: 10,
                    y: 20,
                    width: 100,
                    height: 200,
                },
            ),
            (
                "-10, -20, 100X200",
                ParsedRegion {
                    x: -10,
                    y: -20,
                    width: 100,
                    height: 200,
                },
            ),
            (
                "10,20 100x200",
                ParsedRegion {
                    x: 10,
                    y: 20,
                    width: 100,
                    height: 200,
                },
            ),
            (
                "10, 20 100x200",
                ParsedRegion {
                    x: 10,
                    y: 20,
                    width: 100,
                    height: 200,
                },
            ),
            (
                "10,20  100x200",
                ParsedRegion {
                    x: 10,
                    y: 20,
                    width: 100,
                    height: 200,
                },
            ),
            (
                "  -5, 15   640x480  ",
                ParsedRegion {
                    x: -5,
                    y: 15,
                    width: 640,
                    height: 480,
                },
            ),
            (
                "10, 20  100 x 200",
                ParsedRegion {
                    x: 10,
                    y: 20,
                    width: 100,
                    height: 200,
                },
            ),
            (
                "-10,-20 100x200",
                ParsedRegion {
                    x: -10,
                    y: -20,
                    width: 100,
                    height: 200,
                },
            ),
            (
                "10,\t20\t100x200",
                ParsedRegion {
                    x: 10,
                    y: 20,
                    width: 100,
                    height: 200,
                },
            ),
            (
                " 10 , 20 , 100 x 200 ",
                ParsedRegion {
                    x: 10,
                    y: 20,
                    width: 100,
                    height: 200,
                },
            ),
        ];

        for (raw, expected) in valid_cases {
            assert_eq!(
                parse_capture_region(raw),
                Ok(expected),
                "expected valid region parse for `{raw}`"
            );
        }
    }

    #[test]
    fn rejects_malformed_capture_regions() {
        let invalid_cases = [
            "",
            "   ",
            "10,20",
            "10,20,",
            "10,20,30,100x200",
            "10,20 30 100x200",
            "10,20,0x100",
            "10,20,100x0",
            "10,20 0x100",
            "10,20 100x0",
            "10 20 100x200",
            "10,20,100x200,300",
            "10,20 100x200 extra",
            "10, 100 x 200",
            "10,20,-100x200",
            "abc,20,100x200",
            "10,abc,100x200",
        ];

        for raw in invalid_cases {
            assert!(
                parse_capture_region(raw).is_err(),
                "expected malformed region `{raw}` to be rejected"
            );
        }
    }

    #[test]
    fn rejects_invalid_arguments_and_missing_required_fields() {
        let bad_cases: &[&[&str]] = &[
            &[],
            &["bogus"],
            &["workspace"],
            &["workspace", "0"],
            &["workspace", "-1"],
            &["workspace", "abc"],
            &["layout"],
            &["layout", "set"],
            &["layout", "set", "   "],
            &["layout", "cmd"],
            &["layout", "cmd", "   "],
            &["layout", "cmd", "set_column_width", "missing_equals"],
            &["layout", "cmd", "set_column_width", "=value"],
            &["overview"],
            &["overview", "bogus"],
            &["window"],
            &["window", "focus"],
            &["window", "focus", "not-a-number"],
            &["launcher"],
            &["launcher", "pin"],
            &["launcher", "pin", ""],
            &["launcher", "unpin"],
            &["launcher", "show", "   "],
            &["bar"],
            &["bar", "bogus"],
            &["theme"],
            &["theme", "set"],
            &["theme", "set", "  "],
            &["theme", "roundness"],
            &["shell"],
            &["shell", "show"],
            &["shell", "show", ""],
            &["shell", "hide"],
            &["shell", "toggle"],
            &["shell", "dispatch"],
            &["shell", "dispatch", "launcher"],
            &["shell", "dispatch", "", "toggle"],
            &["shell", "dispatch", "launcher", "  "],
            &["settings", "   "],
            &["workflow"],
            &["workflow", "bogus"],
            &["--socket", "", "ping"],
            &["--socket", "   ", "ping"],
        ];

        for case in bad_cases {
            assert!(
                parse(case).is_err(),
                "expected parse failure for invalid argv: {case:?}"
            );
        }
    }

    #[test]
    fn parses_night_light_subcommands_and_rejects_invalid_values() {
        assert_eq!(
            parse(&["night-light", "status"])
                .expect("night-light status")
                .to_request()
                .expect("ipc request"),
            ControlRequest::NightLight {
                command: NightLightCommand::Get,
            }
        );
        assert_eq!(
            parse(&["night-light", "get"])
                .expect("night-light get alias")
                .to_request()
                .expect("ipc request"),
            ControlRequest::NightLight {
                command: NightLightCommand::Get,
            }
        );
        assert_eq!(
            parse(&["night-light", "on"])
                .expect("night-light on")
                .to_request()
                .expect("ipc request"),
            ControlRequest::NightLight {
                command: NightLightCommand::On,
            }
        );
        assert_eq!(
            parse(&["night-light", "off"])
                .expect("night-light off")
                .to_request()
                .expect("ipc request"),
            ControlRequest::NightLight {
                command: NightLightCommand::Off,
            }
        );
        assert_eq!(
            parse(&["night-light", "toggle"])
                .expect("night-light toggle")
                .to_request()
                .expect("ipc request"),
            ControlRequest::NightLight {
                command: NightLightCommand::Toggle,
            }
        );
        assert_eq!(
            parse(&[
                "night-light",
                "set",
                "--temp",
                "3400K",
                "--mode",
                "schedule",
                "--start",
                "21:30",
                "--end",
                "06:45",
                "--transition",
                "25",
            ])
            .expect("night-light set schedule")
            .to_request()
            .expect("ipc request"),
            ControlRequest::NightLight {
                command: NightLightCommand::Set {
                    temperature_k: Some(3400),
                    mode: Some("schedule".to_owned()),
                    start_minute: Some(21 * 60 + 30),
                    end_minute: Some(6 * 60 + 45),
                    latitude_deg: None,
                    longitude_deg: None,
                    transition_mins: Some(25),
                },
            }
        );
        assert_eq!(
            parse(&[
                "night-light",
                "set",
                "--temp",
                "3200",
                "--mode",
                "solar",
                "--lat",
                "-33.8688",
                "--lon",
                "151.2093",
            ])
            .expect("night-light set solar")
            .to_request()
            .expect("ipc request"),
            ControlRequest::NightLight {
                command: NightLightCommand::Set {
                    temperature_k: Some(3200),
                    mode: Some("auto-solar".to_owned()),
                    start_minute: None,
                    end_minute: None,
                    latitude_deg: Some(-33.8688),
                    longitude_deg: Some(151.2093),
                    transition_mins: None,
                },
            }
        );

        let bad_night_light: &[&[&str]] = &[
            &["night-light"],
            &["night-light", "set"],
            &["night-light", "set", "--temp", "1699"],
            &["night-light", "set", "--temp", "6501"],
            &["night-light", "set", "--temp", "+3400"],
            &["night-light", "set", "--temp", "warm"],
            &["night-light", "set", "--mode", "bogus"],
            &["night-light", "set", "--start", "24:00"],
            &["night-light", "set", "--start", "21:60"],
            &["night-light", "set", "--start", "+9:30"],
            &["night-light", "set", "--end", "21:+5"],
            &["night-light", "set", "--end", "9:5"],
            &["night-light", "set", "--lat", "91.0"],
            &["night-light", "set", "--lon", "-181.0"],
            &["night-light", "set", "--transition", "999"],
        ];
        for case in bad_night_light {
            assert!(
                parse(case).is_err(),
                "expected parse failure for invalid night-light argv: {case:?}"
            );
        }
    }

    #[test]
    fn parses_lock_and_dpms_subcommands() {
        assert_eq!(
            parse(&["lock"])
                .expect("bare lock")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Lock {
                action: LockAction::Lock,
            }
        );
        assert_eq!(
            parse(&["lock", "lock"])
                .expect("explicit lock")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Lock {
                action: LockAction::Lock,
            }
        );
        let lock_status = parse(&["lock", "status", "--json"]).expect("lock status --json");
        assert!(lock_status.json);
        assert_eq!(
            lock_status.to_request().expect("ipc request"),
            ControlRequest::Lock {
                action: LockAction::Status,
            }
        );
        assert_eq!(
            parse(&["lock", "wake"])
                .expect("lock wake")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Lock {
                action: LockAction::Wake,
            }
        );

        assert_eq!(
            parse(&["dpms", "on"])
                .expect("dpms on")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Dpms {
                action: DpmsAction::On,
                output: None,
            }
        );
        assert_eq!(
            parse(&["dpms", "off", "--output", "DP-1"])
                .expect("dpms off --output DP-1")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Dpms {
                action: DpmsAction::Off,
                output: Some("DP-1".to_owned()),
            }
        );
        assert_eq!(
            parse(&["dpms", "--output", "eDP-1", "toggle"])
                .expect("dpms --output eDP-1 toggle")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Dpms {
                action: DpmsAction::Toggle,
                output: Some("eDP-1".to_owned()),
            }
        );
        let dpms_status =
            parse(&["dpms", "status", "--output", "HDMI-A-1", "--json"]).expect("dpms status");
        assert!(dpms_status.json);
        assert_eq!(
            dpms_status.to_request().expect("ipc request"),
            ControlRequest::Dpms {
                action: DpmsAction::Status,
                output: Some("HDMI-A-1".to_owned()),
            }
        );

        for invalid in [
            &["dpms"][..],
            &["dpms", "off", "--output", "   "][..],
            &["dpms", "invalid"][..],
            &["lock", "unlock"][..],
        ] {
            assert!(
                parse(invalid).is_err(),
                "expected parse failure for invalid lock/dpms argv: {invalid:?}"
            );
        }
    }

    #[test]
    fn parses_all_input_subcommands_and_translates_requests() {
        assert_eq!(
            parse(&["input", "status"])
                .expect("input status")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Input {
                command: InputCommand::Status,
            }
        );
        assert_eq!(
            parse(&["input", "devices"])
                .expect("input devices")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Input {
                command: InputCommand::Devices,
            }
        );
        assert_eq!(
            parse(&["input", "reload"])
                .expect("input reload")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Input {
                command: InputCommand::Reload,
            }
        );

        // Layout subcommands
        assert_eq!(
            parse(&["input", "layout", "get"])
                .expect("input layout get")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Input {
                command: InputCommand::LayoutGet,
            }
        );
        assert_eq!(
            parse(&["input", "layout", "next"])
                .expect("input layout next")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Input {
                command: InputCommand::LayoutNext,
            }
        );
        assert_eq!(
            parse(&["input", "layout", "prev"])
                .expect("input layout prev")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Input {
                command: InputCommand::LayoutPrev,
            }
        );
        assert_eq!(
            parse(&["input", "layout", "set", "de"])
                .expect("input layout set de")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Input {
                command: InputCommand::LayoutSet {
                    target: "de".to_owned(),
                },
            }
        );
        assert_eq!(
            parse(&["input", "layout", "set", "1"])
                .expect("input layout set 1")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Input {
                command: InputCommand::LayoutSet {
                    target: "1".to_owned(),
                },
            }
        );

        // Keyboard set
        assert_eq!(
            parse(&[
                "input",
                "keyboard",
                "set",
                "--layout",
                "us,de,jp",
                "--variant",
                ",nodeadkeys,",
                "--model",
                "pc105",
                "--options",
                "grp:win_space_toggle,caps:escape",
                "--repeat-delay",
                "200",
                "--repeat-rate",
                "50",
            ])
            .expect("input keyboard set all flags")
            .to_request()
            .expect("ipc request"),
            ControlRequest::Input {
                command: InputCommand::KeyboardSet {
                    layout: Some("us,de,jp".to_owned()),
                    variant: Some(",nodeadkeys,".to_owned()),
                    model: Some("pc105".to_owned()),
                    options: Some("grp:win_space_toggle,caps:escape".to_owned()),
                    repeat_delay: Some(200),
                    repeat_rate: Some(50),
                },
            }
        );
        // Boundary repeat values & clearing options with empty string
        assert_eq!(
            parse(&[
                "input",
                "keyboard",
                "set",
                "--options",
                "",
                "--repeat-delay",
                "100",
                "--repeat-rate",
                "0",
            ])
            .expect("input keyboard set min bounds")
            .to_request()
            .expect("ipc request"),
            ControlRequest::Input {
                command: InputCommand::KeyboardSet {
                    layout: None,
                    variant: None,
                    model: None,
                    options: Some(String::new()),
                    repeat_delay: Some(100),
                    repeat_rate: Some(0),
                },
            }
        );
        assert_eq!(
            parse(&[
                "input",
                "keyboard",
                "set",
                "--repeat-delay",
                "2000",
                "--repeat-rate",
                "200",
            ])
            .expect("input keyboard set max bounds")
            .to_request()
            .expect("ipc request"),
            ControlRequest::Input {
                command: InputCommand::KeyboardSet {
                    layout: None,
                    variant: None,
                    model: None,
                    options: None,
                    repeat_delay: Some(2000),
                    repeat_rate: Some(200),
                },
            }
        );

        // Touchpad set (all flags + negative accel_speed)
        assert_eq!(
            parse(&[
                "input",
                "touchpad",
                "set",
                "--tap",
                "true",
                "--tap-button-map",
                "lmr",
                "--natural-scroll",
                "false",
                "--click-method",
                "button-areas",
                "--scroll-method",
                "two-finger",
                "--dwt",
                "on",
                "--accel-speed",
                "-0.35",
                "--accel-profile",
                "flat",
                "--middle-emulation",
                "yes",
                "--left-handed",
                "0",
                "--scroll-factor",
                "1.5",
            ])
            .expect("input touchpad set all flags")
            .to_request()
            .expect("ipc request"),
            ControlRequest::Input {
                command: InputCommand::TouchpadSet {
                    tap: Some(true),
                    tap_button_map: Some(TapButtonMap::Lmr),
                    natural_scroll: Some(false),
                    click_method: Some(ClickMethod::ButtonAreas),
                    scroll_method: Some(ScrollMethod::TwoFinger),
                    dwt: Some(true),
                    accel_speed: Some(-0.35),
                    accel_profile: Some(AccelProfile::Flat),
                    middle_emulation: Some(true),
                    left_handed: Some(false),
                    scroll_factor: Some(1.5),
                },
            }
        );

        // Touchpad alternative enum values
        assert_eq!(
            parse(&[
                "input",
                "touchpad",
                "set",
                "--tap-button-map",
                "lrm",
                "--click-method",
                "clickfinger",
                "--scroll-method",
                "edge",
                "--accel-profile",
                "adaptive",
            ])
            .expect("touchpad enums 1")
            .to_request()
            .expect("ipc request"),
            ControlRequest::Input {
                command: InputCommand::TouchpadSet {
                    tap: None,
                    tap_button_map: Some(TapButtonMap::Lrm),
                    natural_scroll: None,
                    click_method: Some(ClickMethod::Clickfinger),
                    scroll_method: Some(ScrollMethod::Edge),
                    dwt: None,
                    accel_speed: None,
                    accel_profile: Some(AccelProfile::Adaptive),
                    middle_emulation: None,
                    left_handed: None,
                    scroll_factor: None,
                },
            }
        );
        assert_eq!(
            parse(&[
                "input",
                "touchpad",
                "set",
                "--click-method",
                "none",
                "--scroll-method",
                "on-button-down",
            ])
            .expect("touchpad enums 2")
            .to_request()
            .expect("ipc request"),
            ControlRequest::Input {
                command: InputCommand::TouchpadSet {
                    tap: None,
                    tap_button_map: None,
                    natural_scroll: None,
                    click_method: Some(ClickMethod::None),
                    scroll_method: Some(ScrollMethod::OnButtonDown),
                    dwt: None,
                    accel_speed: None,
                    accel_profile: None,
                    middle_emulation: None,
                    left_handed: None,
                    scroll_factor: None,
                },
            }
        );
        assert_eq!(
            parse(&["input", "touchpad", "set", "--scroll-method", "no-scroll"])
                .expect("touchpad no-scroll")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Input {
                command: InputCommand::TouchpadSet {
                    tap: None,
                    tap_button_map: None,
                    natural_scroll: None,
                    click_method: None,
                    scroll_method: Some(ScrollMethod::NoScroll),
                    dwt: None,
                    accel_speed: None,
                    accel_profile: None,
                    middle_emulation: None,
                    left_handed: None,
                    scroll_factor: None,
                },
            }
        );

        // Pointer set (all flags + boundary values)
        assert_eq!(
            parse(&[
                "input",
                "pointer",
                "set",
                "--accel-speed",
                "-1.0",
                "--accel-profile",
                "flat",
                "--natural-scroll",
                "true",
                "--left-handed",
                "true",
                "--middle-emulation",
                "false",
                "--scroll-factor",
                "0.1",
            ])
            .expect("input pointer set min bounds")
            .to_request()
            .expect("ipc request"),
            ControlRequest::Input {
                command: InputCommand::PointerSet {
                    accel_speed: Some(-1.0),
                    accel_profile: Some(AccelProfile::Flat),
                    natural_scroll: Some(true),
                    left_handed: Some(true),
                    middle_emulation: Some(false),
                    scroll_factor: Some(0.1),
                },
            }
        );
        assert_eq!(
            parse(&[
                "input",
                "pointer",
                "set",
                "--accel-speed",
                "1.0",
                "--scroll-factor",
                "10.0",
            ])
            .expect("input pointer set max bounds")
            .to_request()
            .expect("ipc request"),
            ControlRequest::Input {
                command: InputCommand::PointerSet {
                    accel_speed: Some(1.0),
                    accel_profile: None,
                    natural_scroll: None,
                    left_handed: None,
                    middle_emulation: None,
                    scroll_factor: Some(10.0),
                },
            }
        );

        // Cursor set
        assert_eq!(
            parse(&[
                "input", "cursor", "set", "--theme", "Adwaita", "--size", "32"
            ])
            .expect("input cursor set")
            .to_request()
            .expect("ipc request"),
            ControlRequest::Input {
                command: InputCommand::CursorSet {
                    theme: Some("Adwaita".to_owned()),
                    size: Some(32),
                },
            }
        );
        assert_eq!(
            parse(&["input", "cursor", "set", "--size", "16"])
                .expect("input cursor min size")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Input {
                command: InputCommand::CursorSet {
                    theme: None,
                    size: Some(16),
                },
            }
        );
        assert_eq!(
            parse(&["input", "cursor", "set", "--size", "64"])
                .expect("input cursor max size")
                .to_request()
                .expect("ipc request"),
            ControlRequest::Input {
                command: InputCommand::CursorSet {
                    theme: None,
                    size: Some(64),
                },
            }
        );
    }

    #[test]
    fn rejects_invalid_input_subcommand_arguments_and_ranges() {
        let bad_cases: &[&[&str]] = &[
            &["input"],
            &["input", "layout"],
            &["input", "layout", "set"],
            &["input", "layout", "set", "   "],
            &["input", "keyboard"],
            &["input", "keyboard", "set"],
            &["input", "keyboard", "set", "--layout", "  "],
            &["input", "keyboard", "set", "--repeat-delay", "99"],
            &["input", "keyboard", "set", "--repeat-delay", "2001"],
            &["input", "keyboard", "set", "--repeat-delay", "-10"],
            &["input", "keyboard", "set", "--repeat-rate", "-1"],
            &["input", "keyboard", "set", "--repeat-rate", "201"],
            &["input", "touchpad"],
            &["input", "touchpad", "set"],
            &["input", "touchpad", "set", "--tap", "maybe"],
            &["input", "touchpad", "set", "--tap-button-map", "rlm"],
            &["input", "touchpad", "set", "--click-method", "invalid"],
            &[
                "input",
                "touchpad",
                "set",
                "--scroll-method",
                "three-finger",
            ],
            &["input", "touchpad", "set", "--accel-profile", "linear"],
            &["input", "touchpad", "set", "--accel-speed", "-1.01"],
            &["input", "touchpad", "set", "--accel-speed", "1.01"],
            &["input", "touchpad", "set", "--accel-speed", "NaN"],
            &["input", "touchpad", "set", "--accel-speed", "inf"],
            &["input", "touchpad", "set", "--accel-speed", "-inf"],
            &["input", "touchpad", "set", "--scroll-factor", "0.09"],
            &["input", "touchpad", "set", "--scroll-factor", "10.01"],
            &["input", "touchpad", "set", "--scroll-factor", "-1.0"],
            &["input", "touchpad", "set", "--scroll-factor", "NaN"],
            &["input", "touchpad", "set", "--scroll-factor", "inf"],
            &["input", "pointer"],
            &["input", "pointer", "set"],
            &["input", "pointer", "set", "--accel-speed", "1.5"],
            &["input", "pointer", "set", "--accel-speed", "-2.0"],
            &["input", "pointer", "set", "--accel-speed", "NaN"],
            &["input", "pointer", "set", "--scroll-factor", "0.0"],
            &["input", "pointer", "set", "--scroll-factor", "12.0"],
            &["input", "pointer", "set", "--scroll-factor", "inf"],
            &["input", "pointer", "set", "--natural-scroll", "nope"],
            &["input", "cursor"],
            &["input", "cursor", "set"],
            &["input", "cursor", "set", "--theme", "   "],
            &["input", "cursor", "set", "--size", "15"],
            &["input", "cursor", "set", "--size", "65"],
            &["input", "cursor", "set", "--size", "0"],
            &["input", "cursor", "set", "--size", "-24"],
            &["input", "cursor", "set", "--size", "large"],
        ];

        for case in bad_cases {
            assert!(
                parse(case).is_err(),
                "expected parse failure for invalid input argv: {case:?}"
            );
        }
    }

    #[test]
    fn parses_window_stash_unstash_windows_alias_and_overview_v2_subcommands() {
        assert_eq!(
            parse(&["window", "stash"])
                .expect("window stash")
                .to_request(),
            Some(ControlRequest::StashWindow { id: None })
        );
        assert_eq!(
            parse(&["window", "stash", "42"])
                .expect("window stash id")
                .to_request(),
            Some(ControlRequest::StashWindow { id: Some(42) })
        );
        assert_eq!(
            parse(&["window", "unstash"])
                .expect("window unstash")
                .to_request(),
            Some(ControlRequest::UnstashWindow { id: None })
        );
        assert_eq!(
            parse(&["window", "unstash", "99"])
                .expect("window unstash id")
                .to_request(),
            Some(ControlRequest::UnstashWindow { id: Some(99) })
        );
        assert_eq!(
            parse(&["windows"]).expect("windows alias").to_request(),
            Some(ControlRequest::WindowList)
        );
        assert_eq!(
            parse(&["overview", "confirm-pull"])
                .expect("overview confirm-pull")
                .to_request(),
            Some(ControlRequest::Overview {
                action: OverviewAction::ConfirmPull,
            })
        );
        for (arg, expected) in [
            ("left", Direction::Left),
            ("right", Direction::Right),
            ("up", Direction::Up),
            ("down", Direction::Down),
        ] {
            assert_eq!(
                parse(&["overview", "move", arg])
                    .expect("overview move")
                    .to_request(),
                Some(ControlRequest::Overview {
                    action: OverviewAction::MoveSelection {
                        direction: expected,
                    },
                })
            );
        }
        assert_eq!(
            parse(&["overview", "jump-section", "-1"])
                .expect("overview jump-section")
                .to_request(),
            Some(ControlRequest::Overview {
                action: OverviewAction::JumpSection { delta: -1 },
            })
        );
        assert_eq!(
            parse(&["overview", "scroll", "-120.5"])
                .expect("overview scroll")
                .to_request(),
            Some(ControlRequest::Overview {
                action: OverviewAction::Scroll { delta_y: -120.5 },
            })
        );
        assert!(parse(&["overview", "scroll", "NaN"]).is_err());
        assert!(parse(&["overview", "move", "diagonal"]).is_err());
    }

    #[test]
    fn parses_all_sync_subcommands_and_typed_setting_values() {
        use serde_json::json;

        assert_eq!(
            parse(&["sync", "list"]).expect("sync list").to_request(),
            Some(ControlRequest::Sync {
                command: SyncCommand::List,
            })
        );
        assert_eq!(
            parse(&["sync", "status"])
                .expect("sync status")
                .to_request(),
            Some(ControlRequest::Sync {
                command: SyncCommand::Status,
            })
        );
        assert_eq!(
            parse(&["sync", "reload"])
                .expect("sync reload")
                .to_request(),
            Some(ControlRequest::Sync {
                command: SyncCommand::Reload,
            })
        );

        // Global tones
        for (arg, expected) in [
            ("default", SyncToneOverride::Default),
            ("darker", SyncToneOverride::Darker),
            ("lighter", SyncToneOverride::Lighter),
            ("contrast", SyncToneOverride::Contrast),
        ] {
            let req = parse(&["sync", "tone", arg])
                .expect("sync tone global")
                .to_request()
                .expect("request");
            assert_eq!(
                req,
                ControlRequest::Sync {
                    command: SyncCommand::SetTone {
                        target: None,
                        tone: expected,
                    },
                }
            );
        }

        // Per-target tone including `inherit`
        assert_eq!(
            parse(&["sync", "tone", "inherit", "--target", "kylver.kitty"])
                .expect("sync tone inherit --target")
                .to_request(),
            Some(ControlRequest::Sync {
                command: SyncCommand::SetTone {
                    target: Some("kylver.kitty".to_owned()),
                    tone: SyncToneOverride::Inherit,
                },
            })
        );
        assert_eq!(
            parse(&["sync", "tone", "darker", "--target", "kylver.ghostty"])
                .expect("sync tone darker --target")
                .to_request(),
            Some(ControlRequest::Sync {
                command: SyncCommand::SetTone {
                    target: Some("kylver.ghostty".to_owned()),
                    tone: SyncToneOverride::Darker,
                },
            })
        );

        // Preview & Run
        assert_eq!(
            parse(&["sync", "preview"])
                .expect("sync preview all")
                .to_request(),
            Some(ControlRequest::Sync {
                command: SyncCommand::Preview { target: None },
            })
        );
        assert_eq!(
            parse(&["sync", "preview", "kylver.kitty"])
                .expect("sync preview target")
                .to_request(),
            Some(ControlRequest::Sync {
                command: SyncCommand::Preview {
                    target: Some("kylver.kitty".to_owned()),
                },
            })
        );
        assert_eq!(
            parse(&["sync", "run"]).expect("sync run all").to_request(),
            Some(ControlRequest::Sync {
                command: SyncCommand::Run {
                    target: None,
                    force: false,
                },
            })
        );
        assert_eq!(
            parse(&["sync", "run", "--force"])
                .expect("sync run --force")
                .to_request(),
            Some(ControlRequest::Sync {
                command: SyncCommand::Run {
                    target: None,
                    force: true,
                },
            })
        );
        assert_eq!(
            parse(&["sync", "run", "kylver.kitty", "--force"])
                .expect("sync run target --force")
                .to_request(),
            Some(ControlRequest::Sync {
                command: SyncCommand::Run {
                    target: Some("kylver.kitty".to_owned()),
                    force: true,
                },
            })
        );

        // Enable / Disable / Auto / Reset / Revert
        assert_eq!(
            parse(&["sync", "enable", "kylver.kitty"])
                .expect("sync enable")
                .to_request(),
            Some(ControlRequest::Sync {
                command: SyncCommand::SetMode {
                    target: "kylver.kitty".to_owned(),
                    mode: SyncTargetMode::Enabled,
                },
            })
        );
        assert_eq!(
            parse(&["sync", "disable", "kylver.zed"])
                .expect("sync disable")
                .to_request(),
            Some(ControlRequest::Sync {
                command: SyncCommand::SetMode {
                    target: "kylver.zed".to_owned(),
                    mode: SyncTargetMode::Disabled,
                },
            })
        );
        assert_eq!(
            parse(&["sync", "auto", "kylver.kitty"])
                .expect("sync auto")
                .to_request(),
            Some(ControlRequest::Sync {
                command: SyncCommand::SetMode {
                    target: "kylver.kitty".to_owned(),
                    mode: SyncTargetMode::Auto,
                },
            })
        );
        assert_eq!(
            parse(&["sync", "reset", "kylver.kitty"])
                .expect("sync reset")
                .to_request(),
            Some(ControlRequest::Sync {
                command: SyncCommand::ResetSettings {
                    target: "kylver.kitty".to_owned(),
                },
            })
        );
        assert_eq!(
            parse(&["sync", "revert", "kylver.kitty"])
                .expect("sync revert")
                .to_request(),
            Some(ControlRequest::Sync {
                command: SyncCommand::Revert {
                    target: "kylver.kitty".to_owned(),
                },
            })
        );

        // Typed JSON parsing + bare string fallback for `sync set`
        for (raw, expected) in [
            ("true", json!(true)),
            ("false", json!(false)),
            ("0.85", json!(0.85)),
            ("42", json!(42)),
            ("-5", json!(-5)),
            (r#"["a","b"]"#, json!(["a", "b"])),
            (r#"{"k":1}"#, json!({"k": 1})),
            ("semantic", json!("semantic")),
            ("JetBrains Mono", json!("JetBrains Mono")),
            ("", json!("")),
        ] {
            let req = parse(&["sync", "set", "kylver.kitty", "some_key", raw])
                .expect("sync set")
                .to_request()
                .expect("request");
            assert_eq!(
                req,
                ControlRequest::Sync {
                    command: SyncCommand::SetSetting {
                        target: "kylver.kitty".to_owned(),
                        key: "some_key".to_owned(),
                        value: expected,
                    },
                },
                "mismatch for raw value {raw:?}"
            );
        }
    }

    #[test]
    fn rejects_invalid_sync_cli_arguments() {
        let bad_cases: &[&[&str]] = &[
            &["sync"],
            &["sync", "tone"],
            &["sync", "tone", "inherit"],
            &["sync", "tone", "bogus"],
            &["sync", "tone", "darker", "--target", "   "],
            &["sync", "preview", "   "],
            &["sync", "run", "   "],
            &["sync", "enable"],
            &["sync", "enable", "   "],
            &["sync", "disable"],
            &["sync", "auto"],
            &["sync", "set", "kylver.kitty", "key"],
            &["sync", "set", "kylver.kitty", "   ", "true"],
            &["sync", "reset"],
            &["sync", "revert"],
        ];

        for case in bad_cases {
            assert!(
                parse(case).is_err(),
                "expected parse failure for invalid sync argv: {case:?}"
            );
        }
    }
}
