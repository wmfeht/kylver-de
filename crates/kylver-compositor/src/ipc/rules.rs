// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use kylver_protocol::ipc::{ControlResponse, RuleCommand, WindowRuleSummary};
use kylver_tokens::rules::{
    TransparencyRuleUpsert, clear_transparency_rule, suppress_rule, upsert_transparency_rule,
};
use serde_json::json;

use crate::state::KylverState;

fn rule_summary(rule: &kylver_tokens::WindowRule) -> WindowRuleSummary {
    WindowRuleSummary {
        id: rule.id().to_owned(),
        filename: rule.filename.clone(),
        layer: rule.layer,
        config: rule.config.clone(),
    }
}

fn require_user_rules_dir(state: &KylverState) -> Result<(Vec<PathBuf>, PathBuf), ControlResponse> {
    let user_dir = state
        .rules_store
        .user_dir()
        .map(std::path::Path::to_path_buf)
        .ok_or_else(|| ControlResponse::err("rules user directory is not configured"))?;
    let dirs = state.rules_store.dirs().to_vec();
    Ok((dirs, user_dir))
}

fn reload_rules_payload(state: &mut KylverState) -> serde_json::Value {
    let errors: Vec<serde_json::Value> = state
        .rules_store
        .reload()
        .iter()
        .map(|err| {
            json!({
                "path": err.path.display().to_string(),
                "message": err.message,
            })
        })
        .collect();
    state.needs_redraw = true;
    json!({
        "rule_count": state.rules_store.rules().len(),
        "errors": errors,
    })
}

pub(super) fn handle(state: &mut KylverState, command: RuleCommand) -> ControlResponse {
    match command {
        RuleCommand::List => {
            let rules: Vec<WindowRuleSummary> =
                state.rules_store.rules().iter().map(rule_summary).collect();
            let errors: Vec<serde_json::Value> = state
                .rules_store
                .last_errors()
                .iter()
                .map(|err| {
                    json!({
                        "path": err.path.display().to_string(),
                        "message": err.message,
                    })
                })
                .collect();
            ControlResponse::ok_data(
                format!("{} rule(s)", rules.len()),
                json!({
                    "rules": rules,
                    "errors": errors,
                }),
            )
        }
        RuleCommand::Reload => {
            let payload = reload_rules_payload(state);
            let count = state.rules_store.rules().len();
            ControlResponse::ok_data(format!("Reloaded {count} rule(s)"), payload)
        }
        RuleCommand::Inspect { id } => {
            let trimmed = id.trim();
            let Some(rule) = state
                .rules_store
                .rules()
                .iter()
                .find(|r| r.id() == trimmed || r.filename == trimmed)
            else {
                return ControlResponse::err(format!("rule '{trimmed}' not found"));
            };
            ControlResponse::ok_data(
                rule.id().to_owned(),
                serde_json::to_value(rule_summary(rule)).unwrap_or_else(|_| json!({})),
            )
        }
        RuleCommand::TransparencyUpsert {
            id,
            label,
            priority,
            enabled,
            matcher,
            transparency,
        } => {
            let (dirs, user_dir) = match require_user_rules_dir(state) {
                Ok(pair) => pair,
                Err(resp) => return resp,
            };
            let existing = state
                .rules_store
                .rules()
                .iter()
                .any(|r| r.id() == id.trim());
            if !existing && matcher.as_ref().is_none_or(|m| !m.has_criterion()) {
                return ControlResponse::err(
                    "new transparency rule requires at least one [match] criterion",
                );
            }
            let spec = TransparencyRuleUpsert {
                id,
                label,
                priority,
                enabled,
                matcher: matcher.map(|m| *m),
                transparency,
            };
            match upsert_transparency_rule(&dirs, &user_dir, &spec) {
                Ok(outcome) => {
                    let _ = state.rules_store.reload();
                    state.needs_redraw = true;
                    ControlResponse::ok_data(
                        format!("Saved transparency rule '{}'", outcome.id),
                        serde_json::to_value(outcome).unwrap_or_else(|_| json!({})),
                    )
                }
                Err(err) => ControlResponse::err(err.to_string()),
            }
        }
        RuleCommand::TransparencyClear { id } => {
            let (dirs, user_dir) = match require_user_rules_dir(state) {
                Ok(pair) => pair,
                Err(resp) => return resp,
            };
            match clear_transparency_rule(&dirs, &user_dir, &id) {
                Ok(outcome) => {
                    let _ = state.rules_store.reload();
                    state.needs_redraw = true;
                    ControlResponse::ok_data(
                        format!("Cleared transparency rule '{}'", outcome.id),
                        serde_json::to_value(outcome).unwrap_or_else(|_| json!({})),
                    )
                }
                Err(err) => ControlResponse::err(err.to_string()),
            }
        }
        RuleCommand::Suppress { id } => {
            let (dirs, user_dir) = match require_user_rules_dir(state) {
                Ok(pair) => pair,
                Err(resp) => return resp,
            };
            match suppress_rule(&dirs, &user_dir, &id) {
                Ok(outcome) => {
                    let _ = state.rules_store.reload();
                    state.needs_redraw = true;
                    ControlResponse::ok_data(
                        format!("Suppressed rule '{}'", outcome.id),
                        serde_json::to_value(outcome).unwrap_or_else(|_| json!({})),
                    )
                }
                Err(err) => ControlResponse::err(err.to_string()),
            }
        }
    }
}
