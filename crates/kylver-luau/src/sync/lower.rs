// SPDX-License-Identifier: MIT

//! Decode reducer output, keeping VM failures distinct from schema errors.
mod json;
mod operations;
mod reload;

use crate::{
    error::LuauError,
    sync_plan::{MAX_RELOAD_ACTIONS, MAX_SYNC_OPS, MAX_TOTAL_PLAN_BYTES, SyncPlan},
};
use mlua::{Table, Value};

enum DecodeError {
    Lua(mlua::Error),
    Invalid(String),
}

type Decoded<T> = Result<T, DecodeError>;

impl From<mlua::Error> for DecodeError {
    fn from(error: mlua::Error) -> Self {
        Self::Lua(error)
    }
}

impl From<String> for DecodeError {
    fn from(message: String) -> Self {
        Self::Invalid(message)
    }
}

pub(super) fn lower_sync_plan(
    plugin_id: &str,
    value: Value,
) -> mlua::Result<Result<SyncPlan, LuauError>> {
    match decode_plan(value) {
        Ok(plan) => Ok(Ok(plan)),
        Err(DecodeError::Lua(err)) => Err(err),
        Err(DecodeError::Invalid(message)) => Ok(Err(LuauError::InvalidOutput {
            plugin_id: plugin_id.to_owned(),
            message,
        })),
    }
}

fn decode_plan(value: Value) -> Decoded<SyncPlan> {
    let Value::Table(tbl) = value else {
        return Err(format!(
            "reduce(ctx) must return a SyncPlan table, got {}",
            value.type_name()
        )
        .into());
    };
    let ops_val: Value = tbl.get("ops")?;
    let Value::Table(ops_tbl) = ops_val else {
        return Err(format!(
            "SyncPlan.ops must be a table array, got {}",
            ops_val.type_name()
        )
        .into());
    };
    let op_values = extract_strict_sequence(&ops_tbl, "SyncPlan.ops", MAX_SYNC_OPS)?;
    let mut total_bytes = 0;
    let mut ops = Vec::with_capacity(op_values.len());
    for (idx, item) in op_values.into_iter().enumerate() {
        ops.push(Item::new(item, format!("ops[{idx}]"))?.operation(&mut total_bytes)?);
    }
    let mut reload = Vec::new();
    match tbl.get::<Value>("reload")? {
        Value::Nil => {}
        Value::Table(actions) => {
            let values = extract_strict_sequence(&actions, "SyncPlan.reload", MAX_RELOAD_ACTIONS)?;
            for (idx, item) in values.into_iter().enumerate() {
                reload.push(
                    Item::new(item, format!("reload[{idx}]"))?.reload_action(&mut total_bytes)?,
                );
            }
        }
        other => {
            return Err(format!(
                "SyncPlan.reload must be a table array or nil, got {}",
                other.type_name()
            )
            .into());
        }
    }
    Ok(SyncPlan { ops, reload })
}

struct Item {
    tbl: Table,
    loc: String,
}

impl Item {
    fn new(item: Value, loc: String) -> Decoded<Self> {
        let Value::Table(tbl) = item else {
            return Err(format!("{loc} must be a table, got {}", item.type_name()).into());
        };
        Ok(Self { tbl, loc })
    }

    fn field_error(&self, key: &str, expected: &str, value: &Value) -> DecodeError {
        let loc = &self.loc;
        if value.is_nil() {
            format!("{loc} is missing required {expected} field `{key}`").into()
        } else {
            format!(
                "{loc}.{key} must be a {expected}, got {}",
                value.type_name()
            )
            .into()
        }
    }

    fn string(&self, key: &str) -> Decoded<String> {
        match self.tbl.get::<Value>(key)? {
            Value::String(s) => Ok(s.to_str()?.to_owned()),
            other => Err(self.field_error(key, "string", &other)),
        }
    }

    fn table(&self, key: &str) -> Decoded<Table> {
        match self.tbl.get::<Value>(key)? {
            Value::Table(t) => Ok(t),
            other => Err(self.field_error(key, "table", &other)),
        }
    }

    fn strings(&self, key: &str, max: usize, bytes: &mut usize) -> Decoded<Vec<String>> {
        let loc = &self.loc;
        let mut strings = Vec::new();
        let table = match self.tbl.get::<Value>(key)? {
            Value::Nil => return Ok(strings),
            Value::Table(t) => t,
            other => {
                return Err(format!(
                    "{loc}.{key} must be a table of strings or nil, got {}",
                    other.type_name()
                )
                .into());
            }
        };
        let values = extract_strict_sequence(&table, &format!("{loc}.{key}"), max)?;
        for (idx, item) in values.into_iter().enumerate() {
            let Value::String(s) = item else {
                return Err(format!(
                    "{loc}.{key}[{}] must be a string, got {}",
                    idx + 1,
                    item.type_name()
                )
                .into());
            };
            let owned = s.to_str()?.to_owned();
            *bytes = bytes.saturating_add(owned.len());
            strings.push(owned);
        }
        Ok(strings)
    }
}

fn add_plan_bytes(total_bytes: &mut usize, delta: usize, loc: &str) -> Result<(), String> {
    *total_bytes = total_bytes.saturating_add(delta);
    if *total_bytes > MAX_TOTAL_PLAN_BYTES {
        return Err(format!(
            "{loc} caused cumulative plan payload to exceed maximum of {MAX_TOTAL_PLAN_BYTES} bytes"
        ));
    }
    Ok(())
}

fn is_i64(n: f64) -> bool {
    n.fract() == 0.0 && (i64::MIN as f64..i64::MAX as f64).contains(&n)
}

fn is_whole(n: f64) -> bool {
    n.is_finite() && n.fract() == 0.0
}

fn is_array_index(n: f64) -> bool {
    is_whole(n) && (1.0..i64::MAX as f64).contains(&n)
}

fn sequence_index(k: Value, loc: &str) -> Decoded<i64> {
    match k {
        Value::Integer(i) if i >= 1 => Ok(i),
        Value::Number(n) if is_array_index(n) => Ok(n as i64),
        other => Err(format!(
            "{loc} must be a contiguous 1-based array (found invalid key of type {})",
            other.type_name()
        )
        .into()),
    }
}

/// Extracts elements from a Lua sequence table, strictly requiring contiguous `1..=N` integer
/// keys (rejecting holes, key `0`, negative keys, non-integer keys, and sequences longer than
/// `max_len`).
fn extract_strict_sequence(tbl: &Table, loc: &str, max_len: usize) -> Decoded<Vec<Value>> {
    let mut entries: Vec<(i64, Value)> = Vec::new();
    for pair in tbl.pairs::<Value, Value>() {
        let (k, v) = pair?;
        let idx = sequence_index(k, loc)?;
        entries.push((idx, v));
        if entries.len() > max_len {
            return Err(DecodeError::Invalid(format!(
                "{loc} exceeded maximum array length ({max_len})"
            )));
        }
    }

    ordered_values(entries, loc)
}

fn ordered_values(mut entries: Vec<(i64, Value)>, loc: &str) -> Decoded<Vec<Value>> {
    entries.sort_by_key(|(idx, _)| *idx);
    for (pos, (idx, _)) in entries.iter().enumerate() {
        let expected = (pos as i64) + 1;
        if *idx != expected {
            return Err(DecodeError::Invalid(format!(
                "{loc} must have contiguous 1..={} integer keys (missing index {expected}, found {idx})",
                entries.len()
            )));
        }
    }

    Ok(entries.into_iter().map(|(_, v)| v).collect())
}
