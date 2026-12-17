// SPDX-License-Identifier: MIT

use super::{DecodeError, Decoded, is_i64};
use crate::sync_plan::{MAX_CONTENT_BYTES, MAX_JSON_NODES};
use mlua::{Table, Value};
use serde_json::{Map, Number, Value as Json};
const MAX_JSON_DEPTH: usize = 32;

#[derive(Default)]
pub(super) struct JsonDecoder {
    nodes: usize,
    pub(super) bytes: usize,
}

impl JsonDecoder {
    fn enter(&mut self, depth: usize, loc: &str) -> Result<(), String> {
        if depth >= MAX_JSON_DEPTH {
            return Err(format!(
                "{loc} exceeded maximum nesting depth ({MAX_JSON_DEPTH})"
            ));
        }
        self.nodes = self.nodes.saturating_add(1);
        if self.nodes > MAX_JSON_NODES {
            return Err(format!(
                "{loc} exceeded maximum of {MAX_JSON_NODES} JSON nodes"
            ));
        }
        Ok(())
    }

    fn charge(&mut self, delta: usize, loc: &str) -> Result<(), String> {
        self.bytes = self.bytes.saturating_add(delta);
        if self.bytes > MAX_CONTENT_BYTES {
            return Err(format!(
                "{loc} exceeded maximum of {MAX_CONTENT_BYTES} bytes"
            ));
        }
        Ok(())
    }

    pub(super) fn map(&mut self, tbl: &Table, loc: &str) -> Decoded<Map<String, Json>> {
        self.enter(0, loc)?;
        let mut map = serde_json::Map::new();
        for pair in tbl.pairs::<Value, Value>() {
            let (k, v) = pair?;
            let Value::String(key_str) = k else {
                return Err(DecodeError::Invalid(format!(
                    "{loc} object keys must be strings, got {}",
                    k.type_name()
                )));
            };
            let key = key_str.to_str()?.to_owned();
            self.charge(key.len(), loc)?;
            let val = self.value(v, &format!("{loc}.{key}"), 1)?;
            map.insert(key, val);
        }
        Ok(map)
    }

    pub(super) fn value(&mut self, val: Value, loc: &str, depth: usize) -> Decoded<Json> {
        self.enter(depth, loc)?;
        match val {
            Value::Nil => {
                self.charge(4, loc)?;
                Ok(Json::Null)
            }
            Value::Boolean(b) => {
                self.charge(5, loc)?;
                Ok(Json::Bool(b))
            }
            Value::Integer(i) => {
                self.charge(20, loc)?;
                Ok(Json::Number(i.into()))
            }
            Value::Number(n) => self.number(n, loc),
            Value::String(s) => {
                let owned = s.to_str()?.to_owned();
                self.charge(owned.len(), loc)?;
                Ok(Json::String(owned))
            }
            Value::Table(tbl) => self.table(&tbl, loc, depth),
            other => Err(format!(
                "{loc} contains unsupported Lua value of type {}",
                other.type_name()
            )
            .into()),
        }
    }

    fn number(&mut self, n: f64, loc: &str) -> Decoded<Json> {
        if !n.is_finite() {
            return Err(format!("{loc} must be a finite number, got {n}").into());
        }
        self.charge(24, loc)?;
        if is_i64(n) {
            return Ok(Json::Number((n as i64).into()));
        }
        let number = Number::from_f64(n)
            .ok_or_else(|| format!("{loc} cannot be represented as JSON number: {n}"))?;
        Ok(Json::Number(number))
    }

    fn table(&mut self, tbl: &Table, loc: &str, depth: usize) -> Decoded<Json> {
        let TableEntries {
            int_entries,
            str_entries,
        } = TableEntries::read(tbl, loc)?;
        if int_entries.is_empty() {
            return self.object(str_entries, loc, depth);
        }
        if !str_entries.is_empty() {
            return Err(format!("{loc} mixes array and object keys in the same table").into());
        }
        self.array(int_entries, loc, depth)
    }

    fn array(
        &mut self,
        mut int_entries: Vec<(i64, Value)>,
        loc: &str,
        depth: usize,
    ) -> Decoded<Json> {
        int_entries.sort_by_key(|(idx, _)| *idx);
        let expected_len = int_entries.len();
        let is_contiguous = int_entries
            .iter()
            .enumerate()
            .all(|(pos, (idx, _))| *idx == (pos as i64) + 1);
        if !is_contiguous {
            return Err(DecodeError::Invalid(format!(
                "{loc} has non-contiguous integer array keys (expected 1..={expected_len})"
            )));
        }
        let mut arr = Vec::with_capacity(expected_len);
        for (idx, v) in int_entries {
            arr.push(self.value(v, &format!("{loc}[{idx}]"), depth + 1)?);
        }
        Ok(Json::Array(arr))
    }

    fn object(
        &mut self,
        str_entries: Vec<(String, Value)>,
        loc: &str,
        depth: usize,
    ) -> Decoded<Json> {
        let mut obj = Map::with_capacity(str_entries.len());
        for (k, v) in str_entries {
            self.charge(k.len(), loc)?;
            let child = self.value(v, &format!("{loc}.{k}"), depth + 1)?;
            obj.insert(k, child);
        }
        Ok(Json::Object(obj))
    }
}

struct TableEntries {
    int_entries: Vec<(i64, Value)>,
    str_entries: Vec<(String, Value)>,
}

impl TableEntries {
    fn read(tbl: &Table, loc: &str) -> Decoded<Self> {
        let mut entries = Self {
            int_entries: Vec::new(),
            str_entries: Vec::new(),
        };
        for pair in tbl.pairs::<Value, Value>() {
            let (key, value) = pair?;
            entries.push(key, value, loc)?;
        }
        Ok(entries)
    }

    fn push(&mut self, k: Value, v: Value, loc: &str) -> Decoded<()> {
        if self.int_entries.len() + self.str_entries.len() >= MAX_JSON_NODES {
            return Err(DecodeError::Invalid(format!(
                "{loc} exceeded maximum of {MAX_JSON_NODES} JSON nodes"
            )));
        }
        match k {
            Value::Integer(i) => self.int_entries.push((i, v)),
            Value::Number(n) if n.is_finite() && is_i64(n) => self.int_entries.push((n as i64, v)),
            Value::String(s) => self.str_entries.push((s.to_str()?.to_owned(), v)),
            other => {
                return Err(DecodeError::Invalid(format!(
                    "{loc} has unsupported table key type {}",
                    other.type_name()
                )));
            }
        }
        Ok(())
    }
}
