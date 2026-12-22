// SPDX-License-Identifier: MIT

use serde_json::Value;

use super::SettingsState;
use crate::host::ConfigFileKind;

impl SettingsState {
    pub(super) fn reconcile_extension_selection(&mut self) {
        if self
            .selected_extension_id
            .as_deref()
            .is_some_and(|id| !self.extensions.iter().any(|e| e.id == id))
        {
            self.selected_extension_id = None;
        }
    }

    pub(super) fn reconcile_layout_selection(&mut self) {
        if self
            .selected_layout_id
            .as_deref()
            .is_some_and(|id| !self.layouts.iter().any(|l| l.id == id))
        {
            self.selected_layout_id = None;
        }
    }

    /// Updates a single extension setting value via the host.
    pub fn update_extension_setting(&mut self, id: &str, key: &str, value: Value) {
        if !self.guard_config_write(ConfigFileKind::Shell) {
            return;
        }
        self.record_host_result(self.host.update_extension_setting(id, key, value), None);
        self.refresh_from_host();
    }

    /// Activates workspace layout plugin `id` on the compositor.
    pub fn set_layout(&mut self, id: &str) {
        self.record_host_result(self.host.set_layout(id), None);
        self.refresh_from_host();
    }

    pub fn reload_layouts(&mut self) {
        self.record_host_result(
            self.host.reload_layouts(),
            Some("Reloaded layout plugins".to_owned()),
        );
        self.refresh_from_host();
    }

    pub fn select_layout_plugin(&mut self, id: &str) {
        self.collapsed_layout_search = None;
        self.selected_layout_id = Some(id.to_owned());
    }

    pub fn set_workspace_layout_assignment(&mut self, workspace: u32, layout_id: Option<&str>) {
        let banner = match layout_id {
            Some(id) => format!("Assigned workspace {workspace} to {id}"),
            None => format!("Cleared layout override for workspace {workspace}"),
        };
        self.record_host_result(
            self.host
                .set_workspace_layout_assignment(workspace, layout_id),
            Some(banner),
        );
        self.refresh_from_host();
    }

    pub fn update_layout_default(&mut self, id: &str, key: &str, value: Value) {
        self.record_host_result(
            self.host.update_layout_default(id, key, value),
            Some(format!("Updated `{key}` for `{id}`")),
        );
        self.refresh_from_host();
    }

    pub fn add_layout_string_list_item(&mut self, layout_id: &str, key: &str, raw_item: &str) {
        let Some(edit) = StringListEdit::append(raw_item) else {
            return;
        };
        let current = self
            .layouts
            .iter()
            .find(|l| l.id == layout_id)
            .and_then(|l| l.default_json(key));
        if let Some(updated) = edit.apply(current.as_ref()) {
            self.update_layout_default(layout_id, key, updated);
        }
    }

    pub fn remove_layout_string_list_item(&mut self, layout_id: &str, key: &str, index: usize) {
        let current = self
            .layouts
            .iter()
            .find(|l| l.id == layout_id)
            .and_then(|l| l.default_json(key));
        if let Some(updated) = StringListEdit::Remove(index).apply(current.as_ref()) {
            self.update_layout_default(layout_id, key, updated);
        }
    }

    /// Reloads `.luau` window decoration packs on the compositor.
    pub fn reload_decorations(&mut self) {
        self.record_host_result(
            self.host.reload_decorations(),
            Some("Reloaded window decoration packs".to_owned()),
        );
        self.refresh_from_host();
    }

    /// Selects extension `id` to show its declarative settings schema panel.
    pub fn select_extension(&mut self, id: &str) {
        self.collapsed_extension_search = None;
        self.selected_extension_id = Some(id.to_owned());
    }

    /// Toggles visibility of the Luau error traceback box for extension `id`.
    pub fn toggle_extension_traceback(&mut self, id: &str) {
        if !self.expanded_tracebacks.remove(id) {
            self.expanded_tracebacks.insert(id.to_owned());
        }
    }

    /// Enables or disables shell extension `id`.
    pub fn set_extension_enabled(&mut self, id: &str, enabled: bool) {
        if !self.guard_config_write(ConfigFileKind::Shell) {
            return;
        }
        self.record_host_result(self.host.set_extension_enabled(id, enabled), None);
        self.refresh_from_host();
    }

    /// Hot-reloads shell extension `id`.
    pub fn reload_extension(&mut self, id: &str) {
        self.record_host_result(
            self.host.reload_extension(id),
            Some(format!("Reloaded extension `{id}`")),
        );
        self.refresh_from_host();
    }

    /// Appends a non-empty string item to a `StringList` extension setting.
    pub fn add_extension_string_list_item(&mut self, ext_id: &str, key: &str, raw_item: &str) {
        let Some(edit) = StringListEdit::append(raw_item) else {
            return;
        };
        self.edit_plugin_strings(PluginSetting::Extension { ext_id, key }, edit);
    }

    /// Removes the element at `index` from a `StringList` extension setting.
    pub fn remove_extension_string_list_item(&mut self, ext_id: &str, key: &str, index: usize) {
        self.edit_plugin_strings(
            PluginSetting::Extension { ext_id, key },
            StringListEdit::Remove(index),
        );
    }

    pub(super) fn edit_plugin_strings(
        &mut self,
        setting: PluginSetting<'_>,
        edit: StringListEdit<'_>,
    ) {
        if let Some(updated) = edit.apply(setting.value(self)) {
            setting.update(self, updated);
        }
    }
}

pub(super) enum PluginSetting<'a> {
    Extension { ext_id: &'a str, key: &'a str },
    SyncTarget { id: &'a str, key: &'a str },
}

impl PluginSetting<'_> {
    fn value<'s>(&self, state: &'s SettingsState) -> Option<&'s Value> {
        match *self {
            Self::Extension { ext_id, key } => state
                .extensions
                .iter()
                .find(|e| e.id == ext_id)
                .and_then(|e| e.values.get(key)),
            Self::SyncTarget { id, key } => state
                .sync_targets
                .iter()
                .find(|t| t.id == id)
                .and_then(|t| t.resolved_settings.get(key)),
        }
    }

    fn update(self, state: &mut SettingsState, value: Value) {
        match self {
            Self::Extension { ext_id, key } => state.update_extension_setting(ext_id, key, value),
            Self::SyncTarget { id, key } => state.update_sync_target_setting(id, key, value),
        }
    }
}

// Both extension and sync plugin settings expose StringList values as JSON arrays.
pub(super) enum StringListEdit<'a> {
    Append(&'a str),
    Remove(usize),
}

impl<'a> StringListEdit<'a> {
    pub(super) fn append(raw: &'a str) -> Option<Self> {
        let item = raw.trim();
        (!item.is_empty()).then_some(Self::Append(item))
    }

    fn apply(self, value: Option<&Value>) -> Option<Value> {
        let mut items = string_items(value);
        match self {
            Self::Append(item) => items.push(Value::String(item.to_owned())),
            Self::Remove(index) if index < items.len() => {
                items.remove(index);
            }
            Self::Remove(_) => return None,
        }
        Some(Value::Array(items))
    }
}

fn string_items(value: Option<&Value>) -> Vec<Value> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| item.is_string())
        .cloned()
        .collect()
}
