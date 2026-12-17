// SPDX-License-Identifier: MIT

//! Input device commands and translation to IPC requests.

use clap::{ArgAction, Subcommand, ValueEnum};
use kylver_protocol::ipc::{ControlRequest, InputCommand};
use kylver_tokens::{AccelProfile, ClickMethod, ScrollMethod, TapButtonMap};

use super::parse_non_empty;

mod values;
pub use values::*;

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
