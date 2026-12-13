//! Hardware display cutout / notch metadata loader (`/usr/share/kylver/display-cutouts.json`).
//!
//! On laptops with a top-center camera notch, the status bar raises its thickness to at least
//! the notch floor (`max(bar_size, notch_floor)`) and shifts the center widget cluster beside
//! the `right` zone so widgets never collide with the hardware cutout.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::surface::BarEdge;

/// Default Kylver platform path containing per-connector display cutout definitions.
pub const DEFAULT_CUTOUTS_PATH: &str = "/usr/share/kylver/display-cutouts.json";

/// Hardware cutout / notch specification for a single display connector.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NotchSpec {
    /// Display connector name (e.g. `"eDP-1"`), or `"*"` for a wildcard fallback.
    #[serde(default)]
    pub connector: String,
    /// Height (thickness) of the display cutout in logical pixels.
    #[serde(default, alias = "notch_height", alias = "bar_floor", alias = "top")]
    pub height: f32,
    /// Optional width of the display cutout in logical pixels.
    #[serde(default, alias = "notch_width")]
    pub width: f32,
    /// Screen edge where the cutout is located (defaults to [`BarEdge::Top`]).
    #[serde(default)]
    pub edge: BarEdge,
    /// Optional explicit minimum bar thickness; defaults to [`Self::height`] when unset.
    #[serde(default, alias = "min_bar_height", alias = "floor")]
    pub notch_floor: Option<f32>,
}

fn sanitize_positive_f32(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

impl NotchSpec {
    /// Returns the effective minimum bar thickness (in logical pixels) required to clear the
    /// hardware cutout.
    #[must_use]
    pub fn effective_floor(&self) -> f32 {
        sanitize_positive_f32(self.notch_floor.unwrap_or(self.height))
    }

    /// Raises `bar_size` to `max(bar_size, notch_floor)` when the bar occupies the same edge as
    /// the display cutout.
    #[must_use]
    pub fn effective_bar_size(&self, bar_edge: BarEdge, bar_size: f32) -> f32 {
        let base = sanitize_positive_f32(bar_size);
        if self.edge == bar_edge {
            base.max(self.effective_floor())
        } else {
            base
        }
    }

    /// Returns `true` when a bar placed along `bar_edge` at `bar_size` should shift its center
    /// cluster beside the `right` zone to avoid overlapping a top-center hardware notch.
    #[must_use]
    pub fn center_beside_right(&self, bar_edge: BarEdge, bar_size: f32) -> bool {
        bar_edge == BarEdge::Top
            && self.edge == BarEdge::Top
            && self.effective_floor() > 0.0
            && bar_size.is_finite()
            && bar_size > 0.0
    }
}

/// Collection of per-connector hardware display cutout specs loaded from Kylver platform metadata.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayCutouts {
    by_connector: BTreeMap<String, NotchSpec>,
}

impl DisplayCutouts {
    /// Creates an empty cutout map (no notched displays).
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Loads cutouts from [`DEFAULT_CUTOUTS_PATH`], gracefully returning an empty table if the
    /// file does not exist or cannot be parsed.
    #[must_use]
    pub fn load_default() -> Self {
        let path = Path::new(DEFAULT_CUTOUTS_PATH);
        if !path.is_file() {
            return Self::empty();
        }
        match Self::from_path(path) {
            Ok(cutouts) => cutouts,
            Err(err) => {
                tracing::debug!(
                    path = %path.display(),
                    error = %err,
                    "ignoring unreadable display cutouts file"
                );
                Self::empty()
            }
        }
    }

    /// Loads and parses display cutouts from an arbitrary JSON file path.
    ///
    /// # Errors
    /// Returns an error if the file cannot be read or contains invalid JSON.
    pub fn from_path(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path)
            .map_err(|err| format!("failed to read `{}`: {err}", path.display()))?;
        Self::from_json(&raw)
    }

    /// Parses display cutouts JSON supporting:
    /// - Object map keyed by connector name: `{ "eDP-1": { "height": 37, "width": 200 } }`
    /// - Wrapped object: `{ "cutouts": [...] }` or `{ "displays": { ... } }`
    /// - Top-level array: `[ { "connector": "eDP-1", "height": 37 } ]`
    ///
    /// # Errors
    /// Returns an error if `raw` is not valid JSON or has an unsupported top-level type.
    pub fn from_json(raw: &str) -> Result<Self, String> {
        let value: Value =
            serde_json::from_str(raw).map_err(|err| format!("invalid cutouts JSON: {err}"))?;
        let mut by_connector = BTreeMap::new();
        parse_value_into(&value, &mut by_connector)?;
        Ok(Self { by_connector })
    }

    /// Inserts or replaces a cutout specification for its connector name.
    pub fn insert(&mut self, spec: NotchSpec) {
        if !spec.connector.is_empty() {
            self.by_connector.insert(spec.connector.clone(), spec);
        }
    }

    /// Returns `true` if no display cutouts are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_connector.is_empty()
    }

    /// Returns the number of configured connector cutout specs.
    #[must_use]
    pub fn len(&self) -> usize {
        self.by_connector.len()
    }

    /// Looks up the [`NotchSpec`] for `connector`, falling back to a `"*"` wildcard entry if set.
    #[must_use]
    pub fn get(&self, connector: &str) -> Option<&NotchSpec> {
        self.by_connector
            .get(connector)
            .or_else(|| self.by_connector.get("*"))
    }

    /// Computes the effective bar thickness for `connector` along `bar_edge`, raising `bar_size`
    /// to at least the connector's notch floor when present.
    #[must_use]
    pub fn effective_bar_size(&self, connector: &str, bar_edge: BarEdge, bar_size: f32) -> f32 {
        let base = sanitize_positive_f32(bar_size);
        self.get(connector)
            .map_or(base, |spec| spec.effective_bar_size(bar_edge, base))
    }

    /// Returns `true` when `connector` has a top hardware notch requiring the center bar cluster
    /// to be shifted beside the `right` zone.
    #[must_use]
    pub fn center_beside_right(&self, connector: &str, bar_edge: BarEdge, bar_size: f32) -> bool {
        self.get(connector)
            .is_some_and(|spec| spec.center_beside_right(bar_edge, bar_size))
    }
}

fn parse_value_into(value: &Value, out: &mut BTreeMap<String, NotchSpec>) -> Result<(), String> {
    match value {
        Value::Array(items) => {
            for item in items {
                parse_entry(None, item, out)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            if let Some(inner) = map.get("cutouts").or_else(|| map.get("displays"))
                && (inner.is_array() || inner.is_object())
            {
                return parse_value_into(inner, out);
            }
            for (connector, entry) in map {
                if entry.is_object() || entry.is_number() {
                    parse_entry(Some(connector), entry, out)?;
                }
            }
            Ok(())
        }
        _ => Err("display cutouts JSON must be an object or array".to_owned()),
    }
}

fn parse_entry(
    key_connector: Option<&str>,
    entry: &Value,
    out: &mut BTreeMap<String, NotchSpec>,
) -> Result<(), String> {
    let mut spec = if let Some(height) = entry.as_f64() {
        NotchSpec {
            connector: key_connector.unwrap_or_default().to_owned(),
            height: height as f32,
            width: 0.0,
            edge: BarEdge::Top,
            notch_floor: None,
        }
    } else if let Some(obj) = entry.as_object() {
        let mut parsed: NotchSpec = serde_json::from_value(entry.clone())
            .map_err(|err| format!("invalid notch spec: {err}"))?;
        if parsed.connector.is_empty() {
            if let Some(name) = obj
                .get("connector")
                .or_else(|| obj.get("output"))
                .or_else(|| obj.get("name"))
                .and_then(Value::as_str)
            {
                parsed.connector = name.to_owned();
            } else if let Some(key) = key_connector {
                parsed.connector = key.to_owned();
            }
        }
        parsed
    } else {
        return Err("each cutout entry must be an object or number".to_owned());
    };

    if spec.connector.is_empty()
        && let Some(key) = key_connector
    {
        spec.connector = key.to_owned();
    }

    if !spec.connector.is_empty() {
        out.insert(spec.connector.clone(), spec);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_object_map_array_and_wrapped_cutout_formats() {
        let map_cutouts =
            DisplayCutouts::from_json(r#"{ "eDP-1": { "height": 37, "width": 200 } }"#)
                .expect("parse map cutouts");
        assert_eq!(map_cutouts.len(), 1);
        assert_eq!(
            map_cutouts.effective_bar_size("eDP-1", BarEdge::Top, 30.0),
            37.0
        );
        assert_eq!(
            map_cutouts.effective_bar_size("eDP-1", BarEdge::Top, 44.0),
            44.0
        );
        assert_eq!(
            map_cutouts.effective_bar_size("eDP-1", BarEdge::Bottom, 30.0),
            30.0
        );
        assert!(map_cutouts.center_beside_right("eDP-1", BarEdge::Top, 37.0));
        assert!(!map_cutouts.center_beside_right("eDP-1", BarEdge::Bottom, 30.0));
        assert!(!map_cutouts.center_beside_right("DP-1", BarEdge::Top, 30.0));

        let wrapped = DisplayCutouts::from_json(
            r#"{ "cutouts": [ { "output": "eDP-2", "notch_height": 32, "floor": 36 }, { "connector": "*", "height": 28 } ] }"#,
        )
        .expect("parse wrapped cutouts");
        assert_eq!(
            wrapped.effective_bar_size("eDP-2", BarEdge::Top, 30.0),
            36.0
        );
        assert_eq!(wrapped.effective_bar_size("DP-1", BarEdge::Top, 24.0), 28.0);
        assert!(wrapped.center_beside_right("DP-1", BarEdge::Top, 28.0));

        let numeric = DisplayCutouts::from_json(r#"{ "eDP-1": 34 }"#).expect("parse numeric entry");
        assert_eq!(
            numeric.effective_bar_size("eDP-1", BarEdge::Top, 28.0),
            34.0
        );

        assert!(DisplayCutouts::from_json("42").is_err());
    }

    #[test]
    fn loads_cutouts_from_temp_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("cutouts.json");
        fs::write(&file, r#"[{"connector":"eDP-1","height":38}]"#).expect("write cutouts");

        let loaded = DisplayCutouts::from_path(&file).expect("load cutouts");
        assert!(!loaded.is_empty());
        assert_eq!(loaded.effective_bar_size("eDP-1", BarEdge::Top, 30.0), 38.0);
    }

    #[test]
    fn effective_bar_size_sanitizes_invalid_sizes_for_missing_and_present_connectors() {
        let empty = DisplayCutouts::empty();
        let populated = DisplayCutouts::from_json(r#"{ "eDP-1": { "height": 37 } }"#)
            .expect("parse populated cutouts");

        let invalid_sizes = [-24.0, -0.0, 0.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
        let edges = [BarEdge::Top, BarEdge::Bottom, BarEdge::Left, BarEdge::Right];

        for edge in edges {
            for size in invalid_sizes {
                let from_empty = empty.effective_bar_size("DP-1", edge, size);
                assert_eq!(from_empty, 0.0);
                assert!(!from_empty.is_sign_negative());

                let from_missing = populated.effective_bar_size("HDMI-A-1", edge, size);
                assert_eq!(from_missing, 0.0);
                assert!(!from_missing.is_sign_negative());
            }

            assert_eq!(empty.effective_bar_size("DP-1", edge, 32.0), 32.0);
            assert_eq!(populated.effective_bar_size("HDMI-A-1", edge, 32.0), 32.0);
        }

        // Present connector raises invalid/zero bar_size to the notch floor on matching edge,
        // and sanitizes to +0.0 on non-matching edges.
        for size in invalid_sizes {
            assert_eq!(
                populated.effective_bar_size("eDP-1", BarEdge::Top, size),
                37.0
            );
            let non_matching = populated.effective_bar_size("eDP-1", BarEdge::Bottom, size);
            assert_eq!(non_matching, 0.0);
            assert!(!non_matching.is_sign_negative());
        }
    }
}
