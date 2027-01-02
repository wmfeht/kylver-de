// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, HashSet};
use std::ffi::c_void;

use mlua::{Lua, Table, Value};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const MAX_VALUE_DEPTH: usize = 32;
pub const MAX_MODEL_BYTES: usize = 256 * 1024;
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DesktopValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<DesktopValue>),
    Record(BTreeMap<String, DesktopValue>),
}

impl DesktopValue {
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(n) => Some(*n),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_array(&self) -> Option<&[Self]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_record(&self) -> Option<&BTreeMap<String, Self>> {
        match self {
            Self::Record(map) => Some(map),
            _ => None,
        }
    }

    #[must_use]
    pub fn from_json(value: &serde_json::Value) -> Option<Self> {
        match value {
            serde_json::Value::Null => Some(Self::Null),
            serde_json::Value::Bool(b) => Some(Self::Bool(*b)),
            serde_json::Value::Number(n) => {
                let f = n.as_f64()?;
                f.is_finite().then_some(Self::Number(f))
            }
            serde_json::Value::String(s) => Some(Self::String(s.clone())),
            serde_json::Value::Array(items) => items
                .iter()
                .map(Self::from_json)
                .collect::<Option<Vec<_>>>()
                .map(Self::Array),
            serde_json::Value::Object(map) => map
                .iter()
                .map(|(k, v)| Self::from_json(v).map(|dv| (k.clone(), dv)))
                .collect::<Option<BTreeMap<_, _>>>()
                .map(Self::Record),
        }
    }

    pub fn serialized_byte_len(&self) -> Result<usize, DesktopValueError> {
        serde_json::to_vec(self)
            .map(|bytes| bytes.len())
            .map_err(|err| DesktopValueError::Serialization(err.to_string()))
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum DesktopValueError {
    #[error("value at {path} exceeds maximum nesting depth ({MAX_VALUE_DEPTH})")]
    MaxDepthExceeded { path: String },

    #[error("value exceeds maximum serialized size ({limit} bytes, got {actual} bytes)")]
    SizeLimitExceeded { limit: usize, actual: usize },

    #[error("cycle detected in table at {path}")]
    CycleDetected { path: String },

    #[error("non-finite number at {path}")]
    NonFiniteNumber { path: String },

    #[error("unsupported Luau value type '{kind}' at {path}")]
    UnsupportedType { path: String, kind: &'static str },

    #[error("table at {path} must not have a metatable")]
    MetatableForbidden { path: String },

    #[error("mixed array/record table at {path}")]
    MixedTable { path: String },

    #[error("sparse or non-1-based integer key {key} at {path}")]
    InvalidArrayIndex { path: String, key: i64 },

    #[error("table key at {path} must be a UTF-8 string or 1-based integer")]
    InvalidKeyType { path: String },

    #[error("non-UTF-8 string at {path}")]
    InvalidUtf8 { path: String },

    #[error("serialization error: {0}")]
    Serialization(String),
}

struct DecodeState {
    active_tables: HashSet<*const c_void>,
    approx_bytes: usize,
    max_bytes: usize,
}

impl DecodeState {
    fn new(max_bytes: usize) -> Self {
        Self {
            active_tables: HashSet::new(),
            approx_bytes: 0,
            max_bytes,
        }
    }

    fn charge(&mut self, bytes: usize) -> Result<(), DesktopValueError> {
        self.approx_bytes = self.approx_bytes.saturating_add(bytes);
        let hard_cap = self
            .max_bytes
            .saturating_mul(2)
            .max(self.max_bytes.saturating_add(64));
        if self.approx_bytes > hard_cap {
            return Err(DesktopValueError::SizeLimitExceeded {
                limit: self.max_bytes,
                actual: self.approx_bytes,
            });
        }
        Ok(())
    }
}

pub fn decode_luau_value(
    value: Value,
    max_bytes: usize,
    root_path: &str,
) -> Result<DesktopValue, DesktopValueError> {
    let mut state = DecodeState::new(max_bytes);
    let decoded = decode_inner(value, 0, root_path, &mut state)?;
    let actual = decoded.serialized_byte_len()?;
    if actual > max_bytes {
        return Err(DesktopValueError::SizeLimitExceeded {
            limit: max_bytes,
            actual,
        });
    }
    Ok(decoded)
}

fn decode_inner(
    value: Value,
    depth: usize,
    path: &str,
    state: &mut DecodeState,
) -> Result<DesktopValue, DesktopValueError> {
    if depth > MAX_VALUE_DEPTH {
        return Err(DesktopValueError::MaxDepthExceeded {
            path: path.to_owned(),
        });
    }
    match value {
        Value::Nil => {
            state.charge(4)?;
            Ok(DesktopValue::Null)
        }
        Value::Boolean(b) => {
            state.charge(if b { 4 } else { 5 })?;
            Ok(DesktopValue::Bool(b))
        }
        Value::Integer(i) => {
            state.charge(4)?;
            Ok(DesktopValue::Number(i as f64))
        }
        Value::Number(n) => {
            if !n.is_finite() {
                return Err(DesktopValueError::NonFiniteNumber {
                    path: path.to_owned(),
                });
            }
            state.charge(4)?;
            Ok(DesktopValue::Number(n))
        }
        Value::String(s) => {
            let text = s
                .to_str()
                .map_err(|_| DesktopValueError::InvalidUtf8 {
                    path: path.to_owned(),
                })?
                .to_owned();
            state.charge(text.len() + 2)?;
            Ok(DesktopValue::String(text))
        }
        Value::Table(table) => decode_table(table, depth, path, state),
        other => Err(DesktopValueError::UnsupportedType {
            path: path.to_owned(),
            kind: other.type_name(),
        }),
    }
}

fn decode_table(
    table: Table,
    depth: usize,
    path: &str,
    state: &mut DecodeState,
) -> Result<DesktopValue, DesktopValueError> {
    if depth >= MAX_VALUE_DEPTH {
        return Err(DesktopValueError::MaxDepthExceeded {
            path: path.to_owned(),
        });
    }
    if table.metatable().is_some() {
        return Err(DesktopValueError::MetatableForbidden {
            path: path.to_owned(),
        });
    }
    let ptr = table.to_pointer();
    if !state.active_tables.insert(ptr) {
        return Err(DesktopValueError::CycleDetected {
            path: path.to_owned(),
        });
    }
    let result = decode_table_entries(&table, depth, path, state);
    state.active_tables.remove(&ptr);
    result
}

enum TableEntry {
    Array(i64, Value),
    Record(String, Value),
}

fn classify_table_entry(
    key: Value,
    val: Value,
    path: &str,
    state: &mut DecodeState,
) -> Result<TableEntry, DesktopValueError> {
    match key {
        Value::Integer(i) => {
            state.charge(4)?;
            Ok(TableEntry::Array(i, val))
        }
        Value::Number(n) if n.is_finite() && n.fract() == 0.0 => {
            state.charge(4)?;
            Ok(TableEntry::Array(n as i64, val))
        }
        Value::String(s) => {
            let text = s.to_str().map_err(|_| DesktopValueError::InvalidUtf8 {
                path: path.to_owned(),
            })?;
            state.charge(text.len().saturating_add(3))?;
            Ok(TableEntry::Record(text.to_owned(), val))
        }
        _ => Err(DesktopValueError::InvalidKeyType {
            path: path.to_owned(),
        }),
    }
}

fn decode_table_entries(
    table: &Table,
    depth: usize,
    path: &str,
    state: &mut DecodeState,
) -> Result<DesktopValue, DesktopValueError> {
    let mut array_items: Vec<(i64, Value)> = Vec::new();
    let mut record_items: Vec<(String, Value)> = Vec::new();

    for pair in table.clone().pairs::<Value, Value>() {
        let (key, val) = pair.map_err(|_| DesktopValueError::UnsupportedType {
            path: path.to_owned(),
            kind: "table_pair",
        })?;
        match classify_table_entry(key, val, path, state)? {
            TableEntry::Array(i, v) => array_items.push((i, v)),
            TableEntry::Record(k, v) => record_items.push((k, v)),
        }
    }

    if !array_items.is_empty() && !record_items.is_empty() {
        return Err(DesktopValueError::MixedTable {
            path: path.to_owned(),
        });
    }
    if !array_items.is_empty() {
        return decode_array(array_items, depth, path, state);
    }
    decode_record(record_items, depth, path, state)
}

fn decode_record(
    mut record_items: Vec<(String, Value)>,
    depth: usize,
    path: &str,
    state: &mut DecodeState,
) -> Result<DesktopValue, DesktopValueError> {
    record_items.sort_by(|a, b| a.0.cmp(&b.0));
    let mut map = BTreeMap::new();
    for (key, val) in record_items {
        let child_path = format!("{path}.{key}");
        let decoded = decode_inner(val, depth + 1, &child_path, state)?;
        map.insert(key, decoded);
    }
    Ok(DesktopValue::Record(map))
}

fn decode_array(
    mut entries: Vec<(i64, Value)>,
    depth: usize,
    path: &str,
    state: &mut DecodeState,
) -> Result<DesktopValue, DesktopValueError> {
    entries.sort_by_key(|(idx, _)| *idx);
    let mut out = Vec::with_capacity(entries.len());
    for (pos, (idx, val)) in entries.into_iter().enumerate() {
        let expected = (pos as i64) + 1;
        if idx != expected {
            return Err(DesktopValueError::InvalidArrayIndex {
                path: path.to_owned(),
                key: idx,
            });
        }
        let child_path = format!("{path}[{idx}]");
        out.push(decode_inner(val, depth + 1, &child_path, state)?);
    }
    Ok(DesktopValue::Array(out))
}

pub fn encode_frozen_luau(lua: &Lua, value: &DesktopValue) -> mlua::Result<Value> {
    match value {
        DesktopValue::Null => Ok(Value::Nil),
        DesktopValue::Bool(b) => Ok(Value::Boolean(*b)),
        DesktopValue::Number(n) => {
            if !n.is_finite() {
                return Err(mlua::Error::RuntimeError(
                    "cannot encode non-finite number to Luau".to_owned(),
                ));
            }
            Ok(Value::Number(*n))
        }
        DesktopValue::String(s) => Ok(Value::String(lua.create_string(s)?)),
        DesktopValue::Array(items) => {
            let table = lua.create_table_with_capacity(items.len(), 0)?;
            for (idx, item) in items.iter().enumerate() {
                table.set(idx + 1, encode_frozen_luau(lua, item)?)?;
            }
            table.set_readonly(true);
            Ok(Value::Table(table))
        }
        DesktopValue::Record(map) => {
            let table = lua.create_table_with_capacity(0, map.len())?;
            for (key, item) in map {
                table.set(key.as_str(), encode_frozen_luau(lua, item)?)?;
            }
            table.set_readonly(true);
            Ok(Value::Table(table))
        }
    }
}
