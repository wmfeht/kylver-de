// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use kylver_protocol::ipc::{ControlRequest, ControlResponse, RuleCommand, WindowRuleSummary};
use kylver_tokens::{
    RuleMutationOutcome, TransparencyRuleUpsert, clear_transparency_rule, default_rules_dirs,
    default_rules_dirs_with_env, discover_rules_in_dirs, suppress_rule, upsert_transparency_rule,
    user_rules_dir,
};

use super::LiveSettingsHost;

fn rules_dirs(host: &LiveSettingsHost) -> (Vec<PathBuf>, Option<PathBuf>) {
    if host.isolated_paths {
        let Some(ref xdg) = host.service_paths.xdg_env else {
            return (Vec::new(), None);
        };
        let dirs = default_rules_dirs_with_env(xdg, None, None);
        let user_dir = xdg.config_home().map(|c| c.join("kylver/rules"));
        return (dirs, user_dir);
    }
    (default_rules_dirs(), user_rules_dir())
}

fn load_rules_from_disk(host: &LiveSettingsHost) -> Vec<WindowRuleSummary> {
    let (dirs, user_dir) = rules_dirs(host);
    let (rules, _) = discover_rules_in_dirs(&dirs, user_dir.as_deref());
    rules
        .into_iter()
        .map(|rule| WindowRuleSummary {
            id: rule.id().to_owned(),
            filename: rule.filename,
            layer: rule.layer,
            config: rule.config,
        })
        .collect()
}

pub(in crate::host) fn load_window_rules(host: &LiveSettingsHost) -> Vec<WindowRuleSummary> {
    if !host.isolated_paths
        && let Ok(ControlResponse::Ok {
            data: Some(data), ..
        }) = host.send_ipc(&ControlRequest::Rules {
            command: RuleCommand::List,
        })
        && let Some(val) = data.get("rules")
        && let Ok(rules) = serde_json::from_value::<Vec<WindowRuleSummary>>(val.clone())
    {
        return rules;
    }
    load_rules_from_disk(host)
}

fn try_send_rule_mutation(
    host: &LiveSettingsHost,
    command: RuleCommand,
) -> Option<Result<RuleMutationOutcome, String>> {
    if host.isolated_paths {
        return None;
    }
    match host.send_ipc(&ControlRequest::Rules { command }) {
        Ok(ControlResponse::Ok {
            data: Some(data), ..
        }) => serde_json::from_value::<RuleMutationOutcome>(data)
            .ok()
            .map(Ok),
        Ok(ControlResponse::Err { message }) => Some(Err(message)),
        _ => None,
    }
}

pub(in crate::host) fn upsert_window_transparency_rule(
    host: &LiveSettingsHost,
    spec: &TransparencyRuleUpsert,
) -> Result<RuleMutationOutcome, String> {
    if let Some(res) = try_send_rule_mutation(
        host,
        RuleCommand::TransparencyUpsert {
            id: spec.id.clone(),
            label: spec.label.clone(),
            priority: spec.priority,
            enabled: spec.enabled,
            matcher: spec.matcher.clone().map(Box::new),
            transparency: spec.transparency.clone(),
        },
    ) {
        return res;
    }
    let (dirs, Some(user_dir)) = rules_dirs(host) else {
        return Err("user rules directory is unavailable".to_owned());
    };
    upsert_transparency_rule(&dirs, &user_dir, spec).map_err(|e| e.to_string())
}

pub(in crate::host) fn clear_window_transparency_rule(
    host: &LiveSettingsHost,
    id: &str,
) -> Result<RuleMutationOutcome, String> {
    if let Some(res) =
        try_send_rule_mutation(host, RuleCommand::TransparencyClear { id: id.to_owned() })
    {
        return res;
    }
    let (dirs, Some(user_dir)) = rules_dirs(host) else {
        return Err("user rules directory is unavailable".to_owned());
    };
    clear_transparency_rule(&dirs, &user_dir, id).map_err(|e| e.to_string())
}

pub(in crate::host) fn suppress_window_rule(
    host: &LiveSettingsHost,
    id: &str,
) -> Result<RuleMutationOutcome, String> {
    if let Some(res) = try_send_rule_mutation(host, RuleCommand::Suppress { id: id.to_owned() }) {
        return res;
    }
    let (dirs, Some(user_dir)) = rules_dirs(host) else {
        return Err("user rules directory is unavailable".to_owned());
    };
    suppress_rule(&dirs, &user_dir, id).map_err(|e| e.to_string())
}
