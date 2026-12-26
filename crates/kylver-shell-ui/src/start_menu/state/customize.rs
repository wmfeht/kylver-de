// SPDX-License-Identifier: MIT

use kylver_services::launcher::{
    AppColorValue, AppOverride, MenuItem, MenuKind, format_hex_rgb, normalize_display_name,
};
use kylver_shell_core::ShellAction;
use rune::{Key, KeyEvent, TextEdit, Tx};

use super::selection::Pane;
use super::{HomeFocus, QUERY_FIELD_KEY, StartMenuState, ViewMode};

mod dialog;

pub use dialog::{
    AppOverrideResultPayload, CUSTOMIZE_CANCEL_BUTTON_KEY, CUSTOMIZE_CLEAR_BUTTON_KEY,
    CUSTOMIZE_COLOR_APPLY_KEY, CUSTOMIZE_COLOR_CANCEL_KEY, CUSTOMIZE_COLOR_CUSTOM_KEY,
    CUSTOMIZE_COLOR_DEFAULT_KEY, CUSTOMIZE_COLOR_RESET_KEY, CUSTOMIZE_DIALOG_KEY,
    CUSTOMIZE_DONE_BUTTON_KEY, CUSTOMIZE_EMOJI_BUTTON_KEY, CUSTOMIZE_EMOJI_QUERY_KEY,
    CUSTOMIZE_HEX_FIELD_KEY, CUSTOMIZE_ICON_CHOICES, CUSTOMIZE_ICON_DEFAULT_KEY,
    CUSTOMIZE_NAME_FIELD_KEY, CUSTOMIZE_NAME_RESET_KEY, CustomizeDialogState, CustomizeOrigin,
    CustomizeSaveState, GLYPH_GRID_COLUMNS, customize_color_preset_key, customize_emoji_choice_key,
    customize_icon_choice_key,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CustomizeInputField {
    Name,
    Hex,
    EmojiQuery,
}

impl StartMenuState {
    #[must_use]
    pub fn is_customize_open(&self) -> bool {
        self.customize.is_some()
    }

    pub fn open_customize_for_app(&mut self, item_id: &str, tx: Option<&mut Tx>) -> bool {
        let Some(draft) = self.build_customize_dialog(item_id) else {
            return false;
        };
        self.clear_context_menu_raw();
        self.customize = Some(draft);
        if let Some(tx) = tx {
            tx.focus(CUSTOMIZE_NAME_FIELD_KEY, true);
        }
        true
    }

    fn build_customize_dialog(&mut self, item_id: &str) -> Option<CustomizeDialogState> {
        let entry = self.launcher.menu_tree.get(item_id)?;
        if entry.kind != MenuKind::App || entry.app_id.trim().is_empty() {
            return None;
        }
        let desktop_id = entry.app_id.clone();
        let badge = entry.badge;
        let (original_name, generic_description) =
            self.customize_original_identity(&desktop_id, entry);
        let saved = self
            .launcher
            .app_overrides
            .get(&desktop_id)
            .cloned()
            .unwrap_or_default();
        let pin_label = self
            .launcher
            .pins
            .label_for(item_id)
            .and_then(|s| normalize_display_name(Some(s)));
        let initial_color = saved.parsed_color();
        let initial_rgb = initial_color
            .as_ref()
            .map_or([0xe5, 0xa5, 0x0a], AppColorValue::to_rgb);
        let glyph_selected = initial_glyph_index(&saved);
        let origin = self.capture_customize_origin(item_id);
        self.customize_generation = self.customize_generation.wrapping_add(1);
        Some(CustomizeDialogState {
            desktop_id,
            item_id: item_id.to_owned(),
            original_name,
            generic_description,
            pin_label,
            badge,
            display_name: TextEdit::new(saved.display_name.as_deref().unwrap_or("")),
            color: initial_color,
            icon: saved.icon,
            hex_input: TextEdit::new(format_hex_rgb(initial_rgb)),
            hex_error: None,
            name_error: None,
            custom_color_open: false,
            custom_color_dirty: false,
            custom_rgb: initial_rgb,
            emoji_picker_open: false,
            emoji_query: TextEdit::new(""),
            glyph_selected,
            save_state: CustomizeSaveState::Idle,
            origin,
            generation: self.customize_generation,
        })
    }

    fn customize_original_identity(&self, desktop_id: &str, entry: &MenuItem) -> (String, String) {
        if let Some(app) = self.launcher.app_by_id(desktop_id) {
            return (app.name.clone(), app.description().to_owned());
        }
        let name = if entry.original_label.is_empty() {
            entry.label.clone()
        } else {
            entry.original_label.clone()
        };
        (name, entry.description.clone())
    }

    fn capture_customize_origin(&self, item_id: &str) -> CustomizeOrigin {
        if self.is_searching() {
            let idx = self
                .search_rows
                .iter()
                .position(|r| r.row.item_id == item_id)
                .unwrap_or(self.search_selected);
            return CustomizeOrigin {
                item_id: item_id.to_owned(),
                was_search: true,
                was_pinned_tile: false,
                index: idx,
            };
        }
        if matches!(self.mode, ViewMode::Home) {
            let idx = self
                .pinned_tiles
                .iter()
                .position(|t| t.item_id == item_id)
                .unwrap_or(self.pinned_selected);
            return CustomizeOrigin {
                item_id: item_id.to_owned(),
                was_search: false,
                was_pinned_tile: true,
                index: idx,
            };
        }
        let idx = self
            .browse_rows
            .iter()
            .position(|r| r.item_id == item_id)
            .unwrap_or(self.browse_selected);
        CustomizeOrigin {
            item_id: item_id.to_owned(),
            was_search: false,
            was_pinned_tile: false,
            index: idx,
        }
    }

    pub fn close_customize_discard(&mut self, tx: Option<&mut Tx>) {
        let origin = self.customize.take().map(|d| d.origin);
        if let Some(origin) = origin {
            self.restore_focus_after_customize(&origin, tx);
        }
    }

    pub fn commit_customize(&mut self, tx: Option<&mut Tx>) -> bool {
        let Some(dialog) = self.customize.as_mut() else {
            return false;
        };
        if matches!(dialog.save_state, CustomizeSaveState::Saving) {
            return false;
        }
        let override_value = match dialog.build_override() {
            Ok(val) => val,
            Err(_) => {
                if let Some(tx) = tx {
                    let key = if dialog.name_error.is_some() {
                        CUSTOMIZE_NAME_FIELD_KEY
                    } else {
                        CUSTOMIZE_HEX_FIELD_KEY
                    };
                    tx.focus(key, true);
                }
                return false;
            }
        };
        let desktop_id = dialog.desktop_id.clone();
        let generation = dialog.generation;
        dialog.save_state = CustomizeSaveState::Saving;
        let action = if override_value.is_empty() {
            ShellAction::ClearAppOverride {
                desktop_id,
                generation,
            }
        } else {
            ShellAction::SetAppOverride {
                desktop_id,
                override_value,
                generation,
            }
        };
        self.queue_action(action);
        if let Some(tx) = tx {
            tx.focus(CUSTOMIZE_DONE_BUTTON_KEY, true);
        }
        true
    }

    pub fn apply_app_override_result(
        &mut self,
        payload: &AppOverrideResultPayload,
        tx: Option<&mut Tx>,
    ) -> bool {
        if let Some(overrides) = payload.overrides.clone() {
            self.launcher.app_overrides = overrides;
            self.runtime_extras.launcher_arc = None;
            if self.is_searching() {
                self.query_generation = self.query_generation.wrapping_add(1);
                self.runtime_extras.search_rows_gen = None;
            }
            self.launcher.apply_app_overrides();
            let saved = self.capture_selections();
            self.rebuild_and_restore(saved);
        }
        if self.is_stale_customize_reply(payload) {
            return false;
        }
        let matches_dialog = self.matches_active_customize_dialog(payload);
        if !payload.ok {
            return self.handle_override_save_error(payload, matches_dialog);
        }
        if !matches_dialog {
            return false;
        }
        let origin = self.customize.take().map(|d| d.origin);
        self.clear_status_hint();
        if let Some(origin) = origin {
            self.restore_focus_after_customize(&origin, tx);
        }
        true
    }

    fn is_stale_customize_reply(&self, payload: &AppOverrideResultPayload) -> bool {
        self.customize.as_ref().is_some_and(|d| {
            d.desktop_id == payload.desktop_id && payload.generation != Some(d.generation)
        })
    }

    fn matches_active_customize_dialog(&self, payload: &AppOverrideResultPayload) -> bool {
        self.customize.as_ref().is_some_and(|d| {
            d.desktop_id == payload.desktop_id && payload.generation == Some(d.generation)
        })
    }

    fn handle_override_save_error(
        &mut self,
        payload: &AppOverrideResultPayload,
        matches_dialog: bool,
    ) -> bool {
        let err = payload
            .error
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Could not save changes");
        let msg = format!("{err}. Your draft is still open—fix the issue or select Done to retry.");
        if matches_dialog && let Some(dialog) = self.customize.as_mut() {
            dialog.save_state = CustomizeSaveState::Failed(msg.clone());
        }
        self.set_status_hint(msg);
        matches_dialog
    }

    fn restore_focus_after_customize(&mut self, origin: &CustomizeOrigin, tx: Option<&mut Tx>) {
        if origin.was_search && self.is_searching() {
            let pos = self
                .search_rows
                .iter()
                .position(|r| r.row.item_id == origin.item_id);
            self.search_selected = pick_restored_index(pos, origin.index, self.search_rows.len());
            self.clear_selection_missing(Pane::Search);
        } else if origin.was_pinned_tile && matches!(self.mode, ViewMode::Home) {
            let pos = self
                .pinned_tiles
                .iter()
                .position(|t| t.item_id == origin.item_id);
            self.pinned_selected = pick_restored_index(pos, origin.index, self.pinned_tiles.len());
            self.home_focus = HomeFocus::Pinned;
            self.clear_selection_missing(Pane::Pinned);
        } else if matches!(self.mode, ViewMode::Browse { .. }) {
            let pos = self
                .browse_rows
                .iter()
                .position(|r| r.item_id == origin.item_id);
            self.browse_selected = pick_restored_index(pos, origin.index, self.browse_rows.len());
            self.clear_selection_missing(Pane::Browse);
        }
        if let Some(tx) = tx {
            self.scroll_active_selection(tx);
            tx.focus(QUERY_FIELD_KEY, true);
        }
    }

    pub fn handle_customize_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let Some(dialog) = self.customize.as_ref() else {
            return false;
        };
        if dialog.is_composing() {
            return false;
        }
        if ev.key == Key::Escape {
            return self.handle_customize_escape(tx);
        }
        if has_shortcut_modifier(ev) {
            return true;
        }
        if ev.key == Key::Enter {
            return self.handle_customize_enter(tx);
        }
        false
    }

    pub fn handle_customize_input_key(
        &mut self,
        field: CustomizeInputField,
        ev: &KeyEvent,
        tx: &mut Tx,
    ) -> bool {
        let Some(dialog) = self.customize.as_ref() else {
            return false;
        };
        if dialog.is_composing() {
            return false;
        }
        if ev.key == Key::Escape {
            return self.handle_customize_escape(tx);
        }
        if ev.key == Key::Enter {
            return self.handle_customize_field_enter(field, tx);
        }
        false
    }

    fn handle_customize_escape(&mut self, tx: &mut Tx) -> bool {
        if tx.key_repeat() {
            return true;
        }
        if let Some(dialog) = self.customize.as_mut() {
            if dialog.custom_color_open {
                dialog.cancel_custom_color();
                tx.focus(CUSTOMIZE_COLOR_CUSTOM_KEY, true);
                return true;
            }
            if dialog.emoji_picker_open {
                dialog.emoji_picker_open = false;
                tx.focus(CUSTOMIZE_EMOJI_BUTTON_KEY, true);
                return true;
            }
        }
        self.close_customize_discard(Some(tx));
        true
    }

    fn handle_customize_enter(&mut self, tx: &mut Tx) -> bool {
        let field = self
            .customize
            .as_ref()
            .map_or(CustomizeInputField::Name, |d| {
                if d.custom_color_open {
                    CustomizeInputField::Hex
                } else if d.emoji_picker_open {
                    CustomizeInputField::EmojiQuery
                } else {
                    CustomizeInputField::Name
                }
            });
        self.handle_customize_field_enter(field, tx)
    }

    fn handle_customize_field_enter(&mut self, field: CustomizeInputField, tx: &mut Tx) -> bool {
        if tx.key_repeat() {
            return true;
        }
        match field {
            CustomizeInputField::Name => {
                let _ = self.commit_customize(Some(tx));
            }
            CustomizeInputField::Hex => {
                self.handle_customize_hex_enter(tx);
            }
            CustomizeInputField::EmojiQuery => {
                self.handle_customize_emoji_enter(tx);
            }
        }
        true
    }

    fn handle_customize_hex_enter(&mut self, tx: &mut Tx) {
        let applied = self
            .customize
            .as_mut()
            .is_some_and(CustomizeDialogState::apply_custom_color);
        if applied {
            tx.focus(CUSTOMIZE_COLOR_CUSTOM_KEY, true);
        }
    }

    fn handle_customize_emoji_enter(&mut self, tx: &mut Tx) {
        let Some(dialog) = self.customize.as_mut() else {
            return;
        };
        let Some((glyph, _)) = dialog.filtered_emojis().into_iter().next() else {
            return;
        };
        dialog.select_emoji(&glyph);
        tx.focus(CUSTOMIZE_EMOJI_BUTTON_KEY, true);
    }

    pub fn handle_customize_glyph_grid_key(
        &mut self,
        focused_idx: usize,
        ev: &KeyEvent,
        tx: &mut Tx,
    ) -> bool {
        let Some(dialog) = self.customize.as_mut() else {
            return false;
        };
        let total = CUSTOMIZE_ICON_CHOICES.len();
        if total == 0 {
            return false;
        }
        let current = focused_idx.min(total - 1);
        dialog.glyph_selected = current;
        if is_activation_key(&ev.key) {
            if let Some((icon, _)) = CUSTOMIZE_ICON_CHOICES.get(current) {
                dialog.select_glyph(*icon);
            }
            return true;
        }
        let Some(next) = next_glyph_index(current, total, &ev.key) else {
            return false;
        };
        dialog.glyph_selected = next;
        tx.focus(customize_icon_choice_key(next), true);
        true
    }
}

fn initial_glyph_index(saved: &AppOverride) -> usize {
    saved
        .parsed_icon()
        .and_then(|icon| {
            let id = icon.glyph()?;
            CUSTOMIZE_ICON_CHOICES
                .iter()
                .position(|(choice, _)| choice.id() == id)
        })
        .unwrap_or(0)
}

fn pick_restored_index(found: Option<usize>, fallback: usize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    found.unwrap_or_else(|| fallback.min(len - 1))
}

const fn has_shortcut_modifier(ev: &KeyEvent) -> bool {
    ev.mods.ctrl || ev.mods.alt || ev.mods.cmd
}

fn is_activation_key(key: &Key) -> bool {
    *key == Key::Enter || matches!(key, Key::Text(s) if s == " ")
}

fn next_glyph_index(current: usize, total: usize, key: &Key) -> Option<usize> {
    let last = total.saturating_sub(1);
    match key {
        Key::Right => Some((current + 1).min(last)),
        Key::Left => Some(current.saturating_sub(1)),
        Key::Down => Some((current + GLYPH_GRID_COLUMNS).min(last)),
        Key::Up => Some(current.saturating_sub(GLYPH_GRID_COLUMNS)),
        _ => None,
    }
}
