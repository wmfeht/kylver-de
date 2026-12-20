// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use super::normalize_ids;

/// `[extensions]` section of `~/.config/kylver/shell.toml`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtensionsConfig {
    /// Extension IDs explicitly disabled by the user.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled: Vec<String>,
    /// Per-extension TOML setting overrides (`[extensions.settings."<ext-id>"]`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, toml::Table>,
}

impl ExtensionsConfig {
    /// Returns `true` if `id` is listed in [`Self::disabled`].
    #[must_use]
    pub fn is_disabled(&self, id: &str) -> bool {
        let needle = id.trim();
        !needle.is_empty() && self.disabled.iter().any(|entry| entry == needle)
    }

    /// Enables or disables `id`, maintaining a trimmed, deduplicated [`Self::disabled`] list.
    pub fn set_disabled(&mut self, id: &str, disabled: bool) {
        let needle = id.trim();
        if needle.is_empty() {
            return;
        }
        if disabled {
            if !self.disabled.iter().any(|entry| entry == needle) {
                self.disabled.push(needle.to_owned());
            }
        } else {
            self.disabled.retain(|entry| entry != needle);
        }
    }

    /// Returns the persisted TOML settings table for extension `id`, if any.
    #[must_use]
    pub fn extension_settings(&self, id: &str) -> Option<&toml::Table> {
        let needle = id.trim();
        if needle.is_empty() {
            return None;
        }
        self.settings.get(needle)
    }

    /// Returns the persisted settings for extension `id` converted into a JSON object
    /// (empty `{}` when no overrides are stored).
    #[must_use]
    pub fn extension_settings_json(&self, id: &str) -> serde_json::Value {
        let Some(table) = self.extension_settings(id) else {
            return serde_json::Value::Object(serde_json::Map::new());
        };
        toml_table_to_json(table)
    }

    /// Updates a single setting `key` for extension `id` from a JSON value.
    ///
    /// Passing [`serde_json::Value::Null`] removes `key` (cleaning up empty extension tables)
    /// because TOML cannot represent `null`. Non-finite numbers or empty `id`/`key` are ignored
    /// and return `false`.
    pub fn set_extension_setting(&mut self, id: &str, key: &str, val: serde_json::Value) -> bool {
        let ext_id = id.trim();
        let setting_key = key.trim();
        if ext_id.is_empty() || setting_key.is_empty() {
            return false;
        }
        if val.is_null() {
            let removed = if let Some(table) = self.settings.get_mut(ext_id) {
                let existed = table.remove(setting_key).is_some();
                if table.is_empty() {
                    self.settings.remove(ext_id);
                }
                existed
            } else {
                false
            };
            return removed;
        }
        let Some(toml_val) = json_to_toml_value(val) else {
            return false;
        };
        self.settings
            .entry(ext_id.to_owned())
            .or_default()
            .insert(setting_key.to_owned(), toml_val);
        true
    }

    /// Returns a normalized copy with `disabled` trimmed & deduplicated and empty extension
    /// setting tables pruned.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        normalize_ids(&mut self.disabled, &mut HashSet::new());

        let mut cleaned_settings = BTreeMap::new();
        for (raw_id, table) in self.settings {
            let id = raw_id.trim().to_owned();
            if !id.is_empty() && !table.is_empty() {
                cleaned_settings.insert(id, table);
            }
        }
        self.settings = cleaned_settings;
        self
    }
}

fn json_number_to_toml(n: &serde_json::Number) -> Option<toml::Value> {
    if let Some(i) = n.as_i64() {
        Some(toml::Value::Integer(i))
    } else if let Some(u) = n.as_u64() {
        i64::try_from(u)
            .ok()
            .map(toml::Value::Integer)
            .or(Some(toml::Value::Float(u as f64)))
    } else {
        n.as_f64().filter(|f| f.is_finite()).map(toml::Value::Float)
    }
}

fn json_to_toml_value(val: serde_json::Value) -> Option<toml::Value> {
    match val {
        serde_json::Value::Null => None,
        serde_json::Value::Bool(b) => Some(toml::Value::Boolean(b)),
        serde_json::Value::Number(n) => json_number_to_toml(&n),
        serde_json::Value::String(s) => Some(toml::Value::String(s)),
        serde_json::Value::Array(items) => Some(toml::Value::Array(
            items.into_iter().filter_map(json_to_toml_value).collect(),
        )),
        serde_json::Value::Object(map) => {
            let mut tbl = toml::Table::new();
            for (k, v) in map {
                if let Some(tv) = json_to_toml_value(v) {
                    tbl.insert(k, tv);
                }
            }
            Some(toml::Value::Table(tbl))
        }
    }
}

fn toml_table_to_json(table: &toml::Table) -> serde_json::Value {
    let mut map = serde_json::Map::with_capacity(table.len());
    for (k, v) in table {
        map.insert(k.clone(), toml_to_json_value(v));
    }
    serde_json::Value::Object(map)
}

fn toml_to_json_value(val: &toml::Value) -> serde_json::Value {
    match val {
        toml::Value::Boolean(b) => serde_json::Value::Bool(*b),
        toml::Value::Integer(i) => serde_json::Value::Number((*i).into()),
        toml::Value::Float(f) => serde_json::Number::from_f64(*f)
            .map_or(serde_json::Value::Null, serde_json::Value::Number),
        toml::Value::String(s) => serde_json::Value::String(s.clone()),
        toml::Value::Datetime(dt) => serde_json::Value::String(dt.to_string()),
        toml::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(toml_to_json_value).collect())
        }
        toml::Value::Table(table) => toml_table_to_json(table),
    }
}
