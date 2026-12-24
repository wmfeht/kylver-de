// SPDX-License-Identifier: MIT

//! HDR inspection, calibration, per-window profile, rule, capture, and preset subcommands.

use clap::Subcommand;
use kylver_protocol::ipc::{ControlRequest, HdrCommand, HdrPopoverAction, HdrPresetTarget};

use super::parse_non_empty;

mod args;
mod calibrate;
mod parsers;

pub use args::*;
pub use calibrate::*;

/// Subcommands under `kylverctl hdr`.
#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum HdrSubcommand {
    /// Show complete HDR status across outputs, defaults, capture policy, and rules.
    Status,

    /// Reload `~/.config/kylver/hdr.toml` from disk immediately.
    Reload,

    /// Toggle simulated HDR preview mode on the nested development backend.
    #[command(name = "simulate-nested")]
    SimulateNested {
        /// Enable (`on`) or disable (`off`) simulated HDR preview.
        #[arg(value_enum)]
        state: OnOffArg,
    },

    /// Toggle, open, or close the live HDR overlay popover (`HdrPopoverSurface`).
    Popover {
        /// Popover action (`toggle`, `open`, or `close`; defaults to `toggle`).
        #[arg(value_enum, default_value_t = PopoverActionArg::Toggle)]
        action: PopoverActionArg,

        /// Optional target window ID (`None` targets the focused window or output tab).
        #[arg(long = "window", value_name = "ID")]
        window_id: Option<u64>,
    },

    /// Inspect or configure per-output HDR calibration and defaults.
    Output {
        /// Output HDR operation.
        #[command(subcommand)]
        command: HdrOutputSubcommand,
    },

    /// Update global `[defaults.sdr]` and `[defaults.hdr]` settings.
    Defaults {
        /// Defaults operation.
        #[command(subcommand)]
        command: HdrDefaultsSubcommand,
    },

    /// Inspect or configure `[capture]` HDR screenshot and recording policy.
    Capture {
        /// Capture HDR operation.
        #[command(subcommand)]
        command: HdrCaptureSubcommand,
    },

    /// Inspect, live-edit, save, or reset per-window HDR overrides.
    Window {
        /// Window HDR operation.
        #[command(subcommand)]
        command: HdrWindowSubcommand,
    },

    /// List, upsert, or delete persisted `[[window_rules]]` entries.
    Rules {
        /// Rule management operation.
        #[command(subcommand)]
        command: HdrRulesSubcommand,
    },

    /// List or apply built-in HDR presets.
    Presets {
        /// Preset operation.
        #[command(subcommand)]
        command: HdrPresetsSubcommand,
    },

    Calibration {
        #[command(subcommand)]
        command: HdrCalibrationSubcommand,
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

/// Subcommands under `kylverctl hdr output`.
#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum HdrOutputSubcommand {
    /// Inspect calibration and defaults for a single output.
    Get {
        /// Wayland output connector name (e.g. `DP-1`, `eDP-1`).
        #[arg(value_name = "NAME", value_parser = parse_non_empty)]
        name: String,
    },

    /// Update calibration or default mapping overrides for a single output.
    Set(Box<HdrOutputSetArgs>),
}

/// Subcommands under `kylverctl hdr defaults`.
#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum HdrDefaultsSubcommand {
    /// Update global `[defaults.sdr]` and/or `[defaults.hdr]`.
    #[command(arg_required_else_help = true)]
    Set(Box<WindowPatchArgs>),
}

/// Subcommands under `kylverctl hdr capture`.
#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum HdrCaptureSubcommand {
    /// Show current `[capture]` HDR screenshot and recording policy.
    Get,

    /// Update `[capture]` HDR screenshot and recording policy.
    #[command(arg_required_else_help = true)]
    Set(HdrCaptureSetArgs),
}

/// Subcommands under `kylverctl hdr window`.
#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum HdrWindowSubcommand {
    /// Inspect the resolved HDR profile and provenance for a window.
    Get {
        /// Optional window ID (defaults to the focused window).
        #[arg(long = "window", value_name = "ID")]
        window_id: Option<u64>,
    },

    /// Apply a live Tier 3 session override patch to a window (zero disk I/O).
    #[command(arg_required_else_help = true)]
    Set {
        /// Optional window ID (defaults to the focused window).
        #[arg(long = "window", value_name = "ID")]
        window_id: Option<u64>,

        /// SDR -> HDR / HDR patch flags and `--clear` entries.
        #[command(flatten)]
        patch: Box<WindowPatchArgs>,
    },

    /// Persist a window's effective HDR overrides as an `app` or `window` rule.
    Save {
        /// Optional window ID (defaults to the focused window).
        #[arg(long = "window", value_name = "ID")]
        window_id: Option<u64>,

        /// Rule scope (`app` or `window`).
        #[arg(long = "scope", value_enum)]
        scope: SaveScopeArg,

        /// Optional human-readable label for the saved rule.
        #[arg(long = "label", value_name = "TEXT", value_parser = parse_non_empty)]
        label: Option<String>,

        /// Scope the saved rule strictly to the window's current output.
        #[arg(long = "output-scoped")]
        output_scoped: bool,
    },

    /// Clear a window's live session override and optionally delete its non-inherited saved rule.
    Reset {
        /// Optional window ID (defaults to the focused window).
        #[arg(long = "window", value_name = "ID")]
        window_id: Option<u64>,

        /// Also delete the window's active non-inherited saved rule from `hdr.toml`.
        #[arg(long = "delete-saved")]
        delete_saved: bool,
    },
}

/// Subcommands under `kylverctl hdr rules`.
#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum HdrRulesSubcommand {
    /// List all persisted `[[window_rules]]` entries.
    List,

    /// Insert or update a persisted window rule by `id` via JSON, file, or flags.
    #[command(arg_required_else_help = true)]
    Upsert(Box<HdrRuleUpsertArgs>),

    /// Delete a persisted window rule by unique `id`.
    Delete {
        /// Stable rule identifier to delete.
        #[arg(value_name = "ID", value_parser = parse_non_empty)]
        id: String,
    },
}

/// Subcommands under `kylverctl hdr presets`.
#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum HdrPresetsSubcommand {
    /// List all built-in HDR presets.
    List,

    /// Apply a built-in HDR preset to a window, an output, or global defaults.
    Apply {
        /// Preset slug (e.g. `default`, `reference`, `vivid`, `cinema`, `night`).
        #[arg(value_name = "SLUG", value_parser = parse_non_empty)]
        slug: String,

        /// Apply the preset as a live session override onto a window ID.
        #[arg(long = "window", value_name = "ID", conflicts_with_all = ["output", "defaults"])]
        window_id: Option<u64>,

        /// Apply the preset onto an output's default overrides.
        #[arg(long = "output", value_name = "NAME", conflicts_with_all = ["window_id", "defaults"], value_parser = parse_non_empty)]
        output: Option<String>,

        /// Apply the preset onto global `[defaults]` (default target).
        #[arg(long = "defaults", conflicts_with_all = ["window_id", "output"])]
        defaults: bool,
    },
}

impl HdrSubcommand {
    /// Converts this HDR subcommand into a [`ControlRequest`].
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
            Self::Calibrate(_) | Self::Verify(_) => return None,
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
