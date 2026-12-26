// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::sync::OnceLock;

use kylver_kit::icons::IconName;
use kylver_services::launcher::{
    AppBadge, AppColorPreset, AppColorValue, AppIconOverride, AppOverride, AppOverrideStore,
    EMOJI_ICON_PREFIX, normalize_display_name, normalize_hex_rgb, parse_hex_rgb_bytes,
    validate_display_name,
};
use rune::TextEdit;
use serde_json::Value;

pub const CUSTOMIZE_DIALOG_KEY: &str = "startmenu-customize-dialog";
pub const CUSTOMIZE_NAME_FIELD_KEY: &str = "startmenu-customize-name";
pub const CUSTOMIZE_NAME_RESET_KEY: &str = "startmenu-customize-name-reset";
pub const CUSTOMIZE_HEX_FIELD_KEY: &str = "startmenu-customize-hex";
pub const CUSTOMIZE_EMOJI_QUERY_KEY: &str = "startmenu-customize-emoji-query";
pub const CUSTOMIZE_DONE_BUTTON_KEY: &str = "startmenu-customize-done";
pub const CUSTOMIZE_CANCEL_BUTTON_KEY: &str = "startmenu-customize-cancel";
pub const CUSTOMIZE_CLEAR_BUTTON_KEY: &str = "startmenu-customize-clear";
pub const CUSTOMIZE_COLOR_DEFAULT_KEY: &str = "startmenu-customize-color-default";
pub const CUSTOMIZE_COLOR_CUSTOM_KEY: &str = "startmenu-customize-color-custom";
pub const CUSTOMIZE_COLOR_APPLY_KEY: &str = "startmenu-customize-color-apply";
pub const CUSTOMIZE_COLOR_CANCEL_KEY: &str = "startmenu-customize-color-cancel";
pub const CUSTOMIZE_COLOR_RESET_KEY: &str = "startmenu-customize-color-reset";
pub const CUSTOMIZE_ICON_DEFAULT_KEY: &str = "startmenu-customize-icon-default";
pub const CUSTOMIZE_EMOJI_BUTTON_KEY: &str = "startmenu-customize-emoji-btn";

pub const GLYPH_GRID_COLUMNS: usize = 8;

pub const CUSTOMIZE_ICON_CHOICES: &[(IconName, &str)] = &[
    (IconName::GitBranch, "Branch"),
    (IconName::Terminal, "Terminal"),
    (IconName::Code, "Code"),
    (IconName::FileText, "Documents"),
    (IconName::FileCode, "Source"),
    (IconName::Download, "Downloads"),
    (IconName::Image, "Pictures"),
    (IconName::Video, "Videos"),
    (IconName::Music, "Music"),
    (IconName::Globe, "Web"),
    (IconName::Folder, "Folder"),
    (IconName::Home, "Home"),
    (IconName::Monitor, "System"),
    (IconName::Server, "Server"),
    (IconName::Network, "Network"),
    (IconName::Shield, "Security"),
    (IconName::Lock, "Private"),
    (IconName::Rocket, "Launch"),
    (IconName::Zap, "Fast"),
    (IconName::Puzzle, "Extensions"),
    (IconName::Calculator, "Calculator"),
    (IconName::MessageSquare, "Chat"),
    (IconName::Palette, "Design"),
    (IconName::Settings, "Settings"),
];

const CURATED_EMOJIS: &[(&str, &str)] = &[
    ("🚀", "rocket launch"),
    ("📁", "folder projects"),
    ("💻", "laptop computer code"),
    ("🛠️", "tools dev build"),
    ("⚙️", "gear settings"),
    ("🌐", "globe web browser"),
    ("📝", "note memo write"),
    ("📚", "books docs library"),
    ("🎨", "palette art design"),
    ("🎵", "music audio"),
    ("🎬", "movie video media"),
    ("🎮", "game play"),
    ("⚡", "zap fast lightning"),
    ("🔥", "fire hot"),
    ("⭐", "star favorite"),
    ("💎", "gem diamond"),
    ("🔒", "lock private security"),
    ("🛡️", "shield protect"),
    ("📊", "chart analytics stats"),
    ("💬", "chat message"),
    ("🧭", "compass navigate"),
    ("🧪", "lab test experiment"),
    ("📦", "package box"),
    ("🌿", "branch nature leaf"),
];

const MAX_SHOWN_EMOJIS: usize = 32;

#[must_use]
pub fn customize_color_preset_key(slug: &str) -> String {
    format!("startmenu-customize-color-{slug}")
}

#[must_use]
pub fn customize_icon_choice_key(idx: usize) -> String {
    format!("startmenu-customize-icon-{idx}")
}

#[must_use]
pub fn customize_emoji_choice_key(idx: usize) -> String {
    format!("startmenu-customize-emoji-{idx}")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CustomizeSaveState {
    #[default]
    Idle,
    Saving,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct CustomizeOrigin {
    pub item_id: String,
    pub was_search: bool,
    pub was_pinned_tile: bool,
    pub index: usize,
}

#[derive(Clone, Debug)]
pub struct CustomizeDialogState {
    pub desktop_id: String,
    pub item_id: String,
    pub original_name: String,
    pub generic_description: String,
    pub pin_label: Option<String>,
    pub badge: AppBadge,
    pub display_name: TextEdit,
    pub color: Option<AppColorValue>,
    pub icon: Option<String>,
    pub hex_input: TextEdit,
    pub hex_error: Option<String>,
    pub name_error: Option<String>,
    pub custom_color_open: bool,
    pub custom_color_dirty: bool,
    pub custom_rgb: [u8; 3],
    pub emoji_picker_open: bool,
    pub emoji_query: TextEdit,
    pub glyph_selected: usize,
    pub save_state: CustomizeSaveState,
    pub origin: CustomizeOrigin,
    pub generation: u64,
}

impl CustomizeDialogState {
    #[must_use]
    pub fn is_composing(&self) -> bool {
        self.display_name.is_composing()
            || self.hex_input.is_composing()
            || self.emoji_query.is_composing()
    }

    #[must_use]
    pub fn has_any_override(&self) -> bool {
        !self.display_name.text.trim().is_empty() || self.color.is_some() || self.icon.is_some()
    }

    #[must_use]
    pub fn parsed_icon(&self) -> Option<AppIconOverride> {
        self.icon.as_deref().and_then(AppIconOverride::parse)
    }

    #[must_use]
    pub fn is_icon_unresolvable(&self) -> bool {
        matches!(
            self.parsed_icon(),
            Some(AppIconOverride::Glyph(ref id)) if IconName::from_id(id).is_none()
        )
    }

    #[must_use]
    pub fn effective_display_name(&self) -> String {
        if let Ok(Some(name)) = validate_display_name(&self.display_name.text) {
            return name;
        }
        if let Some(pin_label) = self.pin_label.as_deref()
            && let Some(clean) = normalize_display_name(Some(pin_label))
        {
            return clean;
        }
        self.original_name.clone()
    }

    pub fn validate_name(&mut self) -> bool {
        match validate_display_name(&self.display_name.text) {
            Ok(_) => {
                self.name_error = None;
                true
            }
            Err(msg) => {
                self.name_error = Some(msg.to_owned());
                false
            }
        }
    }

    pub fn on_name_changed(&mut self) {
        self.validate_name();
        if matches!(self.save_state, CustomizeSaveState::Failed(_)) {
            self.save_state = CustomizeSaveState::Idle;
        }
    }

    pub fn reset_name(&mut self) {
        self.display_name.clear();
        self.name_error = None;
    }

    pub fn reset_color(&mut self) {
        self.color = None;
        self.custom_color_open = false;
        self.custom_color_dirty = false;
        self.hex_error = None;
    }

    pub fn reset_icon(&mut self) {
        self.icon = None;
        self.emoji_picker_open = false;
    }

    pub fn clear_draft(&mut self) {
        self.reset_name();
        self.reset_color();
        self.reset_icon();
    }

    pub fn select_preset_color(&mut self, preset: Option<AppColorPreset>) {
        self.custom_color_open = false;
        self.custom_color_dirty = false;
        self.hex_error = None;
        self.color = match preset {
            None => None,
            Some(p) if self.color == Some(AppColorValue::Preset(p)) => None,
            Some(p) => Some(AppColorValue::Preset(p)),
        };
    }

    pub fn open_custom_color(&mut self) {
        self.emoji_picker_open = false;
        let rgb = self
            .color
            .as_ref()
            .map_or([0xe5, 0xa5, 0x0a], AppColorValue::to_rgb);
        self.custom_rgb = rgb;
        self.hex_input = TextEdit::new(kylver_services::launcher::format_hex_rgb(rgb));
        self.hex_error = None;
        self.custom_color_open = true;
        self.custom_color_dirty = false;
    }

    pub fn cancel_custom_color(&mut self) {
        self.custom_color_open = false;
        self.custom_color_dirty = false;
        self.hex_error = None;
    }

    pub fn on_hex_changed(&mut self) {
        self.custom_color_dirty = true;
        match parse_hex_rgb_bytes(&self.hex_input.text) {
            Some(rgb) => {
                self.custom_rgb = rgb;
                self.hex_error = None;
            }
            None => {
                self.hex_error = Some("Enter a valid #RRGGBB color".to_owned());
            }
        }
    }

    pub fn adjust_rgb(&mut self, channel: usize, delta: i16) {
        if let Some(slot) = self.custom_rgb.get_mut(channel) {
            let next = (i16::from(*slot) + delta).clamp(0, 255) as u8;
            *slot = next;
            self.hex_input =
                TextEdit::new(kylver_services::launcher::format_hex_rgb(self.custom_rgb));
            self.hex_error = None;
            self.custom_color_dirty = true;
        }
    }

    pub fn apply_custom_color(&mut self) -> bool {
        let Some(hex) = normalize_hex_rgb(&self.hex_input.text) else {
            self.hex_error = Some("Enter a valid #RRGGBB color".to_owned());
            return false;
        };
        self.color = Some(AppColorValue::Custom(hex));
        self.custom_color_open = false;
        self.custom_color_dirty = false;
        self.hex_error = None;
        true
    }

    pub fn select_glyph(&mut self, name: IconName) {
        self.icon = Some(name.id().to_owned());
        self.emoji_picker_open = false;
        if let Some(idx) = CUSTOMIZE_ICON_CHOICES
            .iter()
            .position(|(choice, _)| *choice == name)
        {
            self.glyph_selected = idx;
        }
    }

    pub fn select_emoji(&mut self, glyph: &str) {
        let stored = format!("{EMOJI_ICON_PREFIX}{glyph}");
        if AppIconOverride::parse(&stored).is_some() {
            self.icon = Some(stored);
            self.emoji_picker_open = false;
        }
    }

    pub fn toggle_emoji_picker(&mut self) {
        self.custom_color_open = false;
        self.custom_color_dirty = false;
        self.emoji_picker_open = !self.emoji_picker_open;
    }

    #[must_use]
    pub fn filtered_emojis(&self) -> Vec<(String, String)> {
        let query = self.emoji_query.text.trim().to_ascii_lowercase();
        emoji_catalog()
            .iter()
            .filter(|(glyph, name)| {
                query.is_empty()
                    || glyph.contains(&query)
                    || name.to_ascii_lowercase().contains(&query)
            })
            .take(MAX_SHOWN_EMOJIS)
            .cloned()
            .collect()
    }

    pub fn build_override(&mut self) -> Result<AppOverride, &'static str> {
        let display_name = match validate_display_name(&self.display_name.text) {
            Ok(name) => {
                self.name_error = None;
                name
            }
            Err(err) => {
                self.name_error = Some(err.to_owned());
                return Err(err);
            }
        };
        if self.should_apply_custom_color() && !self.apply_custom_color() {
            return Err("Enter a valid #RRGGBB color");
        }
        Ok(AppOverride {
            display_name,
            icon: self.icon.clone(),
            color: self.color.as_ref().map(AppColorValue::to_stored_string),
        })
    }

    const fn should_apply_custom_color(&self) -> bool {
        self.custom_color_open && (self.custom_color_dirty || self.hex_error.is_some())
    }
}

fn emoji_catalog() -> &'static Vec<(String, String)> {
    static CATALOG: OnceLock<Vec<(String, String)>> = OnceLock::new();
    CATALOG.get_or_init(load_emoji_catalog)
}

fn load_emoji_catalog() -> Vec<(String, String)> {
    let mut entries: Vec<(String, String)> = CURATED_EMOJIS
        .iter()
        .map(|(glyph, name)| ((*glyph).to_owned(), (*name).to_owned()))
        .collect();
    let Some(raw) = read_emojis_json() else {
        return entries;
    };
    let Ok(parsed) = serde_json::from_str::<Vec<Value>>(&raw) else {
        return entries;
    };
    for item in parsed {
        let Some(glyph) = item.get("glyph").and_then(Value::as_str) else {
            continue;
        };
        if entries.iter().any(|(existing, _)| existing == glyph) {
            continue;
        }
        let name = item.get("name").and_then(Value::as_str).unwrap_or("");
        entries.push((glyph.to_owned(), name.to_owned()));
    }
    entries
}

fn read_emojis_json() -> Option<String> {
    let candidates = [
        "/usr/share/kylver/emojis/emojis.json",
        "/usr/local/share/kylver/emojis/emojis.json",
    ];
    for path in candidates {
        if let Ok(raw) = std::fs::read_to_string(path) {
            return Some(raw);
        }
    }
    None
}

pub struct AppOverrideResultPayload {
    pub ok: bool,
    pub desktop_id: String,
    pub generation: Option<u64>,
    pub error: Option<String>,
    pub overrides: Option<AppOverrideStore>,
}

impl AppOverrideResultPayload {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(raw)
            .map_err(|err| format!("invalid app-override-result payload: {err}"))?;
        let ok = value["ok"]
            .as_bool()
            .ok_or("app-override-result missing boolean `ok`")?;
        let desktop_id = value["desktop_id"]
            .as_str()
            .ok_or("app-override-result missing string `desktop_id`")?
            .to_owned();
        let generation = value.get("generation").and_then(Value::as_u64);
        let error = value["error"].as_str().map(str::to_owned);
        let overrides = value.get("overrides").and_then(|raw_map| {
            serde_json::from_value::<BTreeMap<String, AppOverride>>(raw_map.clone())
                .ok()
                .map(AppOverrideStore::from_map)
        });
        Ok(Self {
            ok,
            desktop_id,
            generation,
            error,
            overrides,
        })
    }
}
