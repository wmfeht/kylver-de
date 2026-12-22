// SPDX-License-Identifier: MIT

use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

use super::{Environment, ErrorCode, Validate, check, valid_id};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum WindowAction {
    Focus {
        window: String,
    },
    Close {
        window: String,
    },
    ToggleFloat {
        window: String,
    },
    Stash {
        window: String,
    },
    Unstash {
        window: String,
    },
    MoveWorkspace {
        window: String,
        workspace: NonZeroU32,
    },
    MoveOutput {
        window: String,
        output: String,
    },
}

impl Validate for WindowAction {
    fn validate(&self, _: Environment) -> Result<(), ErrorCode> {
        let window = match self {
            Self::Focus { window }
            | Self::Close { window }
            | Self::ToggleFloat { window }
            | Self::Stash { window }
            | Self::Unstash { window }
            | Self::MoveWorkspace { window, .. } => window,
            Self::MoveOutput { window, output } => {
                check(valid_id(output))?;
                window
            }
        };
        check(valid_id(window))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopAction {
    SwitchWorkspace {
        output: String,
        workspace: NonZeroU32,
    },
    SetLayout {
        output: String,
        layout: String,
    },
    CycleLayout {
        output: String,
    },
    #[serde(rename = "overview.open")]
    OverviewOpen {},
    #[serde(rename = "overview.close")]
    OverviewClose {},
    #[serde(rename = "overview.toggle")]
    OverviewToggle {},
    #[serde(rename = "overview.set_filter")]
    OverviewFilter {
        filter: String,
    },
    #[serde(rename = "overview.move_selection")]
    OverviewMove {
        direction: String,
    },
    #[serde(rename = "overview.confirm_pull")]
    OverviewConfirm {},
    #[serde(rename = "launcher.open")]
    LauncherOpen {},
    #[serde(rename = "launcher.close")]
    LauncherClose {},
    #[serde(rename = "launcher.toggle")]
    LauncherToggle {},
}

impl Validate for DesktopAction {
    fn validate(&self, _: Environment) -> Result<(), ErrorCode> {
        match self {
            Self::SwitchWorkspace { output, .. } | Self::CycleLayout { output } => {
                check(valid_id(output))
            }
            Self::SetLayout { output, layout } => check(valid_id(output) && valid_id(layout)),
            Self::OverviewMove { direction } => check(valid_id(direction)),
            _ => Ok(()),
        }
    }
}
