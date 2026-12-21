// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::RuleCommand;
use serde_json::Value;

use super::table::format_table;

pub(super) fn format_rules_response(
    command: &RuleCommand,
    message: Option<&str>,
    data: Option<&Value>,
) -> String {
    match command {
        RuleCommand::List => format_rules_list(message, data),
        RuleCommand::Inspect { .. } => format_rule_inspect(message, data),
        _ => message
            .map(str::to_owned)
            .unwrap_or_else(|| default_rules_confirmation(command)),
    }
}

pub(super) fn default_rules_confirmation(command: &RuleCommand) -> String {
    match command {
        RuleCommand::List => "Listed rules".to_owned(),
        RuleCommand::Reload => "Rules reloaded".to_owned(),
        RuleCommand::Inspect { id } => format!("Inspected rule '{id}'"),
        RuleCommand::TransparencyUpsert { id, .. } => {
            format!("Saved transparency rule '{id}'")
        }
        RuleCommand::TransparencyClear { id } => format!("Cleared transparency rule '{id}'"),
        RuleCommand::Suppress { id } => format!("Suppressed rule '{id}'"),
    }
}

fn rule_domains(config: Option<&Value>) -> String {
    let Some(obj) = config.and_then(Value::as_object) else {
        return "-".to_owned();
    };
    let mut domains = Vec::new();
    for key in ["placement", "transparency", "hdr"] {
        if obj.get(key).is_some_and(|v| !v.is_null()) {
            domains.push(key);
        }
    }
    if domains.is_empty() {
        "-".to_owned()
    } else {
        domains.join(",")
    }
}

fn format_rules_list(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(items) = data.and_then(|d| d.get("rules")).and_then(Value::as_array) else {
        return message.unwrap_or("No rules").to_owned();
    };
    if items.is_empty() {
        return "No window rules loaded.".to_owned();
    }
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|entry| {
            let id = entry.get("id").and_then(Value::as_str).unwrap_or("-");
            let layer = entry.get("layer").and_then(Value::as_str).unwrap_or("-");
            let config = entry.get("config");
            let enabled = config
                .and_then(|c| c.get("rule"))
                .and_then(|r| r.get("enabled"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let domains = rule_domains(config);
            let file = entry.get("filename").and_then(Value::as_str).unwrap_or("-");
            vec![
                id.to_owned(),
                layer.to_owned(),
                if enabled { "yes" } else { "no" }.to_owned(),
                domains,
                file.to_owned(),
            ]
        })
        .collect();
    format_table(&["ID", "LAYER", "ENABLED", "DOMAINS", "FILE"], &rows)
}

fn format_rule_inspect(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(val) = data else {
        return message.unwrap_or("Rule details unavailable").to_owned();
    };
    serde_json::to_string_pretty(val).unwrap_or_else(|_| val.to_string())
}
