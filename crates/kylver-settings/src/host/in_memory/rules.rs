// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use kylver_protocol::ipc::WindowRuleSummary;
use kylver_tokens::{
    RuleMeta, RuleMutationKind, RuleMutationOutcome, RuleSourceLayer, TransparencyRuleUpsert,
    WindowRuleConfig, has_any_domain_section, sanitize_rule_id,
};

use super::InMemorySettingsHost;

fn rule_path(id: &str) -> PathBuf {
    PathBuf::from(format!("/mem/rules/{id}.toml"))
}

pub(in crate::host) fn load_window_rules(host: &InMemorySettingsHost) -> Vec<WindowRuleSummary> {
    host.lock().window_rules.clone()
}

pub(in crate::host) fn upsert_window_transparency_rule(
    host: &InMemorySettingsHost,
    spec: &TransparencyRuleUpsert,
) -> Result<RuleMutationOutcome, String> {
    let id = sanitize_rule_id(&spec.id).map_err(|e| e.to_string())?;
    let mut g = host.lock();
    if let Some(existing) = g.window_rules.iter_mut().find(|r| r.id == id) {
        existing.layer = RuleSourceLayer::User;
        existing.config.rule.id.clone_from(&id);
        if let Some(ref label) = spec.label {
            existing.config.rule.label.clone_from(label);
        }
        if let Some(priority) = spec.priority {
            existing.config.rule.priority = priority;
        }
        if let Some(enabled) = spec.enabled {
            existing.config.rule.enabled = enabled;
        }
        if let Some(ref matcher) = spec.matcher {
            existing.config.matcher = matcher.clone();
        }
        existing.config.transparency = Some(spec.transparency.clone());
    } else {
        let matcher = spec.matcher.clone().unwrap_or_default();
        if !matcher.has_criterion() {
            return Err("new transparency rule requires at least one [match] criterion".to_owned());
        }
        g.window_rules.push(WindowRuleSummary {
            id: id.clone(),
            filename: format!("{id}.toml"),
            layer: RuleSourceLayer::User,
            config: WindowRuleConfig {
                rule: RuleMeta {
                    id: id.clone(),
                    label: spec.label.clone().unwrap_or_default(),
                    enabled: spec.enabled.unwrap_or(true),
                    priority: spec.priority.unwrap_or(0),
                },
                matcher,
                placement: None,
                transparency: Some(spec.transparency.clone()),
                hdr: None,
            },
        });
    }
    Ok(RuleMutationOutcome {
        id: id.clone(),
        path: rule_path(&id),
        kind: RuleMutationKind::WroteUserFile,
    })
}

pub(in crate::host) fn clear_window_transparency_rule(
    host: &InMemorySettingsHost,
    raw_id: &str,
) -> Result<RuleMutationOutcome, String> {
    let id = sanitize_rule_id(raw_id).map_err(|e| e.to_string())?;
    let mut g = host.lock();
    let Some(idx) = g.window_rules.iter().position(|r| r.id == id) else {
        return Ok(RuleMutationOutcome {
            id: id.clone(),
            path: rule_path(&id),
            kind: RuleMutationKind::NoChange,
        });
    };
    if g.window_rules[idx].config.transparency.is_none() {
        return Ok(RuleMutationOutcome {
            id: id.clone(),
            path: rule_path(&id),
            kind: RuleMutationKind::NoChange,
        });
    }
    let is_system = g.window_rules[idx].layer == RuleSourceLayer::System;
    g.window_rules[idx].config.transparency = None;
    let kind = if has_any_domain_section(&g.window_rules[idx].config) {
        g.window_rules[idx].layer = RuleSourceLayer::User;
        RuleMutationKind::WroteUserFile
    } else if is_system {
        g.window_rules[idx].layer = RuleSourceLayer::User;
        g.window_rules[idx].config.rule.enabled = false;
        RuleMutationKind::SuppressedSystemRule
    } else {
        g.window_rules.remove(idx);
        RuleMutationKind::RemovedUserFile
    };
    Ok(RuleMutationOutcome {
        id: id.clone(),
        path: rule_path(&id),
        kind,
    })
}

pub(in crate::host) fn suppress_window_rule(
    host: &InMemorySettingsHost,
    raw_id: &str,
) -> Result<RuleMutationOutcome, String> {
    let id = sanitize_rule_id(raw_id).map_err(|e| e.to_string())?;
    let mut g = host.lock();
    let Some(rule) = g.window_rules.iter_mut().find(|r| r.id == id) else {
        return Err(format!("rule '{id}' not found"));
    };
    let kind = if rule.layer == RuleSourceLayer::System {
        RuleMutationKind::SuppressedSystemRule
    } else {
        RuleMutationKind::WroteUserFile
    };
    rule.layer = RuleSourceLayer::User;
    rule.config.rule.enabled = false;
    Ok(RuleMutationOutcome {
        id: id.clone(),
        path: rule_path(&id),
        kind,
    })
}

#[cfg(test)]
mod tests {
    use kylver_tokens::{PlacementRuleSection, WindowRuleMatch, hdr::MatchPattern};

    use super::*;

    #[test]
    fn clear_placement_only_rule_returns_no_change() {
        for layer in [RuleSourceLayer::User, RuleSourceLayer::System] {
            let host = InMemorySettingsHost::default();
            host.set_window_rules(vec![WindowRuleSummary {
                id: "placement-only".to_owned(),
                filename: "placement-only.toml".to_owned(),
                layer,
                config: WindowRuleConfig {
                    rule: RuleMeta {
                        id: "placement-only".to_owned(),
                        label: "Placement Only".to_owned(),
                        enabled: true,
                        priority: 0,
                    },
                    matcher: WindowRuleMatch {
                        app_id: Some(MatchPattern::Exact("mpv".to_owned())),
                        ..WindowRuleMatch::default()
                    },
                    placement: Some(PlacementRuleSection {
                        floating: Some(true),
                        ..PlacementRuleSection::default()
                    }),
                    transparency: None,
                    hdr: None,
                },
            }]);

            let outcome = clear_window_transparency_rule(&host, "placement-only").expect("clear");
            assert_eq!(outcome.kind, RuleMutationKind::NoChange);
            let rules = load_window_rules(&host);
            assert_eq!(rules.len(), 1);
            assert_eq!(rules[0].layer, layer);
            assert!(rules[0].config.placement.is_some());
        }
    }
}
