// SPDX-License-Identifier: MIT

use mlua::{Lua, LuaSerdeExt, MultiValue, SerializeOptions, Value};
use serde::Serialize;

/// Serializes a Rust value into a Luau [`Value`], mapping `Option::None` and unit/`null`
/// to Luau `nil` rather than the truthy `Value::NULL` userdata sentinel.
pub(crate) fn to_lua_value<T: Serialize + ?Sized>(lua: &Lua, value: &T) -> mlua::Result<Value> {
    let opts = SerializeOptions::new()
        .serialize_none_to_null(false)
        .serialize_unit_to_null(false);
    lua.to_value_with(value, opts)
}

pub(super) fn to_lua_json(lua: &Lua, value: &serde_json::Value) -> mlua::Result<Value> {
    to_lua_value(lua, value)
}

pub(super) fn from_lua_json(lua: &Lua, value: Value) -> mlua::Result<serde_json::Value> {
    if matches!(value, Value::Nil) {
        return Ok(serde_json::Value::Null);
    }
    lua.from_value(value)
}

pub(super) fn lua_value_to_bytes(val: Value, api: &str) -> mlua::Result<Vec<u8>> {
    match val {
        Value::Buffer(buf) => Ok(buf.to_vec()),
        Value::String(s) => Ok(s.as_bytes().to_vec()),
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects a Luau buffer or string, got {}",
            other.type_name()
        ))),
    }
}

pub(super) fn multi_args_to_json(lua: &Lua, args: MultiValue) -> mlua::Result<serde_json::Value> {
    let mut iter = args.into_iter();
    let Some(first) = iter.next() else {
        return Ok(serde_json::Value::Null);
    };
    let rest: Vec<Value> = iter.collect();
    if rest.is_empty() {
        from_lua_json(lua, first)
    } else {
        let mut arr = Vec::with_capacity(1 + rest.len());
        arr.push(from_lua_json(lua, first)?);
        for v in rest {
            arr.push(from_lua_json(lua, v)?);
        }
        Ok(serde_json::Value::Array(arr))
    }
}

pub(super) fn is_integer(n: f64) -> bool {
    n.is_finite() && n.fract() == 0.0
}

fn parse_32_bit_integer<T: TryFrom<i64>>(
    val: &Value,
    bounds: std::ops::RangeInclusive<f64>,
    invalid: impl Fn(String) -> mlua::Error,
) -> mlua::Result<T> {
    match val {
        Value::Integer(i) => T::try_from(*i).map_err(|_| invalid(i.to_string())),
        Value::Number(n) if is_integer(*n) && bounds.contains(n) => {
            T::try_from(*n as i64).map_err(|_| invalid(n.to_string()))
        }
        Value::Number(n) => Err(invalid(n.to_string())),
        other => Err(invalid(other.type_name().to_owned())),
    }
}

pub(super) fn parse_lua_strict_i32(val: &Value, api: &str) -> mlua::Result<i32> {
    let bounds = f64::from(i32::MIN)..=f64::from(i32::MAX);
    parse_32_bit_integer(val, bounds, |got| {
        mlua::Error::RuntimeError(format!("{api} expects a finite 32-bit integer, got {got}"))
    })
}

pub(super) fn parse_lua_strict_u32(val: &Value, api: &str) -> mlua::Result<u32> {
    parse_32_bit_integer(val, 0.0..=f64::from(u32::MAX), |got| {
        mlua::Error::RuntimeError(format!(
            "{api} expects a non-negative 32-bit integer, got {got}"
        ))
    })
}

pub(super) fn parse_lua_strict_i64(val: &Value, api: &str) -> mlua::Result<i64> {
    match val {
        Value::Integer(i) => Ok(*i),
        Value::Number(n) => {
            // 2^63 as f64 is exact (9223372036854775808.0); i64::MAX is strictly less than 2^63.
            const MIN_I64_F64: f64 = -9_223_372_036_854_775_808.0;
            const TWO_POW_63_F64: f64 = 9_223_372_036_854_775_808.0;
            if !is_integer(*n) || !(MIN_I64_F64..TWO_POW_63_F64).contains(n) {
                return Err(mlua::Error::RuntimeError(format!(
                    "{api} expects a finite 64-bit integer, got {n}"
                )));
            }
            Ok(*n as i64)
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects a finite 64-bit integer, got {}",
            other.type_name()
        ))),
    }
}

pub(super) fn parse_lua_strict_non_neg_i64(val: &Value, api: &str) -> mlua::Result<i64> {
    let parsed = parse_lua_strict_i64(val, api)?;
    if parsed < 0 {
        return Err(mlua::Error::RuntimeError(format!(
            "{api} expects a non-negative finite 64-bit integer, got {parsed}"
        )));
    }
    Ok(parsed)
}

pub(super) fn parse_lua_finite_f64(val: &Value, api: &str) -> mlua::Result<f64> {
    match val {
        Value::Integer(i) => Ok(*i as f64),
        Value::Number(n) if n.is_finite() => Ok(*n),
        Value::Number(n) => Err(mlua::Error::RuntimeError(format!(
            "{api} expects a finite number, got {n}"
        ))),
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects a finite number, got {}",
            other.type_name()
        ))),
    }
}

pub(super) fn parse_lua_non_empty_string(
    val: Value,
    field: &str,
    api: &str,
) -> mlua::Result<String> {
    match val {
        Value::String(s) => {
            let text = s.to_str()?.to_owned();
            if text.trim().is_empty() {
                return Err(mlua::Error::RuntimeError(format!(
                    "{api} expects non-empty {field}"
                )));
            }
            Ok(text)
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects string {field}, got {}",
            other.type_name()
        ))),
    }
}

pub(super) fn parse_lua_bool(val: Value, field: &str, api: &str) -> mlua::Result<bool> {
    match val {
        Value::Boolean(b) => Ok(b),
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects boolean {field}, got {}",
            other.type_name()
        ))),
    }
}
