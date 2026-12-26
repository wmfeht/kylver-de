// SPDX-License-Identifier: MIT

use clap::{ArgAction, Subcommand, ValueEnum};
use kylver_protocol::ipc::{ControlRequest, InputCommand};
use kylver_tokens::{AccelProfile, ClickMethod, ScrollMethod, TapButtonMap};

use super::parse_non_empty;

mod values;
pub use values::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TapButtonMapArg {
    Lrm,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ClickMethodArg {
    #[value(name = "button-areas")]
    ButtonAreas,
    Clickfinger,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ScrollMethodArg {
    #[value(name = "two-finger")]
    TwoFinger,
    Edge,
    #[value(name = "on-button-down")]
    OnButtonDown,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum AccelProfileArg {
    Adaptive,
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

#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum InputSubcommand {
    Status,

    Devices,

    Reload,

    Layout {
        #[command(subcommand)]
        command: InputLayoutSubcommand,
    },

    Keyboard {
        #[command(subcommand)]
        command: InputKeyboardSubcommand,
    },

    Touchpad {
        #[command(subcommand)]
        command: InputTouchpadSubcommand,
    },

    Pointer {
        #[command(subcommand)]
        command: InputPointerSubcommand,
    },

    Cursor {
        #[command(subcommand)]
        command: InputCursorSubcommand,
    },
}

impl InputSubcommand {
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

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum InputLayoutSubcommand {
    Get,

    Next,

    Prev,

    Set {
        #[arg(value_name = "TARGET", value_parser = parse_non_empty)]
        target: String,
    },
}

impl InputLayoutSubcommand {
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

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum InputKeyboardSubcommand {
    #[command(arg_required_else_help = true)]
    Set {
        #[arg(long, value_name = "LAYOUTS", value_parser = parse_non_empty)]
        layout: Option<String>,

        #[arg(long, value_name = "VARIANTS")]
        variant: Option<String>,

        #[arg(long, value_name = "MODEL")]
        model: Option<String>,

        #[arg(long, value_name = "OPTIONS")]
        options: Option<String>,

        #[arg(
            long = "repeat-delay",
            value_name = "MS",
            allow_hyphen_values = true,
            value_parser = parse_repeat_delay
        )]
        repeat_delay: Option<i32>,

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

#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum InputTouchpadSubcommand {
    #[command(arg_required_else_help = true)]
    Set {
        #[arg(long, value_name = "BOOL", action = ArgAction::Set, value_parser = parse_cli_bool)]
        tap: Option<bool>,

        #[arg(long = "tap-button-map", value_enum)]
        tap_button_map: Option<TapButtonMapArg>,

        #[arg(
            long = "natural-scroll",
            value_name = "BOOL",
            action = ArgAction::Set,
            value_parser = parse_cli_bool
        )]
        natural_scroll: Option<bool>,

        #[arg(long = "click-method", value_enum)]
        click_method: Option<ClickMethodArg>,

        #[arg(long = "scroll-method", value_enum)]
        scroll_method: Option<ScrollMethodArg>,

        #[arg(long, value_name = "BOOL", action = ArgAction::Set, value_parser = parse_cli_bool)]
        dwt: Option<bool>,

        #[arg(
            long = "accel-speed",
            value_name = "F64",
            allow_hyphen_values = true,
            value_parser = parse_accel_speed
        )]
        accel_speed: Option<f64>,

        #[arg(long = "accel-profile", value_enum)]
        accel_profile: Option<AccelProfileArg>,

        #[arg(
            long = "middle-emulation",
            value_name = "BOOL",
            action = ArgAction::Set,
            value_parser = parse_cli_bool
        )]
        middle_emulation: Option<bool>,

        #[arg(
            long = "left-handed",
            value_name = "BOOL",
            action = ArgAction::Set,
            value_parser = parse_cli_bool
        )]
        left_handed: Option<bool>,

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

#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum InputPointerSubcommand {
    #[command(arg_required_else_help = true)]
    Set {
        #[arg(
            long = "accel-speed",
            value_name = "F64",
            allow_hyphen_values = true,
            value_parser = parse_accel_speed
        )]
        accel_speed: Option<f64>,

        #[arg(long = "accel-profile", value_enum)]
        accel_profile: Option<AccelProfileArg>,

        #[arg(
            long = "natural-scroll",
            value_name = "BOOL",
            action = ArgAction::Set,
            value_parser = parse_cli_bool
        )]
        natural_scroll: Option<bool>,

        #[arg(
            long = "left-handed",
            value_name = "BOOL",
            action = ArgAction::Set,
            value_parser = parse_cli_bool
        )]
        left_handed: Option<bool>,

        #[arg(
            long = "middle-emulation",
            value_name = "BOOL",
            action = ArgAction::Set,
            value_parser = parse_cli_bool
        )]
        middle_emulation: Option<bool>,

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

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum InputCursorSubcommand {
    #[command(arg_required_else_help = true)]
    Set {
        #[arg(long, value_name = "NAME", value_parser = parse_non_empty)]
        theme: Option<String>,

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
