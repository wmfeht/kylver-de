// SPDX-License-Identifier: MIT

use kylver_luau::{ModalCtx, ModalSpec};
use kylver_shell_core::{ActiveModal, LUAU_MODAL_SURFACE_ID, ShellAction, ShellDispatcher};

use super::LuauModalSurface;
use super::native::{is_native_picker_id, open_native_target, resolve_native_modal};

fn parse_modal_command_args(raw: Option<&str>, requested: &str) -> serde_json::Value {
    let mut map = match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => serde_json::Map::new(),
        Some(text) => match serde_json::from_str::<serde_json::Value>(text) {
            Ok(serde_json::Value::Object(obj)) => obj,
            Ok(serde_json::Value::Null) => serde_json::Map::new(),
            Ok(other) => {
                tracing::warn!(
                    modal = requested,
                    kind = ?other,
                    "luau-modal command arguments must be a JSON object; falling back to empty object"
                );
                serde_json::Map::new()
            }
            Err(err) => {
                tracing::warn!(
                    modal = requested,
                    error = %err,
                    "invalid JSON arguments for luau-modal command; falling back to empty object"
                );
                serde_json::Map::new()
            }
        },
    };

    map.entry("_command".to_owned())
        .or_insert_with(|| serde_json::Value::String(requested.to_owned()));

    serde_json::Value::Object(map)
}

impl LuauModalSurface {
    fn same_toggle_target(&self, requested: &str, resolved_id: &str) -> bool {
        self.active_modal.get().is_some_and(|current| {
            if current.ext_id != resolved_id {
                return false;
            }
            if requested == resolved_id {
                return true;
            }
            match current
                .args
                .get("_command")
                .and_then(serde_json::Value::as_str)
            {
                Some(active_cmd) => active_cmd == requested,
                None => true,
            }
        })
    }

    fn resolve_modal_target(&self, requested: &str) -> Result<(String, ModalSpec), String> {
        if let Some((native_id, native_spec)) = resolve_native_modal(requested) {
            return Ok((native_id.to_owned(), native_spec));
        }
        let mgr = self
            .extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let resolved = mgr
            .resolve_modal_id(requested)
            .ok_or_else(|| format!("unknown modal `{requested}`"))?;
        let spec = mgr.modal_spec(&resolved).unwrap_or_default();
        Ok((resolved, spec))
    }

    pub(super) fn open_command(
        &mut self,
        action: &str,
        args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<serde_json::Value, String> {
        let requested = args
            .first()
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| format!("luau-modal `{action}` requires a modal ID"))?;
        let (resolved_id, spec) = self.resolve_modal_target(requested)?;
        if action == "toggle" && self.same_toggle_target(requested, &resolved_id) {
            self.dismiss_active("toggle", dispatcher);
            return Ok(serde_json::json!({
                "modal_id": resolved_id,
                "visible": false,
            }));
        }

        let parsed_args = parse_modal_command_args(args.get(1).map(String::as_str), requested);
        self.activate_modal(&resolved_id, spec, parsed_args);
        dispatcher.dispatch(ShellAction::ShowPanel(LUAU_MODAL_SURFACE_ID.to_owned()));
        dispatcher.dispatch(ShellAction::RequestRedraw);
        Ok(serde_json::json!({
            "modal_id": resolved_id,
            "visible": true,
        }))
    }

    fn notify_replaced_modal(&self, prev: &ActiveModal) {
        if is_native_picker_id(&prev.ext_id) {
            self.close_native_picker(&prev.ext_id, "replaced");
            return;
        }
        let prev_h = self
            .extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extension_handle(&prev.ext_id);
        if let Some(handle) = prev_h {
            handle.try_on_modal_close("replaced");
        }
    }

    fn open_modal_target(
        &self,
        resolved_id: &str,
        parsed_args: serde_json::Value,
        modal_ctx: &ModalCtx,
    ) {
        if open_native_target(self, resolved_id, &parsed_args, modal_ctx) {
            return;
        }
        let target_handle = self
            .extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extension_handle(resolved_id);
        if let Some(target) = target_handle {
            let _ = target.on_modal_open(parsed_args, modal_ctx);
        }
    }

    fn activate_modal(
        &mut self,
        resolved_id: &str,
        spec: ModalSpec,
        parsed_args: serde_json::Value,
    ) {
        let cached = self.cached_context();
        let previous = self.active_modal.set_with_target(
            ActiveModal {
                ext_id: resolved_id.to_owned(),
                args: parsed_args.clone(),
                monitor: cached.has_context.then(|| cached.output_name.clone()),
                spec,
            },
            cached.focused_window_id,
        );

        if previous
            .as_ref()
            .is_some_and(|prev| prev.ext_id != resolved_id)
        {
            self.image_pool.clear();
        }
        self.sync_image_pool_for_modal(Some(resolved_id));
        self.open_generation = self.open_generation.saturating_add(1);
        let modal_ctx = ModalCtx {
            monitor_name: cached.output_name,
            monitor_width: cached.output_size.0.round().max(1.0) as u32,
            monitor_height: cached.output_size.1.round().max(1.0) as u32,
            scale: cached.scale,
            font_scale: cached.font_scale,
            corner_radius: cached.corner_radius,
            card_border_width: cached.card_border_width,
            reduce_motion: cached.reduce_motion,
            is_light: cached.is_light,
            emoji_font: kylver_kit::fonts::has_emoji_font(),
            caps_lock: cached.caps_lock,
            lid_closed: cached.lid_closed,
            xkb_layout: cached.xkb_layout,
            args: parsed_args.clone(),
            open_generation: self.open_generation,
        };
        if let Some(prev) = previous.as_ref().filter(|prev| prev.ext_id != resolved_id) {
            self.notify_replaced_modal(prev);
        }
        self.open_modal_target(resolved_id, parsed_args, &modal_ctx);
    }
}
