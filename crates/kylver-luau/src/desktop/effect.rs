// SPDX-License-Identifier: MIT

use super::scene_paint::RecordView;
use super::subscription::{MAX_TIMER_MS, MIN_AFTER_MS, req_u64};
use super::value::DesktopValue;
use crate::ext_manifest::{DesktopPermissionTable, DesktopRuleKind};

pub const MAX_EFFECTS_PER_TURN: usize = 8;
pub const MAX_OUTSTANDING_REQUESTS: usize = 4;

#[derive(Debug, Clone, PartialEq)]
pub enum DesktopEffect {
    After {
        key: String,
        delay_ms: u64,
        tag: String,
    },
    Cancel {
        key: String,
    },
    Request {
        key: String,
        source: String,
        payload: Option<DesktopValue>,
        tag: String,
    },
    IpcCall {
        key: String,
        rule: String,
        args: Vec<DesktopValue>,
        tag: String,
    },
    ProcessRun {
        key: String,
        rule: String,
        tag: String,
    },
}

pub fn parse_effects(
    raw: &[DesktopValue],
    permissions: Option<&DesktopPermissionTable>,
) -> Result<Vec<DesktopEffect>, String> {
    if raw.len() > MAX_EFFECTS_PER_TURN {
        return Err(format!(
            "effects: exceeded maximum effects per turn ({MAX_EFFECTS_PER_TURN}, got {})",
            raw.len()
        ));
    }
    raw.iter()
        .enumerate()
        .map(|(idx, item)| parse_one_effect(item, &format!("effects[{idx}]"), permissions))
        .collect()
}

struct EffectParser<'a> {
    rec: RecordView<'a>,
    permissions: Option<&'a DesktopPermissionTable>,
}

impl<'a> EffectParser<'a> {
    fn key(&self) -> Result<String, String> {
        self.rec.req_non_empty("key")
    }

    fn tag(&self) -> Result<String, String> {
        self.rec.req_non_empty("tag")
    }

    fn parse_after(&self) -> Result<DesktopEffect, String> {
        let delay_ms = req_u64(self.rec, "delay_ms")?;
        if !(MIN_AFTER_MS..=MAX_TIMER_MS).contains(&delay_ms) {
            return Err(format!(
                "{}.delay_ms: must be in {MIN_AFTER_MS}..={MAX_TIMER_MS}, got {delay_ms}",
                self.rec.path
            ));
        }
        Ok(DesktopEffect::After {
            key: self.key()?,
            delay_ms,
            tag: self.tag()?,
        })
    }

    fn parse_request(&self) -> Result<DesktopEffect, String> {
        let source = self.rec.req_non_empty("source")?;
        if let Some(table) = self.permissions
            && !table.allows_service(&source)
        {
            return Err(format!(
                "{}.source: service '{source}' is not permitted by manifest",
                self.rec.path
            ));
        }
        Ok(DesktopEffect::Request {
            key: self.key()?,
            source,
            payload: self.rec.opt("payload").cloned(),
            tag: self.tag()?,
        })
    }

    fn require_rule(&self, expected: DesktopRuleKind, label: &str) -> Result<String, String> {
        let rule = self.rec.req_non_empty("rule")?;
        if let Some(table) = self.permissions {
            let valid = table
                .get(&rule)
                .is_some_and(|entry| entry.descriptor.kind() == expected);
            if !valid {
                return Err(format!(
                    "{}.rule: undeclared {label} rule '{rule}'",
                    self.rec.path
                ));
            }
        }
        Ok(rule)
    }

    fn parse_ipc_call(&self) -> Result<DesktopEffect, String> {
        let rule = self.require_rule(DesktopRuleKind::IpcCall, "ipc.call")?;
        let args = parse_opt_args(self.rec.opt("args"), self.rec.path)?;
        Ok(DesktopEffect::IpcCall {
            key: self.key()?,
            rule,
            args,
            tag: self.tag()?,
        })
    }

    fn parse_process_run(&self) -> Result<DesktopEffect, String> {
        let rule = self.require_rule(DesktopRuleKind::ProcessRun, "process.run")?;
        Ok(DesktopEffect::ProcessRun {
            key: self.key()?,
            rule,
            tag: self.tag()?,
        })
    }
}

fn parse_one_effect(
    value: &DesktopValue,
    path: &str,
    permissions: Option<&DesktopPermissionTable>,
) -> Result<DesktopEffect, String> {
    let rec = RecordView::from_value(value, path)?;
    let kind = rec.req_str("kind")?;
    let parser = EffectParser { rec, permissions };
    match kind {
        "after" => parser.parse_after(),
        "cancel" => Ok(DesktopEffect::Cancel { key: parser.key()? }),
        "request" => parser.parse_request(),
        "ipc.call" => parser.parse_ipc_call(),
        "process.run" => parser.parse_process_run(),
        other => Err(format!("{path}.kind: unsupported effect kind '{other}'")),
    }
}

fn parse_opt_args(value: Option<&DesktopValue>, path: &str) -> Result<Vec<DesktopValue>, String> {
    match value {
        None => Ok(Vec::new()),
        Some(DesktopValue::Array(items)) => Ok(items.clone()),
        Some(DesktopValue::Record(r)) if r.is_empty() => Ok(Vec::new()),
        Some(_) => Err(format!("{path}.args: expected array")),
    }
}
