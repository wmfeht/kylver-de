// SPDX-License-Identifier: MIT

//! Named, positional and scalar Luau arguments and strict integer validation.

use kylver_luau::{HostError, HostResult};
use serde_json::Value;

fn extract_at<'a, T>(
    params: &'a Value,
    keys: &[&str],
    pos: usize,
    read: impl Fn(&'a Value) -> Option<T>,
) -> Option<T> {
    match params {
        Value::Object(obj) => keys.iter().find_map(|key| obj.get(*key).and_then(&read)),
        Value::Array(arr) => arr.get(pos).and_then(read),
        scalar if pos == 0 => read(scalar),
        _ => None,
    }
}

pub(super) fn extract_str<'a>(params: &'a Value, keys: &[&str]) -> Option<&'a str> {
    extract_str_at(params, keys, 0)
}

pub(super) fn extract_str_at<'a>(params: &'a Value, keys: &[&str], pos: usize) -> Option<&'a str> {
    extract_at(params, keys, pos, Value::as_str)
}

pub(super) fn extract_u64(params: &Value, keys: &[&str]) -> Option<u64> {
    extract_u64_at(params, keys, 0)
}

pub(super) fn extract_u64_at(params: &Value, keys: &[&str], pos: usize) -> Option<u64> {
    extract_at(params, keys, pos, Value::as_u64)
}

pub(super) fn extract_i64(params: &Value, keys: &[&str]) -> Option<i64> {
    extract_i64_at(params, keys, 0)
}

pub(super) fn extract_i64_at(params: &Value, keys: &[&str], pos: usize) -> Option<i64> {
    extract_at(params, keys, pos, Value::as_i64)
}

pub(super) fn extract_f64(params: &Value, keys: &[&str]) -> Option<f64> {
    extract_f64_at(params, keys, 0)
}

pub(super) fn extract_f64_at(params: &Value, keys: &[&str], pos: usize) -> Option<f64> {
    extract_at(params, keys, pos, Value::as_f64)
}

pub(super) fn extract_bool(params: &Value, keys: &[&str]) -> Option<bool> {
    extract_bool_at(params, keys, 0)
}

pub(super) fn extract_bool_at(params: &Value, keys: &[&str], pos: usize) -> Option<bool> {
    extract_at(params, keys, pos, Value::as_bool)
}

fn parse_integer<T: TryFrom<i128>>(
    val: &Value,
    requirement: std::fmt::Arguments<'_>,
) -> HostResult<T> {
    let invalid = |number: &dyn std::fmt::Display| {
        HostError::InvalidArgument(format!("{requirement}, got {number}"))
    };
    if let Some(i) = val.as_i64() {
        return T::try_from(i128::from(i)).map_err(|_| invalid(&i));
    }
    if let Some(u) = val.as_u64() {
        return T::try_from(i128::from(u)).map_err(|_| invalid(&u));
    }
    if let Some(f) = val.as_f64() {
        if !f.is_finite() || f.fract() != 0.0 {
            return Err(invalid(&f));
        }
        // Luau can supply whole floats. Cast to a wider type so saturation
        // outside i128 still fails the checked conversion to i32, u32 or i64.
        return T::try_from(f as i128).map_err(|_| invalid(&f));
    }
    Err(HostError::InvalidArgument(requirement.to_string()))
}

pub(super) fn parse_json_strict_i32(val: &Value, label: &str) -> HostResult<i32> {
    parse_integer(val, format_args!("{label} must be a finite 32-bit integer"))
}

pub(super) fn parse_json_strict_u32(val: &Value, label: &str) -> HostResult<u32> {
    parse_integer(
        val,
        format_args!("{label} must be a non-negative 32-bit integer"),
    )
}

pub(super) fn parse_json_strict_i64(val: &Value, label: &str) -> HostResult<i64> {
    parse_integer(val, format_args!("{label} must be a finite 64-bit integer"))
}
