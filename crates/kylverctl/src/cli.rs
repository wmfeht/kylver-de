//! `clap`-derived CLI definition and [`ControlRequest`] translation for `kylverctl`.

use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};
use kylver_protocol::ipc::{
    BarAction, CaptureAction, CaptureAudioMode, CaptureOverlayMode, CaptureTarget, ControlRequest,
    LauncherAction, ThemeCommand, default_socket_path,
};
use kylver_tokens::{MAX_ROUNDNESS, MIN_ROUNDNESS, SemanticTokens, clamp_roundness};

/// Minimum valid parametric roundness percentage (`0%`, square corners).
pub const MIN_ROUNDNESS_PERCENT: u16 = 0;

/// Maximum valid parametric roundness percentage (`200%`, double base radius).
pub const MAX_ROUNDNESS_PERCENT: u16 = 200;

/// Native control CLI for the `kylver` Wayland compositor and `kylver-shell`.
#[derive(Debug, Clone, PartialEq, Eq, Parser)]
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

    /// Converts the parsed CLI subcommand into a wire [`ControlRequest`].
    #[must_use]
    pub fn to_request(&self) -> ControlRequest {
        self.command.to_request()
    }
}

/// Top-level `kylverctl` subcommands.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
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

    /// List, focus, close, or toggle floating state on top-level windows.
    Window {
        /// Window action to run.
        #[command(subcommand)]
        command: WindowSubcommand,
    },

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

    /// Inspect and dispatch commands to out-of-process `kylver-shell` panels.
    Shell {
        /// Shell action to run.
        #[command(subcommand)]
        command: ShellSubcommand,
    },

    /// Capture screenshots, record hardware-accelerated videos, or open the capture overlay.
    Capture {
        /// Capture action to run.
        #[command(subcommand)]
        command: CaptureSubcommand,
    },

    /// Ask the compositor session to shut down cleanly.
    Quit,
}

impl Command {
    /// Translates this CLI subcommand into a protocol [`ControlRequest`].
    #[must_use]
    pub fn to_request(&self) -> ControlRequest {
        match self {
            Self::Ping => ControlRequest::Ping,
            Self::Status => ControlRequest::Status,
            Self::Workspace { id } => ControlRequest::SwitchWorkspace { id: *id },
            Self::Layout { command } => command.to_request(),
            Self::Window { command } => command.to_request(),
            Self::Launcher { command } => command.to_request(),
            Self::Bar { command } => command.to_request(),
            Self::Theme { command } => command.to_request(),
            Self::Shell { command } => command.to_request(),
            Self::Capture { command } => command.to_request(),
            Self::Quit => ControlRequest::Quit,
        }
    }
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
        }
    }
}

/// Subcommands under `kylverctl window`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum WindowSubcommand {
    /// List open top-level windows.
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

    /// Reload TOML theme files from disk and broadcast updates atomically.
    Reload,

    /// Switch to a named theme preset (bundled presets include `kylver-dark`, `kylver-light`,
    /// `tokyo-night`, `catppuccin-mocha`, `nord`, `gruvbox-dark`).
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
            Self::Reload => ThemeCommand::Reload,
            Self::Set { name } => ThemeCommand::Set { name: name.clone() },
            Self::Roundness { percent } => ThemeCommand::Roundness { percent: *percent },
        };
        ControlRequest::Theme { command }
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
    let (xy_part, wh_part) = if let Some((a, b)) = trimmed.split_once(' ') {
        (a.trim(), b.trim())
    } else if let Some((x_s, rest)) = trimmed.split_once(',') {
        let Some((y_s, wh_s)) = rest.split_once(',') else {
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
        let (w, h) = parse_wh(wh_s.trim(), raw)?;
        return Ok(ParsedRegion {
            x,
            y,
            width: w,
            height: h,
        });
    } else {
        return Err(format!(
            "invalid region `{raw}`: expected `X,Y,WxH` or `X,Y WxH`"
        ));
    };

    let Some((x_s, y_s)) = xy_part.split_once(',') else {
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
    let (width, height) = parse_wh(wh_part, raw)?;
    Ok(ParsedRegion {
        x,
        y,
        width,
        height,
    })
}

fn parse_wh(part: &str, raw: &str) -> Result<(u32, u32), String> {
    let Some((w_s, h_s)) = part.split_once('x').or_else(|| part.split_once('X')) else {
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
        assert_eq!(ping.to_request(), ControlRequest::Ping);

        let status = parse(&["status", "--json"]).expect("status --json");
        assert!(status.json);
        assert_eq!(status.to_request(), ControlRequest::Status);

        let status_leading =
            parse(&["--json", "--socket", "/tmp/k.sock", "status"]).expect("leading global flags");
        assert!(status_leading.json);
        assert_eq!(status_leading.socket, Some(PathBuf::from("/tmp/k.sock")));
        assert_eq!(status_leading.socket_path(), PathBuf::from("/tmp/k.sock"));
        assert_eq!(status_leading.to_request(), ControlRequest::Status);

        let ws = parse(&["workspace", "3", "--socket", "/run/test.sock"]).expect("workspace 3");
        assert_eq!(ws.socket, Some(PathBuf::from("/run/test.sock")));
        assert_eq!(ws.to_request(), ControlRequest::SwitchWorkspace { id: 3 });

        let quit = parse(&["quit"]).expect("quit");
        assert_eq!(quit.to_request(), ControlRequest::Quit);
    }

    #[test]
    fn parses_all_layout_subcommands() {
        assert_eq!(
            parse(&["layout", "get"]).expect("layout get").to_request(),
            ControlRequest::LayoutGet
        );
        assert_eq!(
            parse(&["layout", "set", "dwindle"])
                .expect("layout set")
                .to_request(),
            ControlRequest::LayoutSet {
                id: "dwindle".to_owned()
            }
        );
        assert_eq!(
            parse(&["layout", "cycle"])
                .expect("layout cycle")
                .to_request(),
            ControlRequest::LayoutCycle
        );
        assert_eq!(
            parse(&["layout", "list"])
                .expect("layout list")
                .to_request(),
            ControlRequest::LayoutList
        );
    }

    #[test]
    fn parses_all_window_subcommands() {
        assert_eq!(
            parse(&["window", "list"])
                .expect("window list")
                .to_request(),
            ControlRequest::WindowList
        );
        assert_eq!(
            parse(&["window", "focus", "42"])
                .expect("window focus")
                .to_request(),
            ControlRequest::WindowFocus { id: 42 }
        );
        assert_eq!(
            parse(&["window", "close"])
                .expect("window close focused")
                .to_request(),
            ControlRequest::WindowClose { id: None }
        );
        assert_eq!(
            parse(&["window", "close", "99"])
                .expect("window close id")
                .to_request(),
            ControlRequest::WindowClose { id: Some(99) }
        );
        assert_eq!(
            parse(&["window", "float"])
                .expect("window float focused")
                .to_request(),
            ControlRequest::WindowToggleFloat { id: None }
        );
        assert_eq!(
            parse(&["window", "float", "7"])
                .expect("window float id")
                .to_request(),
            ControlRequest::WindowToggleFloat { id: Some(7) }
        );
    }

    #[test]
    fn parses_all_launcher_and_bar_subcommands() {
        assert_eq!(
            parse(&["launcher", "toggle"])
                .expect("launcher toggle")
                .to_request(),
            ControlRequest::Launcher {
                action: LauncherAction::Toggle,
                route: None,
                item_id: None,
            }
        );
        assert_eq!(
            parse(&["launcher", "toggle", "apps"])
                .expect("launcher toggle route")
                .to_request(),
            ControlRequest::Launcher {
                action: LauncherAction::Toggle,
                route: Some("apps".to_owned()),
                item_id: None,
            }
        );
        assert_eq!(
            parse(&["launcher", "show"])
                .expect("launcher show")
                .to_request(),
            ControlRequest::Launcher {
                action: LauncherAction::Show,
                route: None,
                item_id: None,
            }
        );
        assert_eq!(
            parse(&["launcher", "show", "windows"])
                .expect("launcher show route")
                .to_request(),
            ControlRequest::Launcher {
                action: LauncherAction::Show,
                route: Some("windows".to_owned()),
                item_id: None,
            }
        );
        assert_eq!(
            parse(&["launcher", "close"])
                .expect("launcher close")
                .to_request(),
            ControlRequest::Launcher {
                action: LauncherAction::Close,
                route: None,
                item_id: None,
            }
        );
        assert_eq!(
            parse(&["launcher", "refresh"])
                .expect("launcher refresh")
                .to_request(),
            ControlRequest::Launcher {
                action: LauncherAction::Refresh,
                route: None,
                item_id: None,
            }
        );
        assert_eq!(
            parse(&["launcher", "pin", "org.mozilla.firefox"])
                .expect("launcher pin")
                .to_request(),
            ControlRequest::Launcher {
                action: LauncherAction::Pin,
                route: None,
                item_id: Some("org.mozilla.firefox".to_owned()),
            }
        );
        assert_eq!(
            parse(&["launcher", "unpin", "org.mozilla.firefox"])
                .expect("launcher unpin")
                .to_request(),
            ControlRequest::Launcher {
                action: LauncherAction::Unpin,
                route: None,
                item_id: Some("org.mozilla.firefox".to_owned()),
            }
        );

        assert_eq!(
            parse(&["bar", "show"]).expect("bar show").to_request(),
            ControlRequest::Bar {
                action: BarAction::Show,
            }
        );
        assert_eq!(
            parse(&["bar", "hide"]).expect("bar hide").to_request(),
            ControlRequest::Bar {
                action: BarAction::Hide,
            }
        );
        assert_eq!(
            parse(&["bar", "toggle"]).expect("bar toggle").to_request(),
            ControlRequest::Bar {
                action: BarAction::Toggle,
            }
        );
    }

    #[test]
    fn parses_all_theme_subcommands_and_roundness_bounds() {
        assert_eq!(
            parse(&["theme", "get"]).expect("theme get").to_request(),
            ControlRequest::Theme {
                command: ThemeCommand::Get,
            }
        );
        assert_eq!(
            parse(&["theme", "reload"])
                .expect("theme reload")
                .to_request(),
            ControlRequest::Theme {
                command: ThemeCommand::Reload,
            }
        );
        assert_eq!(
            parse(&["theme", "set", "tokyo-night"])
                .expect("theme set")
                .to_request(),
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
                parsed.to_request(),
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
            parse(&["shell", "list"]).expect("shell list").to_request(),
            ControlRequest::ShellList
        );
        assert_eq!(
            parse(&["shell", "show", "bar:DP-1"])
                .expect("shell show")
                .to_request(),
            ControlRequest::ShellShow {
                id: "bar:DP-1".to_owned(),
            }
        );
        assert_eq!(
            parse(&["shell", "hide", "bar:DP-1"])
                .expect("shell hide")
                .to_request(),
            ControlRequest::ShellHide {
                id: "bar:DP-1".to_owned(),
            }
        );
        assert_eq!(
            parse(&["shell", "toggle", "launcher"])
                .expect("shell toggle")
                .to_request(),
            ControlRequest::ShellToggle {
                id: "launcher".to_owned(),
            }
        );
        assert_eq!(
            parse(&["shell", "dispatch", "launcher", "toggle"])
                .expect("shell dispatch no args")
                .to_request(),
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
            dispatch_with_args.to_request(),
            ControlRequest::ShellDispatch {
                target: "launcher".to_owned(),
                action: "open".to_owned(),
                args: vec!["apps".to_owned(), "recent".to_owned()],
            }
        );
        assert_eq!(
            parse(&["shell", "reload"])
                .expect("shell reload")
                .to_request(),
            ControlRequest::ShellReload
        );
    }

    #[test]
    fn parses_capture_subcommands_and_region_formats() {
        assert_eq!(
            parse(&["capture", "overlay", "--mode", "video"])
                .expect("capture overlay")
                .to_request(),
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
            .to_request(),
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
            .to_request(),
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
                .to_request(),
            ControlRequest::Capture {
                action: CaptureAction::RecordStop,
            }
        );
        assert_eq!(
            parse(&["capture", "status"])
                .expect("capture status")
                .to_request(),
            ControlRequest::Capture {
                action: CaptureAction::Status,
            }
        );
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
}
