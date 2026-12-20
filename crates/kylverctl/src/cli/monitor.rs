// SPDX-License-Identifier: MIT

//! Monitor commands and conversion of display units to wire values.

use clap::Subcommand;
use kylver_protocol::ipc::{ControlRequest, MonitorCommand, TearingPolicy};

use super::{input::parse_cli_bool, parse_non_empty};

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

    /// Apply and persist display resolution, refresh rate, fractional scale, rotation, layout, or
    /// HDR mode.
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

        /// Binary HDR mode toggle (`on` or `off`).
        #[arg(long, value_name = "on|off", value_parser = parse_cli_bool)]
        hdr: Option<bool>,

        /// Skip the 15-second revert confirmation guard when enabling HDR.
        #[arg(long)]
        confirm: bool,
    },

    /// Confirm a pending 15-second HDR display confirmation and persist `monitors.toml`.
    Confirm {
        /// Target connector name (e.g. `DP-1`, `eDP-1`).
        #[arg(value_name = "NAME", value_parser = parse_non_empty)]
        name: String,
    },

    /// Immediately revert a pending 15-second HDR display confirmation back to SDR.
    Revert {
        /// Target connector name (e.g. `DP-1`, `eDP-1`).
        #[arg(value_name = "NAME", value_parser = parse_non_empty)]
        name: String,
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
                hdr,
                confirm,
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
                hdr: *hdr,
                confirm: *confirm,
                suppress_confirm_popover: false,
            },
            Self::Confirm { name } => MonitorCommand::Confirm { name: name.clone() },
            Self::Revert { name } => MonitorCommand::Revert { name: name.clone() },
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
