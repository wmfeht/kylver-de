// SPDX-License-Identifier: MIT

//! Decode, validate and encode ordered portal shortcut lists.

use std::collections::{HashMap, HashSet};

use zbus::zvariant::{Array, Dict, OwnedValue, Str, StructureBuilder, Type, Value};

use super::{
    GlobalShortcutsError, MAX_SHORTCUT_DESCRIPTION_LEN, MAX_SHORTCUT_ID_LEN,
    MAX_SHORTCUT_TRIGGER_LEN, MAX_SHORTCUTS_PER_SESSION, PORTAL_RESPONSE_OTHER,
    PORTAL_RESPONSE_SUCCESS, ShortcutDescriptor,
};

impl ShortcutDescriptor {
    /// Converts this shortcut descriptor into the XDG GlobalShortcuts `(s, a{sv})` wire entry.
    #[must_use]
    pub fn to_portal_entry(&self) -> (String, HashMap<String, OwnedValue>) {
        let mut props = HashMap::with_capacity(2);
        props.insert(
            "description".to_owned(),
            OwnedValue::from(Str::from(self.description.clone())),
        );
        props.insert(
            "trigger_description".to_owned(),
            OwnedValue::from(Str::from(self.trigger_description.clone())),
        );
        (self.id.clone(), props)
    }
}

/// Encodes a slice of [`ShortcutDescriptor`] entries into a D-Bus `OwnedValue` with signature
/// `a(sa{sv})` for the `"shortcuts"` result key of `BindShortcuts` and `ListShortcuts`.
///
/// # Errors
/// Returns a [`zbus::zvariant::Error`] if `zvariant` value construction fails.
pub fn encode_shortcuts_owned_value(
    shortcuts: &[ShortcutDescriptor],
) -> Result<OwnedValue, zbus::zvariant::Error> {
    let elem_sig = <(String, HashMap<String, OwnedValue>) as Type>::SIGNATURE;
    let mut arr = Array::new(elem_sig);
    for shortcut in shortcuts {
        let (id, props) = shortcut.to_portal_entry();
        let dict = Dict::from(props);
        let tuple = StructureBuilder::new()
            .add_field(id)
            .append_field(Value::Dict(dict))
            .build()?;
        arr.append(Value::Structure(tuple))?;
    }
    OwnedValue::try_from(Value::Array(arr))
}

pub(super) fn shortcuts_response(
    shortcuts: &[ShortcutDescriptor],
) -> (u32, HashMap<String, OwnedValue>) {
    let Ok(encoded) = encode_shortcuts_owned_value(shortcuts) else {
        return (PORTAL_RESPONSE_OTHER, HashMap::new());
    };
    let mut results = HashMap::with_capacity(1);
    results.insert("shortcuts".to_owned(), encoded);
    (PORTAL_RESPONSE_SUCCESS, results)
}

fn forbidden_character(c: char) -> bool {
    c == '\0' || c.is_control()
}

fn invalid_text(text: &str, max_bytes: usize) -> bool {
    text.len() > max_bytes || text.chars().any(forbidden_character)
}

/// Validates a single global shortcut identifier.
///
/// # Errors
/// Returns [`GlobalShortcutsError::InvalidId`] if empty, whitespace-only, longer than
/// [`MAX_SHORTCUT_ID_LEN`], or containing NUL/control characters.
pub fn validate_shortcut_id(id: &str) -> Result<&str, GlobalShortcutsError> {
    let blank = id.is_empty() || id.trim().is_empty();
    if blank || invalid_text(id, MAX_SHORTCUT_ID_LEN) {
        return Err(GlobalShortcutsError::InvalidId(
            "shortcut id must be non-empty, <= 128 bytes, and contain no control characters"
                .to_owned(),
        ));
    }
    Ok(id)
}

fn malformed_separator(trigger: &str) -> bool {
    trigger.contains("++") || trigger.starts_with('+') || trigger.ends_with('+')
}

/// Validates a preferred shortcut trigger string (XDG Shortcuts syntax such as `"CTRL+SHIFT+m"`,
/// `"LOGO+F1"`, or `"<Control><Alt>p"`).
///
/// # Errors
/// Returns [`GlobalShortcutsError::InvalidTrigger`] when oversized or containing control chars.
pub fn validate_preferred_trigger(id: &str, trigger: &str) -> Result<String, GlobalShortcutsError> {
    let trimmed = trigger.trim();
    if trimmed.len() > MAX_SHORTCUT_TRIGGER_LEN {
        return Err(GlobalShortcutsError::InvalidTrigger {
            id: id.to_owned(),
            reason: format!("trigger exceeds {MAX_SHORTCUT_TRIGGER_LEN} bytes"),
        });
    }
    if trimmed.chars().any(forbidden_character) {
        return Err(GlobalShortcutsError::InvalidTrigger {
            id: id.to_owned(),
            reason: "trigger contains control characters".to_owned(),
        });
    }
    if malformed_separator(trimmed) {
        return Err(GlobalShortcutsError::InvalidTrigger {
            id: id.to_owned(),
            reason: "malformed `+` separator in trigger".to_owned(),
        });
    }
    Ok(trimmed.to_owned())
}

struct ShortcutOptions<'a> {
    id: &'a str,
    properties: &'a HashMap<String, OwnedValue>,
}

impl ShortcutOptions<'_> {
    fn description(&self) -> Result<String, GlobalShortcutsError> {
        let Some(value) = self.properties.get("description") else {
            return Ok(self.id.to_owned());
        };
        let text: &str =
            value
                .try_into()
                .map_err(|_| GlobalShortcutsError::InvalidDescription {
                    id: self.id.to_owned(),
                    reason: "`description` must be a string".to_owned(),
                })?;
        if invalid_text(text, MAX_SHORTCUT_DESCRIPTION_LEN) {
            return Err(GlobalShortcutsError::InvalidDescription {
                id: self.id.to_owned(),
                reason: format!(
                    "description must be <= {MAX_SHORTCUT_DESCRIPTION_LEN} bytes with no control characters"
                ),
            });
        }
        Ok(text.to_owned())
    }

    fn preferred_trigger(&self) -> Result<Option<String>, GlobalShortcutsError> {
        let Some(value) = self.properties.get("preferred_trigger") else {
            return Ok(None);
        };
        let raw: &str = value
            .try_into()
            .map_err(|_| GlobalShortcutsError::InvalidTrigger {
                id: self.id.to_owned(),
                reason: "`preferred_trigger` must be a string".to_owned(),
            })?;
        let validated = validate_preferred_trigger(self.id, raw)?;
        Ok((!validated.is_empty()).then_some(validated))
    }

    fn descriptor(&self) -> Result<ShortcutDescriptor, GlobalShortcutsError> {
        let description = self.description()?;
        let preferred_trigger = self.preferred_trigger()?;
        let trigger_description = preferred_trigger.clone().unwrap_or_default();
        Ok(ShortcutDescriptor {
            id: self.id.to_owned(),
            description,
            preferred_trigger,
            trigger_description,
        })
    }
}

/// Parses and validates the raw `shortcuts: a(sa{sv})` payload passed to `BindShortcuts`.
///
/// # Errors
/// Returns [`GlobalShortcutsError`] if count limits, uniqueness, IDs, descriptions, or triggers
/// fail validation.
pub fn parse_bind_shortcuts(
    raw: &[(String, HashMap<String, OwnedValue>)],
) -> Result<Vec<ShortcutDescriptor>, GlobalShortcutsError> {
    if raw.len() > MAX_SHORTCUTS_PER_SESSION {
        return Err(GlobalShortcutsError::TooManyShortcuts { count: raw.len() });
    }

    let mut seen = HashSet::with_capacity(raw.len());
    let mut parsed = Vec::with_capacity(raw.len());
    for (id, properties) in raw {
        let id = validate_shortcut_id(id)?;
        if !seen.insert(id) {
            return Err(GlobalShortcutsError::DuplicateId(id.to_owned()));
        }
        parsed.push(ShortcutOptions { id, properties }.descriptor()?);
    }
    Ok(parsed)
}
