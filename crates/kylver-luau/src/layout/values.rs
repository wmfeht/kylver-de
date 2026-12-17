// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn is_within_snapshot_limit(json: &serde_json::Value) -> bool {
    serde_json::to_vec(json).is_ok_and(|bytes| bytes.len() <= MAX_WORKSPACE_SNAPSHOT_BYTES)
}

pub(super) fn lua_value_to_json_lossy(val: &Value, depth: usize) -> serde_json::Value {
    if depth >= MAX_VALUE_DEPTH {
        return serde_json::Value::Null;
    }
    match val {
        Value::Nil => serde_json::Value::Null,
        Value::Boolean(b) => serde_json::Value::Bool(*b),
        Value::Integer(i) => serde_json::Value::Number(serde_json::Number::from(*i)),
        Value::Number(n) => serde_json::Number::from_f64(*n)
            .map_or(serde_json::Value::Null, serde_json::Value::Number),
        Value::String(s) => s.to_str().map_or(serde_json::Value::Null, |txt| {
            serde_json::Value::String(txt.to_owned())
        }),
        Value::Table(tbl) if is_lua_array(tbl) => serde_json::Value::Array(
            tbl.sequence_values::<Value>()
                .flatten()
                .map(|item| lua_value_to_json_lossy(&item, depth + 1))
                .collect(),
        ),
        Value::Table(tbl) => snapshot_object(tbl, depth),
        _ => serde_json::Value::Null,
    }
}

fn snapshot_object(tbl: &Table, depth: usize) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for pair in tbl.pairs::<Value, Value>().flatten() {
        let Value::String(k) = pair.0 else {
            continue;
        };
        let Ok(key_str) = k.to_str() else {
            continue;
        };
        let v = lua_value_to_json_lossy(&pair.1, depth + 1);
        if !matches!(
            pair.1,
            Value::Function(_) | Value::Thread(_) | Value::UserData(_) | Value::LightUserData(_)
        ) {
            map.insert(key_str.to_owned(), v);
        }
    }
    serde_json::Value::Object(map)
}

fn valid_array_index(k: Value, len: usize) -> bool {
    let idx = match k {
        Value::Integer(i) if i >= 1 => i as usize,
        Value::Number(n) if n >= 1.0 && n.fract() == 0.0 => n as usize,
        _ => return false,
    };
    idx <= len
}

fn is_lua_array(tbl: &Table) -> bool {
    let len = tbl.raw_len();
    if len == 0 {
        return false;
    }
    let mut count = 0usize;
    for pair in tbl.pairs::<Value, Value>() {
        let Ok((k, _)) = pair else {
            return false;
        };
        if !valid_array_index(k, len) {
            return false;
        }
        count += 1;
    }
    count == len
}

pub(crate) fn layout_value_to_lua(lua: &Lua, val: &LayoutValue) -> mlua::Result<Value> {
    match val {
        LayoutValue::Null => Ok(Value::Nil),
        LayoutValue::Bool(b) => Ok(Value::Boolean(*b)),
        LayoutValue::Int(i) => Ok(Value::Number(*i as f64)),
        LayoutValue::Float(f) => Ok(Value::Number(*f)),
        LayoutValue::String(s) => Ok(Value::String(lua.create_string(s)?)),
        LayoutValue::List(items) => layout_list(lua, items).map(Value::Table),
        LayoutValue::Map(map) => layout_map(lua, map).map(Value::Table),
    }
}

fn layout_list(lua: &Lua, items: &[LayoutValue]) -> mlua::Result<Table> {
    let tbl = lua.create_table_with_capacity(items.len(), 0)?;
    for (idx, item) in items.iter().enumerate() {
        tbl.set(idx + 1, layout_value_to_lua(lua, item)?)?;
    }
    Ok(tbl)
}

pub(super) fn layout_map(lua: &Lua, map: &BTreeMap<String, LayoutValue>) -> mlua::Result<Table> {
    let tbl = lua.create_table_with_capacity(0, map.len())?;
    for (k, v) in map {
        tbl.set(k.as_str(), layout_value_to_lua(lua, v)?)?;
    }
    Ok(tbl)
}

pub(crate) fn lua_to_layout_value(val: Value, depth: usize) -> mlua::Result<LayoutValue> {
    if depth >= MAX_VALUE_DEPTH {
        return Ok(LayoutValue::Null);
    }
    match val {
        Value::Nil => Ok(LayoutValue::Null),
        Value::Boolean(b) => Ok(LayoutValue::Bool(b)),
        Value::Integer(i) => Ok(LayoutValue::Int(i)),
        Value::Number(n) => Ok(LayoutValue::Float(n)),
        Value::String(s) => Ok(LayoutValue::String(s.to_str()?.to_owned())),
        Value::Table(tbl) if is_lua_array(&tbl) => tbl
            .sequence_values::<Value>()
            .map(|item| lua_to_layout_value(item?, depth + 1))
            .collect::<mlua::Result<_>>()
            .map(LayoutValue::List),
        Value::Table(tbl) => {
            let mut map = BTreeMap::new();
            for pair in tbl.pairs::<String, Value>() {
                let (k, v) = pair?;
                map.insert(k, lua_to_layout_value(v, depth + 1)?);
            }
            Ok(LayoutValue::Map(map))
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "unsupported LayoutValue type `{}`",
            other.type_name()
        ))),
    }
}
