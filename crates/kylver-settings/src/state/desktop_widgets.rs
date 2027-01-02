// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use kylver_services::EditorTarget;
use rune::TextEdit;

use crate::host::{DesktopPermissionAction, DesktopWidgetsSnapshot};

use super::SettingsState;

#[derive(Clone, Debug)]
pub struct DesktopWidgetsUiState {
    pub permissions_open: bool,
    pub catalog_open: bool,
    pub preview_plugin_id: Option<String>,
    pub export_output: Option<String>,
    pub import_open: bool,
    pub import_draft: TextEdit,
    pub import_preview: Option<String>,
}

impl Default for DesktopWidgetsUiState {
    fn default() -> Self {
        Self {
            permissions_open: false,
            catalog_open: false,
            preview_plugin_id: None,
            export_output: None,
            import_open: false,
            import_draft: TextEdit::new(""),
            import_preview: None,
        }
    }
}

impl SettingsState {
    pub fn refresh_desktop_widgets(&mut self) {
        self.desktop_widgets = self.host.desktop_widgets_snapshot();
    }

    pub fn open_desktop_widget_editor(&mut self) {
        self.record_host_result(
            self.host.desktop_widgets_open_editor(),
            Some("Opened desktop widget placement editor".to_owned()),
        );
        self.refresh_desktop_widgets();
    }

    pub fn set_desktop_animations_paused(&mut self, paused: bool) {
        self.record_host_result(self.host.desktop_widgets_set_pause_animations(paused), None);
        self.refresh_desktop_widgets();
    }

    pub fn add_desktop_widget(&mut self, plugin_id: &str) {
        self.record_host_result(
            self.host.desktop_widgets_add(plugin_id),
            Some(format!("Added desktop widget {plugin_id}")),
        );
        self.desktop_widgets_ui.catalog_open = false;
        self.refresh_desktop_widgets();
    }

    pub fn set_desktop_widget_enabled(&mut self, placement_id: &str, enabled: bool) {
        self.record_host_result(
            self.host.desktop_widgets_set_enabled(placement_id, enabled),
            None,
        );
        self.refresh_desktop_widgets();
    }

    pub fn remove_desktop_widget(&mut self, placement_id: &str) {
        self.record_host_result(
            self.host.desktop_widgets_remove(placement_id),
            Some(format!("Removed desktop widget {placement_id}")),
        );
        self.refresh_desktop_widgets();
    }

    pub fn move_desktop_widget_to_current_output(&mut self, placement_id: &str) {
        let target = self.desktop_widgets.primary_output.clone();
        self.record_host_result(
            self.host
                .desktop_widgets_move_to_output(placement_id, target.as_deref()),
            Some(format!("Moved {placement_id} to current output")),
        );
        self.refresh_desktop_widgets();
    }

    pub fn retry_desktop_widget(&mut self, placement_id: &str) {
        self.record_host_result(
            self.host.desktop_widgets_retry(placement_id),
            Some(format!("Retrying desktop widget {placement_id}")),
        );
        self.refresh_desktop_widgets();
    }

    pub fn open_desktop_widget_source(&mut self, plugin_id: &str) {
        let path = kylver_services::kylver_config_dir()
            .unwrap_or_else(|| PathBuf::from(".config/kylver"))
            .join("extensions")
            .join(plugin_id)
            .join("init.luau");
        let res = self
            .host
            .open_in_editor(&EditorTarget::File(path))
            .map(|_| ());
        self.record_host_result(res, None);
    }

    pub fn set_desktop_widget_permission(
        &mut self,
        placement_id: &str,
        rule_id: &str,
        action: DesktopPermissionAction,
    ) {
        self.record_host_result(
            self.host
                .desktop_widgets_set_permission(placement_id, rule_id, action),
            None,
        );
        self.refresh_desktop_widgets();
    }

    pub fn export_desktop_widget(&mut self, placement_id: &str) {
        match self.host.desktop_widgets_export(placement_id) {
            Ok(json) => {
                self.desktop_widgets_ui.export_output = Some(json);
                self.status_banner =
                    Some(format!("Exported appearance settings for {placement_id}"));
                self.save_error = None;
            }
            Err(err) => {
                self.save_error = Some(err);
            }
        }
    }

    pub fn preview_import_desktop_widget(&mut self) {
        let raw = self.desktop_widgets_ui.import_draft.text.clone();
        match self.host.desktop_widgets_import(&raw, false) {
            Ok(preview) => {
                self.desktop_widgets_ui.import_preview = Some(preview);
                self.save_error = None;
            }
            Err(err) => {
                self.desktop_widgets_ui.import_preview = None;
                self.save_error = Some(err);
            }
        }
    }

    pub fn confirm_import_desktop_widget(&mut self) {
        let raw = self.desktop_widgets_ui.import_draft.text.clone();
        match self.host.desktop_widgets_import(&raw, true) {
            Ok(_) => {
                self.desktop_widgets_ui.import_open = false;
                self.desktop_widgets_ui.import_preview = None;
                self.desktop_widgets_ui.import_draft = TextEdit::new("");
                self.status_banner = Some("Imported desktop widget appearance settings".to_owned());
                self.save_error = None;
                self.refresh_desktop_widgets();
            }
            Err(err) => {
                self.save_error = Some(err);
            }
        }
    }

    #[must_use]
    pub fn desktop_widgets_snapshot(&self) -> &DesktopWidgetsSnapshot {
        &self.desktop_widgets
    }
}
