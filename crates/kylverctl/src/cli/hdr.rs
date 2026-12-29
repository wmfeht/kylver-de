// SPDX-License-Identifier: MIT

use clap::Subcommand;
use kylver_protocol::ipc::{ControlRequest, HdrCommand, HdrPopoverAction, HdrPresetTarget};

use super::parse_non_empty;

mod args;
mod calibrate;
mod color_profile;
mod parsers;

pub use args::*;
pub use calibrate::*;
pub use color_profile::*;

#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum HdrSubcommand {
    Status,

    Reload,

    #[command(name = "simulate-nested")]
    SimulateNested {
        #[arg(value_enum)]
        state: OnOffArg,
    },

    Popover {
        #[arg(value_enum, default_value_t = PopoverActionArg::Toggle)]
        action: PopoverActionArg,

        #[arg(long = "window", value_name = "ID")]
        window_id: Option<u64>,
    },

    Output {
        #[command(subcommand)]
        command: HdrOutputSubcommand,
    },

    Defaults {
        #[command(subcommand)]
        command: HdrDefaultsSubcommand,
    },

    Capture {
        #[command(subcommand)]
        command: HdrCaptureSubcommand,
    },

    Window {
        #[command(subcommand)]
        command: HdrWindowSubcommand,
    },

    Rules {
        #[command(subcommand)]
        command: HdrRulesSubcommand,
    },

    Presets {
        #[command(subcommand)]
        command: HdrPresetsSubcommand,
    },

    Calibration {
        #[command(subcommand)]
        command: HdrCalibrationSubcommand,
    },

    Profile {
        #[command(subcommand)]
        command: HdrProfileSubcommand,
    },

    Calibrate(Box<HdrCalibrateArgs>),

    Verify(Box<HdrVerifyArgs>),
}

#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum HdrCalibrationSubcommand {
    Status {
        #[arg(long = "output", value_name = "NAME", value_parser = parse_non_empty)]
        output: Option<String>,
    },

    Reload {
        #[arg(long = "output", value_name = "NAME", value_parser = parse_non_empty)]
        output: Option<String>,
    },

    Patch(HdrCalibrationPatchArgs),

    Clear {
        #[arg(long = "output", value_name = "NAME", value_parser = parse_non_empty)]
        output: String,

        #[arg(long = "session-id", value_name = "ID", default_value_t = 0)]
        session_id: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum HdrOutputSubcommand {
    Get {
        #[arg(value_name = "NAME", value_parser = parse_non_empty)]
        name: String,
    },

    Set(Box<HdrOutputSetArgs>),
}

#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum HdrDefaultsSubcommand {
    #[command(arg_required_else_help = true)]
    Set(Box<WindowPatchArgs>),
}

#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum HdrCaptureSubcommand {
    Get,

    #[command(arg_required_else_help = true)]
    Set(HdrCaptureSetArgs),
}

#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum HdrWindowSubcommand {
    Get {
        #[arg(long = "window", value_name = "ID")]
        window_id: Option<u64>,
    },

    #[command(arg_required_else_help = true)]
    Set {
        #[arg(long = "window", value_name = "ID")]
        window_id: Option<u64>,

        #[command(flatten)]
        patch: Box<WindowPatchArgs>,
    },

    Save {
        #[arg(long = "window", value_name = "ID")]
        window_id: Option<u64>,

        #[arg(long = "scope", value_enum)]
        scope: SaveScopeArg,

        #[arg(long = "label", value_name = "TEXT", value_parser = parse_non_empty)]
        label: Option<String>,

        #[arg(long = "output-scoped")]
        output_scoped: bool,
    },

    Reset {
        #[arg(long = "window", value_name = "ID")]
        window_id: Option<u64>,

        #[arg(long = "delete-saved")]
        delete_saved: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum HdrRulesSubcommand {
    List,

    #[command(arg_required_else_help = true)]
    Upsert(Box<HdrRuleUpsertArgs>),

    Delete {
        #[arg(value_name = "ID", value_parser = parse_non_empty)]
        id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum HdrPresetsSubcommand {
    List,

    Apply {
        #[arg(value_name = "SLUG", value_parser = parse_non_empty)]
        slug: String,

        #[arg(long = "window", value_name = "ID", conflicts_with_all = ["output", "defaults"])]
        window_id: Option<u64>,

        #[arg(long = "output", value_name = "NAME", conflicts_with_all = ["window_id", "defaults"], value_parser = parse_non_empty)]
        output: Option<String>,

        #[arg(long = "defaults", conflicts_with_all = ["window_id", "output"])]
        defaults: bool,
    },
}

impl HdrSubcommand {
    #[must_use]
    pub fn to_request(&self) -> Option<ControlRequest> {
        let command = match self {
            Self::Status => HdrCommand::Status,
            Self::Reload => HdrCommand::Reload,
            Self::SimulateNested { state } => HdrCommand::SimulateNested {
                enabled: state.as_bool(),
            },
            Self::Popover { action, window_id } => HdrCommand::Popover {
                action: HdrPopoverAction::from(*action),
                window_id: *window_id,
            },
            Self::Output { command } => match command {
                HdrOutputSubcommand::Get { name } => HdrCommand::OutputGet {
                    output: name.clone(),
                },
                HdrOutputSubcommand::Set(args) => HdrCommand::OutputSet {
                    output: args.name.clone(),
                    patch: args.to_patch(),
                },
            },
            Self::Defaults {
                command: HdrDefaultsSubcommand::Set(args),
            } => {
                let (sdr, hdr) = args.to_patches();
                HdrCommand::DefaultsSet { sdr, hdr }
            }
            Self::Capture { command } => match command {
                HdrCaptureSubcommand::Get => HdrCommand::CaptureGet,
                HdrCaptureSubcommand::Set(args) => HdrCommand::CaptureSet {
                    patch: args.to_patch(),
                },
            },
            Self::Window { command } => window_to_command(command),
            Self::Rules { command } => rules_to_command(command),
            Self::Presets { command } => presets_to_command(command),
            Self::Calibration { command } => calibration_to_command(command),
            Self::Profile { .. } | Self::Calibrate(_) | Self::Verify(_) => return None,
        };
        Some(ControlRequest::Hdr { command })
    }
}

fn calibration_to_command(command: &HdrCalibrationSubcommand) -> HdrCommand {
    match command {
        HdrCalibrationSubcommand::Status { output } => HdrCommand::CalibrationStatus {
            output: output.clone(),
        },
        HdrCalibrationSubcommand::Reload { output } => HdrCommand::CalibrationReload {
            output: output.clone(),
        },
        HdrCalibrationSubcommand::Patch(args) => HdrCommand::CalibrationPatchSet {
            output: args.output.clone(),
            session_id: args.session_id,
            encoding: args.encoding.into(),
            rgb: args.rgb,
            surround_rgb: args.surround,
            window_area_fraction: args.area,
            apply_calibration_lut: args.apply_lut,
            ttl_secs: args.ttl_secs,
        },
        HdrCalibrationSubcommand::Clear { output, session_id } => {
            HdrCommand::CalibrationPatchClear {
                output: output.clone(),
                session_id: *session_id,
            }
        }
    }
}

fn window_to_command(command: &HdrWindowSubcommand) -> HdrCommand {
    match command {
        HdrWindowSubcommand::Get { window_id } => HdrCommand::WindowGet {
            window_id: *window_id,
        },
        HdrWindowSubcommand::Set { window_id, patch } => {
            let (sdr, hdr) = patch.to_patches();
            HdrCommand::WindowSet {
                window_id: *window_id,
                sdr,
                hdr,
            }
        }
        HdrWindowSubcommand::Save {
            window_id,
            scope,
            label,
            output_scoped,
        } => HdrCommand::WindowSave {
            window_id: *window_id,
            scope: (*scope).into(),
            label: label.clone(),
            output_scoped: *output_scoped,
        },
        HdrWindowSubcommand::Reset {
            window_id,
            delete_saved,
        } => HdrCommand::WindowReset {
            window_id: *window_id,
            delete_saved: *delete_saved,
        },
    }
}

fn rules_to_command(command: &HdrRulesSubcommand) -> HdrCommand {
    match command {
        HdrRulesSubcommand::List => HdrCommand::RuleList,
        HdrRulesSubcommand::Upsert(args) => HdrCommand::RuleUpsert {
            rule: args.to_rule(),
        },
        HdrRulesSubcommand::Delete { id } => HdrCommand::RuleDelete { id: id.clone() },
    }
}

fn presets_to_command(command: &HdrPresetsSubcommand) -> HdrCommand {
    match command {
        HdrPresetsSubcommand::List => HdrCommand::PresetList,
        HdrPresetsSubcommand::Apply {
            slug,
            window_id,
            output,
            defaults: _,
        } => {
            let target = if let Some(id) = window_id {
                HdrPresetTarget::Window { window_id: *id }
            } else if let Some(name) = output {
                HdrPresetTarget::Output { name: name.clone() }
            } else {
                HdrPresetTarget::Defaults
            };
            HdrCommand::PresetApply {
                target,
                slug: slug.clone(),
            }
        }
    }
}
