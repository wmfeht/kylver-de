// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::ServiceError;
use crate::config::{kylver_config_dir, write_file_atomic};
use crate::launcher::model::{DesktopApp, MenuItem, MenuKind, MenuTree};
use crate::launcher::pins::PinStore;

mod values;

pub use values::{
    AppColorPreset, AppColorValue, AppIconOverride, EMOJI_ICON_PREFIX, MAX_EMOJI_BYTES,
    custom_emoji_from_icon, format_hex_rgb, normalize_display_name, normalize_hex_rgb,
    parse_hex_rgb_bytes, validate_display_name,
};

pub const APP_OVERRIDES_VERSION: u32 = 1;

#[must_use]
pub fn valid_app_desktop_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && !trimmed
            .chars()
            .any(values::is_disallowed_control_or_linebreak)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

impl AppOverride {
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.display_name.is_none() && self.icon.is_none() && self.color.is_none()
    }

    #[must_use]
    pub fn sanitized(&self) -> Self {
        let display_name = normalize_display_name(self.display_name.as_deref());
        let icon = self
            .icon
            .as_deref()
            .and_then(AppIconOverride::parse)
            .map(|parsed| parsed.to_stored_string());
        let color = self
            .color
            .as_deref()
            .and_then(AppColorValue::parse)
            .map(|parsed| parsed.to_stored_string());
        Self {
            display_name,
            icon,
            color,
        }
    }

    #[must_use]
    pub fn parsed_icon(&self) -> Option<AppIconOverride> {
        self.icon.as_deref().and_then(AppIconOverride::parse)
    }

    #[must_use]
    pub fn parsed_color(&self) -> Option<AppColorValue> {
        self.color.as_deref().and_then(AppColorValue::parse)
    }
}

#[must_use]
pub fn default_app_overrides_path() -> Option<PathBuf> {
    kylver_config_dir().map(|dir| dir.join("app-overrides.toml"))
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct AppOverridesFile {
    #[serde(default)]
    version: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    apps: BTreeMap<String, AppOverride>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppOverrideStore {
    apps: BTreeMap<String, AppOverride>,
}

impl AppOverrideStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn from_map(raw: BTreeMap<String, AppOverride>) -> Self {
        let mut apps = BTreeMap::new();
        for (id, entry) in raw {
            let trimmed_id = id.trim();
            if !valid_app_desktop_id(trimmed_id) {
                continue;
            }
            let clean = entry.sanitized();
            if !clean.is_empty() {
                apps.insert(trimmed_id.to_owned(), clean);
            }
        }
        Self { apps }
    }

    #[must_use]
    pub fn load_or_default(path: &Path) -> Self {
        match Self::load(path) {
            Ok(store) => store,
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to load app-overrides.toml; starting empty"
                );
                Self::default()
            }
        }
    }

    pub fn load(path: &Path) -> Result<Self, ServiceError> {
        let raw = match fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => return Err(ServiceError::Io(source)),
        };
        let value: toml::Value = toml::from_str(&raw)?;
        Ok(Self::from_toml_value(&value))
    }

    fn from_toml_value(value: &toml::Value) -> Self {
        let Some(apps_table) = value.get("apps").and_then(toml::Value::as_table) else {
            return Self::default();
        };
        let mut apps = BTreeMap::new();
        for (id, entry_val) in apps_table {
            let trimmed_id = id.trim();
            if !valid_app_desktop_id(trimmed_id) {
                continue;
            }
            let Some(table) = entry_val.as_table() else {
                continue;
            };
            let entry = parse_override_table(table);
            if !entry.is_empty() {
                apps.insert(trimmed_id.to_owned(), entry);
            }
        }
        Self { apps }
    }

    pub fn save(&self, path: &Path) -> Result<(), ServiceError> {
        let mut clean_apps = BTreeMap::new();
        for (id, entry) in &self.apps {
            let clean = entry.sanitized();
            if valid_app_desktop_id(id) && !clean.is_empty() {
                clean_apps.insert(id.clone(), clean);
            }
        }
        let mut body = toml::to_string_pretty(&AppOverridesFile {
            version: APP_OVERRIDES_VERSION,
            apps: clean_apps,
        })?;
        if !body.ends_with('\n') {
            body.push('\n');
        }
        write_file_atomic(path, body.as_bytes())
    }

    #[must_use]
    pub fn get(&self, desktop_id: &str) -> Option<&AppOverride> {
        self.apps.get(desktop_id.trim())
    }

    #[must_use]
    pub fn display_name(&self, desktop_id: &str) -> Option<&str> {
        self.get(desktop_id)?.display_name.as_deref()
    }

    #[must_use]
    pub fn entries(&self) -> &BTreeMap<String, AppOverride> {
        &self.apps
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.apps.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.apps.is_empty()
    }

    pub fn set(&mut self, desktop_id: &str, value: AppOverride) -> bool {
        let trimmed_id = desktop_id.trim();
        if !valid_app_desktop_id(trimmed_id) {
            return false;
        }
        let clean = value.sanitized();
        if clean.is_empty() {
            return self.apps.remove(trimmed_id).is_some();
        }
        if self.apps.get(trimmed_id) == Some(&clean) {
            return false;
        }
        self.apps.insert(trimmed_id.to_owned(), clean);
        true
    }

    pub fn clear(&mut self, desktop_id: &str) -> bool {
        self.apps.remove(desktop_id.trim()).is_some()
    }
}

fn parse_override_table(table: &toml::map::Map<String, toml::Value>) -> AppOverride {
    let display_name = table
        .get("display_name")
        .and_then(toml::Value::as_str)
        .and_then(|s| normalize_display_name(Some(s)));
    let icon = table
        .get("icon")
        .and_then(toml::Value::as_str)
        .and_then(AppIconOverride::parse)
        .map(|parsed| parsed.to_stored_string());
    let color = table
        .get("color")
        .and_then(toml::Value::as_str)
        .and_then(AppColorValue::parse)
        .map(|parsed| parsed.to_stored_string());
    AppOverride {
        display_name,
        icon,
        color,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedAppAppearance {
    pub desktop_id: String,
    pub display_name: String,
    pub original_name: String,
    pub pin_label: Option<String>,
    pub has_custom_display_name: bool,
    pub is_pin_label_name: bool,
    pub icon_override: Option<AppIconOverride>,
    pub color_override: Option<AppColorValue>,
}

#[must_use]
pub fn resolve_app_appearance(
    app: &DesktopApp,
    overrides: &AppOverrideStore,
    pin_label: Option<&str>,
) -> ResolvedAppAppearance {
    let entry = overrides.get(&app.desktop_id);
    let custom_name = entry.and_then(|ov| normalize_display_name(ov.display_name.as_deref()));
    let clean_pin_label = normalize_display_name(pin_label);
    let has_custom_display_name = custom_name.is_some();
    let is_pin_label_name = !has_custom_display_name && clean_pin_label.is_some();
    let display_name = custom_name
        .or_else(|| clean_pin_label.clone())
        .unwrap_or_else(|| app.name.clone());
    ResolvedAppAppearance {
        desktop_id: app.desktop_id.clone(),
        display_name,
        original_name: app.name.clone(),
        pin_label: clean_pin_label,
        has_custom_display_name,
        is_pin_label_name,
        icon_override: entry.and_then(AppOverride::parsed_icon),
        color_override: entry.and_then(AppOverride::parsed_color),
    }
}

pub fn apply_app_overrides_to_menu_tree(
    tree: &mut MenuTree,
    apps: &[DesktopApp],
    pins: &PinStore,
    overrides: &AppOverrideStore,
) {
    for app in apps {
        let Some(item) = tree.items.get_mut(&app.id) else {
            continue;
        };
        if item.kind != MenuKind::App {
            continue;
        }
        let resolved = resolve_app_appearance(app, overrides, pins.label_for(&app.id));
        apply_resolved_to_menu_item(item, app, resolved);
    }
}

fn apply_resolved_to_menu_item(
    item: &mut MenuItem,
    app: &DesktopApp,
    resolved: ResolvedAppAppearance,
) {
    item.label = resolved.display_name.clone();
    item.title = resolved.display_name.clone();
    item.original_label = resolved.original_name;
    item.icon_override = resolved
        .icon_override
        .map(|choice| choice.to_stored_string());
    item.color_override = resolved
        .color_override
        .map(|choice| choice.to_stored_string());
    item.aliases = build_app_aliases(app, &resolved.display_name);
}

fn build_app_aliases(app: &DesktopApp, effective_name: &str) -> Vec<String> {
    let description = app.description();
    let mut aliases = Vec::new();
    if effective_name != app.name && !app.name.is_empty() {
        aliases.push(app.name.clone());
    }
    if !description.is_empty() {
        aliases.push(description.to_owned());
    }
    if !app.comment.is_empty() && app.comment != description {
        aliases.push(app.comment.clone());
    }
    if let Some(ref wm_class) = app.startup_wm_class
        && !wm_class.is_empty()
    {
        aliases.push(wm_class.clone());
    }
    aliases.extend(app.keywords.iter().cloned());
    aliases
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launcher::model::AppBadge;

    fn sample_app(desktop_id: &str, name: &str) -> DesktopApp {
        DesktopApp {
            id: format!("apps.{desktop_id}"),
            desktop_id: desktop_id.to_owned(),
            name: name.to_owned(),
            generic_name: "Code Editor".to_owned(),
            comment: "Edit files".to_owned(),
            exec: format!("{desktop_id} --open"),
            raw_exec: format!("{desktop_id} %F"),
            icon_name: desktop_id.to_owned(),
            icon_path: None,
            keywords: vec!["workspace".to_owned()],
            categories: vec!["Development".to_owned()],
            terminal: false,
            prefers_non_default_gpu: false,
            startup_wm_class: None,
            badge: AppBadge::None,
            desktop_file: PathBuf::from(format!("/usr/share/applications/{desktop_id}.desktop")),
        }
    }

    #[test]
    fn precedence_and_reset_reveal_pin_label_then_desktop_name() {
        let app = sample_app("strata", "Strata");
        let mut store = AppOverrideStore::new();

        let default = resolve_app_appearance(&app, &store, None);
        assert_eq!(default.display_name, "Strata");
        assert!(!default.has_custom_display_name);

        let pin_only = resolve_app_appearance(&app, &store, Some("  My Pin  "));
        assert_eq!(pin_only.display_name, "My Pin");
        assert!(!pin_only.has_custom_display_name);
        assert!(pin_only.is_pin_label_name);

        store.set(
            "strata",
            AppOverride {
                display_name: Some("  Projects  ".to_owned()),
                icon: Some("git-branch".to_owned()),
                color: Some("gold".to_owned()),
            },
        );
        let overridden = resolve_app_appearance(&app, &store, Some("My Pin"));
        assert_eq!(overridden.display_name, "Projects");
        assert_eq!(overridden.original_name, "Strata");
        assert!(overridden.has_custom_display_name);
        assert_eq!(
            overridden.icon_override,
            Some(AppIconOverride::Glyph("git-branch".to_owned()))
        );
        assert_eq!(
            overridden.color_override,
            Some(AppColorValue::Preset(AppColorPreset::Gold))
        );

        store.set(
            "strata",
            AppOverride {
                display_name: None,
                icon: Some("git-branch".to_owned()),
                color: Some("gold".to_owned()),
            },
        );
        let reset_name = resolve_app_appearance(&app, &store, Some("My Pin"));
        assert_eq!(reset_name.display_name, "My Pin");
        assert!(reset_name.is_pin_label_name);
        assert!(reset_name.icon_override.is_some());
        assert!(reset_name.color_override.is_some());
    }

    #[test]
    fn validates_names_hex_colors_and_emojis() {
        assert_eq!(
            validate_display_name("  Café 🚀  "),
            Ok(Some("Café 🚀".to_owned()))
        );
        assert_eq!(validate_display_name("   "), Ok(None));
        assert!(validate_display_name("line1\nline2").is_err());
        assert!(validate_display_name("line1\u{2028}line2").is_err());
        assert!(validate_display_name("para1\u{2029}para2").is_err());
        assert!(validate_display_name("bad\tname").is_err());
        assert!(validate_display_name("null\0char").is_err());
        assert!(!valid_app_desktop_id("strata\u{2028}app"));
        assert!(!valid_app_desktop_id("strata\u{2029}app"));

        assert_eq!(
            AppColorValue::parse("gold"),
            Some(AppColorValue::Preset(AppColorPreset::Gold))
        );
        assert_eq!(
            AppColorValue::parse("YELLOW"),
            Some(AppColorValue::Preset(AppColorPreset::Gold))
        );
        assert_eq!(
            AppColorValue::parse("#34D399"),
            Some(AppColorValue::Custom("#34d399".to_owned()))
        );
        assert_eq!(AppColorValue::parse("#fff"), None);
        assert_eq!(AppColorValue::parse("#12345678"), None);
        assert_eq!(AppColorValue::parse("34d399"), None);
        assert_eq!(AppColorValue::parse("not-a-color"), None);

        assert_eq!(
            AppIconOverride::parse("emoji:🚀"),
            Some(AppIconOverride::Emoji("🚀".to_owned()))
        );
        assert_eq!(AppIconOverride::parse("emoji:"), None);
        assert_eq!(AppIconOverride::parse("emoji:a\nb"), None);
        assert_eq!(AppIconOverride::parse("emoji:a\u{2028}b"), None);
        assert_eq!(AppIconOverride::parse("emoji:a\u{2029}b"), None);
        assert_eq!(AppIconOverride::parse("git\u{2028}branch"), None);
        assert_eq!(
            AppIconOverride::parse("git_branch"),
            Some(AppIconOverride::Glyph("git-branch".to_owned()))
        );
    }

    #[test]
    fn toml_load_ignores_invalid_fields_individually_and_clears_empty_records() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("app-overrides.toml");
        fs::write(
            &path,
            r##"
version = 1

[apps.strata]
display_name = "Projects"
color = "not-a-color"
icon = "git-branch"

[apps.broken_types]
display_name = 42
color = "#ffaa00"
icon = "emoji:"

[apps.only_bad]
display_name = "bad\nname"
color = "#12"
"##,
        )
        .expect("write toml");

        let mut store = AppOverrideStore::load(&path).expect("load");
        let strata = store.get("strata").expect("strata kept");
        assert_eq!(strata.display_name.as_deref(), Some("Projects"));
        assert_eq!(strata.color, None);
        assert_eq!(strata.icon.as_deref(), Some("git-branch"));

        let broken = store.get("broken_types").expect("valid color kept");
        assert_eq!(broken.display_name, None);
        assert_eq!(broken.color.as_deref(), Some("#ffaa00"));
        assert_eq!(broken.icon, None);

        assert!(store.get("only_bad").is_none());

        assert!(store.set("strata", AppOverride::default()));
        assert!(store.get("strata").is_none());

        store.save(&path).expect("save");
        let reloaded = AppOverrideStore::load(&path).expect("reload");
        assert_eq!(reloaded, store);
    }

    #[test]
    fn preserves_unavailable_app_overrides_and_isolates_different_ids() {
        let mut store = AppOverrideStore::new();
        store.set(
            "org.example.old",
            AppOverride {
                display_name: Some("Projects".to_owned()),
                icon: Some("git-branch".to_owned()),
                color: Some("gold".to_owned()),
            },
        );
        let other = sample_app("org.example.new", "Projects");
        let resolved = resolve_app_appearance(&other, &store, None);
        assert_eq!(resolved.display_name, "Projects");
        assert!(!resolved.has_custom_display_name);
        assert!(resolved.icon_override.is_none());
        assert!(resolved.color_override.is_none());
        assert!(store.get("org.example.old").is_some());
    }
}
