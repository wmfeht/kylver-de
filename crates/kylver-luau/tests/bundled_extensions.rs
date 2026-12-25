// SPDX-License-Identifier: MIT

//! Integration tests validating all 23 bundled `--!strict` `.luau` shell extensions under
//! `extensions/` against a realistic Kylver mock [`HostBridge`].

use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use kylver_luau::{
    ExtensionKind, ExtensionManager, ExtensionStatus, HostBridge, HostError, HostResult,
    ManifestSource, ModalCtx, MonitorCtx, OverlayCtx, PanelCtx, ServiceDomain, UiCommand, ViewNode,
    XdgPaths,
};
use serde_json::{Value, json};

#[path = "bundled_extensions/mock_host/mod.rs"]
mod mock_host;
use mock_host::RealisticMockHostBridge;

#[path = "bundled_extensions/clock_and_indicators.rs"]
mod clock_and_indicators;
#[path = "bundled_extensions/discovery_smoke.rs"]
mod discovery_smoke;
#[path = "bundled_extensions/modals_and_pickers.rs"]
mod modals_and_pickers;
#[path = "bundled_extensions/monitor_and_perf.rs"]
mod monitor_and_perf;
#[path = "bundled_extensions/network_bluetooth_power.rs"]
mod network_bluetooth_power;
#[path = "bundled_extensions/notifications.rs"]
mod notifications;
#[path = "bundled_extensions/tray.rs"]
mod tray;
#[path = "bundled_extensions/wallpaper_picker_library.rs"]
mod wallpaper_picker_library;
#[path = "bundled_extensions/wallpaper_picker_outputs.rs"]
mod wallpaper_picker_outputs;
#[path = "bundled_extensions/workspaces_and_media.rs"]
mod workspaces_and_media;

const BUNDLED_EXTENSION_IDS: &[&str] = &[
    "kylver.audio",
    "kylver.bluetooth",
    "kylver.capture",
    "kylver.clipboard",
    "kylver.clock",
    "kylver.emojis",
    "kylver.indicators",
    "kylver.keyboard-layout",
    "kylver.media",
    "kylver.menu-dialog",
    "kylver.monitor",
    "kylver.network",
    "kylver.notifications",
    "kylver.osd",
    "kylver.perf",
    "kylver.polkit",
    "kylver.portal-picker",
    "kylver.power",
    "kylver.stay-awake",
    "kylver.theme-picker",
    "kylver.tray",
    "kylver.wallpaper-picker",
    "kylver.workspaces",
];

fn bundled_extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")
}

fn bundled_manager(host: Arc<dyn HostBridge>) -> ExtensionManager {
    ExtensionManager::with_dirs(host, Some(bundled_extensions_dir()), None)
}

fn assert_not_error_badge(ext_id: &str, node: &ViewNode) {
    if let ViewNode::BarIconButton { props, .. } = node
        && let Some(key) = &props.events.key
    {
        assert!(
            !key.starts_with("error:"),
            "extension '{ext_id}' rendered an isolated error badge: {node:?}"
        );
    }
}

fn container_children(node: &ViewNode) -> &[ViewNode] {
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => children,
        _ => &[],
    }
}

fn view_children(node: &ViewNode) -> &[ViewNode] {
    match node {
        ViewNode::PanelHero { trailing, .. } | ViewNode::SectionHeader { trailing, .. } => {
            trailing.as_deref().map_or(&[], std::slice::from_ref)
        }
        _ => container_children(node),
    }
}

fn count_nodes(node: &ViewNode) -> usize {
    1 + view_children(node).iter().map(count_nodes).sum::<usize>()
}

fn texts_in(node: &ViewNode) -> Vec<&str> {
    let mut texts = Vec::new();
    collect_texts(node, &mut texts);
    texts
}

fn collect_texts<'a>(node: &'a ViewNode, out: &mut Vec<&'a str>) {
    match node {
        ViewNode::Text { text, .. } | ViewNode::Marquee { text, .. } => out.push(text.as_str()),
        ViewNode::BarIconButton {
            label: Some(lbl), ..
        } => {
            out.push(lbl.as_str());
        }
        ViewNode::Button { label, .. } => out.push(label.as_str()),
        ViewNode::Toggle {
            label, description, ..
        } => {
            out.push(label.as_str());
            if let Some(desc) = description {
                out.push(desc.as_str());
            }
        }
        ViewNode::Segmented { options, .. } => {
            for opt in options {
                out.push(opt.label.as_str());
            }
        }
        ViewNode::PanelHero {
            title, subtitle, ..
        } => {
            out.push(title.as_str());
            if let Some(sub) = subtitle {
                out.push(sub.as_str());
            }
        }
        ViewNode::SectionHeader { title, .. } => out.push(title.as_str()),
        ViewNode::MenuRow { label, .. } => out.push(label.as_str()),
        _ => {}
    }
    for child in view_children(node) {
        collect_texts(child, out);
    }
}

fn default_test_monitor_ctx(panel_open: bool) -> MonitorCtx {
    MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        width: 1920,
        height: 1080,
        scale: 1.0,
        bar_position: "top".to_owned(),
        bar_thickness: 30.0,
        available_bar_span: None,
        font_scale: 1.0,
        vertical: false,
        panel_open,
        fullscreen: false,
        reduce_motion: false,
    }
}

fn default_test_panel_ctx(panel_id: &str) -> PanelCtx {
    PanelCtx {
        panel_id: Some(panel_id.to_owned()),
        monitor_name: "DP-1".to_owned(),
        width: 360.0,
        max_height: 540.0,
        font_scale: 1.0,
        reduce_motion: false,
    }
}

fn default_test_modal_ctx() -> ModalCtx {
    ModalCtx {
        monitor_name: "DP-1".to_owned(),
        monitor_width: 1920,
        monitor_height: 1080,
        scale: 1.0,
        font_scale: 1.0,
        corner_radius: 10.0,
        reduce_motion: false,
        is_light: false,
        args: json!({}),
        open_generation: 1,
        ..ModalCtx::default()
    }
}

fn merge_config(entry: &mut Value, patch: Value) {
    if let (Value::Object(base), Value::Object(updates)) = (entry, patch) {
        base.extend(updates);
    }
}

fn validate_mock_fs_path(path: &Path) -> HostResult<()> {
    if path.as_os_str().to_string_lossy().trim().is_empty() {
        return Err(HostError::InvalidArgument("empty fs path".to_owned()));
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(HostError::InvalidArgument(format!(
            "parent directory traversal '..' forbidden in fs path: {}",
            path.display()
        )));
    }
    Ok(())
}

fn read_error(path: &Path, err: std::io::Error) -> HostError {
    if err.kind() == std::io::ErrorKind::NotFound {
        HostError::NotFound(path.display().to_string())
    } else {
        HostError::OperationFailed(err.to_string())
    }
}

impl HostBridge for RealisticMockHostBridge {
    fn timer_schedule(&self, _ext_id: &str, _spec: kylver_luau::TimerSpec) -> HostResult<String> {
        if self.fail_timers.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(HostError::OperationFailed(
                "timer quota exhausted".to_owned(),
            ));
        }
        Err(HostError::Unsupported("timer_schedule".to_owned()))
    }

    fn config_get(&self, ext_id: &str) -> HostResult<Value> {
        let s = self.lock_state();
        Ok(s.configs.get(ext_id).cloned().unwrap_or_else(|| json!({})))
    }

    fn config_update_self(&self, ext_id: &str, patch: Value) -> HostResult<Value> {
        let mut s = self.lock_state();
        let entry = s
            .configs
            .entry(ext_id.to_owned())
            .or_insert_with(|| json!({}));
        merge_config(entry, patch);
        Ok(entry.clone())
    }

    fn ui_command(&self, ext_id: &str, command: UiCommand) -> HostResult<Value> {
        self.lock_state()
            .ui_commands
            .push((ext_id.to_owned(), command));
        Ok(json!({ "ok": true }))
    }

    fn tz_query(&self, _ext_id: &str, action: &str, params: Value) -> HostResult<Value> {
        let state = self.lock_state();
        match action {
            "offset" | "offset_secs" => state.timezone_offset(&params),
            other => Err(HostError::Unsupported(format!("tz_query({other})"))),
        }
    }

    fn fs_exists(&self, _ext_id: &str, path: &str) -> HostResult<bool> {
        validate_mock_fs_path(Path::new(path))?;
        let s = self.lock_state();
        if s.virtual_files.contains_key(path) {
            return Ok(true);
        }
        Ok(Path::new(path).exists())
    }

    fn fs_read(&self, _ext_id: &str, path: &str) -> HostResult<String> {
        let file = Path::new(path);
        validate_mock_fs_path(file)?;
        {
            let s = self.lock_state();
            if let Some(content) = s.virtual_files.get(path) {
                return Ok(content.clone());
            }
        }
        std::fs::read_to_string(file).map_err(|err| read_error(file, err))
    }

    fn fs_write_atomic(&self, _ext_id: &str, path: &str, data: &[u8]) -> HostResult<()> {
        validate_mock_fs_path(Path::new(path))?;
        let content = String::from_utf8_lossy(data).into_owned();
        self.lock_state()
            .virtual_files
            .insert(path.to_owned(), content);
        Ok(())
    }

    fn xdg_paths(&self) -> HostResult<XdgPaths> {
        Ok(XdgPaths {
            home: "/mock/home".to_owned(),
            config_home: "/mock/config".to_owned(),
            state_home: "/mock/state".to_owned(),
            cache_home: "/mock/cache".to_owned(),
            data_home: "/mock/data".to_owned(),
            runtime_dir: Some("/mock/run".to_owned()),
        })
    }

    fn service_call(
        &self,
        ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        params: Value,
    ) -> HostResult<Value> {
        let mut s = self.lock_state();
        s.service_calls
            .push((ext_id.to_owned(), domain, method.to_owned(), params.clone()));
        s.dispatch(domain, method, &params)
    }

    fn notifications_status(&self, ext_id: &str) -> HostResult<Value> {
        Ok(self
            .lock_state()
            .notification_call(ext_id, "status")
            .notification_status())
    }

    fn notifications_list_active(&self, ext_id: &str) -> HostResult<Value> {
        Ok(self
            .lock_state()
            .notification_call(ext_id, "list_active")
            .active_notifications())
    }

    fn notifications_list_history(&self, ext_id: &str, _limit: Option<usize>) -> HostResult<Value> {
        let mut state = self.lock_state();
        state.notification_call(ext_id, "list_history");
        Ok(Value::Array(state.history.clone()))
    }

    fn notifications_is_dnd(&self, ext_id: &str) -> HostResult<bool> {
        Ok(self.lock_state().notification_call(ext_id, "is_dnd").dnd)
    }

    fn notifications_set_dnd(&self, ext_id: &str, enabled: bool) -> HostResult<bool> {
        let mut state = self.lock_state();
        state.notification_call(ext_id, "set_dnd");
        state.dnd = enabled;
        Ok(state.dnd)
    }

    fn notifications_toggle_dnd(&self, ext_id: &str) -> HostResult<bool> {
        let mut state = self.lock_state();
        state.notification_call(ext_id, "toggle_dnd");
        state.dnd = !state.dnd;
        Ok(state.dnd)
    }

    fn notifications_dismiss(&self, ext_id: &str, id: Option<u32>) -> HostResult<bool> {
        Ok(self
            .lock_state()
            .notification_call(ext_id, format!("dismiss:{id:?}"))
            .dismiss_notification(id))
    }

    fn notifications_mark_read(&self, ext_id: &str, id: u32) -> HostResult<bool> {
        Ok(self
            .lock_state()
            .notification_call(ext_id, format!("mark_read:{id}"))
            .mark_read(id))
    }

    fn notifications_mark_read_ids(&self, ext_id: &str, ids: &[u32]) -> HostResult<usize> {
        Ok(self
            .lock_state()
            .notification_call(ext_id, format!("mark_read_ids:{ids:?}"))
            .mark_read_ids(ids))
    }

    fn notifications_mark_all_read(&self, ext_id: &str) -> HostResult<()> {
        self.lock_state()
            .notification_call(ext_id, "mark_all_read")
            .mark_all_read();
        Ok(())
    }

    fn notifications_remove_history(&self, ext_id: &str, id: u32) -> HostResult<bool> {
        Ok(self
            .lock_state()
            .notification_call(ext_id, format!("remove_history:{id}"))
            .remove_notification(id))
    }

    fn notifications_clear_history(&self, ext_id: &str) -> HostResult<()> {
        self.lock_state()
            .notification_call(ext_id, "clear_history")
            .clear_history();
        Ok(())
    }

    fn notifications_set_app_muted(
        &self,
        ext_id: &str,
        app_name: &str,
        muted: bool,
    ) -> HostResult<()> {
        self.lock_state()
            .notification_call(ext_id, format!("set_app_muted:{app_name}:{muted}"));
        Ok(())
    }

    fn notifications_invoke(&self, ext_id: &str, id: Option<u32>) -> HostResult<bool> {
        self.lock_state()
            .notification_call(ext_id, format!("invoke:{id:?}"));
        Ok(true)
    }

    fn notifications_invoke_action(&self, ext_id: &str, id: u32, key: &str) -> HostResult<bool> {
        self.lock_state()
            .notification_call(ext_id, format!("invoke_action:{id}:{key}"));
        Ok(true)
    }

    fn notifications_send_test(&self, ext_id: &str) -> HostResult<u32> {
        self.lock_state().notification_call(ext_id, "send_test");
        Ok(999)
    }
}
