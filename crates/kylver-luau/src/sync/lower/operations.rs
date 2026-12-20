// SPDX-License-Identifier: MIT

use super::{DecodeError, Decoded, Item, add_plan_bytes, is_i64, is_whole, json::JsonDecoder};
use crate::sync_plan::{
    MAX_APPEND_ARRAYS, MAX_CONTENT_BYTES, MAX_INI_ENTRIES, ManagedBlockPlacement, SyncOp,
    SyncScalar,
};
use mlua::Value;
use std::collections::BTreeMap;

impl Item {
    pub(super) fn operation(&self, total: &mut usize) -> Decoded<SyncOp> {
        let loc = &self.loc;
        match self.string("kind")?.as_str() {
            "write" => self.write(total),
            "managed_block" => self.managed_block(total),
            kind @ ("merge_json" | "merge_toml") => self.merge_patch(total, kind),
            "merge_ini" => self.merge_ini(total),
            "symlink" => {
                let path = self.string("path")?;
                let target = self.string("target")?;
                add_plan_bytes(total, target.len(), loc)?;
                Ok(SyncOp::Symlink { path, target })
            }
            "remove" => {
                let path = self.string("path")?;
                add_plan_bytes(total, path.len(), loc)?;
                Ok(SyncOp::Remove { path })
            }
            "gsettings" => self.gsettings(total),
            other => Err(format!("{loc} has unknown op kind `{other}`").into()),
        }
    }

    fn content(&self) -> Decoded<String> {
        let loc = &self.loc;
        let content = self.string("content")?;
        if content.len() > MAX_CONTENT_BYTES {
            return Err(DecodeError::Invalid(format!(
                "{loc}.content is {} bytes, exceeding maximum of {MAX_CONTENT_BYTES}",
                content.len()
            )));
        }
        Ok(content)
    }

    fn write(&self, total: &mut usize) -> Decoded<SyncOp> {
        let path = self.string("path")?;
        let content = self.content()?;
        add_plan_bytes(total, content.len(), &self.loc)?;
        let mode = self.mode()?;
        Ok(SyncOp::Write {
            path,
            content,
            mode,
        })
    }

    fn mode(&self) -> Decoded<Option<u32>> {
        let loc = &self.loc;
        match self.tbl.get::<Value>("mode")? {
            Value::Nil => Ok(None),
            Value::Integer(i) => {
                Ok(Some(u32::try_from(i).map_err(|_| {
                    format!("{loc}.mode out of u32 range: {i}")
                })?))
            }
            Value::Number(n) if is_whole(n) && (0.0..=f64::from(u32::MAX)).contains(&n) => {
                Ok(Some(n as u32))
            }
            Value::Number(n) => {
                Err(format!("{loc}.mode must be a non-negative integer, got {n}").into())
            }
            other => Err(format!(
                "{loc}.mode must be a number or nil, got {}",
                other.type_name()
            )
            .into()),
        }
    }

    fn create_if_missing(&self) -> Decoded<bool> {
        match self.tbl.get::<Value>("create_if_missing")? {
            Value::Nil => Ok(false),
            Value::Boolean(b) => Ok(b),
            other => Err(format!(
                "{}.create_if_missing must be a boolean or nil, got {}",
                self.loc,
                other.type_name()
            )
            .into()),
        }
    }

    fn managed_block(&self, total: &mut usize) -> Decoded<SyncOp> {
        let path = self.string("path")?;
        let marker = self.string("marker")?;
        let comment = self.string("comment")?;
        let content = self.content()?;
        add_plan_bytes(
            total,
            marker.len() + comment.len() + content.len(),
            &self.loc,
        )?;
        let create_if_missing = self.create_if_missing()?;
        let placement = self.placement()?;
        Ok(SyncOp::ManagedBlock {
            path,
            marker,
            comment,
            content,
            create_if_missing,
            placement,
        })
    }

    fn placement(&self) -> Decoded<ManagedBlockPlacement> {
        let loc = &self.loc;
        let placement = match self.tbl.get::<Value>("placement")? {
            Value::Nil => ManagedBlockPlacement::Bottom,
            Value::String(s) => match &*s.to_str()? {
                "bottom" => ManagedBlockPlacement::Bottom,
                "top" => ManagedBlockPlacement::Top,
                other => {
                    return Err(DecodeError::Invalid(format!(
                        "{loc}.placement must be `top` or `bottom`, got `{other}`"
                    )));
                }
            },
            other => {
                return Err(DecodeError::Invalid(format!(
                    "{loc}.placement must be a string or nil, got {}",
                    other.type_name()
                )));
            }
        };
        Ok(placement)
    }

    fn merge_patch(&self, total: &mut usize, kind: &str) -> Decoded<SyncOp> {
        let path = self.string("path")?;
        let patch_tbl = self.table("patch")?;
        let mut decoder = JsonDecoder::default();
        let patch = decoder.map(&patch_tbl, &format!("{}.patch", self.loc))?;
        let mut bytes = decoder.bytes;
        if kind == "merge_json" {
            add_plan_bytes(total, bytes, &self.loc)?;
            return Ok(SyncOp::MergeJson {
                path,
                patch,
                create_if_missing: self.create_if_missing()?,
            });
        }
        let append_arrays = self.strings("append_arrays", MAX_APPEND_ARRAYS, &mut bytes)?;
        add_plan_bytes(total, bytes, &self.loc)?;
        Ok(SyncOp::MergeToml {
            path,
            patch,
            create_if_missing: self.create_if_missing()?,
            append_arrays,
        })
    }

    fn merge_ini(&self, total: &mut usize) -> Decoded<SyncOp> {
        let loc = &self.loc;
        let path = self.string("path")?;
        let sections_tbl = self.table("sections")?;
        let mut budget = IniBudget::default();
        let mut sections = BTreeMap::new();
        for pair in sections_tbl.pairs::<Value, Value>() {
            let (sec_key, sec_val) = pair?;
            let Value::String(sec_name) = sec_key else {
                return Err(DecodeError::Invalid(format!(
                    "{loc}.sections keys must be strings, got {}",
                    sec_key.type_name()
                )));
            };
            let sec_name_str = sec_name.to_str()?.to_owned();
            let Value::Table(entries_tbl) = sec_val else {
                return Err(DecodeError::Invalid(format!(
                    "{loc}.sections.{sec_name_str} must be a table, got {}",
                    sec_val.type_name()
                )));
            };
            budget.bytes = budget.bytes.saturating_add(sec_name_str.len());
            let entries = budget.entries(&entries_tbl, loc, &sec_name_str)?;
            sections.insert(sec_name_str, entries);
        }
        add_plan_bytes(total, budget.bytes, loc)?;
        Ok(SyncOp::MergeIni {
            path,
            sections,
            create_if_missing: self.create_if_missing()?,
        })
    }

    fn gsettings(&self, total: &mut usize) -> Decoded<SyncOp> {
        let schema = self.string("schema")?;
        let key = self.string("key")?;
        let value = lua_value_to_scalar(self.tbl.get("value")?, &format!("{}.value", self.loc))?;
        add_plan_bytes(
            total,
            schema.len() + key.len() + scalar_len(&value),
            &self.loc,
        )?;
        Ok(SyncOp::GSettings { schema, key, value })
    }
}

#[derive(Default)]
struct IniBudget {
    entry_count: usize,
    bytes: usize,
}

impl IniBudget {
    fn entries(
        &mut self,
        entries_tbl: &mlua::Table,
        loc: &str,
        sec_name_str: &str,
    ) -> Decoded<BTreeMap<String, SyncScalar>> {
        let mut entries = BTreeMap::new();
        for entry_pair in entries_tbl.pairs::<Value, Value>() {
            let (ek, ev) = entry_pair?;
            self.entry_count = self.entry_count.saturating_add(1);
            if self.entry_count > MAX_INI_ENTRIES {
                return Err(DecodeError::Invalid(format!(
                    "{loc}.sections exceeded maximum of {MAX_INI_ENTRIES} entries"
                )));
            }
            let Value::String(entry_key) = ek else {
                return Err(DecodeError::Invalid(format!(
                    "{loc}.sections.{sec_name_str} keys must be strings, got {}",
                    ek.type_name()
                )));
            };
            let key_str = entry_key.to_str()?.to_owned();
            let scalar =
                lua_value_to_scalar(ev, &format!("{loc}.sections.{sec_name_str}.{key_str}"))?;
            let val_len = scalar_len(&scalar);
            self.bytes = self.bytes.saturating_add(key_str.len() + val_len);
            if self.bytes > MAX_CONTENT_BYTES {
                return Err(DecodeError::Invalid(format!(
                    "{loc}.sections exceeded maximum of {MAX_CONTENT_BYTES} bytes"
                )));
            }
            entries.insert(key_str, scalar);
        }
        Ok(entries)
    }
}

fn scalar_len(value: &SyncScalar) -> usize {
    match value {
        SyncScalar::String(s) => s.len(),
        _ => 24,
    }
}

fn lua_value_to_scalar(val: Value, loc: &str) -> Decoded<SyncScalar> {
    match val {
        Value::Boolean(b) => Ok(SyncScalar::Bool(b)),
        Value::Integer(i) => Ok(SyncScalar::Int(i)),
        Value::Number(n) => {
            if !n.is_finite() {
                return Err(DecodeError::Invalid(format!(
                    "{loc} must be a finite number, got {n}"
                )));
            }
            if is_i64(n) {
                Ok(SyncScalar::Int(n as i64))
            } else {
                Ok(SyncScalar::Float(n))
            }
        }
        Value::String(s) => Ok(SyncScalar::String(s.to_str()?.to_owned())),
        other => Err(DecodeError::Invalid(format!(
            "{loc} must be a string, number, or boolean, got {}",
            other.type_name()
        ))),
    }
}
