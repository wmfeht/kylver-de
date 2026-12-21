// SPDX-License-Identifier: MIT

use clap::{ArgAction, Args, Subcommand, ValueEnum};
use kylver_protocol::ipc::{ControlRequest, RuleCommand};
use kylver_tokens::{
    hdr::MatchPattern,
    rules::{TransparencyMode, TransparencyRuleSection, WindowRuleMatch},
};

use crate::cli::input::parse_cli_bool;

#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum RulesSubcommand {
    List,
    Reload,
    Inspect {
        #[arg(value_name = "ID")]
        id: String,
    },
    Transparency {
        #[command(subcommand)]
        command: RulesTransparencySubcommand,
    },
    Suppress {
        #[arg(value_name = "ID")]
        id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum RulesTransparencySubcommand {
    Set(TransparencySetArgs),
    Clear {
        #[arg(value_name = "ID")]
        id: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TransparencyModeArg {
    Compositor,
    Native,
}

impl From<TransparencyModeArg> for TransparencyMode {
    fn from(value: TransparencyModeArg) -> Self {
        match value {
            TransparencyModeArg::Compositor => Self::Compositor,
            TransparencyModeArg::Native => Self::Native,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Args)]
pub struct TransparencySetArgs {
    #[arg(value_name = "ID")]
    pub id: String,
    #[arg(long, value_name = "LABEL")]
    pub label: Option<String>,
    #[arg(long, value_name = "APP_ID")]
    pub app_id: Option<String>,
    #[arg(long, value_name = "GLOB")]
    pub app_id_glob: Option<String>,
    #[arg(long, value_name = "TITLE")]
    pub title: Option<String>,
    #[arg(long, value_name = "GLOB")]
    pub title_glob: Option<String>,
    #[arg(long, value_name = "OUTPUT")]
    pub output: Option<String>,
    #[arg(long, value_name = "PRIORITY")]
    pub priority: Option<i32>,
    #[arg(long, action = ArgAction::Set, value_parser = parse_cli_bool, value_name = "BOOL")]
    pub enabled: Option<bool>,
    #[arg(long, value_enum)]
    pub mode: Option<TransparencyModeArg>,
    #[arg(long, value_name = "OPACITY")]
    pub opacity: Option<f32>,
    #[arg(long, value_name = "MULT")]
    pub unfocused_multiplier: Option<f32>,
    #[arg(long, action = ArgAction::Set, value_parser = parse_cli_bool, value_name = "BOOL")]
    pub blur: Option<bool>,
    #[arg(long, action = ArgAction::Set, value_parser = parse_cli_bool, value_name = "BOOL")]
    pub fullscreen_exempt: Option<bool>,
}

impl RulesSubcommand {
    #[must_use]
    pub fn to_request(&self) -> ControlRequest {
        let command = match self {
            Self::List => RuleCommand::List,
            Self::Reload => RuleCommand::Reload,
            Self::Inspect { id } => RuleCommand::Inspect { id: id.clone() },
            Self::Suppress { id } => RuleCommand::Suppress { id: id.clone() },
            Self::Transparency { command } => match command {
                RulesTransparencySubcommand::Clear { id } => {
                    RuleCommand::TransparencyClear { id: id.clone() }
                }
                RulesTransparencySubcommand::Set(args) => build_transparency_upsert(args),
            },
        };
        ControlRequest::Rules { command }
    }
}

fn build_transparency_upsert(args: &TransparencySetArgs) -> RuleCommand {
    let app_id = args
        .app_id
        .as_deref()
        .map(|v| MatchPattern::Exact(v.to_owned()))
        .or_else(|| {
            args.app_id_glob
                .as_deref()
                .map(|v| MatchPattern::Glob(v.to_owned()))
        });
    let title = args
        .title
        .as_deref()
        .map(|v| MatchPattern::Exact(v.to_owned()))
        .or_else(|| {
            args.title_glob
                .as_deref()
                .map(|v| MatchPattern::Glob(v.to_owned()))
        });
    let has_matcher = app_id.is_some() || title.is_some() || args.output.is_some();
    let matcher = has_matcher.then(|| {
        Box::new(WindowRuleMatch {
            app_id,
            title,
            output: args.output.clone(),
            ..WindowRuleMatch::default()
        })
    });
    RuleCommand::TransparencyUpsert {
        id: args.id.clone(),
        label: args.label.clone(),
        priority: args.priority,
        enabled: args.enabled,
        matcher,
        transparency: TransparencyRuleSection {
            mode: args.mode.map(Into::into),
            opacity: args.opacity,
            unfocused_multiplier: args.unfocused_multiplier,
            blur: args.blur,
            fullscreen_exempt: args.fullscreen_exempt.unwrap_or(true),
        },
    }
}
