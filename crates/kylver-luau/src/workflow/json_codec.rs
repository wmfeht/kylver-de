// SPDX-License-Identifier: MIT

//! Strict JSON arguments for shell modals. Tables share one budget across the entire traversal.

use mlua::{Error, Table, Value};
use serde_json::{Map, Number, Value as Json};

const MAX_MODAL_ARGS_DEPTH: usize = 8;
const MAX_MODAL_ARGS_NODES: usize = 1024;
const MAX_MODAL_ARGS_JSON_BYTES: usize = 16 * 1024;

pub(super) fn modal_args(plugin_id: &str, args: Option<Value>) -> mlua::Result<Option<String>> {
    match args {
        None | Some(Value::Nil) => Ok(None),
        Some(Value::String(s)) => validate_json(plugin_id, s.to_str()?.trim().to_owned()),
        Some(Value::Table(table)) => encode_table(plugin_id, &table).map(Some),
        Some(other) => Err(Error::RuntimeError(format!(
            "workflow `{plugin_id}` open_shell_modal `args` must be a table or JSON string, got {}",
            other.type_name()
        ))),
    }
}

fn check_size(plugin_id: &str, text: &str) -> mlua::Result<()> {
    if text.len() > MAX_MODAL_ARGS_JSON_BYTES {
        return Err(Error::RuntimeError(format!(
            "workflow `{plugin_id}` open_shell_modal `args` exceeds {MAX_MODAL_ARGS_JSON_BYTES} bytes"
        )));
    }
    Ok(())
}

fn validate_json(plugin_id: &str, text: String) -> mlua::Result<Option<String>> {
    if text.is_empty() {
        return Ok(None);
    }
    check_size(plugin_id, &text)?;
    serde_json::from_str::<Json>(&text).map_err(|err| {
        Error::RuntimeError(format!(
            "workflow `{plugin_id}` open_shell_modal `args` is not valid JSON: {err}"
        ))
    })?;
    Ok(Some(text))
}

fn encode_table(plugin_id: &str, table: &Table) -> mlua::Result<String> {
    let mut budget = JsonEncodeBudget {
        plugin_id,
        nodes: MAX_MODAL_ARGS_NODES,
        bytes: MAX_MODAL_ARGS_JSON_BYTES,
    };
    let json = budget.table(table, 0)?;
    let encoded = serde_json::to_string(&json).map_err(|err| {
        Error::RuntimeError(format!(
            "workflow `{plugin_id}` open_shell_modal failed to serialize `args`: {err}"
        ))
    })?;
    // Escaping and punctuation can make the serialized result larger than the traversal estimate.
    check_size(plugin_id, &encoded)?;
    Ok(encoded)
}

struct JsonEncodeBudget<'a> {
    plugin_id: &'a str,
    nodes: usize,
    bytes: usize,
}

impl JsonEncodeBudget<'_> {
    fn error(&self, message: impl std::fmt::Display) -> Error {
        Error::RuntimeError(format!(
            "workflow `{}` open_shell_modal `args` {message}",
            self.plugin_id
        ))
    }

    fn charge_node(&mut self) -> mlua::Result<()> {
        self.nodes = self
            .nodes
            .checked_sub(1)
            .ok_or_else(|| self.error("exceeds node budget"))?;
        Ok(())
    }

    fn charge_bytes(&mut self, cost: usize) -> mlua::Result<()> {
        self.bytes = self
            .bytes
            .checked_sub(cost)
            .ok_or_else(|| self.error("exceeds byte budget"))?;
        Ok(())
    }

    fn value(&mut self, value: Value, depth: usize) -> mlua::Result<Json> {
        match value {
            Value::Nil => {
                self.charge_bytes(4)?;
                Ok(Json::Null)
            }
            Value::Boolean(b) => {
                self.charge_bytes(if b { 4 } else { 5 })?;
                Ok(Json::Bool(b))
            }
            Value::Integer(i) => {
                self.charge_bytes(2)?;
                Ok(Json::from(i))
            }
            Value::Number(n) => self.number(n),
            Value::String(s) => self.string(&s, 2).map(Json::String),
            Value::Table(tbl) => self.table(&tbl, depth + 1),
            other => Err(self.error(format_args!(
                "contains unsupported value type {}",
                other.type_name()
            ))),
        }
    }

    fn string(&mut self, s: &mlua::String, overhead: usize) -> mlua::Result<String> {
        let borrowed = s.to_str()?;
        self.charge_bytes(borrowed.len() + overhead)?;
        Ok(borrowed.to_owned())
    }

    fn number(&mut self, n: f64) -> mlua::Result<Json> {
        if !n.is_finite() {
            return Err(self.error(format_args!("contains non-finite number {n}")));
        }
        self.charge_bytes(2)?;
        // `i64::MAX as f64` rounds up to `2^63`; exclude that endpoint to avoid saturation.
        if n.fract() == 0.0 && (i64::MIN as f64..i64::MAX as f64).contains(&n) {
            return Ok(Json::from(n as i64));
        }
        Number::from_f64(n)
            .map(Json::Number)
            .ok_or_else(|| self.error(format_args!("contains unrepresentable number {n}")))
    }

    fn table(&mut self, table: &Table, depth: usize) -> mlua::Result<Json> {
        if depth > MAX_MODAL_ARGS_DEPTH {
            return Err(self.error(format_args!(
                "exceeds max nesting depth {MAX_MODAL_ARGS_DEPTH}"
            )));
        }
        self.charge_node()?;
        self.charge_bytes(2)?;
        let mut pairs = Vec::new();
        for entry in table.pairs::<Value, Value>() {
            self.charge_node()?;
            pairs.push(entry?);
        }
        if is_sequence(&pairs) {
            pairs.sort_unstable_by_key(|(key, _)| sequence_index(key));
            let values = pairs.into_iter().map(|(_, value)| self.value(value, depth));
            return values.collect::<mlua::Result<_>>().map(Json::Array);
        }
        self.object(pairs, depth)
    }

    fn object(&mut self, pairs: Vec<(Value, Value)>, depth: usize) -> mlua::Result<Json> {
        let mut map = Map::new();
        for (key, value) in pairs {
            let Value::String(s) = key else {
                return Err(self.error(format_args!(
                    "object keys must be strings, got {}",
                    key.type_name()
                )));
            };
            let key = self.string(&s, 3)?;
            map.insert(key, self.value(value, depth)?);
        }
        Ok(Json::Object(map))
    }
}

fn sequence_index(key: &Value) -> Option<usize> {
    match key {
        Value::Integer(i) if *i >= 1 => Some(*i as usize),
        Value::Number(n) if *n >= 1.0 && n.fract() == 0.0 => Some(*n as usize),
        _ => None,
    }
}

// Empty tables are objects. Keep the original pair order for errors on mixed or sparse tables.
fn is_sequence(pairs: &[(Value, Value)]) -> bool {
    if pairs.is_empty() {
        return false;
    }
    let mut seen = vec![false; pairs.len()];
    for (key, _) in pairs {
        let Some(index) = sequence_index(key) else {
            return false;
        };
        let Some(slot) = seen.get_mut(index - 1) else {
            return false;
        };
        if *slot {
            return false;
        }
        *slot = true;
    }
    true
}
