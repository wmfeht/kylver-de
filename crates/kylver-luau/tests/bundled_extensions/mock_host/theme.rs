// SPDX-License-Identifier: MIT

use kylver_luau::{HostError, HostResult};
use serde_json::{Value, json};

use super::{MockHostState, extract_id_param};

impl MockHostState {
    pub(super) fn theme(&mut self, method: &str, params: &Value) -> HostResult<Value> {
        match method {
            "text_size" => Ok(json!(13.0)),
            "set_text_size" => Ok(json!({ "ok": true, "base_size": 14.0 })),
            "backgrounds" => Ok(self
                .wallpapers
                .clone()
                .map_or_else(backgrounds, Value::Array)),
            "wallpaper_dirs" => Ok(self
                .wallpaper_dirs_info
                .clone()
                .unwrap_or_else(default_wallpaper_dirs_info)),
            "wallpaper_mode" => Ok(Value::String(
                self.wallpaper_mode
                    .clone()
                    .unwrap_or_else(|| "same".to_owned()),
            )),
            "set_wallpaper_mode" => {
                if let Some(mode) = extract_id_param(params, &["mode", "value"]) {
                    self.wallpaper_mode = Some(mode);
                }
                Ok(json!({ "ok": true, "mode": self.wallpaper_mode }))
            }
            "wallpaper_outputs" => {
                if self.fail_wallpaper_outputs {
                    return Err(HostError::OperationFailed(
                        "output list unavailable".to_owned(),
                    ));
                }
                Ok(self.wallpaper_outputs_info.clone().unwrap_or_else(
                    || json!({ "available": false, "outputs": [], "mirrored": {} }),
                ))
            }
            "choose_wallpaper_image" => Ok(json!({ "ok": true, "started": true })),
            "open_wallpaper_folder" => Ok(json!({ "ok": true })),
            "list" => Ok(self.theme_list()),
            "current" => Ok(Value::String(self.active_theme.clone())),
            "apply" => {
                if let Some(slug) = extract_id_param(params, &["slug", "name"]) {
                    self.active_theme = slug;
                    self.preview_theme = None;
                }
                Ok(json!({ "ok": true, "active": self.active_theme }))
            }
            "preview_colors" | "preview" => {
                self.preview_theme = extract_id_param(params, &["slug", "name"]);
                Ok(json!({ "ok": true, "preview": self.preview_theme }))
            }
            "revert_preview" => {
                self.preview_theme = None;
                Ok(json!({ "ok": true }))
            }
            "remove" => self.remove_theme(params),
            "prefetch_thumbnails" => Ok(json!({ "ok": true, "queued": 2 })),
            _ => Ok(super::ok()),
        }
    }

    fn theme_list(&self) -> Value {
        let active = self.active_theme.clone();
        let list: Vec<Value> = self
            .themes
            .iter()
            .cloned()
            .map(|mut item| {
                if let Some(obj) = item.as_object_mut() {
                    let is_active = obj
                        .get("slug")
                        .and_then(Value::as_str)
                        .is_some_and(|slug| slug == active);
                    obj.insert("is_active".to_owned(), Value::Bool(is_active));
                }
                item
            })
            .collect();
        Value::Array(list)
    }

    fn remove_theme(&mut self, params: &Value) -> HostResult<Value> {
        if let Some(slug) = extract_id_param(params, &["slug", "name"]) {
            let deletable = self
                .themes
                .iter()
                .find(|t| t.get("slug").and_then(Value::as_str) == Some(slug.as_str()))
                .and_then(|t| t.get("deletable").and_then(Value::as_bool))
                .unwrap_or(false);
            if !deletable {
                return Err(HostError::InvalidArgument(format!(
                    "cannot remove stock theme `{slug}`"
                )));
            }
            self.themes
                .retain(|t| t.get("slug").and_then(Value::as_str) != Some(slug.as_str()));
        }
        Ok(json!({ "ok": true }))
    }
}

fn default_wallpaper_dirs_info() -> Value {
    json!({
        "dirs": [
            "/home/tester/.config/kylver/wallpapers",
            "/home/tester/Pictures/Wallpapers",
            "/usr/share/kylver/wallpapers"
        ],
        "user_dirs": [
            "/home/tester/.config/kylver/wallpapers",
            "/home/tester/Pictures/Wallpapers"
        ],
        "primary_dir": "/home/tester/.config/kylver/wallpapers",
        "can_choose_image": true,
        "can_open_folder": true
    })
}

fn backgrounds() -> Value {
    json!([
        {
            "path": "/home/tester/.config/kylver/wallpapers/everforest/01-forest.png",
            "filename": "01-forest.png",
            "label": "Forest",
            "theme_slug": "everforest",
            "is_user": true,
            "is_video": false,
            "is_active": true,
            "thumbnail_path": "/cache/thumbs/forest.jpg",
            "width": 1920,
            "height": 1080,
            "file_size": 500_000
        },
        {
            "path": "/home/tester/.config/kylver/wallpapers/02-ridge.webp",
            "filename": "02-ridge.webp",
            "label": "Ridge",
            "theme_slug": "",
            "is_user": true,
            "is_video": false,
            "is_active": false,
            "thumbnail_path": null,
            "width": 2560,
            "height": 1440,
            "file_size": 2_000_000
        }
    ])
}
