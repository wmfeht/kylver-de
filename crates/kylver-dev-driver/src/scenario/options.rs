// SPDX-License-Identifier: MIT

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

pub const DEFAULT_SETTINGS_TARGET: &str = "displays#hdr:DP-1";
const PROTECTED_MODALS: &[&str] = &[
    "kylver.polkit",
    "kylver.portal-picker",
    "kylver.agent-consent",
];
const VALID_KEYS: &[&str] = &[
    "Enter",
    "Down",
    "Up",
    "Left",
    "Right",
    "Escape",
    "Tab",
    "Backspace",
    "Space",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LauncherPins {
    #[default]
    List,
    Grid,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum View {
    #[default]
    Bar,
    Launcher {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pins: Option<LauncherPins>,
    },
    Settings {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },
    Modal {
        id: String,
    },
}

impl View {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Bar => "bar",
            Self::Launcher { .. } => "launcher",
            Self::Settings { .. } => "settings",
            Self::Modal { .. } => "modal",
        }
    }

    pub fn is_bar(&self) -> bool {
        matches!(self, Self::Bar)
    }

    pub fn is_launcher(&self) -> bool {
        matches!(self, Self::Launcher { .. })
    }

    pub fn is_settings(&self) -> bool {
        matches!(self, Self::Settings { .. })
    }

    pub fn launcher_pins(&self) -> Option<LauncherPins> {
        match self {
            Self::Launcher { pins } => *pins,
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct KeyInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FocusCheck {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_focused: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclusive: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LauncherCheck {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pins: Option<LauncherPins>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_window: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub removed_window: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focused_window: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection_preserved: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus_emitted_selected: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub removed_not_focused: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decoration_insets_consistent: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclusive_zones_consistent: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hit_targets_valid: Option<bool>,
}

impl LauncherCheck {
    fn has_layout_check(&self) -> bool {
        self.pins.is_some()
            || self.rows.is_some()
            || self.selected_index.is_some()
            || self.selected_window.is_some()
            || self.removed_window.is_some()
    }

    fn has_selection_check(&self) -> bool {
        self.focused_window.is_some()
            || self.selection_preserved.is_some()
            || self.focus_emitted_selected.is_some()
            || self.removed_not_focused.is_some()
    }

    fn has_geometry_check(&self) -> bool {
        self.decoration_insets_consistent.is_some()
            || self.exclusive_zones_consistent.is_some()
            || self.hit_targets_valid.is_some()
    }

    fn has_any(&self) -> bool {
        self.has_layout_check() || self.has_selection_check() || self.has_geometry_check()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsCheck {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hdr: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hardware_writes: Option<usize>,
}

pub fn is_valid_theme(name: &str) -> bool {
    kylver_services::bundled_preset_names().contains(&name)
}

pub fn validate_theme(name: &str) -> Result<()> {
    ensure!(
        is_valid_theme(name),
        "unknown theme preset `{name}` (expected one of: {})",
        kylver_services::bundled_preset_names().join(", ")
    );
    Ok(())
}

fn is_protected_modal_id(id: &str) -> bool {
    let trimmed = id.trim();
    PROTECTED_MODALS
        .iter()
        .any(|protected| trimmed.eq_ignore_ascii_case(protected))
}

pub fn is_ordinary_modal_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && !is_protected_modal_id(id)
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        && !id.starts_with('.')
        && !id.ends_with('.')
        && !id.contains("..")
}

pub fn validate_settings_target(target: &str) -> Result<()> {
    ensure!(
        kylver_settings::parse_page_target(target).is_some(),
        "invalid settings target `{target}`"
    );
    Ok(())
}

pub fn validate_view(view: &View, launcher_pins: Option<LauncherPins>) -> Result<()> {
    ensure!(
        launcher_pins.is_none() || view.is_launcher(),
        "launcher_pins requires launcher view"
    );
    match view {
        View::Bar => Ok(()),
        View::Launcher { pins } => {
            ensure!(
                pins.is_none() || launcher_pins.is_none() || *pins == launcher_pins,
                "conflicting launcher_pins settings"
            );
            ensure!(
                !matches!(pins, Some(LauncherPins::Grid))
                    && launcher_pins != Some(LauncherPins::Grid),
                "launcher_pins \"grid\" is unsupported after list layout consolidation"
            );
            Ok(())
        }
        View::Settings { target } => {
            if let Some(target) = target {
                validate_settings_target(target)?;
            }
            Ok(())
        }
        View::Modal { id } => {
            ensure!(
                !is_protected_modal_id(id),
                "protected modal `{id}` cannot be opened in driver views"
            );
            ensure!(is_ordinary_modal_id(id), "invalid modal id `{id}`");
            Ok(())
        }
    }
}

pub fn validate_key(input: &KeyInput) -> Result<()> {
    match (&input.key, &input.text) {
        (Some(name), None) => ensure!(
            VALID_KEYS.contains(&name.as_str()),
            "unsupported key `{name}`"
        ),
        (None, Some(text)) => ensure!(
            !text.is_empty() && text.chars().count() <= 128 && !text.chars().any(char::is_control),
            "invalid text input"
        ),
        _ => anyhow::bail!("expected exactly one of key or text"),
    }
    Ok(())
}

pub fn validate_focus_check(check: &FocusCheck) -> Result<()> {
    ensure!(
        check.key.is_some() || check.window_focused.is_some() || check.exclusive.is_some(),
        "empty focus predicate"
    );
    if let Some(key) = &check.key {
        ensure!(!key.is_empty(), "empty focus key");
    }
    Ok(())
}

pub fn validate_launcher_check(view: &View, check: &LauncherCheck) -> Result<()> {
    ensure!(
        view.is_launcher(),
        "launcher predicate requires launcher view"
    );
    ensure!(check.has_any(), "empty launcher predicate");
    Ok(())
}

pub fn validate_settings_check(view: &View, check: &SettingsCheck) -> Result<()> {
    ensure!(
        view.is_settings(),
        "settings predicate requires settings view"
    );
    ensure!(
        check.display.is_some()
            || check.hdr.is_some()
            || check.pending.is_some()
            || check.hardware_writes.is_some(),
        "empty settings predicate"
    );
    if let Some(display) = &check.display {
        ensure!(!display.is_empty(), "empty display name");
    }
    Ok(())
}
