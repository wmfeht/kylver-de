// SPDX-License-Identifier: MIT

use super::{LuauError, Table, Value, err};

/// A named Luau field and the parent path used in schema diagnostics.
#[derive(Clone, Copy)]
pub(super) struct Field<'a> {
    table: &'a Table,
    key: &'a str,
    path: &'a str,
}

pub(super) fn field<'a>(table: &'a Table, key: &'a str, path: &'a str) -> Field<'a> {
    Field { table, key, path }
}

impl Field<'_> {
    pub(super) fn path(self) -> String {
        format!("{}.{}", self.path, self.key)
    }

    fn missing(self) -> LuauError {
        err(
            &self.path(),
            format!("missing required field '{}'", self.key),
        )
    }

    fn unexpected(self, expected: &str, other: &Value) -> LuauError {
        err(
            &self.path(),
            format!("expected {expected}, got {}", other.type_name()),
        )
    }

    pub(super) fn raw(self) -> Result<Value, LuauError> {
        self.table
            .raw_get::<Value>(self.key)
            .map_err(|e| err(&self.path(), e.to_string()))
    }

    pub(super) fn opt_string(self) -> Result<Option<String>, LuauError> {
        match self.raw()? {
            Value::Nil => Ok(None),
            Value::String(s) => s
                .to_str()
                .map(|v| Some(v.to_owned()))
                .map_err(|e| err(&self.path(), e.to_string())),
            other => Err(self.unexpected("string", &other)),
        }
    }

    pub(super) fn req_string(self) -> Result<String, LuauError> {
        self.opt_string()?.ok_or_else(|| self.missing())
    }

    pub(super) fn opt_bool(self) -> Result<Option<bool>, LuauError> {
        match self.raw()? {
            Value::Nil => Ok(None),
            Value::Boolean(b) => Ok(Some(b)),
            other => Err(self.unexpected("boolean", &other)),
        }
    }

    pub(super) fn opt_f64(self) -> Result<Option<f64>, LuauError> {
        match self.raw()? {
            Value::Nil => Ok(None),
            Value::Number(n) => Ok(Some(n)),
            Value::Integer(n) => Ok(Some(n as f64)),
            other => Err(self.unexpected("number", &other)),
        }
    }

    pub(super) fn req_f64(self) -> Result<f64, LuauError> {
        self.opt_f64()?.ok_or_else(|| self.missing())
    }

    pub(super) fn opt_f32(self) -> Result<Option<f32>, LuauError> {
        Ok(self.opt_f64()?.map(|v| v as f32))
    }

    pub(super) fn req_f32(self) -> Result<f32, LuauError> {
        Ok(self.req_f64()? as f32)
    }

    pub(super) fn opt_i32(self) -> Result<Option<i32>, LuauError> {
        match self.raw()? {
            Value::Nil => Ok(None),
            Value::Integer(n) => i32::try_from(n)
                .map(Some)
                .map_err(|_| err(&self.path(), format!("integer {n} out of i32 range"))),
            Value::Number(n) => Ok(Some(n as i32)),
            other => Err(self.unexpected("integer", &other)),
        }
    }

    pub(super) fn opt_u32(self) -> Result<Option<u32>, LuauError> {
        match self.raw()? {
            Value::Nil => Ok(None),
            Value::Integer(n) if n >= 0 => Ok(Some(n as u32)),
            Value::Number(n) if n >= 0.0 => Ok(Some(n as u32)),
            other => Err(self.unexpected("non-negative integer", &other)),
        }
    }

    pub(super) fn req_u32(self) -> Result<u32, LuauError> {
        self.opt_u32()?.ok_or_else(|| self.missing())
    }

    pub(super) fn opt_finite_f32(self) -> Result<Option<f32>, LuauError> {
        match self.opt_f64()? {
            None => Ok(None),
            Some(raw) => validate_finite_f32(raw, &self.path()).map(Some),
        }
    }

    pub(super) fn opt_non_neg_f32(self) -> Result<Option<f32>, LuauError> {
        match self.opt_f64()? {
            None => Ok(None),
            Some(raw) => validate_non_neg_f32(raw, &self.path()).map(Some),
        }
    }

    pub(super) fn req_non_neg_f32(self) -> Result<f32, LuauError> {
        let raw = self.req_f64()?;
        validate_non_neg_f32(raw, &self.path())
    }

    pub(super) fn opt_pos_f32(self) -> Result<Option<f32>, LuauError> {
        match self.opt_f64()? {
            None => Ok(None),
            Some(raw) => validate_pos_f32(raw, &self.path()).map(Some),
        }
    }
}

fn validate_finite_f32(raw: f64, path: &str) -> Result<f32, LuauError> {
    let v = raw as f32;
    if !raw.is_finite() || !v.is_finite() {
        return Err(err(path, format!("expected finite number, got {raw}")));
    }
    Ok(v)
}

pub(super) fn validate_non_neg_f32(raw: f64, path: &str) -> Result<f32, LuauError> {
    let v = validate_finite_f32(raw, path)?;
    if v < 0.0 {
        return Err(err(path, format!("expected number >= 0.0, got {v}")));
    }
    Ok(v)
}

fn validate_pos_f32(raw: f64, path: &str) -> Result<f32, LuauError> {
    let v = validate_finite_f32(raw, path)?;
    if v <= 0.0 {
        return Err(err(path, format!("expected number > 0.0, got {v}")));
    }
    Ok(v)
}

enum NumberMode {
    Plain,
    Finite,
}

fn positional_number(
    table: &Table,
    index: usize,
    path: &str,
    mode: NumberMode,
) -> Result<f32, LuauError> {
    let value = table
        .raw_get::<Value>(index)
        .map_err(|e| err(path, e.to_string()))?;
    match (value, mode) {
        (Value::Number(n), NumberMode::Plain) => Ok(n as f32),
        (Value::Integer(n), NumberMode::Plain) => Ok(n as f32),
        (Value::Number(n), NumberMode::Finite) => validate_finite_f32(n, path),
        (Value::Integer(n), NumberMode::Finite) => validate_finite_f32(n as f64, path),
        (other, mode) => {
            let expected = match mode {
                NumberMode::Plain => "number",
                NumberMode::Finite => "finite number",
            };
            Err(err(
                path,
                format!(
                    "expected {expected} at index {index}, got {}",
                    other.type_name()
                ),
            ))
        }
    }
}

pub(super) fn get_pos_f32(table: &Table, index: usize, path: &str) -> Result<f32, LuauError> {
    positional_number(table, index, path, NumberMode::Plain)
}

pub(super) fn get_pos_finite_f32(
    table: &Table,
    index: usize,
    path: &str,
) -> Result<f32, LuauError> {
    positional_number(
        table,
        index,
        &format!("{path}[{index}]"),
        NumberMode::Finite,
    )
}

pub(super) fn get_pos_non_neg_f32(
    table: &Table,
    index: usize,
    path: &str,
) -> Result<f32, LuauError> {
    let item_path = format!("{path}[{index}]");
    let v = get_pos_finite_f32(table, index, path)?;
    if v < 0.0 {
        return Err(err(&item_path, format!("expected number >= 0.0, got {v}")));
    }
    Ok(v)
}
