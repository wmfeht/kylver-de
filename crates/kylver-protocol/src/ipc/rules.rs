// SPDX-License-Identifier: MIT

use kylver_tokens::rules::{
    RuleSourceLayer, TransparencyRuleSection, WindowRuleConfig, WindowRuleMatch,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowRuleSummary {
    pub id: String,
    pub filename: String,
    pub layer: RuleSourceLayer,
    pub config: WindowRuleConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum RuleCommand {
    List,
    Reload,
    Inspect {
        id: String,
    },
    TransparencyUpsert {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        priority: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        matcher: Option<Box<WindowRuleMatch>>,
        transparency: TransparencyRuleSection,
    },
    TransparencyClear {
        id: String,
    },
    Suppress {
        id: String,
    },
}
