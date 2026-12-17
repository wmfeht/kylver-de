// SPDX-License-Identifier: MIT

use serde_json::{Map, Value};

use super::{LuauError, MAX_CONTENT_BYTES, MAX_JSON_NODES};

pub(super) struct JsonBudget<'a> {
    plugin_id: &'a str,
    loc: &'a str,
    nodes: usize,
    bytes: usize,
}

impl<'a> JsonBudget<'a> {
    pub(super) fn patch(
        plugin_id: &'a str,
        loc: &'a str,
        map: &Map<String, Value>,
    ) -> Result<usize, LuauError> {
        let mut budget = Self {
            plugin_id,
            loc,
            nodes: 1,
            bytes: 0,
        };
        budget.object(map)?;
        Ok(budget.bytes)
    }

    pub(super) fn args(
        plugin_id: &'a str,
        loc: &'a str,
        values: &[Value],
    ) -> Result<usize, LuauError> {
        let mut budget = Self {
            plugin_id,
            loc,
            nodes: 0,
            bytes: 0,
        };
        budget.array(values)?;
        Ok(budget.bytes)
    }

    fn error(&self, message: impl std::fmt::Display) -> LuauError {
        LuauError::InvalidOutput {
            plugin_id: self.plugin_id.to_owned(),
            message: format!("{} {message}", self.loc),
        }
    }

    fn object(&mut self, map: &Map<String, Value>) -> Result<(), LuauError> {
        for (k, v) in map {
            if k.contains('\0') {
                return Err(self.error("key must not contain NUL bytes"));
            }
            self.bytes = self.bytes.saturating_add(k.len());
            self.walk(v)?;
        }
        Ok(())
    }

    fn array(&mut self, values: &[Value]) -> Result<(), LuauError> {
        for value in values {
            self.walk(value)?;
        }
        Ok(())
    }

    fn walk(&mut self, value: &Value) -> Result<(), LuauError> {
        self.nodes = self.nodes.saturating_add(1);
        if self.nodes > MAX_JSON_NODES {
            return Err(self.error(format!("exceeded maximum of {MAX_JSON_NODES} JSON nodes")));
        }
        match value {
            Value::Null => self.bytes = self.bytes.saturating_add(4),
            Value::Bool(_) => self.bytes = self.bytes.saturating_add(5),
            Value::Number(n) => self.bytes = self.bytes.saturating_add(n.to_string().len()),
            Value::String(s) => {
                if s.contains('\0') {
                    return Err(self.error("string value must not contain NUL bytes"));
                }
                self.bytes = self.bytes.saturating_add(s.len());
            }
            Value::Array(arr) => self.array(arr)?,
            Value::Object(obj) => self.object(obj)?,
        }
        if self.bytes > MAX_CONTENT_BYTES {
            return Err(self.error(format!("exceeded maximum of {MAX_CONTENT_BYTES} bytes")));
        }
        Ok(())
    }
}
